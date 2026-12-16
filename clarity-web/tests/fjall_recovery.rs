//! Process-level checks for the canonical CLI event store.
use clarity_web::storage::{EventEnvelope, FjallEventStore};
use serde_json::{json, Value};
use std::{error::Error, path::Path, process::Command, sync::Barrier};

type TestResult = Result<(), Box<dyn Error>>;
const SESSION: &str = "clarity-recovery-test";

fn event(seq: u64, id: &str) -> EventEnvelope {
  EventEnvelope {
    session_id: SESSION.into(),
    seq,
    event_id: id.into(),
    event_type: "InterviewStarted".into(),
    payload: json!({"kind": "session", "profile": "rust-cli"}),
    created_at: "2026-06-21T00:00:00Z".into(),
    idempotency_key: format!("session-start:{SESSION}"),
    schema_version: "1.0.0".into(),
    actor: "System".into(),
    prev_event_hash: None,
    event_hash: None,
  }
}

fn cli(root: &Path) -> Command {
  let mut child = Command::new(env!("CARGO_BIN_EXE_clarity-web"));
  child.env("CLARITY_FJALL_ROOT", root).arg("--json");
  child
}

#[test]
fn busy_database_fails_closed_without_affecting_another_root() -> TestResult {
  let dir = tempfile::tempdir()?;
  let another = tempfile::tempdir()?;
  let owner = FjallEventStore::open(dir.path())?;
  owner.append_event_sync_all(&event(1, "first"))?;
  for args in [
    ["interview", "abort", SESSION],
    ["interview", "status", SESSION],
  ] {
    let blocked = cli(dir.path()).args(args).output()?;
    assert_eq!(
      blocked.status.code(),
      Some(6),
      "{}",
      String::from_utf8_lossy(&blocked.stderr)
    );
    let failure: Value = serde_json::from_slice(&blocked.stderr)?;
    assert_eq!(failure["error"]["error_code"], "DatabaseAlreadyOpen");
  }
  let other = cli(another.path())
    .args(["interview", "start", "--profile", "rust-cli"])
    .output()?;
  assert!(other.status.success());
  assert_eq!(owner.load_events(SESSION)?, [event(1, "first")]);
  drop(owner);
  assert!(cli(dir.path())
    .args(["interview", "status", SESSION])
    .output()?
    .status
    .success());
  Ok(())
}

#[test]
fn rejects_gaps_and_preserves_committed_events() -> TestResult {
  let dir = tempfile::tempdir()?;
  let store = FjallEventStore::open(dir.path())?;
  assert!(store.append_event_sync_all(&event(0, "zero")).is_err());
  assert!(store.append_event_sync_all(&event(2, "gap")).is_err());
  store.append_event_sync_all(&event(1, "first"))?;
  assert!(store.append_event_sync_all(&event(1, "overwrite")).is_err());
  assert!(store.append_event_sync_all(&event(3, "gap")).is_err());
  assert_eq!(store.load_events(SESSION)?, [event(1, "first")]);
  Ok(())
}

#[test]
fn concurrent_writers_cannot_replace_one_another() -> TestResult {
  let dir = tempfile::tempdir()?;
  let store = FjallEventStore::open(dir.path())?;
  let ready = Barrier::new(2);
  let write = |id: &str| {
    ready.wait();
    store.append_event_sync_all(&event(1, id)).is_ok()
  };
  let (left, right) = std::thread::scope(|scope| {
    let left = scope.spawn(|| write("left"));
    let right = write("right");
    (left.join(), right)
  });
  let won = left.map_err(|_| "worker failed")?;
  assert_ne!(won, right);
  let winner = if won { "left" } else { "right" };
  drop(store);
  assert_eq!(
    FjallEventStore::open(dir.path())?.load_events(SESSION)?,
    [event(1, winner)]
  );
  Ok(())
}

#[test]
fn synced_event_survives_abrupt_process_exit() -> TestResult {
  const CHILD: &str = "CLARITY_TEST_ABRUPT_CHILD";
  if let Some(root) = std::env::var_os(CHILD) {
    let db = FjallEventStore::open(root)?;
    db.append_event_sync_all(&event(1, "durable"))?;
    // Skip all destructors, including Fjall's normal close path.
    std::process::exit(73);
  }
  let dir = tempfile::tempdir()?;
  let status = Command::new(std::env::current_exe()?)
    .args(["--exact", "synced_event_survives_abrupt_process_exit"])
    .env(CHILD, dir.path())
    .output()?
    .status;
  assert_eq!(status.code(), Some(73));
  let db = FjallEventStore::open(dir.path())?;
  assert_eq!(db.load_events(SESSION)?, [event(1, "durable")]);
  drop(db);
  let resumed = cli(dir.path())
    .args(["interview", "resume", SESSION])
    .output()?;
  assert!(resumed.status.success());
  let output: Value = serde_json::from_slice(&resumed.stdout)?;
  assert_eq!(output["last_seq"], 1);
  Ok(())
}

#[test]
fn rejected_batch_never_publishes_a_partial_session() -> TestResult {
  let root = tempfile::tempdir()?;
  let db = FjallEventStore::open(root.path())?;
  let first = event(1, "one");
  let mut foreign = event(2, "other");
  foreign.session_id = "different".into();
  assert!(db.append_batch_sync_all(&[first.clone(), foreign]).is_err());
  assert!(db
    .append_batch_sync_all(&[first.clone(), event(3, "gap")])
    .is_err());
  assert!(db.load_events(SESSION)?.is_empty());
  assert!(db.load_events("different")?.is_empty());
  let batch = [first, event(2, "two")];
  db.append_batch_sync_all(&batch)?;
  drop(db);
  assert_eq!(
    FjallEventStore::open(root.path())?.load_events(SESSION)?,
    batch
  );
  Ok(())
}

#[test]
fn reject_mislabeled_answer_before_replay() -> TestResult {
  let root = tempfile::tempdir()?;
  let db = FjallEventStore::open(root.path())?;
  let mut misplaced = event(2, "second");
  misplaced.event_type = "UserAnswerRecorded".into();
  misplaced.payload = json!({"answer":"A user", "section":"Target Persona"});
  db.append_batch_sync_all(&[event(1, "first"), misplaced])?;
  drop(db);
  let output = cli(root.path())
    .args(["interview", "resume", SESSION])
    .output()?;
  assert_eq!(output.status.code(), Some(7));
  let error: Value = serde_json::from_slice(&output.stderr)?;
  assert_eq!(error["error"]["error_code"], "InvalidHistory");
  Ok(())
}
