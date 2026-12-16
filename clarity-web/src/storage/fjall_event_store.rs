#![warn(clippy::unwrap_used)]
#![warn(clippy::expect_used)]
#![warn(clippy::panic)]
#![warn(clippy::pedantic)]
#![allow(clippy::module_name_repetitions)]
#![forbid(unsafe_code)]
#![cfg(not(target_arch = "wasm32"))]

//! Fjall-backed canonical event store foundation for the Clarity CLI.
//!
//! Redb modules in this crate are legacy UI/transcript persistence. This module
//! is the canonical storage foundation for `MASTER_DOC.md` event-sourced CLI
//! sessions.

use std::{collections::BTreeMap, path::Path, sync::Mutex};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

pub(crate) const SESSION_HASH_BYTES: usize = 16;

fn valid_cursor(cursor: &str) -> bool {
  let Some((stamp, id)) = cursor.split_once('/') else {
    return false;
  };
  cursor.len() <= 512
    && !id.is_empty()
    && !id.contains('/')
    && !id.chars().any(char::is_whitespace)
    && chrono::DateTime::parse_from_rfc3339(stamp).is_ok_and(|instant| {
      instant.offset().local_minus_utc() == 0
        && instant.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, stamp.ends_with('Z')) == stamp
    })
}

#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum FjallStoreError {
  #[error("commit outcome unknown for sequence {attempted} after {previous}: {message}")]
  CommitOutcomeUnknown {
    previous: u64,
    attempted: u64,
    message: String,
  },

  #[error("invalid session page size or cursor")]
  InvalidPage,

  #[error("database is already open")]
  DatabaseAlreadyOpen,

  #[error("event sequence {received} does not follow the current session head")]
  SequenceConflict { received: u64 },

  #[error("a batch must contain 1 to 128 consecutive events from one session")]
  InvalidBatch,

  #[error("event writer is unavailable after an interrupted append")]
  WriterUnavailable,

  #[error("fjall operation failed: {message}")]
  Fjall { message: String },

  #[error("event serialization failed: {message}")]
  Serialization { message: String },
}

impl From<fjall::Error> for FjallStoreError {
  fn from(error: fjall::Error) -> Self {
    if matches!(error, fjall::Error::Locked) {
      return Self::DatabaseAlreadyOpen;
    }
    Self::Fjall {
      message: error.to_string(),
    }
  }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EventEnvelope {
  pub session_id: String,
  pub seq: u64,
  pub event_id: String,
  pub event_type: String,
  pub payload: serde_json::Value,
  pub created_at: String,
  pub idempotency_key: String,
  pub schema_version: String,
  pub actor: String,
  pub prev_event_hash: Option<String>,
  pub event_hash: Option<String>,
}

pub struct FjallEventStore {
  writer: Mutex<bool>,
  db: fjall::Database,
  events: fjall::Keyspace,
  snapshots: fjall::Keyspace,
  locks: fjall::Keyspace,
  artifacts: fjall::Keyspace,
  gate_results: fjall::Keyspace,
  projection_status: fjall::Keyspace,
  bd_mappings: fjall::Keyspace,
}

impl FjallEventStore {
  /// Open the canonical Fjall database and all required Clarity keyspaces.
  ///
  /// # Errors
  ///
  /// Returns `FjallStoreError` when the database cannot be opened or any
  /// required keyspace cannot be created/opened.
  pub fn open(path: impl AsRef<Path>) -> Result<Self, FjallStoreError> {
    let db = fjall::Database::builder(path.as_ref()).open()?;
    Ok(Self {
      writer: Mutex::new(true),
      events: open_keyspace(&db, "events")?,
      snapshots: open_keyspace(&db, "snapshots")?,
      locks: open_keyspace(&db, "locks")?,
      artifacts: open_keyspace(&db, "artifacts")?,
      gate_results: open_keyspace(&db, "gate_results")?,
      projection_status: open_keyspace(&db, "projection_status")?,
      bd_mappings: open_keyspace(&db, "bd_mappings")?,
      db,
    })
  }

  /// Append one event and persist it with `SyncAll` durability.
  ///
  /// # Errors
  ///
  /// Rejects stale, skipped and zero sequence numbers. Returns a storage error
  /// when the head cannot be read, serialized, committed or synced.
  pub fn append_event_sync_all(&self, event: &EventEnvelope) -> Result<(), FjallStoreError> {
    self.append_batch_sync_all(std::slice::from_ref(event))
  }

  /// Commit a bounded, contiguous session update in a single Fjall batch.
  ///
  /// # Errors
  /// Rejects empty, oversized, mixed-session, non-contiguous or stale batches.
  /// A persistence error requires reopening and checking the committed head.
  pub fn append_batch_sync_all(&self, events: &[EventEnvelope]) -> Result<(), FjallStoreError> {
    self.append_with_sync(events, |db| db.persist(fjall::PersistMode::SyncAll))
  }

