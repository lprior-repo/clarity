#![warn(clippy::pedantic)]
#![warn(clippy::nursery)]
#![allow(clippy::missing_errors_doc)]
// `CliFailure` (below) is intentionally detailed for human-readable CLI error
// reporting. Its size exceeds the `clippy::result_large_err` threshold, but
// every field is either a reference or a heap-allocated `String`, so the
// stack footprint is just pointer wrappers and boxing would not reduce the
// cost. The value is also constructed and immediately formatted rather than
// stored, so the size does not matter in practice.
#![allow(clippy::result_large_err)]
#![forbid(unsafe_code)]

mod interview;
use clarity_web::domain::newtypes::{RustProfile as DomainRustProfile, SessionId};
use clarity_web::intent::interview::types::RustProfile;
use clarity_web::storage::fjall_event_store::FjallStoreError;
use clarity_web::storage::safe_paths::project_root;
use std::path::PathBuf;
use std::process::ExitCode;

use chrono::Utc;
use clap::{Parser, Subcommand};
use clarity_web::domain::error::ClarityError;
use clarity_web::storage::fjall_event_store::artifact_kind_for_event;
use clarity_web::storage::{canonical_sha256, EventEnvelope, FjallEventStore};
use serde_json::{json, Value};
use uuid::Uuid;

#[derive(Parser)]
#[command(
  name = "clarity",
  version,
  about = "Clarity - Rust planning and interrogation CLI"
)]
struct Cli {
  #[arg(long, global = true)]
  json: bool,

  #[command(subcommand)]
  command: Commands,
}

#[derive(Subcommand)]
enum Commands {
  Interview {
    #[command(subcommand)]
    command: InterviewCommand,
  },
  Gates {
    #[command(subcommand)]
    command: GatesCommand,
  },
  Spec {
    #[command(subcommand)]
    command: SpecCommand,
  },
  Beads {
    #[command(subcommand)]
    command: BeadsCommand,
  },
  Sessions {
    #[command(subcommand)]
    command: SessionsCommand,
  },
}

#[derive(Subcommand)]
enum InterviewCommand {
  Start {
    #[arg(long)]
    profile: RustProfile,
  },
  /// Read one answer from stdin. Requires --expected-seq from the displayed prompt.
  Answer {
    session_id: String,
    #[arg(long)]
    expected_seq: Option<u64>,
  },
  /// Create a new session with one replaced answer read from stdin.
  Revise {
    session_id: String,
    #[arg(long)]
    question: usize,
    #[arg(long)]
    expected_seq: u64,
  },
  Resume {
    session_id: String,
  },
  Status {
    session_id: String,
  },
  Export {
    session_id: String,
    #[arg(long)]
    raw: bool,
    /// Explicit consent for a raw export; required together with --raw (§8A.2).
    #[arg(long)]
    export_consent: bool,
  },
  Abort {
    session_id: String,
  },
}

#[derive(Subcommand)]
enum GatesCommand {
  Run {
    session_id: String,
    /// Check interview coverage, scenario gaps and requirement patterns. Never certifies release readiness.
    #[arg(long)]
    draft: bool,
  },
}

#[derive(Subcommand)]
enum SpecCommand {
  Compile { session_id: String },
}

#[derive(Subcommand)]
enum BeadsCommand {
  Generate {
    session_id: String,
  },
  /// Emit validated beads to bd. Requires explicit privacy consent (§1846),
  /// distinct from raw export consent.
  Emit {
    session_id: String,
    #[arg(long)]
    privacy_consent: bool,
  },
}

#[derive(Clone, Subcommand)]
enum SessionsCommand {
  List {
    #[arg(long, default_value_t = 100)]
    limit: usize,
    #[arg(long)]
    after: Option<String>,
  },
}

struct CliOutput {
  command: &'static str,
  session_id: Option<String>,
  state: Option<&'static str>,
  last_seq: u64,
  data: Value,
  warnings: Vec<String>,
  human: String,
}

#[derive(Debug)]
struct CliFailure {
  command: &'static str,
  session_id: Option<String>,
  state: Option<&'static str>,
  last_seq: u64,
  exit_code: u8,
  error_code: &'static str,
  message: String,
  remediation: Option<String>,
  // §6A.1 item 6 / §6A.3: errors carry the events supporting the failure (when
  // applicable) and the warning list, so machine consumers need no human prose.
  evidence_event_ids: Vec<String>,
  warnings: Vec<String>,
}

#[tokio::main]
async fn main() -> ExitCode {
  let cli = Cli::parse();
  let json_mode = cli.json;
  let command = command_label(&cli.command);
  let session_id = session_id_of(&cli.command);
  // §6A.2 row 130: a SIGINT must leave committed events untouched and exit 130.
  // The command runs on a blocking thread (interactive stdin is synchronous), so
  // we race it against the interrupt signal and emit a stable envelope on exit.
  match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt()) {
    Ok(mut interrupts) => tokio::select! {
      result = tokio::task::spawn_blocking(move || run_cli(cli)) => match result {
        Ok(Ok(output)) => print_success(&output, json_mode),
        Ok(Err(failure)) => print_failure(&failure, json_mode),
        Err(join_error) => {
          print_failure(&join_failure(&join_error, command, session_id), json_mode)
        }
      },
      _ = interrupts.recv() => print_failure(&interrupted_failure(command, session_id), json_mode),
    },
    Err(_) => match run_cli(cli) {
      Ok(output) => print_success(&output, json_mode),
      Err(failure) => print_failure(&failure, json_mode),
    },
  }
}

