#![forbid(unsafe_code)]
#[path = "review/check.rs"]
mod check;
#[path = "review/roles.rs"]
mod roles;

use check::{Envelope, Evidence};
use clap::Parser;
use clarity_web::storage::canonical_sha256 as digest;
use clarity_web::storage::{EventEnvelope, FjallEventStore};
use roles::{Role, ROLES};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
  collections::BTreeMap,
  env, fs,
  io::{self, Read, Write},
  path::{Path, PathBuf},
  process::{ExitCode, Stdio},
  time::Duration,
};
use tokio::{process::Command, time::timeout};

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

async fn replay(session_id: &str, output: &Path, store_root: &Path) -> Result<()> {
  let exe = env::current_exe()?;
  let bin =
    env::var_os("CLARITY_BIN").map_or_else(|| exe.with_file_name("clarity-web"), PathBuf::from);
  let mut command = Command::new(exe.with_file_name("clarity-plan"));
  command
    .env("CLARITY_BIN", bin)
    .env("CLARITY_FJALL_ROOT", store_root)
    .args(["--resume", session_id, "--draft-only", "--output"])
    .arg(output)
    .kill_on_drop(true)
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null());
  let status = timeout(Duration::from_secs(45), command.status())
    .await
    .map_err(|_| Error::ReviewUnavailable)??;
  match status.code() {
    Some(0) => Ok(()),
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

fn copy_tree(src: &Path, dst: &Path) -> Result<()> {
  fs::create_dir_all(dst).map_err(|_| Error::ReplayFailed)?;
  for entry in fs::read_dir(src).map_err(|_| Error::ReplayFailed)? {
    let entry = entry.map_err(|_| Error::ReplayFailed)?;
    let name = entry.file_name();
    if clarity_web::storage::session_projection::is_transcript_entry(&name) {
      continue;
    }
    let path = entry.path();
    let target = dst.join(name);
    let kind = entry.file_type().map_err(|_| Error::ReplayFailed)?;
    if kind.is_dir() {
      copy_tree(&path, &target)?;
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

async fn verify(folder: &Path, stage: &Path) -> Result<Summary> {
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
  let replay_store = stage.join("replay-store");
  copy_tree(&fjall_root()?, &replay_store)?;
  let events = FjallEventStore::open(&replay_store)
    .and_then(|store| store.load_events(&spec.session_id))
    .map_err(|_| Error::ReplayFailed)?;
  if events.is_empty() {
    return Err(Error::ReplayFailed);
  }
  let fresh = stage.join("replay");
  replay(&spec.session_id, &fresh, &replay_store).await?;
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

async fn validate_report(stage: &Path, candidate: &Path) -> Result<bool> {
  let mut cmd = Command::new("cue");
  cmd
    .arg("export")
    .arg(stage.join(SCHEMA_FILE))
    .arg(candidate)
    .args(["-d", "#ReviewerReport", "-e", "confidence < 0.75"])
    .kill_on_drop(true)
    .stdin(Stdio::null())
    .stderr(Stdio::null());
  let output = timeout(Duration::from_secs(15), cmd.output())
    .await
    .map_err(|_| Error::ReviewUnavailable)??;
  match output.status.code() {
    Some(0) => Ok(serde_json::from_slice(&output.stdout)?),
    Some(_) => Err(Error::InvalidReport),
    None => Err(Error::ReviewUnavailable),
  }
}

async fn apply_report(path: &Path, summary: &mut Summary, stage: &Path) -> Result<()> {
  let raw = read_file(path, REPORT_LIMIT, Error::InvalidReport)?;
  // Typed deserialization rejects duplicate keys and missing lists, including
  // lists that CUE could otherwise infer as empty during unification.
  let Envelope {
    report,
    bundle_hash,
  } = serde_json::from_slice(&raw).map_err(|_| Error::InvalidReport)?;
  let candidate = stage.join("report.json");
  fs::write(&candidate, serde_json::to_vec(&report)?)?;
  // Evaluate the original decimal in CUE. An f64 conversion can change a verdict.
  let low_confidence = validate_report(stage, &candidate).await?;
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

fn prepare(destination: &Path, summary: &Summary) -> Result<()> {
  let mut dir = fs::DirBuilder::new();
  #[cfg(unix)]
  {
    use std::os::unix::fs::DirBuilderExt;
    dir.mode(0o700);
  }
  dir.create(destination).map_err(|e| {
    if e.kind() == io::ErrorKind::AlreadyExists {
      Error::OutputExists
    } else {
      Error::ReviewUnavailable
    }
  })?;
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
    let mut options = fs::OpenOptions::new();
    #[cfg(unix)]
    {
      use std::os::unix::fs::OpenOptionsExt;
      options.mode(0o600);
    }
    let mut file = options
      .create_new(true)
      .write(true)
      .open(destination.join(format!("{}.json", role.name)))?;
    writeln!(file, "{details:#}")?;
  }
  Ok(())
}

async fn review(args: Args) -> Result<String> {
  if args.report.len() > ROLES.len() {
    return Err(Error::TooManyReports);
  }
  let stage = tempfile::tempdir()?;
  let mut result = verify(&args.bundle, stage.path()).await?;
  fs::write(stage.path().join(SCHEMA_FILE), SCHEMA)?;
  for path in args.report {
    apply_report(&path, &mut result, stage.path()).await?;
  }
  stage.close()?;
  if let Some(destination) = args.prepare {
    prepare(&destination, &result)?;
  }
  Ok(serde_json::to_string_pretty(&result)?)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
  let (code, output) = match review(Args::parse()).await {
    Ok(value) => (4, value),
    Err(error) => {
      let code = if matches!(error, Error::ReviewUnavailable) {
        7
      } else {
        5
      };
      (
        code,
        format!("{:#}", json!({"error":error,"release_ready":false})),
      )
    }
  };
  if writeln!(io::stdout().lock(), "{output}").is_err() {
    return ExitCode::from(7);
  }
  ExitCode::from(code)
}
