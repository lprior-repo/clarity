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

use std::{
  collections::{BTreeMap, BTreeSet},
  path::Path,
  sync::Mutex,
};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use uuid::Uuid;

pub(crate) const SESSION_HASH_BYTES: usize = 16;

/// §18A.1 max value size per keyspace. Events are capped at 1 `MiB` and the
/// session lock at 16 `KiB`; oversized values are rejected at write time so the
/// committed log never carries a payload the replay verifier cannot bound.
pub(crate) const MAX_EVENT_VALUE_BYTES: usize = 1024 * 1024;
pub(crate) const MAX_LOCK_VALUE_BYTES: usize = 16 * 1024;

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

  #[error("database is already open at {path}")]
  DatabaseAlreadyOpen { path: String, pid_hint: Option<u32> },

  #[error("event sequence {received} does not follow the current session head")]
  SequenceConflict { received: u64 },

  #[error(
    "event value for sequence {seq} is {size_bytes} bytes, exceeding the 1 MiB events keyspace cap"
  )]
  EventValueTooLarge { seq: u64, size_bytes: usize },

  #[error("session lock value is {size_bytes} bytes, exceeding the 16 KiB locks keyspace cap")]
  LockValueTooLarge { size_bytes: usize },

  #[error("a batch must contain 1 to 128 consecutive events from one session")]
  InvalidBatch,

  #[error("event writer is unavailable after an interrupted append")]
  WriterUnavailable,

  #[error("fjall operation failed: {message}")]
  Fjall { message: String },

  #[error("event serialization failed: {message}")]
  Serialization { message: String },

  #[error("idempotency key {key} already committed for this session")]
  IdempotencyKeyCollision { key: String },

  #[error("storage corruption at sequence {seq}: {reason}")]
  StorageCorruptionDetected { seq: u64, reason: String },

  #[error("session lock held by pid {owner_pid} (token hash {owner_token_hash})")]
  SessionLockConflict {
    owner_pid: u32,
    owner_token_hash: String,
  },
}

