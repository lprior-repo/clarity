#![forbid(unsafe_code)]
#[path = "review/check.rs"]
mod check;
#[path = "review/child.rs"]
mod child;
mod private_output;
#[path = "review/roles.rs"]
mod roles;

use check::{Envelope, Evidence};
use clap::Parser;
use clarity_web::storage::canonical_sha256 as digest;
use clarity_web::storage::{EventEnvelope, FjallEventStore};
use roles::{Role, ROLES};
use rustix::fs::{open, renameat_with, Mode, OFlags, RenameFlags, CWD};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
  collections::BTreeMap,
  env, fs,
  io::{self, Read, Write},
  path::{Path, PathBuf},
  process::ExitCode,
};
use tokio::{
  process::Command,
  signal::unix::{signal, SignalKind},
};
use tokio_util::sync::CancellationToken;

const SCHEMA: &[u8] = include_bytes!("../../../schemas/reviewer-report.cue");
const SCHEMA_FILE: &str = "reviewer-report.cue";
const ARTIFACTS: [&str; 4] = ["kirk.json", "spec.json", "assessment.json", "bead.json"];
const FILE_LIMIT: u64 = 4 * 1024 * 1024;
const REPORT_LIMIT: u64 = 256 * 1024;

#[derive(Parser)]
#[command(
  about = "Check private Clarity artifacts and reviewer evidence against the live session."
)]
struct Args {
  bundle: PathBuf,
  #[arg(long)]
  report: Vec<PathBuf>,
  /// Write separate reviewer checklists without answer text.
  #[arg(long, value_name = "NEW_DIRECTORY")]
  prepare: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, Serialize)]
enum Error {
  ArtifactMismatch,
  ReplayFailed,
  InvalidReport,
  DuplicateReviewer,
  OutputExists,
  TooManyReports,
  ReviewUnavailable,
  ChecklistOutcomeUnknown,
  DatabaseAlreadyOpen,
  Interrupted,
}
type Result<T> = std::result::Result<T, Error>;

impl From<io::Error> for Error {
  fn from(_: io::Error) -> Self {
    Self::ReviewUnavailable
  }
}
impl From<serde_json::Error> for Error {
  fn from(_: serde_json::Error) -> Self {
    Self::ReviewUnavailable
  }
}

#[derive(Deserialize)]
struct Spec {
  session_id: String,
  metadata: Metadata,
}
#[derive(Deserialize)]
struct Metadata {
  source_event_prefix_hash: String,
}
#[derive(Serialize)]
struct Slot {
  evidence: Evidence,
  status: &'static str,
  unavailable: Vec<&'static str>,
  #[serde(flatten)]
  submission: Option<Submission>,
}
#[derive(Serialize)]
struct Submission {
  report_hash: String,
  confidence: Box<serde_json::value::RawValue>,
  low_confidence: bool,
}

#[derive(Serialize)]
struct Summary {
  bundle_hash: String,
  event_prefix_hash: String,
  hashes: BTreeMap<&'static str, String>,
  notice: &'static str,
  release_ready: bool,
  reviewers: BTreeMap<&'static str, Slot>,
  session_id: String,
}

fn read_file(path: &Path, limit: u64, error: Error) -> Result<Vec<u8>> {
  let meta = path.symlink_metadata().map_err(|_| error)?;
  if !meta.is_file() || meta.len() > limit {
    return Err(error);
  }
  let mut bytes = Vec::new();
  let bound = limit.saturating_add(1);
  fs::File::open(path)
    .map_err(|_| error)?
    .take(bound)
    .read_to_end(&mut bytes)
    .map_err(|_| error)?;
  if u64::try_from(bytes.len()).map_err(|_| error)? > limit {
    return Err(error);
  }
  Ok(bytes)
}

fn checkpoint(interrupt: &CancellationToken) -> Result<()> {
  if interrupt.is_cancelled() {
    Err(Error::Interrupted)
  } else {
    Ok(())
  }
}