fn run_cli(cli: Cli) -> Result<CliOutput, CliFailure> {
  match cli.command {
    Commands::Interview { command } => run_interview(command),
    Commands::Gates { command } => run_gates(command),
    Commands::Spec { command } => run_spec(command),
    Commands::Beads { command } => run_beads(command),
    Commands::Sessions { command } => run_sessions(command),
  }
}

/// Stable §6A.3 `command` label for the interrupt envelope, independent of the
/// move of `Cli` into the blocking task.
const fn command_label(command: &Commands) -> &'static str {
  match command {
    Commands::Interview { command } => match command {
      InterviewCommand::Start { .. } => "interview start",
      InterviewCommand::Answer { .. } => "interview answer",
      InterviewCommand::Revise { .. } => "interview revise",
      InterviewCommand::Resume { .. } => "interview resume",
      InterviewCommand::Status { .. } => "interview status",
      InterviewCommand::Export { .. } => "interview export",
      InterviewCommand::Abort { .. } => "interview abort",
    },
    Commands::Gates { command } => match command {
      GatesCommand::Run { .. } => "gates run",
    },
    Commands::Spec { command } => match command {
      SpecCommand::Compile { .. } => "spec compile",
    },
    Commands::Beads { command } => match command {
      BeadsCommand::Generate { .. } => "beads generate",
      BeadsCommand::Emit { .. } => "beads emit",
    },
    Commands::Sessions { command } => match command {
      SessionsCommand::List { .. } => "sessions list",
    },
  }
}

/// Best-effort session id for the interrupt envelope when the command carries one.
fn session_id_of(command: &Commands) -> Option<String> {
  match command {
    Commands::Interview { command } => match command {
      InterviewCommand::Start { .. } => None,
      InterviewCommand::Answer { session_id, .. }
      | InterviewCommand::Revise { session_id, .. }
      | InterviewCommand::Resume { session_id, .. }
      | InterviewCommand::Status { session_id, .. }
      | InterviewCommand::Export { session_id, .. }
      | InterviewCommand::Abort { session_id, .. } => Some(session_id.clone()),
    },
    Commands::Gates { command } => match command {
      GatesCommand::Run { session_id, .. } => Some(session_id.clone()),
    },
    Commands::Spec { command } => match command {
      SpecCommand::Compile { session_id } => Some(session_id.clone()),
    },
    Commands::Beads { command } => match command {
      BeadsCommand::Generate { session_id, .. } | BeadsCommand::Emit { session_id, .. } => {
        Some(session_id.clone())
      }
    },
    Commands::Sessions { .. } => None,
  }
}

/// §6A.2 row 130: SIGINT exit. Committed events are untouched; the envelope
/// reports the interrupt so machine consumers see a stable code, not a signal death.
fn interrupted_failure(command: &'static str, session_id: Option<String>) -> CliFailure {
  CliFailure {
    command,
    session_id,
    state: None,
    last_seq: 0,
    exit_code: 130,
    error_code: "Interrupted",
    message: "SIGINT received; exiting with state preserved at the last committed event."
      .to_string(),
    remediation: Some("resume the session to continue from the last committed event".into()),
    evidence_event_ids: Vec::new(),
    warnings: Vec::new(),
  }
}

fn run_interview(command: InterviewCommand) -> Result<CliOutput, CliFailure> {
  match command {
    InterviewCommand::Start { profile } => start_interview(profile),
    InterviewCommand::Answer {
      session_id,
      expected_seq,
    } => interview::answer(&session_id, expected_seq),
    InterviewCommand::Revise {
      session_id,
      question,
      expected_seq,
    } => interview::revise(&session_id, question, expected_seq),
    InterviewCommand::Resume { session_id } => interview::resume(&session_id),
    InterviewCommand::Status { session_id } => summarize_session("interview status", &session_id),
    InterviewCommand::Export {
      session_id,
      raw,
      export_consent,
    } => interview::export(&session_id, raw, export_consent),
    InterviewCommand::Abort { session_id } => interview::abort(&session_id),
  }
}

fn run_gates(command: GatesCommand) -> Result<CliOutput, CliFailure> {
  match command {
    GatesCommand::Run { session_id, draft } => interview::gates(&session_id, draft),
  }
}

fn run_spec(command: SpecCommand) -> Result<CliOutput, CliFailure> {
  match command {
    SpecCommand::Compile { session_id } => interview::compile(&session_id),
  }
}

fn run_beads(command: BeadsCommand) -> Result<CliOutput, CliFailure> {
  match command {
    BeadsCommand::Generate { session_id } => interview::bead::generate(&session_id),
    BeadsCommand::Emit {
      session_id,
      privacy_consent,
    } => interview::bead::emit(&session_id, privacy_consent),
  }
}

fn run_sessions(command: SessionsCommand) -> Result<CliOutput, CliFailure> {
  match command {
    SessionsCommand::List { limit, after } => interview::list(limit, after.as_deref()),
  }
}

