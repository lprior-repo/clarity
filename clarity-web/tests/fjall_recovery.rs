//! Process-level checks for the canonical CLI event store.
use clarity_web::storage::{seal_event, EventEnvelope, FjallEventStore, FjallStoreError};
use serde_json::{json, Value};
use std::{error::Error, path::Path, process::Command, sync::Barrier};

type TestResult = Result<(), Box<dyn Error>>;
const CLI: &str = env!("CARGO_BIN_EXE_clarity-web");
const SESSION: &str = "clarity-recovery-test";

fn event(seq: u64, id: &str) -> Result<EventEnvelope, FjallStoreError> {
  let base = EventEnvelope {
    session_id: SESSION.into(),
    seq,
    event_id: id.into(),
    event_type: "InterviewStarted".into(),
    payload: json!({"kind": "session", "profile": "rust-cli"}),
    created_at: "2026-06-21T00:00:00Z".into(),
    idempotency_key: format!("session-start:{SESSION}:{seq}:{id}"),
    schema_version: "1.0.0".into(),
    actor: "System".into(),
    prev_event_hash: None,
    event_hash: None,
  };
  seal_event(&base, None)
}

/// Seal a contiguous batch with the same running hash chain the store uses.
fn seal_chain(events: Vec<EventEnvelope>) -> Result<Vec<EventEnvelope>, FjallStoreError> {
  let mut prev: Option<String> = None;
  let mut out = Vec::with_capacity(events.len());
  for event in events {
    let sealed = seal_event(&event, prev.clone())?;
    prev.clone_from(&sealed.event_hash);
    out.push(sealed);
  }
  Ok(out)
}

fn cli(root: &Path) -> Command {
  let mut child = Command::new(CLI);
  child.env("CLARITY_FJALL_ROOT", root).arg("--json");
  child
}

fn listing_store(sessions: &[(&str, &str)]) -> Result<tempfile::TempDir, Box<dyn Error>> {
  let root = tempfile::tempdir()?;
  {
    let store = FjallEventStore::open(root.path())?;
    for &(id, stamp) in sessions {
      store.append_event_sync_all(&EventEnvelope {
        session_id: id.into(),
        created_at: stamp.into(),
        idempotency_key: format!("interview start:{id}:1"),
        ..event(1, "start")?
      })?;
    }
  }
  Ok(root)
}

fn list_page(root: &Path, limit: &str, after: Option<&str>) -> Result<Value, Box<dyn Error>> {
  let mut command = cli(root);
  command.args(["sessions", "list", "--limit", limit]);
  if let Some(after) = after {
    command.args(["--after", after]);
  }
  let output = command.output()?;
  assert_eq!(
    output.status.code(),
    Some(0),
    "{}",
    String::from_utf8_lossy(&output.stderr)
  );
  Ok(serde_json::from_slice(&output.stdout)?)
}

#[test]
fn listing_pages_by_instant_then_session_id() -> TestResult {
  const FRACTIONAL: &str = "clarity-00000000-0000-4000-8000-000000000001";
  const WHOLE_A: &str = "clarity-00000000-0000-4000-8000-000000000002";
  const WHOLE_B: &str = "clarity-00000000-0000-4000-8000-000000000003";
  const EARLIER: &str = "clarity-00000000-0000-4000-8000-000000000004";
  let expected = [
    (FRACTIONAL, "2026-06-21T00:00:00.125Z"),
    (WHOLE_B, "2026-06-20T23:00:00-01:00"),
    (WHOLE_A, "2026-06-21T00:00:00Z"),
    (EARLIER, "2026-06-21T00:59:59.999+01:00"),
  ];
  let root = listing_store(&[expected[2], expected[3], expected[0], expected[1]])?;
  let mut cursor = None;
  for (index, &(id, stamp)) in expected.iter().enumerate() {
    let output = list_page(root.path(), "1", cursor.as_deref())?;
    let data = &output["data"];
    assert_eq!(
      data["sessions"],
      json!([{
        "session_id": id, "state": "Interviewing", "last_seq": 1, "updated_at": stamp,
      }])
    );
    cursor = data["next_cursor"].as_str().map(str::to_owned);
    assert_eq!(cursor.is_some(), index + 1 < expected.len());
  }

  let legacy_cursor = format!("2026-06-21T00:00:00+00:00/{WHOLE_B}");
  let page = list_page(root.path(), "1", Some(&legacy_cursor))?;
  assert_eq!(page["data"]["sessions"][0]["session_id"], WHOLE_A);
  Ok(())
}

