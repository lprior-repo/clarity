use super::{
  safe_paths::project_root, EventEnvelope, FjallEventStore, FjallStoreError, SessionLockGuard,
};
use crate::redaction::REDACTION_POLICY_VERSION;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
  fs::{self, File, Permissions},
  io::{self, BufWriter, Read, Seek, Write},
  os::unix::fs::PermissionsExt,
  path::{Path, PathBuf},
};
use uuid::Uuid;

const WRITTEN: &str = "JsonlProjectionWritten";
const FAILED: &str = "JsonlProjectionFailed";

#[must_use]
pub fn is_transcript_entry(name: &std::ffi::OsStr) -> bool {
  let name = name.as_encoded_bytes();
  [
    b"projection-".as_slice(),
    b".transcript-",
    b"clarity-export-",
  ]
  .iter()
  .any(|prefix| name.starts_with(prefix))
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
  Written,
  OutOfSync,
  Unknown,
}

#[derive(Serialize)]
pub struct Report {
  pub status: Status,
  path: String,
  last_seq: Option<u64>,
  canonical_seq: Option<u64>,
  written_at: Option<String>,
}

#[derive(Deserialize)]
pub struct FileReceipt {
  pub content_hash: String,
  pub size_bytes: u64,
}

#[derive(Serialize)]
struct MetadataLine<'a> {
  session_id: &'a str,
  seq: u64,
  event_id: &'a str,
  event_type: &'a str,
  created_at: &'a str,
  #[serde(skip_serializing_if = "Option::is_none")]
  payload: Option<&'a serde_json::Value>,
}

fn write_line(mut file: impl Write, event: &EventEnvelope, raw: bool) -> io::Result<()> {
  serde_json::to_writer(
    &mut file,
    &MetadataLine {
      session_id: &event.session_id,
      seq: event.seq,
      event_id: &event.event_id,
      event_type: &event.event_type,
      created_at: &event.created_at,
      payload: raw.then_some(&event.payload),
    },
  )?;
  writeln!(file)
}

fn is_receipt(event: &EventEnvelope) -> bool {
  matches!(event.event_type.as_str(), WRITTEN | FAILED)
}

fn source_prefix(events: &[EventEnvelope]) -> &[EventEnvelope] {
  events
    .iter()
    .rposition(|event| !is_receipt(event))
    .map_or(&[], |i| &events[..=i])
}

fn location(store: &FjallEventStore, id: &str) -> PathBuf {
  store.root().join(format!(
    "projection-{:x}.jsonl",
    Sha256::digest(id.as_bytes())
  ))
}

fn path_hash(path: &Path) -> String {
  super::canonical_sha256(path.as_os_str().as_encoded_bytes())
}

#[must_use]
pub fn inspect(store: &FjallEventStore, id: &str, events: &[EventEnvelope]) -> Report {
  let path = location(store, id);
  let head = source_prefix(events).last();
  let latest = events.iter().rev().find(|event| is_receipt(event));
  let written = events
    .iter()
    .rev()
    .find(|event| event.event_type == WRITTEN);
  let status = if store.read_projection_status(id).is_err() {
    Status::Unknown
  } else if latest
    .zip(head)
    .is_some_and(|(audit, source)| matches_file(&path, audit, source))
  {
    Status::Written
  } else {
    Status::OutOfSync
  };
  Report {
    status,
    path: path.to_string_lossy().into_owned(),
    last_seq: written.and_then(|event| event.payload["source_seq"].as_u64()),
    canonical_seq: head.map(|event| event.seq),
    written_at: written.map(|event| event.created_at.clone()),
  }
}

fn matches_file(path: &Path, audit: &EventEnvelope, source: &EventEnvelope) -> bool {
  if audit.event_type != WRITTEN
    || audit.payload["source_seq"].as_u64() != Some(source.seq)
    || audit.payload["source_event_prefix_hash"].as_str() != source.event_hash.as_deref()
    || audit.payload["destination_path_hash"] != path_hash(path)
    || audit.payload["redaction_policy_version"] != REDACTION_POLICY_VERSION
    || audit.payload["mode"] != "sanitized"
  {
    return false;
  }
  let file = FileReceipt::deserialize(&audit.payload);
  file.is_ok_and(|receipt| file_matches(path, &receipt).unwrap_or(false))
}