  fn append_with_sync(
    &self,
    events: &[EventEnvelope],
    sync: impl FnOnce(&fjall::Database) -> Result<(), fjall::Error>,
  ) -> Result<(), FjallStoreError> {
    let event = events
      .first()
      .filter(|_| events.len() <= 128)
      .ok_or(FjallStoreError::InvalidBatch)?;
    let mut batch = self.db.batch();
    for (offset, item) in events.iter().enumerate() {
      let expected = u64::try_from(offset)
        .ok()
        .and_then(|n| event.seq.checked_add(n));
      if item.session_id != event.session_id || Some(item.seq) != expected {
        return Err(FjallStoreError::InvalidBatch);
      }
      let value = serde_json::to_vec(item).map_err(|error| FjallStoreError::Serialization {
        message: error.to_string(),
      })?;
      batch.insert(&self.events, event_key(&item.session_id, item.seq), value);
    }
    // Fjall excludes other processes. Serialize the head check through SyncAll
    // for callers sharing this store within one process.
    let mut writable = self
      .writer
      .lock()
      .map_err(|_| FjallStoreError::WriterUnavailable)?;
    if !*writable {
      return Err(FjallStoreError::WriterUnavailable);
    }
    let head = self
      .events
      .prefix(session_key_prefix(&event.session_id))
      .next_back()
      .map(fjall::Guard::key)
      .transpose()?;
    let follows_head = match (head, event.seq.checked_sub(1)) {
      (None, Some(0)) => true,
      (Some(previous), Some(seq)) if seq > 0 => {
        previous.as_ref() == event_key(&event.session_id, seq)
      }
      _ => false,
    };
    if !follows_head {
      return Err(FjallStoreError::SequenceConflict {
        received: event.seq,
      });
    }
    let attempted = events.last().ok_or(FjallStoreError::InvalidBatch)?.seq;
    if let Err(error) = batch.commit().and_then(|()| sync(&self.db)) {
      // The commit may already be visible. Force a reopen before any new write.
      *writable = false;
      drop(writable);
      return Err(FjallStoreError::CommitOutcomeUnknown {
        previous: event.seq.saturating_sub(1),
        attempted,
        message: error.to_string(),
      });
    }
    Ok(())
  }

  /// Return newest sessions first. The exclusive cursor encodes timestamp and
  /// session ID, so ties remain stable and the cursor needs no separate lookup.
  ///
  /// # Errors
  /// Rejects unreadable records, invalid cursor formats and unbounded page sizes.
  pub fn session_page(
    &self,
    limit: usize,
    after: Option<&str>,
  ) -> Result<(Vec<EventEnvelope>, Option<String>), FjallStoreError> {
    if !(1..=1000).contains(&limit) || after.is_some_and(|s| !valid_cursor(s)) {
      return Err(FjallStoreError::InvalidPage);
    }
    // Keys group each session by hash, then sequence. Walking backwards selects
    // the latest event once. Keep only one page in memory, never the transcripts.
    let mut page = BTreeMap::new();
    let mut previous = None;
    let mut more = false;
    for entry in self.events.iter().rev() {
      let value = entry.value()?;
      let mut event: EventEnvelope =
        serde_json::from_slice(value.as_ref()).map_err(|error| FjallStoreError::Serialization {
          message: error.to_string(),
        })?;
      if previous.as_ref() == Some(&event.session_id) {
        continue;
      }
      previous = Some(event.session_id.clone());
      let cursor = format!("{}/{}", event.created_at, event.session_id);
      if after.is_some_and(|upper| cursor.as_str() >= upper) {
        continue;
      }
      event.payload = serde_json::Value::Null;
      page.insert(cursor, event);
      if page.len() > limit {
        more = true;
        page.pop_first();
      }
    }
    let next = page
      .first_key_value()
      .filter(|_| more)
      .map(|(cursor, _)| cursor.clone());
    Ok((page.into_values().rev().collect(), next))
  }