async fn replay(
  session_id: &str,
  stage: &Path,
  store_root: &Path,
  interrupt: &CancellationToken,
) -> Result<PathBuf> {
  let output = stage.join("replay");
  let exe = env::current_exe()?;
  let bin =
    env::var_os("CLARITY_BIN").map_or_else(|| exe.with_file_name("clarity-web"), PathBuf::from);
  let mut command = Command::new(exe.with_file_name("clarity-plan"));
  command
    .env("CLARITY_BIN", bin)
    .env("CLARITY_FJALL_ROOT", store_root)
    .env("TMPDIR", stage)
    .args(["--resume", session_id, "--draft-only", "--output"])
    .arg(&output);
  let (status, _) = child::run(&mut command, child::Work::Replay, interrupt).await?;
  match status.code() {
    Some(0) => Ok(output),
    Some(7) | None => Err(Error::ReviewUnavailable),
    Some(_) => Err(Error::ReplayFailed),
  }
}

fn fjall_root() -> Result<PathBuf> {
  env::var_os("CLARITY_FJALL_ROOT").map_or_else(
    || {
      dirs::data_local_dir()
        .map(|path| path.join("clarity").join("fjall"))
        .ok_or(Error::ReviewUnavailable)
    },
    |path| Ok(PathBuf::from(path)),
  )
}

fn copy_snapshot(src: &Path, dst: &Path, interrupt: &CancellationToken) -> Result<()> {
  // Fjall 3 holds an exclusive File lock on this inode until its workers stop.
  // Opening the live database would run recovery; just coordinate the copy.
  let lock = open(
    src.join("lock"),
    OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
    Mode::empty(),
  )
  .map(fs::File::from)
  .map_err(|_| Error::ReplayFailed)?;
  if !lock.metadata().map_err(|_| Error::ReplayFailed)?.is_file() {
    return Err(Error::ReplayFailed);
  }
  lock.try_lock_shared().map_err(|error| match error {
    fs::TryLockError::WouldBlock => Error::DatabaseAlreadyOpen,
    fs::TryLockError::Error(_) => Error::ReplayFailed,
  })?;
  copy_tree(src, dst, interrupt)
}

fn copy_tree(src: &Path, dst: &Path, interrupt: &CancellationToken) -> Result<()> {
  checkpoint(interrupt)?;
  fs::create_dir_all(dst).map_err(|_| Error::ReplayFailed)?;
  for entry in fs::read_dir(src).map_err(|_| Error::ReplayFailed)? {
    checkpoint(interrupt)?;
    let entry = entry.map_err(|_| Error::ReplayFailed)?;
    let name = entry.file_name();
    if clarity_web::storage::session_projection::is_transcript_entry(&name) {
      continue;
    }
    let path = entry.path();
    let target = dst.join(name);
    let kind = entry.file_type().map_err(|_| Error::ReplayFailed)?;
    if kind.is_dir() {
      copy_tree(&path, &target, interrupt)?;
    } else if kind.is_file() {
      fs::copy(&path, &target).map_err(|_| Error::ReplayFailed)?;
    } else {
      return Err(Error::ReplayFailed);
    }
  }
  Ok(())
}

fn draft_prefix<'a>(events: &'a [EventEnvelope], source: &str) -> Result<&'a [EventEnvelope]> {
  let (mut kirk, mut spec, mut bead) = (false, false, false);
  let end = events
    .iter()
    .position(|event| {
      let found = match event.event_type.as_str() {
        "KirkCompiled" => &mut kirk,
        "CueSpecValidated" => &mut spec,
        "EnhancedBeadsValidated" => &mut bead,
        _ => return false,
      };
      if event.payload["validated"].as_bool() == Some(true)
        && event.payload["source_event_prefix_hash"].as_str() == Some(source)
      {
        *found = true;
      }
      kirk && spec && bead
    })
    .ok_or(Error::ArtifactMismatch)?;
  events.get(..=end).ok_or(Error::ArtifactMismatch)
}

/// §14A.6 evidence selection: each role category cites canonical event types
/// from the committed session log; categories with no committed evidence stay
/// unavailable instead of borrowing KIRK section positions.
fn slot(role: &Role, events: &[EventEnvelope]) -> Slot {
  let mut unavailable = Vec::new();
  let evidence = role
    .categories
    .iter()
    .map(|category| {
      let ids: Vec<String> = events
        .iter()
        .filter(|event| category.event_types.contains(&event.event_type.as_str()))
        .map(|event| event.event_id.clone())
        .collect();
      if ids.is_empty() {
        unavailable.push(category.name);
      }
      (category.name, ids)
    })
    .collect();
  Slot {
    evidence,
    status: "missing",
    unavailable,
    submission: None,
  }
}