#[test]
fn printed_listing_cursor_round_trips_a_non_uuid_session() -> TestResult {
  const LEGACY: &str = "clarity-legacy's/backup";
  let root = listing_store(&[
    (LEGACY, "2026-06-21T00:00:00Z"),
    (SESSION, "2026-06-20T00:00:00Z"),
  ])?;
  let listed = list_page(root.path(), "1", None)?;
  assert_eq!(listed["data"]["sessions"][0]["session_id"], LEGACY);
  let cursor = listed["data"]["next_cursor"]
    .as_str()
    .ok_or("missing next cursor")?;

  let text = Command::new(CLI)
    .env("CLARITY_FJALL_ROOT", root.path())
    .args(["sessions", "list", "--limit", "1"])
    .output()?;
  assert_eq!(text.status.code(), Some(0));
  let command = std::str::from_utf8(&text.stdout)?
    .lines()
    .find_map(|line| line.strip_prefix("More sessions: "))
    .ok_or("missing continuation command")?;
  let args = shlex::split(command).ok_or("invalid shell quoting")?;
  assert_eq!(
    args,
    ["clarity", "sessions", "list", "--limit", "1", "--after", cursor]
  );
  let continued = cli(root.path()).args(&args[1..]).output()?;
  assert_eq!(
    continued.status.code(),
    Some(0),
    "{}",
    String::from_utf8_lossy(&continued.stderr)
  );
  let page: Value = serde_json::from_slice(&continued.stdout)?;
  assert_eq!(page["data"]["sessions"][0]["session_id"], SESSION);
  assert!(page["data"]["next_cursor"].is_null());
  Ok(())
}

#[test]
fn busy_database_fails_closed_without_affecting_another_root() -> TestResult {
  let dir = tempfile::tempdir()?;
  let another = tempfile::tempdir()?;
  let owner = FjallEventStore::open(dir.path())?;
  owner.append_event_sync_all(&event(1, "first")?)?;
  for args in [
    ["interview", "abort", SESSION].as_slice(),
    ["interview", "status", SESSION].as_slice(),
    ["interview", "start", "--profile", "rust-cli"].as_slice(),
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
    let message = failure["error"]["message"]
      .as_str()
      .ok_or("missing error message")?;
    assert!(message.contains(
      dir
        .path()
        .canonicalize()?
        .to_str()
        .ok_or("non-UTF-8 test root")?
    ));
  }
  let other = cli(another.path())
    .args(["interview", "start", "--profile", "rust-cli"])
    .output()?;
  assert!(other.status.success());
  assert_eq!(owner.load_events(SESSION)?, [event(1, "first")?]);
  drop(owner);
  assert!(cli(dir.path())
    .args(["interview", "status", SESSION])
    .output()?
    .status
    .success());
  Ok(())
}

#[test]
fn retained_domain_lock_allows_read_only_resume_but_rejects_abort() -> TestResult {
  let dir = tempfile::tempdir()?;
  let initial = event(1, "live-lock")?;
  let held = {
    let store = FjallEventStore::open(dir.path())?;
    let guard = store.append_acquiring_lock_sync_all(std::slice::from_ref(&initial), &[])?;
    let lock = store
      .read_session_lock(SESSION)?
      .ok_or("missing durable lock")?;
    // Simulate a command exiting without guard cleanup, then let the CLI
    // reopen the database so this exercises §21 rather than Fjall's flock.
    std::mem::forget(guard);
    lock
  };
  let resume = cli(dir.path())
    .args(["interview", "resume", SESSION])
    .output()?;
  assert_eq!(
    resume.status.code(),
    Some(0),
    "{}",
    String::from_utf8_lossy(&resume.stderr)
  );
  let output: Value = serde_json::from_slice(&resume.stdout)?;
  assert_eq!(output["last_seq"], initial.seq);
  assert_eq!(output["data"]["lock_expires_at"], held.expires_at);

  let status = cli(dir.path())
    .args(["interview", "status", SESSION])
    .output()?;
  assert_eq!(status.status.code(), Some(0));
  let output: Value = serde_json::from_slice(&status.stdout)?;
  assert_eq!(
    output["data"]["lock"],
    json!({"held":true,"expires_at":held.expires_at})
  );

  let abort = cli(dir.path())
    .args(["interview", "abort", SESSION])
    .output()?;
  assert_eq!(abort.status.code(), Some(6));
  assert!(abort.stdout.is_empty());
  let failure: Value = serde_json::from_slice(&abort.stderr)?;
  assert_eq!(failure["error"]["error_code"], "SessionLockAlreadyHeld");
  assert_eq!(failure["session_id"], SESSION);
  assert_eq!(failure["last_seq"], initial.seq);
  let message = failure["error"]["message"]
    .as_str()
    .ok_or("missing lock failure message")?;
  assert!(message.contains(&held.expires_at));
  assert!(message.contains(&format!("pid {}", held.owner_pid)));
  assert!(!String::from_utf8_lossy(&abort.stderr).contains(&held.owner_token.to_string()));
  let store = FjallEventStore::open(dir.path())?;
  assert_eq!(store.load_events(SESSION)?, [initial]);
  assert_eq!(store.read_session_lock(SESSION)?, Some(held));
  Ok(())
}