  /// Load all events for a session from the canonical event keyspace.
  ///
  /// # Errors
  ///
  /// Returns `FjallStoreError` when Fjall iteration or event deserialization
  /// fails.
  pub fn load_events(&self, session_id: &str) -> Result<Vec<EventEnvelope>, FjallStoreError> {
    let prefix = session_key_prefix(session_id);
    self
      .events
      .prefix(prefix)
      .map(|guard| {
        let value = guard.value().map_err(FjallStoreError::from)?;
        serde_json::from_slice(value.as_ref()).map_err(|error| FjallStoreError::Serialization {
          message: error.to_string(),
        })
      })
      .collect()
  }
}

#[must_use]
pub fn event_key(session_id: &str, seq: u64) -> Vec<u8> {
  session_key_prefix(session_id)
    .into_iter()
    .chain(seq.to_be_bytes())
    .collect()
}

#[must_use]
pub fn session_key_prefix(session_id: &str) -> Vec<u8> {
  let digest = Sha256::digest(session_id.as_bytes());
  digest.iter().take(SESSION_HASH_BYTES).copied().collect()
}

#[must_use]
pub fn canonical_sha256(bytes: &[u8]) -> String {
  let digest = Sha256::digest(bytes);
  format!("sha256:{digest:x}")
}

fn open_keyspace(db: &fjall::Database, name: &str) -> Result<fjall::Keyspace, FjallStoreError> {
  db.keyspace(name, fjall::KeyspaceCreateOptions::default)
    .map_err(FjallStoreError::from)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
  use super::*;

  #[test]
  fn event_key_uses_big_endian_sequence_suffix() {
    let key = event_key("session-a", 42);
    let expected_suffix = 42_u64.to_be_bytes();
    assert_eq!(key.len(), SESSION_HASH_BYTES + expected_suffix.len());
    assert!(key.ends_with(&expected_suffix));
  }

  #[test]
  fn append_event_persists_without_redb() -> Result<(), FjallStoreError> {
    let temp_dir = tempfile::tempdir().map_err(|error| FjallStoreError::Fjall {
      message: error.to_string(),
    })?;
    let store = FjallEventStore::open(temp_dir.path())?;
    let event = EventEnvelope {
      session_id: "clarity-test-session".to_string(),
      seq: 1,
      event_id: "018f0000-0000-7000-8000-000000000001".to_string(),
      event_type: "InterviewStarted".to_string(),
      payload: serde_json::json!({"kind":"session","command":"interview start"}),
      created_at: "2026-06-21T00:00:00Z".to_string(),
      idempotency_key: "session-start:clarity-test-session".to_string(),
      schema_version: "1.0.0".to_string(),
      actor: "System".to_string(),
      prev_event_hash: None,
      event_hash: None,
    };
    store.append_event_sync_all(&event)
  }

  fn fixture() -> EventEnvelope {
    EventEnvelope {
      session_id: "base".into(),
      seq: 1,
      event_id: "first".into(),
      event_type: "InterviewStarted".into(),
      payload: serde_json::json!({"profile":"rust-cli"}),
      created_at: "2026-01-01T00:00:00Z".into(),
      idempotency_key: "start".into(),
      schema_version: "1.0.0".into(),
      actor: "System".into(),
      prev_event_hash: None,
      event_hash: None,
    }
  }

  #[test]
  fn sync_failure_requires_reconciliation() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let store = FjallEventStore::open(dir.path())?;
    let event = fixture();
    let result = store.append_with_sync(std::slice::from_ref(&event), |_| {
      Err(std::io::Error::other("injected sync failure").into())
    });
    assert_eq!(store.load_events("base")?, std::slice::from_ref(&event));
    let error = result.expect_err("sync failed");
    assert!(matches!(
      error,
      FjallStoreError::CommitOutcomeUnknown {
        previous: 0,
        attempted: 1,
        ..
      }
    ));
    assert_eq!(
      store.append_event_sync_all(&event),
      Err(FjallStoreError::WriterUnavailable)
    );
    drop(store);
    let reopened = FjallEventStore::open(dir.path())?;
    assert_eq!(reopened.load_events("base")?, std::slice::from_ref(&event));
    assert!(reopened.append_event_sync_all(&event).is_err());
    Ok(())
  }

  #[test]
  fn discovery_above_ten_thousand() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let store = FjallEventStore::open(dir.path())?;
    let mut batch = store.db.batch();
    for n in 0..=10_000 {
      let event = EventEnvelope {
        session_id: format!("session-{n:05}"),
        ..fixture()
      };
      batch.insert(
        &store.events,
        event_key(&event.session_id, 1),
        serde_json::to_vec(&event)?,
      );
    }
    batch.commit()?;
    let (heads, cursor) = store.session_page(1000, None)?;
    assert_eq!(heads.len(), 1000);
    assert_eq!(
      heads.first().map(|e| e.session_id.as_str()),
      Some("session-10000")
    );
    let (next, _) = store.session_page(1000, cursor.as_deref())?;
    assert_eq!(
      next.first().map(|e| e.session_id.as_str()),
      Some("session-09000")
    );
    let (last, end) = store.session_page(1000, Some("2026-01-01T00:00:00Z/session-00001"))?;
    assert_eq!(last.len(), 1);
    assert!(end.is_none());
    Ok(())
  }
}