fn artifact(folder: &Path, name: &str) -> Result<Vec<u8>> {
  let raw = read_file(&folder.join(name), FILE_LIMIT, Error::ArtifactMismatch)?;
  serde_json::from_slice::<BTreeMap<String, Value>>(&raw).map_err(|_| Error::ArtifactMismatch)?;
  Ok(raw)
}

async fn verify(folder: &Path, stage: &Path, interrupt: &CancellationToken) -> Result<Summary> {
  if folder.is_symlink() {
    return Err(Error::ArtifactMismatch);
  }
  let files: BTreeMap<_, _> = ARTIFACTS
    .iter()
    .map(|&name| Ok((name, artifact(folder, name)?)))
    .collect::<Result<_>>()?;
  let lookup = |name: &str| files.get(name).ok_or(Error::ArtifactMismatch);
  let spec: Spec =
    serde_json::from_slice(lookup("spec.json")?).map_err(|_| Error::ArtifactMismatch)?;
  if !spec
    .session_id
    .strip_prefix("clarity-")
    .is_some_and(|s| s.len() == 36 && s.bytes().all(|b| matches!(b,b'a'..=b'f'|b'0'..=b'9'|b'-')))
  {
    return Err(Error::ArtifactMismatch);
  }
  checkpoint(interrupt)?;
  let replay_store = stage.join("replay-store");
  let events = tokio::task::block_in_place(|| {
    copy_snapshot(&fjall_root()?, &replay_store, interrupt)?;
    checkpoint(interrupt)?;
    FjallEventStore::open(&replay_store)
      .and_then(|store| store.load_events(&spec.session_id))
      .map_err(|_| Error::ReplayFailed)
  })?;
  if events.is_empty() {
    return Err(Error::ReplayFailed);
  }
  let fresh = replay(&spec.session_id, stage, &replay_store, interrupt).await?;
  let mut hashes = BTreeMap::new();
  for (&name, bytes) in &files {
    if *bytes != read_file(&fresh.join(name), FILE_LIMIT, Error::ArtifactMismatch)? {
      return Err(Error::ArtifactMismatch);
    }
    hashes.insert(name, digest(bytes));
  }
  hashes.insert(SCHEMA_FILE, digest(SCHEMA));
  let prefix = draft_prefix(&events, &spec.metadata.source_event_prefix_hash)?;
  let event_prefix_hash = prefix
    .last()
    .and_then(|event| event.event_hash.clone())
    .ok_or(Error::ArtifactMismatch)?;
  let reviewers = ROLES
    .iter()
    .map(|role| (role.name, slot(role, prefix)))
    .collect();
  Ok(Summary {
    session_id: spec.session_id,
    event_prefix_hash,
    bundle_hash: digest(&serde_json::to_vec(&hashes)?),
    hashes,
    release_ready: false,
    reviewers,
    notice: "Citation checks do not verify reviewer identity, independence or claim accuracy.",
  })
}

async fn validate_report(
  stage: &Path,
  candidate: &Path,
  interrupt: &CancellationToken,
) -> Result<bool> {
  let mut cmd = Command::new("cue");
  cmd
    .env("TMPDIR", stage)
    .arg("export")
    .arg(stage.join(SCHEMA_FILE))
    .arg(candidate)
    .args(["-d", "#ReviewerReport", "-e", "confidence < 0.75"]);
  let (status, output) = child::run(&mut cmd, child::Work::Report, interrupt).await?;
  match status.code() {
    Some(0) => Ok(serde_json::from_slice(&output)?),
    Some(_) => Err(Error::InvalidReport),
    None => Err(Error::ReviewUnavailable),
  }
}