#[test]
fn successful_start_and_abort_leave_no_lock_after_reopen() -> TestResult {
  let dir = tempfile::tempdir()?;
  let start = cli(dir.path())
    .args(["interview", "start", "--profile", "rust-cli"])
    .output()?;
  assert_eq!(start.status.code(), Some(0));
  let output: Value = serde_json::from_slice(&start.stdout)?;
  let sid = output["session_id"]
    .as_str()
    .ok_or("missing started session id")?;
  let first = {
    let store = FjallEventStore::open(dir.path())?;
    assert_eq!(store.read_session_lock(sid)?, None);
    store.load_events(sid)?
  };
  assert_eq!(
    first.last().ok_or("missing projection")?.event_type,
    "JsonlProjectionWritten"
  );
  assert_eq!(first[0].event_type, "SessionLockAcquired");
  assert_eq!(first[1].event_type, "InterviewStarted");
  assert_eq!(
    first[0].payload["expires_at"],
    output["data"]["lock_expires_at"]
  );
  assert_eq!(first[0].payload["compare_and_set_result"], "accepted");
  let status = cli(dir.path())
    .args(["interview", "status", sid])
    .output()?;
  assert_eq!(status.status.code(), Some(0));
  let status: Value = serde_json::from_slice(&status.stdout)?;
  assert_eq!(
    status["data"]["lock"],
    json!({"held":false,"expires_at":null})
  );

  let abort = cli(dir.path()).args(["interview", "abort", sid]).output()?;
  assert_eq!(
    abort.status.code(),
    Some(0),
    "{}",
    String::from_utf8_lossy(&abort.stderr)
  );
  let output: Value = serde_json::from_slice(&abort.stdout)?;
  assert_eq!(output["state"], "Aborted");
  let store = FjallEventStore::open(dir.path())?;
  let events = store.load_events(sid)?;
  let (before, after) = events.split_at(first.len());
  assert_eq!(before, first.as_slice());
  let [aborted, released, projection] = after else {
    return Err("missing abort, release or projection".into());
  };
  assert_eq!(aborted.event_type, "InterviewAborted");
  assert_eq!(released.event_type, "SessionLockReleased");
  assert_eq!(output["last_seq"], released.seq);
  assert_eq!(projection.event_type, "JsonlProjectionWritten");
  assert_eq!(projection.payload["source_seq"], released.seq);
  assert_eq!(released.payload["compare_and_set_result"], "accepted");
  let owner_hash = released.payload["owner_token_hash"]
    .as_str()
    .ok_or("missing release owner hash")?;
  assert_eq!(owner_hash.len(), 71);
  assert!(owner_hash.starts_with("sha256:"));
  assert_ne!(
    released.payload["owner_token_hash"],
    first[0].payload["owner_token_hash"]
  );
  assert!(released.payload["released_at"].as_str().is_some());
  assert_eq!(store.read_session_lock(sid)?, None);
  drop(store);
  let status = cli(dir.path())
    .args(["interview", "status", sid])
    .output()?;
  assert_eq!(status.status.code(), Some(0));
  let status: Value = serde_json::from_slice(&status.stdout)?;
  assert_eq!(status["state"], "Aborted");
  let list = cli(dir.path()).args(["sessions", "list"]).output()?;
  assert_eq!(list.status.code(), Some(0));
  let list: Value = serde_json::from_slice(&list.stdout)?;
  assert_eq!(list["data"]["sessions"][0]["state"], "Aborted");
  assert_eq!(FjallEventStore::open(dir.path())?.load_events(sid)?, events);
  Ok(())
}