fn start_interview(profile: RustProfile) -> Result<CliOutput, CliFailure> {
  const CMD: &str = "interview start";
  // §22A.6 boundary: generated session ids and profiles are validated at creation.
  let session_id = SessionId::new(format!("clarity-{}", Uuid::new_v4()))
    .map_err(|error| usage_failure(CMD, "InvalidSessionId", &error.to_string()))?
    .to_string();
  let profile = DomainRustProfile::new(profile.as_str().to_string())
    .map_err(|error| usage_failure(CMD, "InvalidProfile", &error.to_string()))?;
  // §8A.0/§8A.2 row 1: interview start runs through the pure reducer; the
  // committed log carries the reducer's decision events with the session profile
  // stamped onto `InterviewStarted` so `load()` can validate the session
  // boundary from the log alone.
  let input = clarity_web::reducer::ValidatedInput {
    session_id: session_id.clone(),
    start_profile: Some(profile.as_str().to_string()),
    ..clarity_web::reducer::ValidatedInput::default()
  };
  let decision = clarity_web::reducer::reduce(
    clarity_web::reducer::SessionState::New,
    clarity_web::reducer::Command::InterviewStart,
    &input,
    &Utc::now().to_rfc3339(),
    &[],
  );
  // §18A.1 `#LockPayload`: the reducer's lock event carries the lock payload
  // fields (owner token hash, expiry, CAS result) that `events.cue` requires.
  let mut events = decision.pre_effect_events;
  if let Some(lock) = events
    .iter_mut()
    .find(|e| e.event_type == "SessionLockAcquired")
  {
    lock.payload = lock_event(&session_id, lock.seq, "SessionLockAcquired", CMD).payload;
  }
  // §8A.0 field 6 / §18A.2: events and their derived-index updates commit in one
  // batch so the derived head cannot drift from the committed log.
  let derived: Vec<clarity_web::storage::fjall_event_store::DerivedIndexEntry> = decision
    .derived_index_updates
    .iter()
    .map(
      |u| clarity_web::storage::fjall_event_store::DerivedIndexEntry {
        index: u.index.clone(),
        key: u.key.clone(),
        value: u.value.clone(),
      },
    )
    .collect();
  let store = open_store(CMD, None)?;
  store
    .acquire_session_lock(&session_id, std::process::id())
    .map_err(|error| write_failure(CMD, &session_id, &error))?;
  let result = store
    .append_decision_batch_sync_all(&events, &derived)
    .map_err(|error| write_failure(CMD, &session_id, &error));
  let _ = store.release_session_lock_force(&session_id);
  result?;
  interview::summary(
    CMD,
    &session_id,
    &events,
    interview::persisted_projection_status(CMD, &session_id),
  )
}

#[allow(clippy::too_many_lines)]
fn summarize_session(command: &'static str, session_id: &str) -> Result<CliOutput, CliFailure> {
  let store = open_store(command, Some(session_id.to_string()))?;
  let mut events = interview::load(&store, command, session_id)?;
  // §18A.1: refresh every derived keyspace record (projection_status, bd_mappings,
  // artifacts, snapshots) from the committed log.
  refresh_durable_records(&store, session_id, &events);
  // §18A.1: record the post-commit projection write in the event log as a
  // JsonlProjectionWritten audit event. Skip when the log already ends with the
  // same projection record so repeated status calls do not grow the log, and skip
  // while the session is still in the interview phase: a mid-interview audit event
  // would shift the committed seq bookkeeping that `interview answer --expected-seq`
  // validates against.
  let projection = events
    .iter()
    .rev()
    .find(|event| event.event_type == "JsonlProjectionWritten");
  let projection_status = projection.map_or("pending", |_| "written");
  let already_recorded = matches!(
    events.last(),
    Some(event)
      if event.event_type == "JsonlProjectionWritten"
        && event
          .payload
          .get("status")
          .and_then(serde_json::Value::as_str)
          == Some(projection_status)
  );
  let interview_phase = matches!(
    clarity_web::reducer::derive_session_state(&events),
    clarity_web::reducer::SessionState::New
      | clarity_web::reducer::SessionState::Interviewing
      | clarity_web::reducer::SessionState::RepairQuestioning
      | clarity_web::reducer::SessionState::NormalQuestioningFrozen
  );
  if !already_recorded && !interview_phase {
    if let Ok(seq) = interview::next_seq(&events) {
      let projection_event =
        projection_written_event(session_id, seq, projection_status, projection);
      if store.append_event_sync_all(&projection_event).is_ok() {
        events = interview::load(&store, command, session_id)?;
      }
    }
  }
  interview::summary(
    command,
    session_id,
    &events,
    interview::persisted_projection_status(command, session_id),
  )
}