fn file_matches(path: &Path, receipt: &FileReceipt) -> io::Result<bool> {
  use rustix::fs::{open, Mode, OFlags};
  let fd = open(
    path,
    OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
    Mode::empty(),
  )?;
  let file = File::from(fd);
  let meta = file.metadata()?;
  Ok(
    meta.is_file()
      && meta.permissions().mode() & 0o777 == 0o600
      && meta.len() == receipt.size_bytes
      && digest_matches(&file, receipt)?,
  )
}

fn digest_matches(file: impl Read, receipt: &FileReceipt) -> io::Result<bool> {
  let mut digest = Sha256::new();
  let size = io::copy(
    &mut file.take(receipt.size_bytes.saturating_add(1)),
    &mut digest,
  )?;
  Ok(
    size == receipt.size_bytes && format!("sha256:{:x}", digest.finalize()) == receipt.content_hash,
  )
}

fn stage<'a>(
  file: &mut File,
  events: impl IntoIterator<Item = &'a EventEnvelope>,
  raw: bool,
) -> io::Result<FileReceipt> {
  let mut buffer = Vec::new();
  let mut digest = Sha256::new();
  let mut writer = BufWriter::new(file);
  for event in events {
    buffer.clear();
    write_line(&mut buffer, event, raw)?;
    digest.update(&buffer);
    writer.write_all(&buffer)?;
  }
  let file = writer
    .into_inner()
    .map_err(io::IntoInnerError::into_error)?;
  let size_bytes = file.stream_position()?;
  let receipt = FileReceipt {
    content_hash: format!("sha256:{:x}", digest.finalize()),
    size_bytes,
  };
  file.rewind()?;
  if !digest_matches(&mut *file, &receipt)? {
    return Err(io::Error::other(
      "projection staging content did not verify",
    ));
  }
  file.sync_all()?;
  Ok(receipt)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
  Projection,
  SanitizedExport,
  RawExport,
}

