#![warn(clippy::pedantic)]
#![warn(clippy::nursery)]
#![forbid(unsafe_code)]

//! Integration tests for storage layer with Discover phase.
//!
//! These tests demonstrate the complete workflow of:
//! 1. Creating a `RedbStore` instance
//! 2. Loading answers on mount
//! 3. Saving each answer on input
//! 4. Saving mode preference to metadata
//! 5. Saving extraction cache
//! 6. Cleanup on unmount (close store)

use crate::storage::fjall_event_store::{
  canonical_sha256, event_key, session_key_prefix, EventEnvelope, FjallEventStore, FjallStoreError,
};
use crate::storage::redb_store::RedbStore;
use crate::storage::types::{ExtractionCache, ProjectMetadata};
use crate::types::Answer;
use fjall::{Database as RawFjallDatabase, KeyspaceCreateOptions, PersistMode};
use serde_json::json;
use tempfile::TempDir;

fn require_some<T>(value: Option<T>, context: &str) -> Result<T, std::io::Error> {
  value.ok_or_else(|| std::io::Error::other(format!("missing value: {context}")))
}

/// Simulate the complete Discover phase workflow with storage.
#[test]
fn test_discover_storage_workflow() -> Result<(), Box<dyn std::error::Error>> {
  // Create a temporary directory for the database
  let temp_dir = TempDir::new()?;
  let db_path = temp_dir.path().join("test.redb");

  // 1. Create RedbStore instance on app init
  let store = RedbStore::open(&db_path)?;

  // 2. Load answers on mount (initially empty)
  let loaded = store.get_all_answers()?;
  assert_eq!(loaded.len(), 0, "Initial database should be empty");

  // 3. User enters answers - simulate input events
  let answer1 = Answer {
    step_id: "problem".to_string(),
    value: "The system needs to handle real-time data processing".to_string(),
    timestamp: "2024-02-25T12:00:00Z".to_string(),
  };

  // Save immediately on input
  store.save_answer(&answer1)?;

  // Verify answer was persisted
  let loaded = store.get_all_answers()?;
  assert_eq!(loaded.len(), 1);
  assert_eq!(loaded[0].step_id, "problem");
  assert_eq!(loaded[0].value, answer1.value);

  // User enters another answer
  let answer2 = Answer {
    step_id: "solution".to_string(),
    value: "Use a streaming architecture with Kafka".to_string(),
    timestamp: "2024-02-25T12:01:00Z".to_string(),
  };

  // Save immediately on input
  store.save_answer(&answer2)?;

  // Verify both answers are persisted
  let loaded = store.get_all_answers()?;
  assert_eq!(loaded.len(), 2);

  // 4. Save mode preference to metadata
  let now = chrono::Utc::now().to_rfc3339();
  let metadata = ProjectMetadata::new(
    "guided".to_string(),
    "discover".to_string(),
    now.clone(),
    now,
  );

  store.save_metadata(&metadata)?;

  // Verify mode preference persisted
  let loaded_metadata = require_some(store.get_metadata()?, "metadata")?;
  assert_eq!(loaded_metadata.mode_preference, "guided");
  assert_eq!(loaded_metadata.current_phase, "discover");

  // 5. Save extraction cache on successful extraction
  let cache = ExtractionCache::new(
    "input-hash-123".to_string(),
    r#"{"problem": "real-time data", "solution": "streaming"}"#.to_string(),
    chrono::Utc::now().to_rfc3339(),
  );

  store.save_extraction_cache("input-hash-123", &cache)?;

  // Verify cache persisted
  let loaded_cache = require_some(
    store.get_extraction_cache("input-hash-123")?,
    "extraction cache input-hash-123",
  )?;
  assert_eq!(
    loaded_cache.fields,
    r#"{"problem": "real-time data", "solution": "streaming"}"#
  );

  // 6. Cleanup on unmount (RedbStore closes on Drop)
  // The store will be dropped here, closing the database
  drop(store);

  // Verify persistence - reopen and check data
  let store2 = RedbStore::open(&db_path)?;

  let loaded = store2.load_answers()?;
  assert_eq!(
    loaded.len(),
    2,
    "Answers should persist across store restarts"
  );

  let loaded_metadata = store2.get_metadata()?;
  assert!(loaded_metadata.is_some(), "Metadata should persist");

  let loaded_cache = store2.get_extraction_cache("input-hash-123")?;
  assert!(loaded_cache.is_some(), "Extraction cache should persist");

  Ok(())
}