/// §18A.1: refresh every derived keyspace record (`projection_status`,
/// `bd_mappings`, `artifacts`, `snapshots`) from the committed log. Best-effort
/// per record: no failure here blocks the read-only status command.
fn refresh_durable_records(store: &FjallEventStore, session_id: &str, events: &[EventEnvelope]) {
  // §18A.1: refresh the durable projection_status record from the committed log
  // so the projection_status keyspace carries a per-session snapshot. The write
  // is best-effort; a failure here must not block the read-only status command.
  //
  // The projection record lives in the projection_status keyspace only. It is
  // deliberately NOT appended to the interview event log here: `interview
  // status` is a read-only poll that runs between answered questions, and a
  // JsonlProjectionWritten log event would consume a sequence slot and displace
  // the next UserAnswerRecorded, breaking the contiguous interview sequence the
  // reducer and the §6A.5 stale-sequence check rely on. A genuine projection
  // write is emitted by the compile/export reducer path instead.
  let projection = events
    .iter()
    .rev()
    .find(|event| event.event_type == "JsonlProjectionWritten");
  let projection_status = if projection.is_some() {
    "written"
  } else {
    "pending"
  };
  let _ = store.write_projection_status(
    session_id,
    projection_status,
    projection.map(|event| event.seq),
    projection.map(|event| event.created_at.clone()),
  );
  // §18A.1: refresh durable bd_mappings records from committed BdBeadCreated
  // events so the bd_mappings keyspace carries a per-session mapping cache. The
  // content hash comes from the BdCreateRequested payload that authorized the
  // creation, not the sealed event hash. Best-effort; a write failure must not
  // block the read-only status command.
  for event in events
    .iter()
    .filter(|event| event.event_type == "BdBeadCreated")
  {
    let local_bead_id = event
      .payload
      .get("local_bead_id")
      .and_then(serde_json::Value::as_str)
      .unwrap_or(event.event_id.as_str());
    let bd_id = event
      .payload
      .get("bd_id")
      .and_then(serde_json::Value::as_str)
      .unwrap_or(event.event_id.as_str());
    // §18A.1: the mapping content hash derives from the BdCreateRequested
    // payload that authorized the creation; fall back to the terminal event's
    // own content hash, then to the event hash.
    let request_event_id = event
      .payload
      .get("bd_create_requested_event_id")
      .and_then(serde_json::Value::as_str);
    let content_hash = request_event_id
      .and_then(|request_id| {
        events
          .iter()
          .find(|candidate| {
            candidate.event_type == "BdCreateRequested" && candidate.event_id == request_id
          })
          .and_then(|request| request.payload.get("content_hash"))
          .and_then(serde_json::Value::as_str)
      })
      .or_else(|| {
        event
          .payload
          .get("content_hash")
          .and_then(serde_json::Value::as_str)
      })
      .unwrap_or_else(|| event.event_hash.as_deref().unwrap_or("sha256:unsealed"));
    let _ = store.write_bd_mapping(session_id, local_bead_id, bd_id, content_hash);
  }
  // §18A.1: refresh durable artifacts records from committed artifact-bearing
  // events so the artifacts keyspace carries a per-session artifact cache, with
  // each event mapped to its canonical `artifact_kind_u8` per events.cue
  // `#ArtifactPayload.artifact_kind`. Best-effort; a write failure must not
  // block the read-only status command.
  for event in events {
    let Some(artifact_kind) = artifact_kind_for_event(&event.event_type) else {
      continue;
    };
    let payload_hash = event.event_hash.as_deref().unwrap_or("sha256:unsealed");
    let _ = store.write_artifact(
      session_id,
      artifact_kind,
      &event.event_id,
      payload_hash,
      event.seq,
    );
  }
  if let Some(head) = events.last() {
    let prefix_hash = head.event_hash.as_deref().unwrap_or("sha256:unsealed");
    let _ = store.write_snapshot(
      session_id,
      head.seq,
      prefix_hash,
      serde_json::json!({ "event_count": events.len() }),
    );
  }
}

/// §18A.1: the `JsonlProjectionWritten` audit event records the post-commit
/// `projection_status` write in the event log.
fn projection_written_event(
  session_id: &str,
  seq: u64,
  status: &str,
  projection: Option<&EventEnvelope>,
) -> EventEnvelope {
  EventEnvelope {
    session_id: session_id.to_string(),
    seq,
    event_id: Uuid::now_v7().to_string(),
    event_type: "JsonlProjectionWritten".to_string(),
    payload: json!({
      "kind": "projection",
      "status": status,
      "last_seq": projection.map(|event| event.seq),
    }),
    created_at: Utc::now().to_rfc3339(),
    idempotency_key: format!("jsonl-projection:{session_id}:{seq}"),
    schema_version: "1.0.0".to_string(),
    actor: "System".to_string(),
    prev_event_hash: None,
    event_hash: None,
  }
}

fn session_event(
  session_id: &str,
  seq: u64,
  event_type: &str,
  command: &str,
  destination_state: &str,
) -> EventEnvelope {
  EventEnvelope {
    session_id: session_id.to_string(),
    seq,
    event_id: Uuid::now_v7().to_string(),
    event_type: event_type.to_string(),
    payload: json!({"kind": "session", "command": command, "destination_state": destination_state}),
    created_at: Utc::now().to_rfc3339(),
    idempotency_key: format!("{command}:{session_id}:{seq}"),
    schema_version: "1.0.0".to_string(),
    actor: "System".to_string(),
    prev_event_hash: None,
    event_hash: None,
  }
}

/// Session lock lifecycle event matching `MASTER_DOC` `events.cue` `#LockPayload`.
fn lock_event(session_id: &str, seq: u64, event_type: &str, command: &str) -> EventEnvelope {
  let expires_at = (Utc::now() + chrono::Duration::minutes(15)).to_rfc3339();
  EventEnvelope {
    session_id: session_id.to_string(),
    seq,
    event_id: Uuid::now_v7().to_string(),
    event_type: event_type.to_string(),
    payload: json!({
      "kind": "lock",
      "owner_token_hash": canonical_sha256(
        format!("{command}:{session_id}:{}", std::process::id()).as_bytes()
      ),
      "expires_at": expires_at,
      "compare_and_set_result": "accepted"
    }),
    created_at: Utc::now().to_rfc3339(),
    idempotency_key: format!("{event_type}:{session_id}:{seq}"),
    schema_version: "1.0.0".to_string(),
    actor: "System".to_string(),
    prev_event_hash: None,
    event_hash: None,
  }
}

