use clarity_web::storage::{
  seal_event, EventEnvelope, FjallEventStore, FjallStoreError, SessionLock,
};
use serde_json::json;
use std::{error::Error, mem};
use tempfile::tempdir;

type TestResult = Result<(), Box<dyn Error>>;

fn event(
  session_id: &str,
  seq: u64,
  id: &str,
  prev_hash: Option<String>,
) -> Result<EventEnvelope, FjallStoreError> {
  let base = EventEnvelope {
    session_id: session_id.to_string(),
    seq,
    event_id: id.to_string(),
    event_type: "InterviewStarted".to_string(),
    payload: json!({"kind": "session", "id": id}),
    created_at: "2026-01-01T00:00:00Z".to_string(),
    idempotency_key: format!("{session_id}:{seq}:{id}"),
    schema_version: "1.0.0".to_string(),
    actor: "System".to_string(),
    prev_event_hash: None,
    event_hash: None,
  };
  seal_event(&base, prev_hash)
}

fn second_event(
  session_id: &str,
  first: &EventEnvelope,
  id: &str,
) -> Result<EventEnvelope, FjallStoreError> {
  event(session_id, 2, id, first.event_hash.clone())
}

fn lock_from_store(
  store: &FjallEventStore,
  session_id: &str,
) -> Result<SessionLock, Box<dyn Error>> {
  store
    .read_session_lock(session_id)?
    .ok_or_else(|| "expected a stored session lock".into())
}

#[test]
fn guard_persists_lock_and_events_across_reopen() -> TestResult {
  let root = tempdir()?;
  let session_id = "lock-reopen";
  let batch = [event(session_id, 1, "first", None)?];
  let store = FjallEventStore::open(root.path())?;
  let guard = store.append_acquiring_lock_sync_all(&batch, &[])?;
  let before = lock_from_store(&store, session_id)?;
  mem::forget(guard);
  drop(store);

  let reopened = FjallEventStore::open(root.path())?;
  let after = lock_from_store(&reopened, session_id)?;
  assert_eq!(after.owner_token, before.owner_token);
  assert_eq!(after.epoch, before.epoch);
  assert_eq!(reopened.load_events(session_id)?, batch);
  assert!(matches!(
    reopened
      .append_acquiring_lock_sync_all(&[second_event(session_id, &batch[0], "blocked")?], &[]),
    Err(FjallStoreError::SessionLockAlreadyHeld { .. })
  ));
  Ok(())
}

#[test]
fn guard_refresh_appends_under_same_owner() -> TestResult {
  let root = tempdir()?;
  let session_id = "lock-refresh";
  let first = event(session_id, 1, "first", None)?;
  let batch = [first.clone()];
  let store = FjallEventStore::open(root.path())?;
  let mut guard = store.append_acquiring_lock_sync_all(&batch, &[])?;
  let before = lock_from_store(&store, session_id)?;
  let second = second_event(session_id, &first, "second")?;
  guard.append_refreshing(std::slice::from_ref(&second), &[])?;

  let after = lock_from_store(&store, session_id)?;
  assert_eq!(after.owner_token, before.owner_token);
  assert_eq!(after.epoch, before.epoch + 1);
  let refreshed = after
    .refreshed_at
    .as_deref()
    .ok_or("missing refresh timestamp")?;
  let refreshed = chrono::DateTime::parse_from_rfc3339(refreshed)?;
  let expires = chrono::DateTime::parse_from_rfc3339(&after.expires_at)?;
  assert_eq!(expires - refreshed, chrono::TimeDelta::minutes(15));
  assert_eq!(store.load_events(session_id)?, [first, second]);
  drop(guard);
  assert_eq!(store.read_session_lock(session_id)?, None);
  Ok(())
}