/// Test that answers update correctly on repeated inputs.
#[test]
fn test_answer_update_workflow() -> Result<(), Box<dyn std::error::Error>> {
  let temp_dir = TempDir::new()?;
  let db_path = temp_dir.path().join("test.redb");

  let store = RedbStore::open(&db_path)?;

  // User enters initial answer
  let answer1 = Answer {
    step_id: "problem".to_string(),
    value: "Initial problem statement".to_string(),
    timestamp: "2024-02-25T12:00:00Z".to_string(),
  };

  store.save_answer(&answer1)?;

  // User revisits and updates the answer
  let answer2 = Answer {
    step_id: "problem".to_string(),
    value: "Revised problem statement with more detail".to_string(),
    timestamp: "2024-02-25T12:05:00Z".to_string(),
  };

  store.save_answer(&answer2)?;

  // Verify only the updated answer exists
  let loaded = store.get_all_answers()?;
  assert_eq!(loaded.len(), 1);
  assert_eq!(
    loaded[0].value,
    "Revised problem statement with more detail"
  );
  assert_eq!(loaded[0].timestamp, "2024-02-25T12:05:00Z");

  Ok(())
}

/// Test that mode preference changes persist.
#[test]
fn test_mode_preference_persistence() -> Result<(), Box<dyn std::error::Error>> {
  let temp_dir = TempDir::new()?;
  let db_path = temp_dir.path().join("test.redb");

  let store = RedbStore::open(&db_path)?;

  // Initial mode: guided
  let now1 = chrono::Utc::now().to_rfc3339();
  let metadata1 = ProjectMetadata::new(
    "guided".to_string(),
    "discover".to_string(),
    now1.clone(),
    now1,
  );

  store.save_metadata(&metadata1)?;

  let loaded1 = require_some(store.get_metadata()?, "initial metadata")?;
  assert_eq!(loaded1.mode_preference, "guided");

  // User switches mode to express
  let now2 = chrono::Utc::now().to_rfc3339();
  let metadata2 = ProjectMetadata::new(
    "express".to_string(),
    "discover".to_string(),
    now2.clone(),
    now2,
  );

  store.save_metadata(&metadata2)?;

  let loaded2 = require_some(store.get_metadata()?, "updated metadata")?;
  assert_eq!(loaded2.mode_preference, "express");

  // Verify persistence across store restarts
  drop(store);
  let store2 = RedbStore::open(&db_path)?;

  let loaded3 = require_some(store2.get_metadata()?, "reloaded metadata")?;
  assert_eq!(loaded3.mode_preference, "express");

  Ok(())
}