/// Derive the session state implied by a head event (`MASTER_DOC` §8 transition
/// rules). Per `§8A.1` an unknown event type is rejected rather than silently
/// mapped to a default state, so corrupt heads surface instead of hiding.
/// Compile/export/lock artifacts occur mid-interview and imply `Interviewing`;
/// §8A.0 reducer-first: the pure reducer (`clarity_web::reducer`) is the single
/// source of truth for event-type -> session-state derivation. Unknown event
/// types are rejected (§8A.1).
fn state_after_event(event_type: &str) -> Result<&'static str, String> {
  clarity_web::reducer::SessionState::after_event(event_type)
    .map(clarity_web::reducer::SessionState::as_str)
    .ok_or_else(|| event_type.to_string())
}

/// §6A.2 exit 2 usage failure for boundary validation errors.
fn usage_failure(command: &'static str, error_code: &'static str, message: &str) -> CliFailure {
  CliFailure {
    command,
    session_id: None,
    state: None,
    last_seq: 0,
    exit_code: 2,
    error_code,
    message: message.to_string(),
    remediation: Some("Check the value and retry.".into()),
    evidence_event_ids: Vec::new(),
    warnings: Vec::new(),
  }
}

fn open_store(
  command: &'static str,
  session_id: Option<String>,
) -> Result<FjallEventStore, CliFailure> {
  let db_root = default_db_root().map_err(|message| CliFailure {
    command,
    session_id: session_id.clone(),
    state: None,
    last_seq: 0,
    exit_code: 7,
    error_code: "FjallCommitFailed",
    message,
    remediation: Some("set CLARITY_FJALL_ROOT or fix local data directory permissions".into()),
    evidence_event_ids: Vec::new(),
    warnings: Vec::new(),
  })?;
  std::fs::create_dir_all(&db_root).map_err(|error| CliFailure {
    command,
    session_id: session_id.clone(),
    state: None,
    last_seq: 0,
    exit_code: 7,
    error_code: "FjallCommitFailed",
    message: error.to_string(),
    remediation: Some("fix local data directory permissions".into()),
    evidence_event_ids: Vec::new(),
    warnings: Vec::new(),
  })?;
  // MASTER_DOC §22: raw transcripts and the event log are private; keep the
  // database root owner-only (0700) so sibling accounts cannot read answers.
  #[cfg(unix)]
  {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(&db_root, std::fs::Permissions::from_mode(0o700));
  }
  // §22A.6: canonicalize the database root and verify it is a real directory
  // before opening the event store on it.
  let root = project_root(&db_root).map_err(|error| CliFailure {
    command,
    session_id: session_id.clone(),
    state: None,
    last_seq: 0,
    exit_code: 9,
    error_code: "UnsafePathRejected",
    message: error.to_string(),
    remediation: Some(
      "Set CLARITY_FJALL_ROOT to an existing directory without '..' or symlink escapes.".into(),
    ),
    evidence_event_ids: Vec::new(),
    warnings: Vec::new(),
  })?;
  let store = FjallEventStore::open(root.as_path()).map_err(|error| match error {
    FjallStoreError::DatabaseAlreadyOpen { path, pid_hint } => CliFailure {
      command,
      session_id,
      state: None,
      last_seq: 0,
      exit_code: 6,
      error_code: "DatabaseAlreadyOpen",
      message: format!(
        "Another process has the Clarity database open at {}{}",
        if path.is_empty() {
          db_root.display().to_string()
        } else {
          path
        },
        pid_hint.map_or_else(String::new, |pid| format!(" (pid hint {pid})")),
      ),
      remediation: Some(
        "Wait for the other command to finish, then check interview status before retrying.".into(),
      ),
      evidence_event_ids: Vec::new(),
      warnings: Vec::new(),
    },
    other => storage_failure(command, session_id, other.to_string()),
  })?;
  // §18A.4: the database holds private transcripts; tighten every file and
  // directory under the root after open so newly created files are 0600/0700.
  #[cfg(unix)]
  tighten_database_permissions(root.as_path());
  Ok(store)
}

/// §18A.4: best-effort private-permission walk over the database root:
/// directories 0700, files 0600. Failures are ignored — the root directory
/// itself is already owner-only, so a failure here cannot expose siblings.
#[cfg(unix)]
fn tighten_database_permissions(root: &std::path::Path) {
  use std::os::unix::fs::PermissionsExt;
  let Ok(entries) = std::fs::read_dir(root) else {
    return;
  };
  for entry in entries.flatten() {
    let path = entry.path();
    let Ok(metadata) = entry.metadata() else {
      continue;
    };
    if metadata.is_dir() {
      let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700));
      tighten_database_permissions(&path);
    } else {
      let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
  }
}

fn default_db_root() -> Result<PathBuf, String> {
  std::env::var_os("CLARITY_FJALL_ROOT").map_or_else(
    || {
      dirs::data_local_dir()
        .map(|path| path.join("clarity").join("fjall"))
        .ok_or_else(|| "could not resolve local data directory".to_string())
    },
    |path| Ok(PathBuf::from(path)),
  )
}