#[derive(Debug, thiserror::Error)]
pub enum PublishError {
  #[error(transparent)]
  BeforePublish(#[from] io::Error),
  #[error("could not sync the published file's directory: {0}")]
  AfterPublish(#[source] io::Error),
}

pub fn write_export<'a>(
  path: &crate::domain::paths::SafeExportPath,
  id: &str,
  source_hash: &str,
  events: impl IntoIterator<Item = &'a EventEnvelope>,
  raw: bool,
) -> Result<FileReceipt, PublishError> {
  let mode = if raw {
    Mode::RawExport
  } else {
    Mode::SanitizedExport
  };
  publish(path.as_path(), id, source_hash, events, mode)
}

fn publish<'a>(
  path: &Path,
  id: &str,
  source_hash: &str,
  events: impl IntoIterator<Item = &'a EventEnvelope>,
  mode: Mode,
) -> Result<FileReceipt, PublishError> {
  if mode == Mode::Projection {
    match fs::symlink_metadata(path) {
      Ok(meta) if !meta.is_file() => {
        return Err(io::Error::other("projection destination is not a regular file").into());
      }
      Ok(_) => {}
      Err(err) if err.kind() == io::ErrorKind::NotFound => {}
      Err(err) => return Err(err.into()),
    }
  }
  let parent = path
    .parent()
    .ok_or_else(|| io::Error::other("projection path has no parent"))?;
  let root = project_root(parent).map_err(io::Error::other)?;
  if root.as_path() != parent {
    return Err(io::Error::other("transcript root is no longer canonical").into());
  }
  let name = path
    .file_stem()
    .and_then(|name| name.to_str())
    .ok_or_else(|| io::Error::other("invalid transcript name"))?;
  let fingerprint = source_hash
    .strip_prefix("sha256:")
    .filter(|hex| hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
    .ok_or_else(|| io::Error::other("invalid source hash"))?;
  let tmp = tempfile::Builder::new()
    .prefix(&format!(".transcript-{:x}-", Sha256::digest(id.as_bytes())))
    .permissions(Permissions::from_mode(0o700))
    .tempdir_in(root.as_path())?;
  let mut file = tempfile::Builder::new()
    .prefix(&format!("{name}-{fingerprint}-"))
    .tempfile_in(tmp.path())?;
  file
    .as_file()
    .set_permissions(Permissions::from_mode(0o600))?;
  let receipt = stage(file.as_file_mut(), events, mode == Mode::RawExport)?;
  if mode == Mode::Projection {
    file.persist(path)
  } else {
    file.persist_noclobber(path)
  }
  .map_err(|error| error.error)?;
  File::open(root.as_path())
    .and_then(|dir| dir.sync_all())
    .map_err(PublishError::AfterPublish)?;
  Ok(receipt)
}

#[derive(Debug, thiserror::Error)]
pub enum ProjectionError {
  #[error("cannot load the committed projection source: {0}")]
  Load(#[source] FjallStoreError),
  #[error("cannot record the projection audit: {0}")]
  Audit(#[source] FjallStoreError),
  #[error("cannot update the projection status cache: {0}")]
  Cache(#[source] FjallStoreError),
  #[error("no committed projection source")]
  MissingSource,
  #[error("could not publish the sanitized JSONL projection: {0}")]
  Write(#[source] PublishError),
}

struct Source<'a> {
  id: &'a str,
  seq: u64,
  hash: &'a str,
  next_seq: u64,
}

impl<'a> Source<'a> {
  fn read(id: &'a str, events: &'a [EventEnvelope]) -> Result<Self, ProjectionError> {
    let head = source_prefix(events)
      .last()
      .ok_or(ProjectionError::MissingSource)?;
    let hash = head
      .event_hash
      .as_deref()
      .ok_or(ProjectionError::MissingSource)?;
    let next_seq = events
      .last()
      .and_then(|event| event.seq.checked_add(1))
      .ok_or(ProjectionError::MissingSource)?;
    Ok(Self {
      id,
      seq: head.seq,
      hash,
      next_seq,
    })
  }

  fn audit(&self, path: &Path, file: Option<&FileReceipt>) -> EventEnvelope {
    let event_type = if file.is_some() { WRITTEN } else { FAILED };
    let mut payload = json!({
      "kind": "projection",
      "destination_path_hash": path_hash(path),
      "redaction_policy_version": REDACTION_POLICY_VERSION,
      "source_seq": self.seq,
      "source_event_prefix_hash": self.hash,
      "mode": "sanitized",
    });
    if let Some(file) = file {
      payload["content_hash"] = json!(file.content_hash);
      payload["size_bytes"] = json!(file.size_bytes);
    }
    EventEnvelope {
      session_id: self.id.into(),
      seq: self.next_seq,
      event_id: Uuid::now_v7().to_string(),
      event_type: event_type.into(),
      payload,
      created_at: Utc::now().to_rfc3339(),
      idempotency_key: format!("projection:{}:{}", self.id, self.next_seq),
      schema_version: "1.0.0".into(),
      actor: "System".into(),
      prev_event_hash: None,
      event_hash: None,
    }
  }
}

pub fn refresh(
  store: &FjallEventStore,
  id: &str,
  guard: Option<&mut SessionLockGuard<'_>>,
) -> Result<(), ProjectionError> {
  let events = store.load_events(id).map_err(ProjectionError::Load)?;
  let source = Source::read(id, &events)?;
  let path = location(store, id);
  let result = publish(
    &path,
    id,
    source.hash,
    source_prefix(&events),
    Mode::Projection,
  );
  let receipt = source.audit(&path, result.as_ref().ok());
  let batch = std::slice::from_ref(&receipt);
  guard
    .map_or_else(
      || store.append_abort_sync_all(batch, &[]),
      |guard| guard.append_refreshing(batch, &[]),
    )
    .map_err(ProjectionError::Audit)?;
  update_cache(store, id, &source, &receipt).map_err(ProjectionError::Cache)?;
  result.map(|_| ()).map_err(ProjectionError::Write)
}

fn update_cache(
  store: &FjallEventStore,
  id: &str,
  source: &Source<'_>,
  receipt: &EventEnvelope,
) -> Result<(), FjallStoreError> {
  if receipt.event_type == WRITTEN {
    store.write_projection_status(
      id,
      "written",
      Some(source.seq),
      Some(receipt.created_at.clone()),
    )
  } else {
    store.write_projection_status(id, "out_of_sync", None, None)
  }
}