/// Test that extraction cache improves performance (simulated).
#[test]
fn test_extraction_cache_workflow() -> Result<(), Box<dyn std::error::Error>> {
  let temp_dir = TempDir::new()?;
  let db_path = temp_dir.path().join("test.redb");

  let store = RedbStore::open(&db_path)?;

  // First extraction - cache miss
  let hash1 = "input-hash-abc";
  let cache1 = store.get_extraction_cache(hash1)?;

  assert!(cache1.is_none(), "Initial cache should be empty");

  // Save extraction result to cache
  let extraction = ExtractionCache::new(
    hash1.to_string(),
    r#"{"field": "extracted value"}"#.to_string(),
    chrono::Utc::now().to_rfc3339(),
  );

  store.save_extraction_cache(hash1, &extraction)?;

  // Second extraction - cache hit
  let cache2 = require_some(store.get_extraction_cache(hash1)?, "cached extraction")?;

  assert_eq!(cache2.fields, r#"{"field": "extracted value"}"#);

  Ok(())
}

/// Test deletion workflow.
#[test]
fn test_answer_deletion_workflow() -> Result<(), Box<dyn std::error::Error>> {
  let temp_dir = TempDir::new()?;
  let db_path = temp_dir.path().join("test.redb");

  let store = RedbStore::open(&db_path)?;

  // Save some answers
  let answers = vec![
    Answer {
      step_id: "problem".to_string(),
      value: "Problem".to_string(),
      timestamp: "2024-02-25T12:00:00Z".to_string(),
    },
    Answer {
      step_id: "solution".to_string(),
      value: "Solution".to_string(),
      timestamp: "2024-02-25T12:01:00Z".to_string(),
    },
  ];

  for answer in &answers {
    store.save_answer(answer)?;
  }

  let loaded = store.get_all_answers()?;
  assert_eq!(loaded.len(), 2);

  // User deletes one answer
  let deleted = store.delete_answer("problem")?;

  assert!(deleted, "Delete should succeed");

  let loaded = store.get_all_answers()?;
  assert_eq!(loaded.len(), 1);
  assert_eq!(loaded[0].step_id, "solution");

  Ok(())
}

/// Test multiple projects with separate stores.
#[test]
fn test_multiple_projects_isolation() -> Result<(), Box<dyn std::error::Error>> {
  let temp_dir = TempDir::new()?;

  let project1_db = temp_dir.path().join("project1.redb");
  let project2_db = temp_dir.path().join("project2.redb");

  let store1 = RedbStore::open(&project1_db)?;
  let store2 = RedbStore::open(&project2_db)?;

  // Store data in project1
  let answer1 = Answer {
    step_id: "problem".to_string(),
    value: "Project 1 problem".to_string(),
    timestamp: "2024-02-25T12:00:00Z".to_string(),
  };

  store1.save_answer(&answer1)?;

  // Store data in project2
  let answer2 = Answer {
    step_id: "problem".to_string(),
    value: "Project 2 problem".to_string(),
    timestamp: "2024-02-25T12:00:00Z".to_string(),
  };

  store2.save_answer(&answer2)?;

  // Verify isolation
  let loaded1 = store1.load_answers()?;
  let loaded2 = store2.load_answers()?;

  assert_eq!(loaded1.len(), 1);
  assert_eq!(loaded2.len(), 1);
  assert_eq!(loaded1[0].value, "Project 1 problem");
  assert_eq!(loaded2[0].value, "Project 2 problem");

  Ok(())
}

/// Test clearing all answers.
#[test]
fn test_clear_all_answers() -> Result<(), Box<dyn std::error::Error>> {
  let temp_dir = TempDir::new()?;
  let db_path = temp_dir.path().join("test.redb");

  let store = RedbStore::open(&db_path)?;

  // Save multiple answers
  for i in 0..5 {
    let answer = Answer {
      step_id: format!("step-{i}"),
      value: format!("Answer {i}"),
      timestamp: "2024-02-25T12:00:00Z".to_string(),
    };

    store.save_answer(&answer)?;
  }

  let loaded = store.get_all_answers()?;
  assert_eq!(loaded.len(), 5);

  // Clear all by deleting each answer
  for answer in &loaded {
    store.delete_answer(&answer.step_id)?;
  }

  let loaded = store.get_all_answers()?;
  assert_eq!(loaded.len(), 0, "All answers should be cleared");

  Ok(())
}

// =============================================================================
// Fjall canonical event store: key ordering, batch atomicity, crash recovery
// =============================================================================

const FJALL_CRASH_CHILD_ENV: &str = "CLARITY_FJALL_INTEGRATION_CRASH_CHILD";
const ABRUPT_STREAM_SESSION: &str = "abrupt-stream";

fn fjall_envelope(session_id: &str, seq: u64) -> EventEnvelope {
  EventEnvelope {
    session_id: session_id.to_string(),
    seq,
    event_id: format!("evt-{seq:06}"),
    event_type: "InterviewStarted".to_string(),
    payload: json!({ "seq": seq, "session": session_id }),
    created_at: "2026-06-21T00:00:00Z".to_string(),
    idempotency_key: format!("idem-{seq}"),
    schema_version: "1.0.0".to_string(),
    actor: "StorageIntegrationTest".to_string(),
    prev_event_hash: None,
    event_hash: None,
  }
}

fn hex_digest_bytes(canonical: &str) -> Result<Vec<u8>, std::io::Error> {
  let hex = canonical
    .strip_prefix("sha256:")
    .ok_or_else(|| std::io::Error::other(format!("missing sha256 prefix: {canonical}")))?;
  if hex.len() != 64 {
    return Err(std::io::Error::other(format!("digest hex must be 64 chars, got {}", hex.len())));
  }
  hex.as_bytes()
    .chunks(2)
    .map(|pair| {
      let text = std::str::from_utf8(pair)
        .map_err(|error| std::io::Error::other(error.to_string()))?;
      u8::from_str_radix(text, 16).map_err(|error| std::io::Error::other(error.to_string()))
    })
    .collect()
}

fn open_raw_events(
  dir: &std::path::Path,
) -> Result<(RawFjallDatabase, fjall::Keyspace), fjall::Error> {
  let db = RawFjallDatabase::builder(dir).open()?;
  let events = db.keyspace("events", KeyspaceCreateOptions::default)?;
  Ok((db, events))
}

fn raw_prefix_entries(
  events: &fjall::Keyspace,
  prefix: &[u8],
) -> Result<Vec<(Vec<u8>, Vec<u8>)>, fjall::Error> {
  events
    .prefix(prefix.to_vec())
    .map(|guard| {
      let (key, value) = guard.into_inner()?;
      Ok((key.as_ref().to_vec(), value.as_ref().to_vec()))
    })
    .collect()
}

#[test]
fn fjall_event_key_is_24_bytes_and_orders_strictly_by_sequence()
-> Result<(), Box<dyn std::error::Error>> {
  for session in ["alpha", "beta", "session with spaces", "unicode-ünïcødé"] {
    let prefix = session_key_prefix(session);
    assert_eq!(
      prefix.len(),
      16,
      "session prefix must be the leading 16 digest bytes"
    );
    let canonical = canonical_sha256(session.as_bytes());
    let digest = hex_digest_bytes(&canonical)?;
    assert_eq!(digest.len(), 32, "sha256 digest must be 32 bytes");
    assert_eq!(
      &digest[..16],
      prefix.as_slice(),
      "store prefix must match the leading digest bytes"
    );

    let mut previous: Option<Vec<u8>> = None;
    for seq in 0..=255u64 {
      let key = event_key(session, seq);
      assert_eq!(key.len(), 24, "event key must be 16-byte prefix + 8-byte big-endian seq");
      assert_eq!(
        &key[..16],
        prefix.as_slice(),
        "key must start with the session prefix"
      );
      assert_eq!(
        &key[16..],
        seq.to_be_bytes().as_slice(),
        "seq suffix must be big-endian"
      );
      if let Some(prev) = previous.as_ref() {
        assert!(prev < &key, "keys must increase strictly with seq for {session}");
      }
      previous = Some(key);
    }
  }
  Ok(())
}

#[test]
fn fjall_append_batches_preserve_global_key_ordering() -> Result<(), Box<dyn std::error::Error>>
{
  let dir = tempfile::tempdir()?;
  let session = "cross-batch-order";
  let batches: [Vec<EventEnvelope>; 3] = [
    (1..=4).map(|seq| fjall_envelope(session, seq)).collect(),
    (5..=9).map(|seq| fjall_envelope(session, seq)).collect(),
    (10..=12).map(|seq| fjall_envelope(session, seq)).collect(),
  ];
  let expected: Vec<EventEnvelope> = (1..=12).map(|seq| fjall_envelope(session, seq)).collect();
  {
    let store = FjallEventStore::open(dir.path())?;
    for batch in &batches {
      store.append_batch_sync_all(batch)?;
    }
  }
  let entries = {
    let (_raw_db, events) = open_raw_events(dir.path())?;
    raw_prefix_entries(&events, &session_key_prefix(session))?
  };
  assert_eq!(entries.len(), 12, "all three batches must land in the events keyspace");
  assert!(
    entries.windows(2).all(|pair| pair[0].0 < pair[1].0),
    "raw keys must strictly increase across batch boundaries"
  );
  for (index, (key, value)) in entries.iter().enumerate() {
    let seq = u64::try_from(index + 1)?;
    assert_eq!(key, &event_key(session, seq), "raw key order must match contiguous seq {seq}");
    let decoded: EventEnvelope = serde_json::from_slice(value)?;
    assert_eq!(decoded.seq, seq);
    assert_eq!(decoded.session_id, session);
  }
  let store = FjallEventStore::open(dir.path())?;
  let loaded = store.load_events(session)?;
  assert_eq!(loaded, expected, "load order must preserve global seq order across batches");
  assert!(loaded.windows(2).all(|pair| pair[0].seq < pair[1].seq));
  Ok(())
}

#[test]
fn fjall_batch_atomicity_boundaries() -> Result<(), Box<dyn std::error::Error>> {
  let session = "atomicity";

  // Empty batch: rejected outright, nothing written.
  let dir = tempfile::tempdir()?;
  let store = FjallEventStore::open(dir.path())?;
  assert_eq!(store.append_batch_sync_all(&[]), Err(FjallStoreError::InvalidBatch));
  assert!(store.load_events(session)?.is_empty(), "empty batch must write nothing");
  drop(store);

  // Oversized batch (129 > 128 cap): rejected, nothing written.
  let dir = tempfile::tempdir()?;
  let store = FjallEventStore::open(dir.path())?;
  let oversized: Vec<EventEnvelope> = (1..=129).map(|seq| fjall_envelope(session, seq)).collect();
  assert_eq!(store.append_batch_sync_all(&oversized), Err(FjallStoreError::InvalidBatch));
  assert!(store.load_events(session)?.is_empty(), "oversized batch must write nothing");
  drop(store);

  // Exact cap (128): accepted in a single batch with strictly ascending keys.
  let dir = tempfile::tempdir()?;
  let store = FjallEventStore::open(dir.path())?;
  let exact: Vec<EventEnvelope> = (1..=128).map(|seq| fjall_envelope(session, seq)).collect();
  store.append_batch_sync_all(&exact)?;
  assert_eq!(store.load_events(session)?, exact);
  drop(store);
  let entries = {
    let (_raw_db, events) = open_raw_events(dir.path())?;
    raw_prefix_entries(&events, &session_key_prefix(session))?
  };
  assert_eq!(entries.len(), 128);
  assert!(entries.windows(2).all(|pair| pair[0].0 < pair[1].0));
  for (index, (key, _value)) in entries.iter().enumerate() {
    let seq = u64::try_from(index + 1)?;
    assert_eq!(key, &event_key(session, seq));
  }

  // Gap mid-batch: rejected all-or-nothing; committed prefix untouched.
  let dir = tempfile::tempdir()?;
  let store = FjallEventStore::open(dir.path())?;
  let committed: Vec<EventEnvelope> = (1..=10).map(|seq| fjall_envelope(session, seq)).collect();
  store.append_batch_sync_all(&committed)?;
  let mut gapped = committed.clone();
  gapped.push(fjall_envelope(session, 13));
  assert_eq!(store.append_batch_sync_all(&gapped), Err(FjallStoreError::InvalidBatch));
  assert_eq!(store.load_events(session)?, committed, "gap rejection must not write partial batch");

  // Mixed session mid-batch: rejected, both sessions untouched.
  let dir = tempfile::tempdir()?;
  let store = FjallEventStore::open(dir.path())?;
  let mut mixed: Vec<EventEnvelope> = (1..=4).map(|seq| fjall_envelope(session, seq)).collect();
  mixed[2].session_id = "foreign".to_string();
  assert_eq!(store.append_batch_sync_all(&mixed), Err(FjallStoreError::InvalidBatch));
  assert!(store.load_events(session)?.is_empty());
  assert!(store.load_events("foreign")?.is_empty());

  // Stale restart after committed head: SequenceConflict, state preserved,
  // and the next contiguous batch still commits.
  let dir = tempfile::tempdir()?;
  let store = FjallEventStore::open(dir.path())?;
  let committed: Vec<EventEnvelope> = (1..=10).map(|seq| fjall_envelope(session, seq)).collect();
  store.append_batch_sync_all(&committed)?;
  let stale: Vec<EventEnvelope> = (6..=8).map(|seq| fjall_envelope(session, seq)).collect();
  assert_eq!(
    store.append_batch_sync_all(&stale),
    Err(FjallStoreError::SequenceConflict { received: 6 })
  );
  assert_eq!(store.load_events(session)?, committed, "stale rejection must preserve state");
  let next: Vec<EventEnvelope> = (11..=12).map(|seq| fjall_envelope(session, seq)).collect();
  store.append_batch_sync_all(&next)?;
  assert_eq!(store.load_events(session)?, [committed, next].concat());
  Ok(())
}

#[test]
fn fjall_crash_mid_batch_leaves_exact_contiguous_prefix() -> Result<(), Box<dyn std::error::Error>>
{
  let dir = tempfile::tempdir()?;
  let session = "crash-prefix";
  {
    let store = FjallEventStore::open(dir.path())?;
    let first: Vec<EventEnvelope> = (1..=6).map(|seq| fjall_envelope(session, seq)).collect();
    store.append_batch_sync_all(&first)?;
  }
  // Simulate a crash after only part of the next batch reached the log:
  // seq 7 and 8 landed, seq 9..=11 never did.
  {
    let (raw_db, events) = open_raw_events(dir.path())?;
    let mut batch = raw_db.batch();
    for seq in 7..=8u64 {
      let event = fjall_envelope(session, seq);
      batch.insert(&events, event_key(session, seq), serde_json::to_vec(&event)?);
    }
    batch.commit()?;
    raw_db.persist(PersistMode::SyncAll)?;
  }
  let store = FjallEventStore::open(dir.path())?;
  let expected: Vec<EventEnvelope> = (1..=8).map(|seq| fjall_envelope(session, seq)).collect();
  assert_eq!(
    store.load_events(session)?,
    expected,
    "crash must leave the exact committed prefix with no torn merge"
  );
  let resumed: Vec<EventEnvelope> = (9..=11).map(|seq| fjall_envelope(session, seq)).collect();
  store.append_batch_sync_all(&resumed)?;
  let full: Vec<EventEnvelope> = (1..=11).map(|seq| fjall_envelope(session, seq)).collect();
  assert_eq!(store.load_events(session)?, full);
  Ok(())
}

#[test]
fn fjall_torn_record_after_crash_is_detected_and_prefix_intact()
-> Result<(), Box<dyn std::error::Error>> {
  let dir = tempfile::tempdir()?;
  let session = "torn-record";
  {
    let store = FjallEventStore::open(dir.path())?;
    let committed: Vec<EventEnvelope> = (1..=5).map(|seq| fjall_envelope(session, seq)).collect();
    store.append_batch_sync_all(&committed)?;
  }
  // Crash mid-tail-write: seq 7's value lands truncated (4 bytes missing);
  // keys for 6..=8 are all present and ordered.
  let torn_seq = 7u64;
  let tail: Vec<EventEnvelope> = (6..=8).map(|seq| fjall_envelope(session, seq)).collect();
  let torn_full = serde_json::to_vec(&tail[1])?;
  let torn_truncated = torn_full[..torn_full.len() - 4].to_vec();
  {
    let (raw_db, events) = open_raw_events(dir.path())?;
    let mut batch = raw_db.batch();
    for event in &tail {
      let bytes = if event.seq == torn_seq {
        torn_truncated.clone()
      } else {
        serde_json::to_vec(event)?
      };
      batch.insert(&events, event_key(session, event.seq), bytes);
    }
    batch.commit()?;
    raw_db.persist(PersistMode::SyncAll)?;
  }
  let entries = {
    let (_raw_db, events) = open_raw_events(dir.path())?;
    raw_prefix_entries(&events, &session_key_prefix(session))?
  };
  assert_eq!(entries.len(), 8);
  assert!(
    entries.windows(2).all(|pair| pair[0].0 < pair[1].0),
    "keys must stay contiguous across the torn tail"
  );
  for (index, (key, value)) in entries.iter().enumerate() {
    let seq = u64::try_from(index + 1)?;
    assert_eq!(key, &event_key(session, seq));
    let full = serde_json::to_vec(&fjall_envelope(session, seq))?;
    if seq == torn_seq {
      assert_eq!(value, &torn_truncated, "torn record must be exactly the truncated bytes");
      assert!(torn_truncated.len() < full.len());
      assert!(
        full.starts_with(&torn_truncated),
        "torn record must be a byte prefix of the intact serialization"
      );
    } else {
      assert_eq!(value, &full, "intact record must round-trip byte-exactly");
      let decoded: EventEnvelope = serde_json::from_slice(value)?;
      assert_eq!(decoded, fjall_envelope(session, seq));
    }
  }
  let store = FjallEventStore::open(dir.path())?;
  let error =
    require_some(store.load_events(session).err(), "torn record must fail deserialization")?;
  assert!(
    matches!(error, FjallStoreError::Serialization { .. }),
    "torn record must surface as Serialization, got {error:?}"
  );
  Ok(())
}

#[test]
fn fjall_abrupt_exit_mid_stream_keeps_exact_committed_prefix()
-> Result<(), Box<dyn std::error::Error>> {
  const CHILD_EXIT: i32 = 73;
  const SURVIVING: u64 = 3;
  if let Some(root) = std::env::var_os(FJALL_CRASH_CHILD_ENV) {
    let store = FjallEventStore::open(root)?;
    for seq in 1..=SURVIVING {
      store.append_event_sync_all(&fjall_envelope(ABRUPT_STREAM_SESSION, seq))?;
    }
    // Die before seq 4 lands; SyncAll already made 1..=SURVIVING durable.
    std::process::exit(CHILD_EXIT);
  }
  let dir = tempfile::tempdir()?;
  let status = std::process::Command::new(std::env::current_exe()?)
    .args([
      "--exact",
      "storage::integration_test::fjall_abrupt_exit_mid_stream_keeps_exact_committed_prefix",
    ])
    .env(FJALL_CRASH_CHILD_ENV, dir.path())
    .output()?
    .status;
  assert_eq!(status.code(), Some(CHILD_EXIT), "child must die before seq 4");
  let store = FjallEventStore::open(dir.path())?;
  let expected: Vec<EventEnvelope> =
    (1..=SURVIVING).map(|seq| fjall_envelope(ABRUPT_STREAM_SESSION, seq)).collect();
  assert_eq!(
    store.load_events(ABRUPT_STREAM_SESSION)?,
    expected,
    "only SyncAll-committed events may survive the abrupt exit"
  );
  store.append_event_sync_all(&fjall_envelope(ABRUPT_STREAM_SESSION, SURVIVING + 1))?;
  let resumed: Vec<EventEnvelope> =
    (1..=SURVIVING + 1).map(|seq| fjall_envelope(ABRUPT_STREAM_SESSION, seq)).collect();
  assert_eq!(store.load_events(ABRUPT_STREAM_SESSION)?, resumed);
  Ok(())
}