fn write_failure(command: &'static str, id: &str, error: &FjallStoreError) -> CliFailure {
  if let FjallStoreError::CommitOutcomeUnknown {
    previous,
    attempted,
    ..
  } = error
  {
    return CliFailure{command,session_id:Some(id.into()),state:None,last_seq:*previous,exit_code:7,
      error_code:"CommitOutcomeUnknown",
      message:format!("Session {id} may already contain sequence {attempted}. The last confirmed sequence was {previous}."),
      remediation:Some("Reopen the session with interview status before retrying. Do not repeat a write that already advanced the sequence.".into()),
      evidence_event_ids: Vec::new(),
      warnings: Vec::new(),};
  }
  match error {
    FjallStoreError::SequenceConflict { received } => CliFailure {
      command,
      session_id: Some(id.into()),
      state: None,
      last_seq: received.saturating_sub(1),
      // §6A.2 row 7: a store-level event sequence conflict is a storage/event
      // failure (exit 7), distinct from the reducer's stale-question rejection
      // (exit 3) which compares the committed head against --expected-seq.
      exit_code: 7,
      error_code: "EventSeqConflict",
      message: format!(
        "Session {id} head sequence mismatch: the next write expected to continue after {received}."
      ),
      remediation: Some(
        "Run interview status to see the current prompt, then retry with the correct --expected-seq.".into(),
      ),
      evidence_event_ids: Vec::new(),
      warnings: Vec::new(),
    },
    FjallStoreError::IdempotencyKeyCollision { key } => CliFailure {
      command,
      session_id: Some(id.into()),
      state: None,
      last_seq: 0,
      exit_code: 7,
      error_code: "IdempotencyKeyCollision",
      message: format!(
        "Idempotency key {key} is already committed for session {id}; this write would duplicate it."
      ),
      remediation: Some("The answer was already recorded. Run interview status before retrying.".into()),
      evidence_event_ids: Vec::new(),
      warnings: Vec::new(),
    },
    FjallStoreError::StorageCorruptionDetected { seq, reason } => CliFailure {
      command,
      session_id: Some(id.into()),
      state: None,
      last_seq: *seq,
      exit_code: 7,
      error_code: "StorageCorruptionDetected",
      message: format!("Storage corruption at sequence {seq}: {reason}."),
      remediation: Some(
        "Inspect the Fjall event log for this session; the tamper-evident hash chain is broken.".into(),
      ),
      evidence_event_ids: Vec::new(),
      warnings: Vec::new(),
    },
    FjallStoreError::EventPayloadSchemaInvalid { seq, reason } => CliFailure {
      command,
      session_id: Some(id.into()),
      state: None,
      last_seq: *seq,
      // §6A.2 row 7 + §17A.5/§17A.9.1: a closed-union violation (unknown
      // event_type or payload.kind that does not match its #EventType branch)
      // is a storage/event failure, not a generic commit failure.
      exit_code: 7,
      error_code: "EventPayloadSchemaInvalid",
      message: format!(
        "Event at sequence {seq} violates the closed event union (schemas/events.cue): {reason}."
      ),
      remediation: Some(
        "The event_type/payload.kind pair is not a member of #EventType; repair the producer or the stored log before replaying.".into(),
      ),
      evidence_event_ids: Vec::new(),
      warnings: Vec::new(),
    },
    FjallStoreError::SessionLockConflict {
      owner_pid,
      owner_token_hash,
    } => CliFailure {
      command,
      session_id: Some(id.into()),
      state: None,
      last_seq: 0,
      exit_code: 6,
      error_code: "SessionLockAlreadyHeld",
      message: format!(
        "Session {id} write lock is held by pid {owner_pid} (token {owner_token_hash})."
      ),
      remediation: Some("Wait for the other writer to finish, then retry.".into()),
      evidence_event_ids: Vec::new(),
      warnings: Vec::new(),
    },
    _ => storage_failure(command, Some(id.into()), error.to_string()),
  }
}

fn storage_failure(
  command: &'static str,
  session_id: Option<String>,
  message: String,
) -> CliFailure {
  CliFailure {
    command,
    session_id,
    state: None,
    last_seq: 0,
    exit_code: 7,
    error_code: "FjallCommitFailed",
    message,
    remediation: Some("inspect the Fjall database path and retry the command".into()),
    evidence_event_ids: Vec::new(),
    warnings: Vec::new(),
  }
}

fn print_success(output: &CliOutput, json_mode: bool) -> ExitCode {
  if json_mode {
    match serde_json::to_string_pretty(&success_envelope(output)) {
      Ok(text) => println!("{text}"),
      Err(error) => return print_failure(&serialization_failure(error.to_string()), true),
    }
  } else {
    println!("{}", output.human);
  }
  ExitCode::SUCCESS
}

fn print_failure(failure: &CliFailure, json_mode: bool) -> ExitCode {
  if json_mode {
    match serde_json::to_string_pretty(&failure_envelope(failure)) {
      Ok(text) => eprintln!("{text}"),
      Err(error) => eprintln!("serialization failure: {error}"),
    }
  } else {
    eprintln!("{}: {}", failure.error_code, failure.message);
    if let Some(remediation) = &failure.remediation {
      eprintln!("remediation: {remediation}");
    }
  }
  ExitCode::from(failure.exit_code)
}

fn success_envelope(output: &CliOutput) -> Value {
  json!({
    "ok": true,
    "command": output.command,
    "session_id": output.session_id,
    "state": output.state,
    "last_seq": output.last_seq,
    "data": output.data,
    "warnings": output.warnings
  })
}

fn failure_envelope(failure: &CliFailure) -> Value {
  json!({
    "ok": false,
    "command": failure.command,
    "session_id": failure.session_id,
    "state": failure.state,
    "last_seq": failure.last_seq,
    "error": {
      "error_code": failure.error_code,
      "message": failure.message,
      "remediation": failure.remediation,
      "evidence_event_ids": failure.evidence_event_ids
    },
    "warnings": failure.warnings
  })
}