async fn apply_report(
  path: &Path,
  summary: &mut Summary,
  stage: &Path,
  interrupt: &CancellationToken,
) -> Result<()> {
  checkpoint(interrupt)?;
  let raw = read_file(path, REPORT_LIMIT, Error::InvalidReport)?;
  // Typed deserialization rejects duplicate keys and missing lists, including
  // lists that CUE could otherwise infer as empty during unification.
  let Envelope {
    report,
    bundle_hash,
  } = serde_json::from_slice(&raw).map_err(|_| Error::InvalidReport)?;
  let candidate = stage.join("report.json");
  private_output::file_options()
    .create(true)
    .truncate(true)
    .open(&candidate)?
    .write_all(&serde_json::to_vec(&report)?)?;
  // Evaluate the original decimal in CUE. An f64 conversion can change a verdict.
  let low_confidence = validate_report(stage, &candidate, interrupt).await?;
  let slot = summary
    .reviewers
    .get_mut(report.reviewer.as_str())
    .ok_or(Error::InvalidReport)?;
  if slot.submission.is_some() {
    return Err(Error::DuplicateReviewer);
  }
  slot.status = if bundle_hash == summary.bundle_hash
    && report.reviewed_event_prefix_hash == summary.event_prefix_hash
  {
    report.check(&slot.evidence, low_confidence)
  } else {
    "stale"
  };
  slot.submission = Some(Submission {
    report_hash: digest(&raw),
    confidence: report.confidence,
    low_confidence,
  });
  Ok(())
}

fn publish_checklists(
  destination: &Path,
  interrupt: &CancellationToken,
  populate: impl FnOnce(&Path) -> Result<()>,
  sync_parent: impl FnOnce(&fs::File) -> io::Result<()>,
) -> Result<()> {
  match destination.symlink_metadata() {
    Ok(_) => return Err(Error::OutputExists),
    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
    Err(error) => return Err(error.into()),
  }
  let parent = destination
    .parent()
    .filter(|path| !path.as_os_str().is_empty())
    .unwrap_or_else(|| Path::new("."));
  let directory = fs::File::open(parent)?;
  let stage = private_output::tempdir_builder()
    .prefix(".review-checklists-")
    .tempdir_in(parent)?;
  populate(stage.path())?;
  fs::File::open(stage.path())?.sync_all()?;
  checkpoint(interrupt)?;
  renameat_with(CWD, stage.path(), CWD, destination, RenameFlags::NOREPLACE).map_err(|error| {
    if error == rustix::io::Errno::EXIST {
      Error::OutputExists
    } else {
      Error::ReviewUnavailable
    }
  })?;
  // The staging name is no longer ours after the rename.
  let _ = stage.keep();
  sync_parent(&directory).map_err(|_| Error::ChecklistOutcomeUnknown)
}

fn write_checklists(stage: &Path, summary: &Summary) -> Result<()> {
  for role in ROLES {
    let slot = summary
      .reviewers
      .get(role.name)
      .ok_or(Error::ReviewUnavailable)?;
    let details = json!({
      "reviewer":role.name, "focus":role.focus, "bundle_hash":summary.bundle_hash,
      "reviewed_event_prefix_hash":summary.event_prefix_hash,"eligible_event_ids":slot.evidence,
      "unavailable":slot.unavailable, "schema_hash":digest(SCHEMA),
      "instructions":[
        "Inspect the relevant evidence independently. IDs alone do not prove a claim.",
        "Use each category name as a gate_id and cite eligible events for each claim.",
        "Leave review pending if required evidence is unavailable.",
        "Return the bundle_hash and a report that conforms to #ReviewerReport."
      ]
    });
    let mut file = private_output::file_options()
      .create_new(true)
      .open(stage.join(format!("{}.json", role.name)))?;
    writeln!(file, "{details:#}")?;
    file.sync_all()?;
  }
  Ok(())
}

async fn review(args: Args, interrupt: &CancellationToken) -> Result<String> {
  if args.report.len() > ROLES.len() {
    return Err(Error::TooManyReports);
  }
  let stage = private_output::tempdir_builder().tempdir()?;
  let mut result = verify(&args.bundle, stage.path(), interrupt).await?;
  fs::write(stage.path().join(SCHEMA_FILE), SCHEMA)?;
  for path in args.report {
    apply_report(&path, &mut result, stage.path(), interrupt).await?;
  }
  stage.close()?;
  let output = serde_json::to_string_pretty(&result)?;
  checkpoint(interrupt)?;
  if let Some(destination) = args.prepare {
    tokio::task::block_in_place(|| {
      publish_checklists(
        &destination,
        interrupt,
        |stage| write_checklists(stage, &result),
        fs::File::sync_all,
      )
    })?;
  }
  Ok(output)
}

