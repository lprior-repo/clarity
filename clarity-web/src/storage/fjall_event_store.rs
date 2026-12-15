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

use std::{path::Path, sync::Mutex};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

const SESSION_HASH_BYTES: usize = 16;

#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum FjallStoreError {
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
  writer: Mutex<()>,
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
      writer: Mutex::new(()),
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
    let _writer = self
      .writer
      .lock()
      .map_err(|_| FjallStoreError::WriterUnavailable)?;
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
    batch.commit()?;
    self.db.persist(fjall::PersistMode::SyncAll)?;
    Ok(())
  }

  /// Read session heads in key order, including sessions predating the index.
  ///
  /// # Errors
  /// Returns an error for unreadable events or excessive session counts.
  pub fn session_heads(&self) -> Result<Vec<EventEnvelope>, FjallStoreError> {
    self
      .events
      .iter()
      .try_fold(Vec::<EventEnvelope>::new(), |mut heads, guard| {
        let value = guard.value()?;
        let event: EventEnvelope = serde_json::from_slice(value.as_ref()).map_err(|error| {
          FjallStoreError::Serialization {
            message: error.to_string(),
          }
        })?;
        if let Some(head) = heads
          .last_mut()
          .filter(|head| head.session_id == event.session_id)
        {
          *head = event;
        } else if heads.len() < 10_000 {
          heads.push(event);
        } else {
          return Err(FjallStoreError::Fjall {
            message: "session limit exceeded".into(),
          });
        }
        Ok(heads)
      })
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
}