/// §6A.2 exit 8: a panicking command task whose payload is a typed
/// `ClarityError` maps to the stable `AiProviderFailure` envelope; other panics
/// keep the legacy serialization exit-1 shape.
fn join_failure(
  join_error: &tokio::task::JoinError,
  command: &'static str,
  session_id: Option<String>,
) -> CliFailure {
  if let Some(clarity_error) = (join_error as &dyn std::error::Error).downcast_ref::<ClarityError>()
  {
    return ai_failure(clarity_error, command, session_id);
  }
  serialization_failure(format!("command task failed: {join_error}"))
}

/// §20A/§6A.2: AI boundary failures exit 8 with the stable
/// `AiProviderFailure` code; the message carries provider/operation context.
fn ai_failure(
  error: &ClarityError,
  command: &'static str,
  session_id: Option<String>,
) -> CliFailure {
  let (message, remediation): (String, &'static str) = match error {
    ClarityError::AiProviderUnavailable { provider, operation, .. } => (
      format!("AI provider '{provider}' unavailable for operation '{operation}'."),
      "Verify the provider endpoint and credentials, then re-run.",
    ),
    ClarityError::AiCallFailed {
      provider,
      operation,
      attempts,
      last_error,
      ..
    } => (
      format!(
        "AI operation '{operation}' via '{provider}' failed after {attempts} attempt(s): {last_error}"
      ),
      "Re-run once the provider is reachable; the AiCallFailed terminal event carries the effect id.",
    ),
    ClarityError::AiEffectAmbiguous { effect_id, .. } => (
      format!(
        "AI effect '{effect_id}' is ambiguous: the terminal event may be committed more than once."
      ),
      "Inspect the effect's request and terminal events before retrying.",
    ),
    ClarityError::AiResponseTooLarge { bytes, max_bytes, .. } => (
      format!("AI response of {bytes} bytes exceeds the {max_bytes}-byte cap."),
      "Shorten the prompt context and re-run.",
    ),
    ClarityError::AiResponseSchemaInvalid { validation_errors, .. } => (
      format!(
        "AI response failed schema validation: {validation_errors}"
      ),
      "Re-run with a tightened field schema.",
    ),
    ClarityError::AiRepairFailed {
      repair_attempts,
      last_error,
      ..
    } => (
      format!(
        "AI JSON repair failed after {repair_attempts} attempt(s): {last_error}"
      ),
      "Re-run with a simpler extraction schema.",
    ),
    ClarityError::UnsafePathRejected { path, reason } => (
      format!("Unsafe path rejected ({path}): {reason}"),
      "Check CLARITY_FJALL_ROOT and the export target for traversal or symlink escapes.",
    ),
    ClarityError::SessionLockOwnerMismatch {
      session_id,
      attempted_owner_token,
    } => (
      format!(
        "Session lock {session_id} is owned by another writer (attempted owner token {attempted_owner_token})."
      ),
      "Re-acquire the session lock with the current owner token, then retry.",
    ),
    ClarityError::SessionLockExpiredDuringCommand {
      session_id,
      owner_token,
      expired_at,
    } => (
      format!(
        "Session lock for {session_id} (owner {owner_token}) expired during the command at {expired_at}."
      ),
      "Re-acquire the session lock and re-run the command.",
    ),
    ClarityError::Internal(_) | ClarityError::Io(_) | ClarityError::Serialization(_) => (
      format!("Clarity failure during AI boundary handling: {error}"),
      "Inspect clarity-cli.log for the underlying error.",
    ),
  };

  CliFailure {
    command,
    session_id,
    state: None,
    last_seq: 0,
    exit_code: 8,
    error_code: "AiProviderFailure",
    message,
    remediation: Some(remediation.into()),
    evidence_event_ids: Vec::new(),
    warnings: Vec::new(),
  }
}