#[test]
fn guard_drop_releases_lock_for_next_owner() -> TestResult {
  let root = tempdir()?;
  let session_id = "lock-drop";
  let batch = [event(session_id, 1, "first", None)?];
  let store = FjallEventStore::open(root.path())?;
  let guard = store.append_acquiring_lock_sync_all(&batch, &[])?;
  let before = lock_from_store(&store, session_id)?;
  drop(guard);
  assert!(store.read_session_lock(session_id)?.is_none());

  let second = second_event(session_id, &batch[0], "second")?;
  let next = store.append_acquiring_lock_sync_all(std::slice::from_ref(&second), &[])?;
  let held = lock_from_store(&store, session_id)?;
  assert_ne!(held.owner_token, before.owner_token);
  assert_eq!(store.load_events(session_id)?.last(), Some(&second));
  drop(next);
  assert_eq!(store.read_session_lock(session_id)?, None);
  Ok(())
}

#[test]
fn failed_refresh_keeps_guard_lock() -> TestResult {
  let root = tempdir()?;
  let session_id = "lock-failed-refresh";
  let first = event(session_id, 1, "first", None)?;
  let batch = [first.clone()];
  let store = FjallEventStore::open(root.path())?;
  let mut guard = store.append_acquiring_lock_sync_all(&batch, &[])?;
  let before = lock_from_store(&store, session_id)?;
  let foreign = event("other-session", 1, "foreign", None)?;
  assert!(matches!(
    guard.append_refreshing(&[foreign], &[]),
    Err(FjallStoreError::InvalidBatch)
  ));

  assert_eq!(store.load_events(session_id)?, batch);
  assert!(store.load_events("other-session")?.is_empty());
  assert!(store.read_session_lock("other-session")?.is_none());
  let after = lock_from_store(&store, session_id)?;
  assert_eq!(after.owner_token, before.owner_token);
  assert_eq!(after.epoch, before.epoch);
  assert!(matches!(
    store.append_acquiring_lock_sync_all(&[second_event(session_id, &first, "blocked")?], &[]),
    Err(FjallStoreError::SessionLockAlreadyHeld { .. })
  ));

  guard.append_refreshing(&[second_event(session_id, &first, "second")?], &[])?;
  assert_eq!(store.load_events(session_id)?.len(), 2);
  Ok(())
}

#[test]
fn failed_acquire_leaves_no_lock() -> TestResult {
  let root = tempdir()?;
  let session_id = "lock-failed-acquire";
  let out_of_sequence = [event(session_id, 5, "skipped", None)?];
  let store = FjallEventStore::open(root.path())?;
  assert!(matches!(
    store.append_acquiring_lock_sync_all(&out_of_sequence, &[]),
    Err(FjallStoreError::SequenceConflict { received: 5 })
  ));
  assert!(store.read_session_lock(session_id)?.is_none());
  assert!(store.load_events(session_id)?.is_empty());
  Ok(())
}

#[test]
fn direct_append_cannot_bypass_an_owned_session_lock() -> TestResult {
  let root = tempdir()?;
  let store = FjallEventStore::open(root.path())?;
  let first = event("alpha", 1, "begin", None)?;
  let mut guard = store.append_acquiring_lock_sync_all(std::slice::from_ref(&first), &[])?;
  let next = second_event("alpha", &first, "next")?;
  assert!(matches!(
    store.append_event_sync_all(&next),
    Err(FjallStoreError::SessionLockAlreadyHeld { .. })
  ));
  assert_eq!(store.load_events("alpha")?, [first]);
  guard.append_refreshing(std::slice::from_ref(&next), &[])?;
  assert_eq!(store.load_events("alpha")?.last(), Some(&next));
  Ok(())
}

#[test]
fn empty_batch_acquire_is_rejected() -> TestResult {
  let root = tempdir()?;
  let session_id = "lock-empty-acquire";
  let store = FjallEventStore::open(root.path())?;
  assert!(matches!(
    store.append_acquiring_lock_sync_all(&[], &[]),
    Err(FjallStoreError::InvalidBatch)
  ));
  assert!(store.read_session_lock(session_id)?.is_none());
  Ok(())
}