#[test]
fn rejects_gaps_and_preserves_committed_events() -> TestResult {
  let dir = tempfile::tempdir()?;
  let store = FjallEventStore::open(dir.path())?;
  assert!(store.append_event_sync_all(&event(0, "zero")?).is_err());
  assert!(store.append_event_sync_all(&event(2, "gap")?).is_err());
  store.append_event_sync_all(&event(1, "first")?)?;
  assert!(store
    .append_event_sync_all(&event(1, "overwrite")?)
    .is_err());
  assert!(store.append_event_sync_all(&event(3, "gap")?).is_err());
  assert_eq!(store.load_events(SESSION)?, [event(1, "first")?]);
  Ok(())
}

#[test]
fn concurrent_writers_cannot_replace_one_another() -> TestResult {
  let dir = tempfile::tempdir()?;
  let store = FjallEventStore::open(dir.path())?;
  let ready = Barrier::new(2);
  let write = |id: &str| -> Result<bool, FjallStoreError> {
    ready.wait();
    Ok(store.append_event_sync_all(&event(1, id)?).is_ok())
  };
  let (left, right) = std::thread::scope(|scope| {
    let left = scope.spawn(|| write("left"));
    let right = write("right");
    (left.join(), right)
  });
  let won = left.map_err(|_| "worker failed")??;
  let right_ok = right?;
  assert_ne!(won, right_ok);
  let winner = if won { "left" } else { "right" };
  drop(store);
  assert_eq!(
    FjallEventStore::open(dir.path())?.load_events(SESSION)?,
    [event(1, winner)?]
  );
  Ok(())
}

#[test]
fn synced_event_survives_abrupt_process_exit() -> TestResult {
  const CHILD: &str = "CLARITY_TEST_ABRUPT_CHILD";
  if let Some(root) = std::env::var_os(CHILD) {
    let db = FjallEventStore::open(root)?;
    db.append_event_sync_all(&event(1, "durable")?)?;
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
  assert_eq!(db.load_events(SESSION)?, [event(1, "durable")?]);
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
  let first = event(1, "one")?;
  let mut foreign = event(2, "other")?;
  foreign.session_id = "different".into();
  assert!(db.append_batch_sync_all(&[first.clone(), foreign]).is_err());
  assert!(db
    .append_batch_sync_all(&[first.clone(), event(3, "gap")?])
    .is_err());
  assert!(db.load_events(SESSION)?.is_empty());
  assert!(db.load_events("different")?.is_empty());
  let batch = [first, event(2, "two")?];
  db.append_batch_sync_all(&batch)?;
  drop(db);
  assert_eq!(
    FjallEventStore::open(root.path())?.load_events(SESSION)?,
    seal_chain(batch.to_vec())?
  );
  Ok(())
}

#[test]
fn reject_mislabeled_answer_before_replay() -> TestResult {
  let root = tempfile::tempdir()?;
  let db = FjallEventStore::open(root.path())?;
  let mut misplaced = event(2, "second")?;
  misplaced.event_type = "UserAnswerRecorded".into();
  misplaced.payload = json!({"answer":"A user", "section":"Target Persona"});
  // §19A.1: a UserAnswerRecorded payload must be a closed `answer` payload; the
  // mislabeled one is refused at commit, so it can never reach replay.
  let error = db
    .append_batch_sync_all(&[event(1, "first")?, misplaced])
    .err();
  assert!(matches!(
    error,
    Some(FjallStoreError::EventPayloadSchemaInvalid { seq: 2, .. })
  ));
  Ok(())
}

#[test]
fn detect_tampered_event_hash_chain() -> TestResult {
  let root = tempfile::tempdir()?;
  let db = FjallEventStore::open(root.path())?;
  let chain = seal_chain(vec![event(1, "one")?, event(2, "two")?, event(3, "three")?])?;
  db.append_batch_sync_all(&chain)?;

  // Rewrite event #2's stored bytes with a tampered payload while leaving its
  // sealed event_hash untouched, so the canonical digest no longer matches.
  let mut corrupted = chain[1].clone();
  corrupted.payload = json!({"kind": "tampered", "profile": "rust-cli"});
  db.overwrite_event_raw(SESSION, 2, serde_json::to_vec(&corrupted)?)?;

  let error = db.load_events(SESSION).err();
  assert!(matches!(
    error,
    Some(FjallStoreError::StorageCorruptionDetected { .. })
  ));
  Ok(())
}