async fn run_review(args: Args) -> Result<String> {
  let mut signals = signal(SignalKind::interrupt())?;
  let interrupt = CancellationToken::new();
  let token = interrupt.clone();
  let mut worker = tokio::spawn(async move { review(args, &token).await });
  let result = tokio::select! {
    biased;
    _ = signals.recv() => {
      interrupt.cancel();
      worker.await
    }
    result = &mut worker => result,
  };
  result.map_err(|_| Error::ReviewUnavailable)?
}

#[tokio::main(flavor = "multi_thread", worker_threads = 1)]
async fn main() -> ExitCode {
  rustix::process::umask(rustix::fs::Mode::from_raw_mode(0o077));
  let (code, output) = match run_review(Args::parse()).await {
    Ok(value) => (4, value),
    Err(error) => {
      let mut output = json!({"error":error,"release_ready":false});
      let code = match error {
        Error::ChecklistOutcomeUnknown => {
          output["remediation"] = json!("The checklists may already exist, but durability could not be confirmed. Inspect the destination before retrying.");
          7
        }
        Error::DatabaseAlreadyOpen => {
          output["remediation"] =
            json!("Close the other Clarity process using this database, then retry.");
          6
        }
        Error::Interrupted => 130,
        Error::ReviewUnavailable => 7,
        _ => 5,
      };
      (code, format!("{output:#}"))
    }
  };
  if writeln!(io::stdout().lock(), "{output}").is_err() {
    return ExitCode::from(7);
  }
  ExitCode::from(code)
}

#[cfg(test)]
mod publication_tests {
  use super::*;

  #[test]
  fn checklist_write_error_removes_stage_and_allows_retry() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let destination = root.path().join("checklists");
    let write = |stage: &Path| -> Result<()> {
      fs::write(stage.join("wardley.json"), b"packet")?;
      Ok(())
    };
    let interrupt = CancellationToken::new();
    let failed = publish_checklists(
      &destination,
      &interrupt,
      |stage| {
        write(stage)?;
        Err(io::Error::from(rustix::io::Errno::NOSPC).into())
      },
      fs::File::sync_all,
    );
    assert!(matches!(failed, Err(Error::ReviewUnavailable)));
    assert!(root.path().read_dir()?.next().is_none());
    assert!(publish_checklists(&destination, &interrupt, write, fs::File::sync_all).is_ok());
    assert_eq!(fs::read(destination.join("wardley.json"))?, b"packet");
    Ok(())
  }

  #[test]
  fn destination_created_while_staging_is_not_replaced() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let destination = root.path().join("checklists");
    let failed = publish_checklists(
      &destination,
      &CancellationToken::new(),
      |stage| {
        fs::write(stage.join("wardley.json"), b"packet")?;
        fs::create_dir(&destination)?;
        Ok(())
      },
      fs::File::sync_all,
    );
    assert!(matches!(failed, Err(Error::OutputExists)));
    assert!(destination.read_dir()?.next().is_none());
    assert_eq!(root.path().read_dir()?.count(), 1);
    Ok(())
  }

  #[test]
  fn interrupt_before_rename_discards_the_staged_directory() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let destination = root.path().join("checklists");
    let interrupt = CancellationToken::new();
    let failed = publish_checklists(
      &destination,
      &interrupt,
      |stage| {
        fs::write(stage.join("wardley.json"), b"packet")?;
        interrupt.cancel();
        Ok(())
      },
      fs::File::sync_all,
    );
    assert!(matches!(failed, Err(Error::Interrupted)));
    assert!(root.path().read_dir()?.next().is_none());
    Ok(())
  }

  #[test]
  fn parent_sync_error_leaves_the_published_directory() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let destination = root.path().join("checklists");
    let failed = publish_checklists(
      &destination,
      &CancellationToken::new(),
      |stage| {
        fs::write(stage.join("wardley.json"), b"packet")?;
        Ok(())
      },
      |_| Err(io::Error::other("could not sync output parent")),
    );
    assert!(matches!(failed, Err(Error::ChecklistOutcomeUnknown)));
    assert_eq!(fs::read(destination.join("wardley.json"))?, b"packet");
    assert_eq!(root.path().read_dir()?.count(), 1);
    Ok(())
  }
}