fn serialization_failure(message: String) -> CliFailure {
  CliFailure {
    command: "json serialization",
    session_id: None,
    state: None,
    last_seq: 0,
    exit_code: 1,
    error_code: "SerializationFailed",
    message,
    remediation: Some("report this bug with the command that produced invalid JSON output".into()),
    evidence_event_ids: Vec::new(),
    warnings: Vec::new(),
  }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
  use super::*;

  #[test]
  fn uncertain_writes_preserve_the_last_confirmed_sequence() {
    let failure = write_failure(
      "interview answer",
      "session-a",
      &FjallStoreError::CommitOutcomeUnknown {
        previous: 4,
        attempted: 5,
        message: "sync failed".into(),
      },
    );
    assert_eq!(failure.last_seq, 4);
    assert_eq!(failure.error_code, "CommitOutcomeUnknown");
    assert!(failure.message.contains("session-a"));
    assert!(failure
      .remediation
      .is_some_and(|msg| msg.contains("interview status")));
  }

  /// §6A.2 row 7 + §17A.9.1: a closed-union violation maps to exit code 7
  /// with the named schema error code, never the generic commit fallback.
  #[test]
  fn closed_union_violation_maps_to_storage_exit_code() {
    let failure = write_failure(
      "interview answer",
      "session-a",
      &FjallStoreError::EventPayloadSchemaInvalid {
        seq: 3,
        reason: "payload.kind \"generic\" does not match event_type \"AiCallRequested\"".into(),
      },
    );
    assert_eq!(failure.exit_code, 7);
    assert_eq!(failure.error_code, "EventPayloadSchemaInvalid");
    assert_eq!(failure.last_seq, 3);
    assert!(failure.message.contains("closed event union"));
    assert!(failure.remediation.is_some());
  }

  #[test]
  fn rust_profile_serializes_to_master_doc_values() {
    assert_eq!(RustProfile::RustCli.as_str(), "rust-cli");
    assert_eq!(RustProfile::RustStorage.as_str(), "rust-storage");
  }

  #[test]
  fn success_envelope_uses_stable_shape() {
    let output = CliOutput {
      command: "interview status",
      session_id: Some("clarity-test".to_string()),
      state: Some("Interviewing"),
      last_seq: 1,
      data: json!({"event_count": 1}),
      warnings: Vec::new(),
      human: "ok".to_string(),
    };
    let envelope = success_envelope(&output);
    assert_eq!(envelope["ok"], true);
    assert_eq!(envelope["command"], "interview status");
    assert_eq!(envelope["state"], "Interviewing");
  }

  /// §6A.3 success envelope: every required top-level field present with the
  /// correct shape, and no `error` object leaking into a success.
  #[test]
  fn success_envelope_carries_all_6a3_fields() {
    let output = CliOutput {
      command: "spec compile",
      session_id: Some("clarity-test".to_string()),
      state: Some("SpecComplete"),
      last_seq: 12,
      data: json!({"kirk": {}}),
      warnings: vec!["heuristic".to_string()],
      human: "ok".to_string(),
    };
    let env = success_envelope(&output);
    let obj = env.as_object().expect("envelope is an object");
    for field in [
      "ok",
      "command",
      "session_id",
      "state",
      "last_seq",
      "data",
      "warnings",
    ] {
      assert!(
        obj.contains_key(field),
        "success envelope missing `{field}`"
      );
    }
    assert_eq!(env["ok"], true);
    assert_eq!(env["command"], "spec compile");
    assert_eq!(env["session_id"], "clarity-test");
    assert_eq!(env["state"], "SpecComplete");
    assert!(env["last_seq"].is_u64());
    assert_eq!(env["last_seq"], 12);
    assert!(env["data"].is_object());
    assert_eq!(env["warnings"], json!(["heuristic"]));
    assert!(env.get("error").is_none());
  }

  /// §6A.3 failure envelope: every required top-level field plus the nested
  /// `error` object's four required subfields, and no top-level `data`.
  #[test]
  fn failure_envelope_carries_all_6a3_fields() {
    let failure = CliFailure {
      command: "interview answer",
      session_id: Some("clarity-test".to_string()),
      state: Some("Interviewing"),
      last_seq: 7,
      exit_code: 3,
      error_code: "StaleQuestion",
      message: "Question changed.".to_string(),
      remediation: Some("Resume the session.".into()),
      evidence_event_ids: vec!["ev-1".to_string(), "ev-2".to_string()],
      warnings: vec!["w".to_string()],
    };
    let env = failure_envelope(&failure);
    let obj = env.as_object().expect("envelope is an object");
    for field in [
      "ok",
      "command",
      "session_id",
      "state",
      "last_seq",
      "error",
      "warnings",
    ] {
      assert!(
        obj.contains_key(field),
        "failure envelope missing `{field}`"
      );
    }
    assert_eq!(env["ok"], false);
    assert_eq!(env["command"], "interview answer");
    assert_eq!(env["session_id"], "clarity-test");
    assert_eq!(env["state"], "Interviewing");
    assert!(env["last_seq"].is_u64());
    assert_eq!(env["last_seq"], 7);
    let err = &env["error"];
    for field in ["error_code", "message", "remediation", "evidence_event_ids"] {
      assert!(
        err[field].is_string() || err[field].is_array() || !err[field].is_null(),
        "error missing `{field}`"
      );
    }
    assert_eq!(err["error_code"], "StaleQuestion");
    assert_eq!(err["message"], "Question changed.");
    assert_eq!(err["remediation"], "Resume the session.");
    assert_eq!(err["evidence_event_ids"], json!(["ev-1", "ev-2"]));
    assert_eq!(env["warnings"], json!(["w"]));
    assert!(env.get("data").is_none());
  }

  /// §6A.2 row 130: a SIGINT failure envelope must carry exit code 130 and the
  /// stable `Interrupted` code, with the command label and session preserved.
  #[test]
  fn interrupt_failure_uses_exit_130_and_stable_code() {
    let failure = interrupted_failure("interview answer", Some("clarity-test".to_string()));
    assert_eq!(failure.exit_code, 130);
    assert_eq!(failure.error_code, "Interrupted");
    assert_eq!(failure.command, "interview answer");
    assert_eq!(failure.session_id.as_deref(), Some("clarity-test"));
    let env = failure_envelope(&failure);
    assert_eq!(env["ok"], false);
    assert_eq!(env["error"]["error_code"], "Interrupted");
    assert_eq!(env["session_id"], "clarity-test");
  }

  /// §6A.3 null contract: `session_id`, `state`, and `remediation` are
  /// `string|null` — a failure with no session/state/remediation must still emit
  /// them as explicit JSON null rather than dropping the keys.
  #[test]
  fn failure_envelope_preserves_null_fields() {
    let failure = CliFailure {
      command: "sessions list",
      session_id: None,
      state: None,
      last_seq: 0,
      exit_code: 1,
      error_code: "StorageUnavailable",
      message: "store offline".to_string(),
      remediation: None,
      evidence_event_ids: Vec::new(),
      warnings: Vec::new(),
    };
    let env = failure_envelope(&failure);
    assert_eq!(env["session_id"], Value::Null);
    assert_eq!(env["state"], Value::Null);
    assert_eq!(env["error"]["remediation"], Value::Null);
    assert_eq!(env["error"]["evidence_event_ids"], json!([]));
    assert_eq!(env["warnings"], json!([]));
  }
}