impl From<fjall::Error> for FjallStoreError {
  fn from(error: fjall::Error) -> Self {
    if matches!(error, fjall::Error::Locked) {
      // §18A.4: the generic conversion has no path context, so fall back to an
      // empty path and no PID hint; the open site attaches the real path.
      return Self::DatabaseAlreadyOpen {
        path: String::new(),
        pid_hint: None,
      };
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

/// Single-writer session lock persisted in the `locks` keyspace.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionLock {
  pub owner_token_hash: String,
  pub owner_pid: u32,
  pub hostname: String,
  pub acquired_at: String,
  pub expires_at: String,
}

pub struct FjallEventStore {
  writer: Mutex<bool>,
  db: fjall::Database,
  events: fjall::Keyspace,
  idempotency: fjall::Keyspace,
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
    let path_ref = path.as_ref();
    // §18A.4: map Fjall's exclusive-lock rejection to DatabaseAlreadyOpen with
    // the database path. fjall does not expose the owning PID, so pid_hint is
    // None.
    let db = fjall::Database::builder(path_ref).open().map_err(|error| {
      match error {
        fjall::Error::Locked => FjallStoreError::DatabaseAlreadyOpen {
          path: path_ref.display().to_string(),
          pid_hint: None,
        },
        other => FjallStoreError::from(other),
      }
    })?;
    Ok(Self {
      writer: Mutex::new(true),
      events: open_keyspace(&db, "events")?,
      idempotency: open_keyspace(&db, "idempotency")?,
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

  /// Overwrite the raw stored bytes for one event, bypassing `seal_event`.
  /// Used by migration/repair paths and by tamper-evidence tests that mutate
  /// the persisted payload to prove the hash-chain verifier catches it.
  ///
  /// # Errors
  ///
  /// Returns a serialization or keyspace error when the raw bytes cannot be
  /// written to the `events` keyspace.
  pub fn overwrite_event_raw(
    &self,
    session_id: &str,
    seq: u64,
    value: Vec<u8>,
  ) -> Result<(), FjallStoreError> {
    self
      .events
      .insert(event_key(session_id, seq), value)
      .map_err(FjallStoreError::from)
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
    for (offset, item) in events.iter().enumerate() {
      let expected = u64::try_from(offset)
        .ok()
        .and_then(|n| event.seq.checked_add(n));
      if item.session_id != event.session_id || Some(item.seq) != expected {
        return Err(FjallStoreError::InvalidBatch);
      }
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
    // Read the head event once: it seeds both the sequence check and the hash
    // chain (the first appended event links to the existing head's hash).
    let head_guard = self
      .events
      .prefix(session_key_prefix(&event.session_id))
      .next_back();
    let head_kv = head_guard.map(fjall::Guard::into_inner).transpose()?;
    let head_hash = match head_kv.as_ref() {
      Some((_key, value)) => {
        let head_event: EventEnvelope =
          serde_json::from_slice(value.as_ref()).map_err(|error| {
            FjallStoreError::Serialization {
              message: error.to_string(),
            }
          })?;
        head_event.event_hash
      }
      None => None,
    };
    let head = head_kv.map(|(key, _value)| key);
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
    let mut batch = self.db.batch();
    let mut prev_hash = head_hash;
    let mut seen_keys: BTreeSet<Vec<u8>> = BTreeSet::new();
    for item in events {
      let idem_key = idempotency_key_bytes(&item.session_id, &item.idempotency_key);
      if self
        .idempotency
        .contains_key(&idem_key)
        .map_err(FjallStoreError::from)?
        || !seen_keys.insert(idem_key.clone())
      {
        return Err(FjallStoreError::IdempotencyKeyCollision {
          key: item.idempotency_key.clone(),
        });
      }
      let sealed = seal_event(item, prev_hash.clone())?;
      prev_hash.clone_from(&sealed.event_hash);
      let value = serde_json::to_vec(&sealed).map_err(|error| FjallStoreError::Serialization {
        message: error.to_string(),
      })?;
      // §18A.1 events keyspace cap: reject an oversized envelope before commit.
      if value.len() > MAX_EVENT_VALUE_BYTES {
        return Err(FjallStoreError::EventValueTooLarge {
          seq: sealed.seq,
          size_bytes: value.len(),
        });
      }
      batch.insert(
        &self.events,
        event_key(&sealed.session_id, sealed.seq),
        value,
      );
      batch.insert(
        &self.idempotency,
        idem_key,
        sealed.seq.to_be_bytes().to_vec(),
      );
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

  /// Acquire the single-writer session lock with a 15 minute TTL and CAS.
  ///
  /// # Errors
  ///
  /// Returns [`FjallStoreError::SessionLockConflict`] when a live lock owned by
  /// another process exists, or a storage error when the lock cannot be read or
  /// written.
  pub fn acquire_session_lock(
    &self,
    session_id: &str,
    owner_pid: u32,
  ) -> Result<SessionLock, FjallStoreError> {
    // MASTER_DOC §18: the `locks` keyspace is keyed by `[session_id_hash_16]`,
    // matching the events keyspace prefix layout.
    let key = session_key_prefix(session_id);
    let writable = self
      .writer
      .lock()
      .map_err(|_| FjallStoreError::WriterUnavailable)?;
    let now = Utc::now();
    let stored = self
      .locks
      .get(&key)
      .map_err(FjallStoreError::from)?
      .map(|value| -> Result<SessionLock, FjallStoreError> {
        serde_json::from_slice(value.as_ref()).map_err(|error| {
          // §18A.1: a corrupt lock value fails the mutating command with
          // StorageCorruptionDetected rather than a plain serialization error.
          // Lock records carry no event sequence, so seq is 0.
          FjallStoreError::StorageCorruptionDetected {
            seq: 0,
            reason: format!("session lock value is corrupt: {error}"),
          }
        })
      })
      .transpose()?;
    let mut lock = match stored {
      Some(existing) => {
        let expired = chrono::DateTime::parse_from_rfc3339(&existing.expires_at)
          .map_or(true, |instant| instant.timestamp() < now.timestamp());
        if !expired && existing.owner_pid != owner_pid {
          return Err(FjallStoreError::SessionLockConflict {
            owner_pid: existing.owner_pid,
            owner_token_hash: existing.owner_token_hash,
          });
        }
        existing
      }
      None => SessionLock {
        owner_token_hash: String::new(),
        owner_pid,
        hostname: String::new(),
        acquired_at: String::new(),
        expires_at: String::new(),
      },
    };
    let token = Uuid::new_v4();
    lock.owner_token_hash = canonical_sha256(token.as_bytes());
    lock.owner_pid = owner_pid;
    lock.hostname = std::env::var("HOSTNAME").unwrap_or_else(|_| "unknown".to_string());
    lock.acquired_at = now.to_rfc3339();
    lock.expires_at = (now + chrono::Duration::minutes(15)).to_rfc3339();
    let value = serde_json::to_vec(&lock).map_err(|error| FjallStoreError::Serialization {
      message: error.to_string(),
    })?;
    // §18A.1 locks keyspace cap: reject an oversized lock record.
    if value.len() > MAX_LOCK_VALUE_BYTES {
      return Err(FjallStoreError::LockValueTooLarge {
        size_bytes: value.len(),
      });
    }
    self
      .locks
      .insert(&key, value)
      .map_err(FjallStoreError::from)?;
    // §18A.3: lock mutation is a SyncAll durability category. Persist the
    // acquired lock so a crash cannot leave it held with no durable record.
    self
      .db
      .persist(fjall::PersistMode::SyncAll)
      .map_err(FjallStoreError::from)?;
    drop(writable);
    Ok(lock)
  }

  /// Release the session lock. Idempotent when no lock is held.
  ///
  /// # Errors
  ///
  /// Returns a storage error when the lock cannot be removed.
  pub fn release_session_lock(&self, session_id: &str) -> Result<(), FjallStoreError> {
    let key = session_key_prefix(session_id);
    let _writable = self
      .writer
      .lock()
      .map_err(|_| FjallStoreError::WriterUnavailable)?;
    self.locks.remove(&key).map_err(FjallStoreError::from)?;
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

  /// Load all events for a session and verify the tamper-evident invariants.
  ///
  /// Verifies sequence contiguity from 1, session binding, schema version,
  /// unique event ids, and the SHA-256 hash chain (`prev_event_hash` linking and
  /// `event_hash` matching the canonical payload bytes).
  ///
  /// # Errors
  ///
  /// Returns [`FjallStoreError::StorageCorruptionDetected`] on any invariant
  /// violation, or serialization errors when an event cannot be decoded.
  pub fn load_events(&self, session_id: &str) -> Result<Vec<EventEnvelope>, FjallStoreError> {
    let prefix = session_key_prefix(session_id);
    let mut expected_seq = 1_u64;
    let mut prev_hash: Option<String> = None;
    let mut seen_ids: BTreeSet<String> = BTreeSet::new();
    let mut loaded = Vec::new();
    for guard in self.events.prefix(prefix) {
      let value = guard.value().map_err(FjallStoreError::from)?;
      let event: EventEnvelope =
        serde_json::from_slice(value.as_ref()).map_err(|error| FjallStoreError::Serialization {
          message: error.to_string(),
        })?;
      if event.session_id != session_id {
        return Err(FjallStoreError::StorageCorruptionDetected {
          seq: event.seq,
          reason: "session_id mismatch".to_string(),
        });
      }
      if event.seq != expected_seq {
        return Err(FjallStoreError::StorageCorruptionDetected {
          seq: event.seq,
          reason: format!("expected sequence {expected_seq}"),
        });
      }
      if event.schema_version != "1.0.0" && event.schema_version != "1" {
        return Err(FjallStoreError::StorageCorruptionDetected {
          seq: event.seq,
          reason: format!("unsupported schema_version {}", event.schema_version),
        });
      }
      if !seen_ids.insert(event.event_id.clone()) {
        return Err(FjallStoreError::StorageCorruptionDetected {
          seq: event.seq,
          reason: "duplicate event_id".to_string(),
        });
      }
      let stored_hash =
        event
          .event_hash
          .clone()
          .ok_or_else(|| FjallStoreError::StorageCorruptionDetected {
            seq: event.seq,
            reason: "missing event_hash".to_string(),
          })?;
      if event.prev_event_hash != prev_hash {
        return Err(FjallStoreError::StorageCorruptionDetected {
          seq: event.seq,
          reason: "prev_event_hash does not link to previous event".to_string(),
        });
      }
      let mut probe = event.clone();
      probe.event_hash = None;
      let recomputed = canonical_sha256(&serde_json::to_vec(&probe).map_err(|error| {
        FjallStoreError::Serialization {
          message: error.to_string(),
        }
      })?);
      if recomputed != stored_hash {
        return Err(FjallStoreError::StorageCorruptionDetected {
          seq: event.seq,
          reason: "event_hash does not match payload".to_string(),
        });
      }
      prev_hash = Some(stored_hash);
      expected_seq = expected_seq.saturating_add(1);
      loaded.push(event);
    }
    Ok(loaded)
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

/// Compute the tamper-evident hash chain fields for one event.
///
/// `event_hash` covers the canonical serialization of the envelope with
/// `event_hash` cleared, so any payload mutation changes the digest.
/// `prev_event_hash` links to the previous event's hash in the same session.
///
/// # Errors
///
/// Returns [`FjallStoreError::Serialization`] when the envelope cannot be
/// serialized (infallible for the concrete field types).
pub fn seal_event(
  event: &EventEnvelope,
  prev_hash: Option<String>,
) -> Result<EventEnvelope, FjallStoreError> {
  let mut sealed = event.clone();
  sealed.prev_event_hash = prev_hash;
  sealed.event_hash = None;
  let hash_input = serde_json::to_vec(&sealed).map_err(|error| FjallStoreError::Serialization {
    message: error.to_string(),
  })?;
  sealed.event_hash = Some(canonical_sha256(&hash_input));
  Ok(sealed)
}

/// Stable 32 byte digest of `session_id` + 0x1f + `idempotency_key`.
#[must_use]
pub fn idempotency_key_bytes(session_id: &str, idempotency_key: &str) -> Vec<u8> {
  let mut digest = Sha256::new();
  digest.update(session_id.as_bytes());
  digest.update([0x1f]);
  digest.update(idempotency_key.as_bytes());
  digest.finalize().to_vec()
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
  fn oversized_event_value_is_rejected_at_write_time() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = FjallEventStore::open(dir.path()).expect("open");
    let big = "x".repeat(MAX_EVENT_VALUE_BYTES + 1024);
    let event = EventEnvelope {
      session_id: "cap-test".into(),
      seq: 1,
      event_id: "cap-1".into(),
      event_type: "InterviewStarted".into(),
      payload: serde_json::json!({"blob": big}),
      created_at: "2026-01-01T00:00:00Z".into(),
      idempotency_key: "cap-start".into(),
      schema_version: "1.0.0".into(),
      actor: "System".into(),
      prev_event_hash: None,
      event_hash: None,
    };
    let err = store
      .append_event_sync_all(&event)
      .expect_err("oversized event must be rejected");
    assert!(matches!(
      err,
      FjallStoreError::EventValueTooLarge { seq: 1, .. }
    ));
  }

  #[test]
  fn oversized_lock_value_is_rejected_at_write_time() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = FjallEventStore::open(dir.path()).expect("open");
    // A hostname at the 16 KiB cap pushes the serialized lock past the limit.
    std::env::set_var("HOSTNAME", "h".repeat(MAX_LOCK_VALUE_BYTES));
    let err = store
      .acquire_session_lock("lock-cap", 4242)
      .expect_err("oversized lock must be rejected");
    std::env::remove_var("HOSTNAME");
    assert!(matches!(err, FjallStoreError::LockValueTooLarge { .. }));
  }

  #[test]
  fn corrupt_lock_value_fails_acquire_with_storage_corruption() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = FjallEventStore::open(dir.path()).expect("open");
    // §18A.1: inject a corrupt lock record straight into the locks keyspace so
    // the next acquire hits the deserialization failure path.
    let key = session_key_prefix("corrupt-lock");
    store
      .locks
      .insert(&key, b"not-valid-json".to_vec())
      .expect("inject corrupt lock");
    let err = store
      .acquire_session_lock("corrupt-lock", 4242)
      .expect_err("corrupt lock must fail the mutating command");
    assert!(matches!(
      err,
      FjallStoreError::StorageCorruptionDetected { seq: 0, .. }
    ));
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
    let sealed = seal_event(&event, None)?;
    assert_eq!(store.load_events("base")?, vec![sealed.clone()]);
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
    assert_eq!(reopened.load_events("base")?, vec![sealed]);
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
