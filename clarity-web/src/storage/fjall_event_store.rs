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
  sync::{LazyLock, Mutex},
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
/// §18A.1: hostname is diagnostic; cap it so a pathological `HOSTNAME` env
/// value cannot inflate a lock record past the `16 KiB` keyspace cap.
pub(crate) const MAX_LOCK_HOSTNAME_BYTES: usize = 128;

/// §18A.1 derived-index record cap; one stored value per decision-batch
/// derived update.
const MAX_DERIVED_INDEX_VALUE_BYTES: usize = 64 * 1024;

/// §18A.1 stored-value schema version stamped on session lock records.
const LOCK_SCHEMA_VERSION: &str = "1.0.0";

/// §18A.1 stored-value schema version stamped on derived-index records.
const DERIVED_INDEX_SCHEMA_VERSION: &str = "1.0.0";

/// §18A.1 `gate_results` keyspace cap and stored-value schema version.
const MAX_GATE_RESULT_VALUE_BYTES: usize = 256 * 1024;
const GATE_RESULT_SCHEMA_VERSION: &str = "1.0.0";

/// §18A.1 `projection_status` keyspace cap and stored-value schema version.
const MAX_PROJECTION_STATUS_VALUE_BYTES: usize = 64 * 1024;
const PROJECTION_STATUS_SCHEMA_VERSION: &str = "1.0.0";

/// §18A.1 `bd_mappings` keyspace cap and stored-value schema version.
const MAX_BD_MAPPING_VALUE_BYTES: usize = 64 * 1024;
const BD_MAPPING_SCHEMA_VERSION: &str = "1.0.0";

/// §18A.1 `artifacts` keyspace cap and stored-value schema version.
const MAX_ARTIFACT_VALUE_BYTES: usize = 4 * 1024 * 1024;
const ARTIFACT_SCHEMA_VERSION: &str = "1.0.0";

/// §18A.1 artifacts keyspace `artifact_kind_u8` codes, ordered per
/// `schemas/events.cue` `#ArtifactPayload.artifact_kind`.
pub const ARTIFACT_KIND_KIRK16: u8 = 0;
pub const ARTIFACT_KIND_CUE_SPEC: u8 = 1;
pub const ARTIFACT_KIND_ENHANCED_BEADS: u8 = 2;
pub const ARTIFACT_KIND_REVIEWER_OUTPUT: u8 = 3;

/// §18A.1: map a committed artifact-bearing event type to its canonical
/// artifacts-keyspace `artifact_kind_u8`. Unmapped event types carry no
/// artifact record.
#[must_use]
pub fn artifact_kind_for_event(event_type: &str) -> Option<u8> {
  match event_type {
    "KirkCompiled" => Some(ARTIFACT_KIND_KIRK16),
    "CueSpecCompiled" | "CueSpecValidated" | "SpecCompiled" => Some(ARTIFACT_KIND_CUE_SPEC),
    "EnhancedBeadsGenerated" | "EnhancedBeadsValidated" | "BeadsGenerated" => {
      Some(ARTIFACT_KIND_ENHANCED_BEADS)
    }
    "ReviewerPassed" | "ReviewerFailed" => Some(ARTIFACT_KIND_REVIEWER_OUTPUT),
    _ => None,
  }
}

const MAX_SNAPSHOT_VALUE_BYTES: usize = 8 * 1024 * 1024;
const SNAPSHOT_SCHEMA_VERSION: &str = "1.0.0";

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

  #[error(
    "gate result value is {size_bytes} bytes, exceeding the 256 KiB gate_results keyspace cap"
  )]
  GateResultValueTooLarge { size_bytes: usize },

  #[error("projection status value is {size_bytes} bytes, exceeding the 64 KiB projection_status keyspace cap")]
  ProjectionStatusValueTooLarge { size_bytes: usize },

  #[error("bd mapping value is {size_bytes} bytes, exceeding the 64 KiB bd_mappings keyspace cap")]
  BdMappingValueTooLarge { size_bytes: usize },

  #[error("artifact value is {size_bytes} bytes, exceeding the 4 MiB artifacts keyspace cap")]
  ArtifactValueTooLarge { size_bytes: usize },

  #[error("snapshot value is {size_bytes} bytes, exceeding the 8 MiB snapshots keyspace cap")]
  SnapshotValueTooLarge { size_bytes: usize },

  #[error("session {session_id} snapshot at sequence {source_seq} has prefix hash {actual}, expected {expected}")]
  SnapshotHashMismatch {
    session_id: String,
    source_seq: u64,
    expected: String,
    actual: String,
  },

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

  /// §21: a non-owner presented an `owner_token` that does not match the stored
  /// lock record. The token is the sole owner authority; `owner_pid` and
  /// `hostname` are diagnostic and never grant release/refresh rights.
  #[error("session lock {session_id} is owned by another writer (attempted owner token {attempted_owner_token})")]
  SessionLockOwnerMismatch {
    session_id: String,
    attempted_owner_token: String,
  },

  /// §8A.3: the lock expired during a command before commit. The command fails
  /// with this error and appends no mutation events; the caller must re-acquire.
  #[error("session lock for {session_id} expired during the command (owner {owner_token}, expired at {expired_at})")]
  SessionLockExpiredDuringCommand {
    session_id: String,
    owner_token: String,
    expired_at: String,
  },

  /// §21: the lock refresh could not be applied (no lock held, or the record
  /// moved out from under the mutation).
  #[error("session lock refresh failed for {session_id} (owner {owner_token}): {reason}")]
  SessionLockRefreshFailed {
    session_id: String,
    owner_token: String,
    reason: String,
  },

  /// §21: compare-and-set conflict — the stored lock record changed between the
  /// read and the commit (epoch mismatch), so the mutation is rejected instead
  /// of silently overwriting the concurrent writer's update.
  #[error(
    "session lock {session_id} CAS conflict: expected epoch {expected_epoch}, found {actual_epoch}"
  )]
  SessionLockCasConflict {
    session_id: String,
    expected_epoch: u64,
    actual_epoch: u64,
  },

  /// §18A.1: a stored envelope payload violates `schemas/events.cue`.
  #[error("event payload at sequence {seq} violates schemas/events.cue: {reason}")]
  EventPayloadSchemaInvalid { seq: u64, reason: String },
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

impl From<FjallStoreError> for crate::domain::error::ClarityError {
  /// §21/§6A.2: map the lock-concurrency storage errors onto the domain error
  /// taxonomy so the CLI exit envelope and the event log agree on one identity.
  /// Lock/concurrency failures map to exit 6; corruption and other storage
  /// failures map to exit 7 (`StorageCorruptionDetected` / internal).
  fn from(error: FjallStoreError) -> Self {
    match error {
      FjallStoreError::SessionLockOwnerMismatch {
        session_id,
        attempted_owner_token,
      } => Self::SessionLockOwnerMismatch {
        session_id,
        attempted_owner_token,
      },
      FjallStoreError::SessionLockExpiredDuringCommand {
        session_id,
        owner_token,
        expired_at,
      } => Self::SessionLockExpiredDuringCommand {
        session_id,
        owner_token,
        expired_at,
      },
      other => Self::Internal(other.to_string()),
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
///
/// §21 (`MASTER_DOC.md`): `owner_token` is the SOLE owner authority — a
/// non-owner release/refresh fails with `SessionLockOwnerMismatch` regardless
/// of `owner_pid` or `hostname`, which are diagnostic hints only. `epoch` is
/// the compare-and-set version: every mutation increments it, and a commit
/// whose stored record no longer carries the epoch the mutation was built on
/// fails with `SessionLockCasConflict` instead of silently losing an update.
///
/// `session_id`, `owner_token`, `epoch` and `refreshed_at` are `serde(default)`
/// so lock records written before §21 (which carried only the hash/pid/hostname
/// and timestamps) still decode; a record decoded without them simply has an
/// empty token and epoch 0 until the next mutation rewrites it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionLock {
  /// §21: the session this lock guards (diagnostic; the keyspace key is the
  /// authoritative binding).
  #[serde(default)]
  pub session_id: String,
  /// §21: the owner authority token (UUID, string form). Only a caller
  /// presenting this exact token may refresh or release the lock.
  #[serde(default)]
  pub owner_token: String,
  /// §21 compare-and-set epoch: incremented by every lock mutation so a commit
  /// built on a stale read is rejected instead of overwriting a concurrent one.
  #[serde(default)]
  pub epoch: u64,
  pub owner_token_hash: String,
  pub owner_pid: u32,
  pub hostname: String,
  pub acquired_at: String,
  /// §19A.3: refresh timestamp, set by the refresh mutation; `None` until the
  /// lock is first refreshed.
  #[serde(default)]
  pub refreshed_at: Option<String>,
  pub expires_at: String,
  /// §18A.1 stored-value schema version, stamped at construction.
  #[serde(default)]
  pub schema_version: String,
}

/// Wire-format wrapper written to the `events` keyspace: the canonical
/// envelope plus the §18A.1 `schema_hash` stamp. `EventEnvelope` itself stays
/// hash-chain neutral so `seal_event` digests keep covering envelope bytes
/// only; every read path strips the wrapper again.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct StoredEvent {
  #[serde(flatten)]
  event: EventEnvelope,
  /// Digest of `schemas/events.cue` at write time. `#[serde(default)]` keeps
  /// raw repair/tamper-test bytes (written without the stamp) decodable, so
  /// the hash-chain verifier reports corruption instead of a decode error.
  #[serde(default)]
  schema_hash: String,
}

/// One derived-index update applied inside the decision batch that produced it.
///
/// Applied per `MASTER_DOC` §8A.0 field 6, §18A.2. Mirrors
/// `clarity_web::reducer::DerivedIndexUpdate` without coupling the storage
/// layer to the reducer module.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DerivedIndexEntry {
  /// Derived index name (for example `session_state` or `answer_count`).
  pub index: String,
  /// Index key within the named index.
  pub key: String,
  /// Stored value; persisted under the §18A.1 stored-value record rules.
  pub value: String,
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
  derived_index: fjall::Keyspace,
}

/// §18A.1/§21: decode a stored lock record. A corrupt value — bad JSON or a
/// corrupt `expires_at` that is not a valid RFC 3339 timestamp — fails the
/// mutating command closed with [`FjallStoreError::StorageCorruptionDetected`]
/// instead of being treated as expired or absent. Lock records carry no event
/// sequence, so `seq` is 0.
fn decode_lock(value: &[u8]) -> Result<SessionLock, FjallStoreError> {
  let lock: SessionLock =
    serde_json::from_slice(value).map_err(|error| FjallStoreError::StorageCorruptionDetected {
      seq: 0,
      reason: format!("session lock value is corrupt: {error}"),
    })?;
  // §21: a lock whose `expires_at` is not a valid RFC 3339 timestamp is
  // corruption, not an expired lock; fail the mutating command closed.
  if chrono::DateTime::parse_from_rfc3339(&lock.expires_at).is_err() {
    return Err(FjallStoreError::StorageCorruptionDetected {
      seq: 0,
      reason: format!("session lock expires_at is corrupt: {:?}", lock.expires_at),
    });
  }
  Ok(lock)
}

/// §21: whether the stored lock has expired at `now`. Callers must have decoded
/// the record first ([`decode_lock`] guarantees `expires_at` parses), so the
/// re-parse here always succeeds; an unparseable value would be corruption
/// caught at decode time, never silently treated as expired.
fn lock_expired(lock: &SessionLock, now: chrono::DateTime<Utc>) -> bool {
  chrono::DateTime::parse_from_rfc3339(&lock.expires_at)
    .is_ok_and(|instant| instant.timestamp() < now.timestamp())
}

/// §21: compute the new lock record for an acquire, given the stored record (if
/// any) and `now`. A live lock held by another owner token is rejected with
/// [`FjallStoreError::SessionLockConflict`]; an expired or absent lock is
/// stolen/created with a fresh `owner_token` and a bumped CAS `epoch`. Shared
/// by [`FjallEventStore::acquire_session_lock`] and the atomic decision batch so
/// both enforce identical authority.
fn compute_acquire(
  session_id: &str,
  owner_pid: u32,
  stored: Option<&SessionLock>,
  now: chrono::DateTime<Utc>,
  ttl: chrono::Duration,
) -> Result<SessionLock, FjallStoreError> {
  let mut lock = match stored {
    Some(existing) => {
      if !lock_expired(existing, now) {
        // §21: authority is `owner_token`; any live lock held by another token
        // rejects the acquire regardless of pid or hostname.
        return Err(FjallStoreError::SessionLockConflict {
          owner_pid: existing.owner_pid,
          owner_token_hash: existing.owner_token_hash.clone(),
        });
      }
      // §21 stale-lock steal: the old lock is expired; the CAS epoch bump below
      // is re-checked against the stored record at commit time.
      existing.clone()
    }
    None => SessionLock {
      session_id: String::new(),
      owner_token: String::new(),
      epoch: 0,
      owner_token_hash: String::new(),
      owner_pid,
      hostname: String::new(),
      acquired_at: String::new(),
      refreshed_at: None,
      expires_at: String::new(),
      schema_version: LOCK_SCHEMA_VERSION.to_string(),
    },
  };
  let token = Uuid::new_v4();
  lock.session_id = session_id.to_string();
  lock.owner_token = token.to_string();
  // §21 CAS epoch: every mutation of the lock record bumps the version so a
  // commit built on a stale read is rejected instead of overwriting.
  lock.epoch = lock.epoch.saturating_add(1);
  lock.owner_token_hash = canonical_sha256(token.as_bytes());
  lock.owner_pid = owner_pid;
  // §18A.1: hostname is diagnostic only and must never inflate the lock record
  // past the 16 KiB keyspace cap; truncate a pathologically long HOSTNAME.
  let hostname = std::env::var("HOSTNAME").unwrap_or_else(|_| "unknown".to_string());
  lock.hostname = if hostname.len() > MAX_LOCK_HOSTNAME_BYTES {
    hostname.chars().take(MAX_LOCK_HOSTNAME_BYTES).collect()
  } else {
    hostname
  };
  lock.acquired_at = now.to_rfc3339();
  lock.refreshed_at = None;
  lock.expires_at = (now + ttl).to_rfc3339();
  lock.schema_version = LOCK_SCHEMA_VERSION.to_string();
  Ok(lock)
}

/// §21 release-on-error guard.
///
/// Holds an acquired session lock and releases it when the guard drops — on
/// every return path, including `?` error propagation and panics. A command
/// that fails mid-flight must not leave the lock held (§8A.2 abort row commits
/// `SessionLockReleased`; this is the error-path equivalent). Release errors
/// are ignored: the guard is best-effort cleanup.
pub struct SessionLockGuard<'a> {
  store: &'a FjallEventStore,
  session_id: String,
  lock: Option<SessionLock>,
}

impl<'a> SessionLockGuard<'a> {
  /// Build a guard that releases `lock` (owned by `session_id`) on drop.
  pub fn new(store: &'a FjallEventStore, lock: SessionLock) -> Self {
    Self {
      store,
      session_id: lock.session_id.clone(),
      lock: Some(lock),
    }
  }

  /// Take the lock out of the guard, disabling the drop-time release (used when
  /// the caller commits the release itself in the same batch as events).
  pub const fn disable(&mut self) -> Option<SessionLock> {
    self.lock.take()
  }
}

impl Drop for SessionLockGuard<'_> {
  fn drop(&mut self) {
    if let Some(lock) = self.lock.take() {
      let _ = self.store.release_session_lock(&self.session_id, &lock);
    }
  }
}

/// §21 lock mutation.
///
/// Committed atomically with decision events inside one Fjall batch
/// (`MASTER_DOC` §21: "Mutating commands must acquire or refresh the domain
/// lock in the same Fjall write batch that appends events"). Every variant is
/// validated against the stored lock record and CAS-guarded: the commit is
/// rejected when the stored record moved between the read and the commit, so
/// a concurrent writer's update is never silently lost.
#[derive(Debug, Clone)]
pub enum LockMutation {
  /// Acquire a fresh lock, or steal an expired one. The stored record is read
  /// by the batch itself; a live lock held by another token is rejected with
  /// [`FjallStoreError::SessionLockConflict`].
  Acquire {
    owner_pid: u32,
    ttl: chrono::Duration,
  },
  /// Extend the expiry of the lock held by `owner_token`. Owner-token
  /// authority; the stored record must still carry `expected_epoch` (CAS
  /// lost-update prevention) and must not be expired
  /// ([`FjallStoreError::SessionLockExpiredDuringCommand`]).
  Refresh {
    owner_token: Uuid,
    expected_epoch: u64,
    ttl: chrono::Duration,
  },
  /// Remove the lock held by `owner_token` (owner-token authority). Idempotent
  /// when no lock is held.
  Release { owner_token: Uuid },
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
    let db = fjall::Database::builder(path_ref)
      .open()
      .map_err(|error| match error {
        fjall::Error::Locked => FjallStoreError::DatabaseAlreadyOpen {
          path: path_ref.display().to_string(),
          pid_hint: None,
        },
        other => FjallStoreError::from(other),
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
      derived_index: open_keyspace(&db, "derived_index")?,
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
    self.append_with_sync(events, &[], None, |db| {
      db.persist(fjall::PersistMode::SyncAll)
    })
  }

  /// Commit a lock mutation (acquire / refresh / release) together with its
  /// decision events and derived-index updates in ONE Fjall batch (§21):
  /// "Mutating commands must acquire or refresh the domain lock in the same
  /// Fjall write batch that appends events". The lock record is validated
  /// against the stored record BEFORE the event head is read and the CAS is
  /// re-checked immediately before commit, so lock events, derived state and
  /// the lock record commit atomically and a concurrent update is rejected
  /// instead of silently lost.
  ///
  /// # Errors
  ///
  /// Propagates every [`FjallEventStore::append_decision_batch_sync_all`]
  /// rejection, plus the §21 lock authority errors
  /// ([`FjallStoreError::SessionLockConflict`],
  /// [`FjallStoreError::SessionLockOwnerMismatch`],
  /// [`FjallStoreError::SessionLockCasConflict`],
  /// [`FjallStoreError::SessionLockExpiredDuringCommand`],
  /// [`FjallStoreError::SessionLockRefreshFailed`]) and a corrupt lock record
  /// ([`FjallStoreError::StorageCorruptionDetected`]).
  pub fn append_lock_decision_batch_sync_all(
    &self,
    lock_plan: &LockMutation,
    events: &[EventEnvelope],
    derived: &[DerivedIndexEntry],
  ) -> Result<(), FjallStoreError> {
    self.append_with_sync(events, derived, Some(lock_plan), |db| {
      db.persist(fjall::PersistMode::SyncAll)
    })
  }

  /// Commit decision events plus their derived-index updates in ONE Fjall
  /// batch (`MASTER_DOC` §18A.2, §8A.0 field 6). Events are sealed and appended
  /// exactly as [`FjallEventStore::append_batch_sync_all`]; every
  /// [`DerivedIndexEntry`] is applied to the `derived_index` keyspace inside
  /// the same batch and persisted with `SyncAll`. Derived entries are keyed
  /// by session, the batch's terminal sequence number, index and key, and
  /// their stored values carry the §18A.1 record fields (`schema_version`,
  /// `updated_at`, `source_seq`, `payload_hash`).
  ///
  /// # Errors
  ///
  /// Propagates every [`FjallEventStore::append_batch_sync_all`] rejection,
  /// plus a `derived_index` value-size violation. Requires at least one
  /// event: the batch's terminal sequence seeds every derived record.
  pub fn append_decision_batch_sync_all(
    &self,
    events: &[EventEnvelope],
    derived: &[DerivedIndexEntry],
  ) -> Result<(), FjallStoreError> {
    self.append_with_sync(events, derived, None, |db| {
      db.persist(fjall::PersistMode::SyncAll)
    })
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
    let cap = value_size_cap("events");
    if value.len() > cap {
      return Err(FjallStoreError::StorageCorruptionDetected {
        seq,
        reason: format!(
          "raw event value is {} bytes, over the {cap}-byte §18A.1 cap",
          value.len()
        ),
      });
    }
    self
      .events
      .insert(event_key(session_id, seq), value)
      .map_err(FjallStoreError::from)
  }

  #[allow(clippy::too_many_lines)]
  fn append_with_sync(
    &self,
    events: &[EventEnvelope],
    derived: &[DerivedIndexEntry],
    lock_plan: Option<&LockMutation>,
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
    // §21: acquire or refresh the domain lock in the SAME batch as the events,
    // validated BEFORE the event head is read (acquire-before-head-read). The
    // mutation is checked against the stored lock record here; the CAS is
    // re-checked again immediately before commit so a concurrent update is
    // rejected instead of silently lost.
    let lock_plan = match lock_plan {
      Some(mutation) => {
        let session_id = event.session_id.clone();
        let now = Utc::now();
        let stored = self
          .locks
          .get(session_key_prefix(&session_id))
          .map_err(FjallStoreError::from)?
          .map(|value| decode_lock(value.as_ref()))
          .transpose()?;
        let new_lock = Self::apply_lock_mutation(&session_id, mutation, stored.as_ref(), now)?;
        Some((session_id, mutation, new_lock))
      }
      None => None,
    };
    // Read the head event once: it seeds both the sequence check and the hash
    // chain (the first appended event links to the existing head's hash).
    let head_guard = self
      .events
      .prefix(session_key_prefix(&event.session_id))
      .next_back();
    let head_kv = head_guard.map(fjall::Guard::into_inner).transpose()?;
    let head_hash = match head_kv.as_ref() {
      Some((_key, value)) => {
        let head_event: StoredEvent = serde_json::from_slice(value.as_ref()).map_err(|error| {
          FjallStoreError::Serialization {
            message: error.to_string(),
          }
        })?;
        head_event.event.event_hash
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
      // §18A.1/§17A.5: payloads are validated against `schemas/events.cue`
      // (closed event union + kind constraints) before anything is committed.
      validate_event_payload(&item.event_type, &item.payload).map_err(|reason| {
        FjallStoreError::EventPayloadSchemaInvalid {
          seq: item.seq,
          reason,
        }
      })?;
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
      let stored_event = StoredEvent {
        event: sealed.clone(),
        schema_hash: events_schema_hash(),
      };
      let value =
        serde_json::to_vec(&stored_event).map_err(|error| FjallStoreError::Serialization {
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
    // §18A.2: derived-index updates join the same Fjall batch as the events
    // they were derived from, keyed by the batch's terminal sequence.
    let source_seq = events.last().ok_or(FjallStoreError::InvalidBatch)?.seq;
    for entry in derived {
      let record = derived_index_record(entry, source_seq);
      let value = serde_json::to_vec(&record).map_err(|error| FjallStoreError::Serialization {
        message: error.to_string(),
      })?;
      let cap = value_size_cap("derived_index");
      if value.len() > cap {
        return Err(FjallStoreError::StorageCorruptionDetected {
          seq: source_seq,
          reason: format!(
            "derived index value is {} bytes, over the {cap}-byte §18A.1 cap",
            value.len()
          ),
        });
      }
      batch.insert(
        &self.derived_index,
        derived_index_key(&event.session_id, source_seq, entry),
        value,
      );
    }
    // §21: commit the lock record in the SAME batch as the events and derived
    // state. The CAS is re-checked against the stored record immediately before
    // commit so a concurrent update is rejected instead of silently lost.
    if let Some((session_id, mutation, new_lock)) = &lock_plan {
      let stored = self
        .locks
        .get(session_key_prefix(session_id))
        .map_err(FjallStoreError::from)?
        .map(|value| decode_lock(value.as_ref()))
        .transpose()?;
      match mutation {
        LockMutation::Refresh {
          owner_token,
          expected_epoch,
          ..
        } => match &stored {
          Some(s) if s.owner_token == owner_token.to_string() && s.epoch == *expected_epoch => {}
          Some(s) => {
            return Err(FjallStoreError::SessionLockCasConflict {
              session_id: session_id.clone(),
              expected_epoch: *expected_epoch,
              actual_epoch: s.epoch,
            });
          }
          None => {
            return Err(FjallStoreError::SessionLockRefreshFailed {
              session_id: session_id.clone(),
              owner_token: owner_token.to_string(),
              reason: "no lock is held".to_string(),
            });
          }
        },
        LockMutation::Release { owner_token } => {
          if let Some(s) = &stored {
            if s.owner_token != owner_token.to_string() {
              return Err(FjallStoreError::SessionLockOwnerMismatch {
                session_id: session_id.clone(),
                attempted_owner_token: owner_token.to_string(),
              });
            }
          }
        }
        LockMutation::Acquire { .. } => {}
      }
      match new_lock {
        Some(lock) => {
          let value = serde_json::to_vec(lock).map_err(|error| FjallStoreError::Serialization {
            message: error.to_string(),
          })?;
          // §18A.1 locks keyspace cap: reject an oversized lock record.
          if value.len() > MAX_LOCK_VALUE_BYTES {
            return Err(FjallStoreError::LockValueTooLarge {
              size_bytes: value.len(),
            });
          }
          batch.insert(&self.locks, session_key_prefix(session_id), value);
        }
        None => {
          batch.remove(&self.locks, session_key_prefix(session_id));
        }
      }
    }
    let attempted = source_seq;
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

  /// Acquire the single-writer session lock with a 15 minute TTL (§21).
  ///
  /// §21 authority: `owner_token` (a fresh UUID) is the sole owner authority;
  /// `owner_pid` and `hostname` are diagnostic only. A live lock held under a
  /// different token rejects the acquire with [`FjallStoreError::SessionLockConflict`];
  /// an expired lock is stolen with a compare-and-set epoch bump.
  ///
  /// # Errors
  ///
  /// Returns [`FjallStoreError::SessionLockConflict`] when a live lock held by
  /// another owner token exists, [`FjallStoreError::StorageCorruptionDetected`]
  /// when the stored record is corrupt (including a corrupt `expires_at`), or a
  /// storage error when the lock cannot be read or written.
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
    // §18A.1/§21: decode through `decode_lock` so a corrupt record (bad JSON or
    // a corrupt `expires_at`) fails the mutating command closed with
    // StorageCorruptionDetected instead of being treated as expired or absent.
    let stored = self
      .locks
      .get(&key)
      .map_err(FjallStoreError::from)?
      .map(|value| decode_lock(value.as_ref()))
      .transpose()?;
    let lock = compute_acquire(
      session_id,
      owner_pid,
      stored.as_ref(),
      now,
      chrono::Duration::minutes(15),
    )?;
    self.commit_lock_record(&key, &lock)?;
    drop(writable);
    Ok(lock)
  }

  /// Read and decode the stored lock record for one session (§21).
  ///
  /// # Errors
  ///
  /// Returns [`FjallStoreError::StorageCorruptionDetected`] when the stored
  /// record is corrupt (bad JSON or a corrupt `expires_at`), or a storage error
  /// when the record cannot be read. `Ok(None)` when no lock is held.
  pub fn read_session_lock(
    &self,
    session_id: &str,
  ) -> Result<Option<SessionLock>, FjallStoreError> {
    let key = session_key_prefix(session_id);
    let _writable = self
      .writer
      .lock()
      .map_err(|_| FjallStoreError::WriterUnavailable)?;
    self
      .locks
      .get(&key)
      .map_err(FjallStoreError::from)?
      .map(|value| decode_lock(value.as_ref()))
      .transpose()
  }

  /// Refresh the session lock held by the caller's snapshot (§21).
  ///
  /// §21 owner authority: the stored record must still carry `expected`'s exact
  /// `owner_token`; a mismatch fails with
  /// [`FjallStoreError::SessionLockOwnerMismatch`]. The compare-and-set epoch
  /// must still match (`SessionLockCasConflict`), and the lock must not have
  /// expired during the command (`SessionLockExpiredDuringCommand`, §8A.3). On
  /// success the epoch is bumped and the expiry extended by `ttl`.
  ///
  /// # Errors
  ///
  /// [`FjallStoreError::SessionLockRefreshFailed`] when no lock is held,
  /// `SessionLockOwnerMismatch` on a token mismatch, `SessionLockCasConflict`
  /// on an epoch mismatch, `SessionLockExpiredDuringCommand` when the lock
  /// expired, or a storage error on read/write failure.
  pub fn refresh_session_lock(
    &self,
    session_id: &str,
    expected: &SessionLock,
    ttl: chrono::Duration,
  ) -> Result<SessionLock, FjallStoreError> {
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
      .map(|value| decode_lock(value.as_ref()))
      .transpose()?;
    let mut lock = Self::validate_lock_refresh(
      session_id,
      &expected.owner_token,
      expected.epoch,
      stored.as_ref(),
      now,
    )?;
    lock.expires_at = (now + ttl).to_rfc3339();
    lock.refreshed_at = Some(now.to_rfc3339());
    lock.schema_version = LOCK_SCHEMA_VERSION.to_string();
    self.commit_lock_record(&key, &lock)?;
    drop(writable);
    Ok(lock)
  }

  /// §21: validate a refresh mutation against the stored record and return the
  /// mutated lock (epoch bumped, ready to be written). Shared by the standalone
  /// refresh and the atomic decision batch so both enforce identical authority.
  fn validate_lock_refresh(
    session_id: &str,
    owner_token: &str,
    expected_epoch: u64,
    stored: Option<&SessionLock>,
    now: chrono::DateTime<Utc>,
  ) -> Result<SessionLock, FjallStoreError> {
    let Some(existing) = stored else {
      return Err(FjallStoreError::SessionLockRefreshFailed {
        session_id: session_id.to_string(),
        owner_token: owner_token.to_string(),
        reason: "no lock is held".to_string(),
      });
    };
    // §21 owner authority: the token is the sole authority.
    if existing.owner_token != owner_token {
      return Err(FjallStoreError::SessionLockOwnerMismatch {
        session_id: session_id.to_string(),
        attempted_owner_token: owner_token.to_string(),
      });
    }
    // §21 CAS: the stored epoch must still match the snapshot the mutation was
    // built on; a concurrent writer bumped it, so this commit is rejected.
    if existing.epoch != expected_epoch {
      return Err(FjallStoreError::SessionLockCasConflict {
        session_id: session_id.to_string(),
        expected_epoch,
        actual_epoch: existing.epoch,
      });
    }
    // §8A.3: the lock expired during the command; fail closed, mutate nothing.
    if lock_expired(existing, now) {
      return Err(FjallStoreError::SessionLockExpiredDuringCommand {
        session_id: session_id.to_string(),
        owner_token: owner_token.to_string(),
        expired_at: existing.expires_at.clone(),
      });
    }
    let mut lock = existing.clone();
    lock.epoch = existing.epoch.saturating_add(1);
    Ok(lock)
  }

  /// §21: apply a lock mutation against the stored record and return the new
  /// lock record to commit, or `None` for a release (delete). Shared by the
  /// atomic decision batch so the batch enforces identical owner-token authority
  /// and CAS semantics as the standalone lock methods.
  fn apply_lock_mutation(
    session_id: &str,
    mutation: &LockMutation,
    stored: Option<&SessionLock>,
    now: chrono::DateTime<Utc>,
  ) -> Result<Option<SessionLock>, FjallStoreError> {
    match mutation {
      LockMutation::Acquire { owner_pid, ttl } => Ok(Some(compute_acquire(
        session_id, *owner_pid, stored, now, *ttl,
      )?)),
      LockMutation::Refresh {
        owner_token,
        expected_epoch,
        ttl,
      } => {
        let token = owner_token.to_string();
        let mut lock =
          Self::validate_lock_refresh(session_id, &token, *expected_epoch, stored, now)?;
        lock.expires_at = (now + *ttl).to_rfc3339();
        lock.refreshed_at = Some(now.to_rfc3339());
        lock.schema_version = LOCK_SCHEMA_VERSION.to_string();
        Ok(Some(lock))
      }
      LockMutation::Release { owner_token } => {
        // §21 owner authority: only the token holder may release. Idempotent
        // when no lock is held.
        if let Some(existing) = stored {
          if existing.owner_token != owner_token.to_string() {
            return Err(FjallStoreError::SessionLockOwnerMismatch {
              session_id: session_id.to_string(),
              attempted_owner_token: owner_token.to_string(),
            });
          }
        }
        Ok(None)
      }
    }
  }

  /// Release the session lock held by the caller's snapshot (§21).
  ///
  /// §21 owner authority: the stored record must carry `expected`'s exact
  /// `owner_token`; a mismatch fails with
  /// [`FjallStoreError::SessionLockOwnerMismatch`]. Idempotent when no lock is
  /// held (`Ok(())`).
  ///
  /// # Errors
  ///
  /// [`FjallStoreError::SessionLockOwnerMismatch`] on a token mismatch, or a
  /// storage error when the lock cannot be removed.
  pub fn release_session_lock(
    &self,
    session_id: &str,
    expected: &SessionLock,
  ) -> Result<(), FjallStoreError> {
    let key = session_key_prefix(session_id);
    let _writable = self
      .writer
      .lock()
      .map_err(|_| FjallStoreError::WriterUnavailable)?;
    // §21 owner authority: only the token holder may release. Idempotent when
    // no lock is held.
    if let Some(existing) = self
      .locks
      .get(&key)
      .map_err(FjallStoreError::from)?
      .map(|value| decode_lock(value.as_ref()))
      .transpose()?
    {
      if existing.owner_token != expected.owner_token {
        return Err(FjallStoreError::SessionLockOwnerMismatch {
          session_id: session_id.to_string(),
          attempted_owner_token: expected.owner_token.clone(),
        });
      }
    }
    self.locks.remove(&key).map_err(FjallStoreError::from)?;
    // §18A.3: persist the removal so a crash cannot resurrect the lock.
    self
      .db
      .persist(fjall::PersistMode::SyncAll)
      .map_err(FjallStoreError::from)?;
    Ok(())
  }

  /// §21 end-of-command cleanup release: remove the session lock regardless of
  /// owner token. Used by command shells that acquired the lock via
  /// [`FjallEventStore::acquire_session_lock`] in `reducer_gate` and release it
  /// unconditionally once the command completes (single-writer lifecycle).
  ///
  /// # Errors
  ///
  /// A storage error when the lock cannot be removed.
  pub fn release_session_lock_force(&self, session_id: &str) -> Result<(), FjallStoreError> {
    let key = session_key_prefix(session_id);
    let _writable = self
      .writer
      .lock()
      .map_err(|_| FjallStoreError::WriterUnavailable)?;
    self.locks.remove(&key).map_err(FjallStoreError::from)?;
    self
      .db
      .persist(fjall::PersistMode::SyncAll)
      .map_err(FjallStoreError::from)?;
    Ok(())
  }

  /// §18A.1/§21: serialize a lock record, enforce the 16 `KiB` locks keyspace
  /// cap, write it to the `locks` keyspace, and persist with `SyncAll`. The
  /// caller must hold the writer mutex.
  fn commit_lock_record(&self, key: &[u8], lock: &SessionLock) -> Result<(), FjallStoreError> {
    let value = serde_json::to_vec(lock).map_err(|error| FjallStoreError::Serialization {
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
      .insert(key, value)
      .map_err(FjallStoreError::from)?;
    // §18A.3: lock mutation is a SyncAll durability category. Persist the lock
    // so a crash cannot leave it held with no durable record.
    self
      .db
      .persist(fjall::PersistMode::SyncAll)
      .map_err(FjallStoreError::from)?;
    Ok(())
  }

  /// §18A.1: persist the latest outcome for one gate under the `gate_results`
  /// keyspace, keyed by `[session_id_hash_16 | gate_id_u16]`.
  ///
  /// # Errors
  ///
  /// Returns [`FjallStoreError::InvalidBatch`] when `gate_id` is not a canonical
  /// gate, [`FjallStoreError::GateResultValueTooLarge`] when the record exceeds
  /// the 256 `KiB` cap, or a storage error on serialization/write failure.
  #[allow(clippy::too_many_arguments)] // §18A.1 gate outcome carries session, gate, pass flag, evidence, and source seq together.
  pub fn write_gate_result(
    &self,
    session_id: &str,
    gate_id: &str,
    passed: bool,
    evidence_event_ids: &[String],
    source_seq: u64,
  ) -> Result<(), FjallStoreError> {
    let gate_idx = gate_id_to_u16(gate_id).ok_or(FjallStoreError::InvalidBatch)?;
    let stored = StoredGateResult {
      gate_id: gate_id.to_string(),
      passed,
      evidence_event_ids: evidence_event_ids.to_vec(),
      source_seq,
      schema_version: GATE_RESULT_SCHEMA_VERSION.to_string(),
      updated_at: Utc::now().to_rfc3339(),
    };
    let value = serde_json::to_vec(&stored).map_err(|error| FjallStoreError::Serialization {
      message: error.to_string(),
    })?;
    if value.len() > MAX_GATE_RESULT_VALUE_BYTES {
      return Err(FjallStoreError::GateResultValueTooLarge {
        size_bytes: value.len(),
      });
    }
    let key = gate_result_key(session_id, gate_idx);
    let _writable = self
      .writer
      .lock()
      .map_err(|_| FjallStoreError::WriterUnavailable)?;
    self
      .gate_results
      .insert(&key, value)
      .map_err(FjallStoreError::from)?;
    self
      .db
      .persist(fjall::PersistMode::SyncAll)
      .map_err(FjallStoreError::from)?;
    Ok(())
  }

  /// §18A.1: read the latest gate outcome for one gate. A corrupt record fails
  /// with [`FjallStoreError::StorageCorruptionDetected`] so callers recompute
  /// from events instead of trusting the cache.
  ///
  /// # Errors
  ///
  /// Returns [`FjallStoreError::StorageCorruptionDetected`] on deserialization
  /// failure or a storage error on read failure.
  pub fn read_gate_result(
    &self,
    session_id: &str,
    gate_idx: u16,
  ) -> Result<Option<StoredGateResult>, FjallStoreError> {
    let key = gate_result_key(session_id, gate_idx);
    self
      .gate_results
      .get(&key)
      .map_err(FjallStoreError::from)?
      .map(|value| -> Result<StoredGateResult, FjallStoreError> {
        serde_json::from_slice(value.as_ref()).map_err(|error| {
          FjallStoreError::StorageCorruptionDetected {
            seq: 0,
            reason: format!("gate_results value is corrupt: {error}"),
          }
        })
      })
      .transpose()
  }

  /// §18A.1: persist the latest projection status under the `projection_status`
  /// keyspace, keyed by `[session_id_hash_16]`.
  ///
  /// # Errors
  ///
  /// Returns [`FjallStoreError::ProjectionStatusValueTooLarge`] when the record
  /// exceeds the 64 `KiB` cap, or a storage error on serialization/write failure.
  pub fn write_projection_status(
    &self,
    session_id: &str,
    status: &str,
    last_seq: Option<u64>,
    written_at: Option<String>,
  ) -> Result<(), FjallStoreError> {
    let stored = ProjectionStatus {
      status: status.to_string(),
      last_seq,
      written_at,
      schema_version: PROJECTION_STATUS_SCHEMA_VERSION.to_string(),
      updated_at: Utc::now().to_rfc3339(),
    };
    let value = serde_json::to_vec(&stored).map_err(|error| FjallStoreError::Serialization {
      message: error.to_string(),
    })?;
    if value.len() > MAX_PROJECTION_STATUS_VALUE_BYTES {
      return Err(FjallStoreError::ProjectionStatusValueTooLarge {
        size_bytes: value.len(),
      });
    }
    let key = session_key_prefix(session_id);
    let _writable = self
      .writer
      .lock()
      .map_err(|_| FjallStoreError::WriterUnavailable)?;
    self
      .projection_status
      .insert(&key, value)
      .map_err(FjallStoreError::from)?;
    self
      .db
      .persist(fjall::PersistMode::SyncAll)
      .map_err(FjallStoreError::from)?;
    Ok(())
  }

  /// §18A.1: read the persisted projection status for one session. A corrupt
  /// record fails with [`FjallStoreError::StorageCorruptionDetected`] so callers
  /// mark the projection unknown instead of trusting the cache.
  ///
  /// # Errors
  ///
  /// Returns [`FjallStoreError::StorageCorruptionDetected`] on deserialization
  /// failure or a storage error on read failure.
  pub fn read_projection_status(
    &self,
    session_id: &str,
  ) -> Result<Option<ProjectionStatus>, FjallStoreError> {
    let key = session_key_prefix(session_id);
    self
      .projection_status
      .get(&key)
      .map_err(FjallStoreError::from)?
      .map(|value| -> Result<ProjectionStatus, FjallStoreError> {
        serde_json::from_slice(value.as_ref()).map_err(|error| {
          FjallStoreError::StorageCorruptionDetected {
            seq: 0,
            reason: format!("projection_status value is corrupt: {error}"),
          }
        })
      })
      .transpose()
  }

  /// §18A.1: persist the local-bead-to-bd mapping under the `bd_mappings`
  /// keyspace, keyed by `[session_id_hash_16 | local_bead_id_hash_16]`.
  ///
  /// # Errors
  ///
  /// Returns [`FjallStoreError::BdMappingValueTooLarge`] when the record exceeds
  /// the 64 `KiB` cap, or a storage error on serialization/write failure.
  pub fn write_bd_mapping(
    &self,
    session_id: &str,
    local_bead_id: &str,
    bd_id: &str,
    content_hash: &str,
  ) -> Result<(), FjallStoreError> {
    let stored = BdMapping {
      local_bead_id: local_bead_id.to_string(),
      bd_id: bd_id.to_string(),
      content_hash: content_hash.to_string(),
      schema_version: BD_MAPPING_SCHEMA_VERSION.to_string(),
      updated_at: Utc::now().to_rfc3339(),
    };
    let value = serde_json::to_vec(&stored).map_err(|error| FjallStoreError::Serialization {
      message: error.to_string(),
    })?;
    if value.len() > MAX_BD_MAPPING_VALUE_BYTES {
      return Err(FjallStoreError::BdMappingValueTooLarge {
        size_bytes: value.len(),
      });
    }
    let key = bd_mapping_key(session_id, local_bead_id);
    let _writable = self
      .writer
      .lock()
      .map_err(|_| FjallStoreError::WriterUnavailable)?;
    self
      .bd_mappings
      .insert(&key, value)
      .map_err(FjallStoreError::from)?;
    self
      .db
      .persist(fjall::PersistMode::SyncAll)
      .map_err(FjallStoreError::from)?;
    Ok(())
  }

  /// §18A.1: read the bd mapping for one local bead. A corrupt record fails
  /// with [`FjallStoreError::StorageCorruptionDetected`] so callers re-emit the
  /// bead instead of trusting the mapping cache.
  ///
  /// # Errors
  ///
  /// Returns [`FjallStoreError::StorageCorruptionDetected`] on deserialization
  /// failure or a storage error on read failure.
  pub fn read_bd_mapping(
    &self,
    session_id: &str,
    local_bead_id: &str,
  ) -> Result<Option<BdMapping>, FjallStoreError> {
    let key = bd_mapping_key(session_id, local_bead_id);
    self
      .bd_mappings
      .get(&key)
      .map_err(FjallStoreError::from)?
      .map(|value| -> Result<BdMapping, FjallStoreError> {
        serde_json::from_slice(value.as_ref()).map_err(|error| {
          FjallStoreError::StorageCorruptionDetected {
            seq: 0,
            reason: format!("bd_mappings value is corrupt: {error}"),
          }
        })
      })
      .transpose()
  }

  /// §18A.1: persist one artifact under the artifacts keyspace, keyed by
  /// `[session_id_hash_16 | artifact_kind_u8 | sha256(artifact_id)[..16]]`.
  ///
  /// # Errors
  ///
  /// Returns [`FjallStoreError::ArtifactValueTooLarge`] when the record exceeds
  /// the `4 MiB` cap, or a storage error on serialization/write failure.
  #[allow(clippy::too_many_arguments)]
  pub fn write_artifact(
    &self,
    session_id: &str,
    artifact_kind: u8,
    artifact_id: &str,
    payload_hash: &str,
    source_seq: u64,
  ) -> Result<(), FjallStoreError> {
    let stored = StoredArtifact {
      artifact_kind,
      artifact_id: artifact_id.to_string(),
      payload_hash: payload_hash.to_string(),
      source_seq,
      schema_version: ARTIFACT_SCHEMA_VERSION.to_string(),
      created_at: Utc::now().to_rfc3339(),
    };
    let value = serde_json::to_vec(&stored).map_err(|error| FjallStoreError::Serialization {
      message: error.to_string(),
    })?;
    if value.len() > MAX_ARTIFACT_VALUE_BYTES {
      return Err(FjallStoreError::ArtifactValueTooLarge {
        size_bytes: value.len(),
      });
    }
    let key = artifact_key(session_id, artifact_kind, artifact_id);
    let _writable = self
      .writer
      .lock()
      .map_err(|_| FjallStoreError::WriterUnavailable)?;
    self
      .artifacts
      .insert(&key, value)
      .map_err(FjallStoreError::from)?;
    self
      .db
      .persist(fjall::PersistMode::SyncAll)
      .map_err(FjallStoreError::from)?;
    Ok(())
  }

  /// §18A.1: read one artifact by kind and id. A corrupt record fails with
  /// [`FjallStoreError::StorageCorruptionDetected`] so callers recompile the
  /// artifact instead of trusting the cache.
  ///
  /// # Errors
  ///
  /// Returns [`FjallStoreError::StorageCorruptionDetected`] on deserialization
  /// failure or a storage error on read failure.
  pub fn read_artifact(
    &self,
    session_id: &str,
    artifact_kind: u8,
    artifact_id: &str,
  ) -> Result<Option<StoredArtifact>, FjallStoreError> {
    let key = artifact_key(session_id, artifact_kind, artifact_id);
    self
      .artifacts
      .get(&key)
      .map_err(FjallStoreError::from)?
      .map(|value| -> Result<StoredArtifact, FjallStoreError> {
        serde_json::from_slice(value.as_ref()).map_err(|error| {
          FjallStoreError::StorageCorruptionDetected {
            seq: 0,
            reason: format!("artifacts value is corrupt: {error}"),
          }
        })
      })
      .transpose()
  }

  /// Persist a snapshot for `session_id` at `source_seq` with its prefix hash.
  ///
  /// # Errors
  ///
  /// Returns [`FjallStoreError::SnapshotValueTooLarge`] when the record exceeds
  /// the snapshot cap, [`FjallStoreError::WriterUnavailable`] when the writer
  /// lock is poisoned, or a storage error on serialization/write failure.
  pub fn write_snapshot(
    &self,
    session_id: &str,
    source_seq: u64,
    prefix_hash: &str,
    payload: serde_json::Value,
  ) -> Result<(), FjallStoreError> {
    let stored = StoredSnapshot {
      source_seq,
      prefix_hash: prefix_hash.to_string(),
      payload,
      schema_version: SNAPSHOT_SCHEMA_VERSION.to_string(),
      created_at: Utc::now().to_rfc3339(),
    };
    let value = serde_json::to_vec(&stored).map_err(|error| FjallStoreError::Serialization {
      message: error.to_string(),
    })?;
    if value.len() > MAX_SNAPSHOT_VALUE_BYTES {
      return Err(FjallStoreError::SnapshotValueTooLarge {
        size_bytes: value.len(),
      });
    }
    let key = snapshot_key(session_id, source_seq);
    let _writable = self
      .writer
      .lock()
      .map_err(|_| FjallStoreError::WriterUnavailable)?;
    self
      .snapshots
      .insert(&key, value)
      .map_err(FjallStoreError::from)?;
    self
      .db
      .persist(fjall::PersistMode::SyncAll)
      .map_err(FjallStoreError::from)?;
    Ok(())
  }

  /// Read the snapshot for `session_id` at `source_seq`, verifying its prefix
  /// hash against `expected_prefix_hash`.
  ///
  /// # Errors
  ///
  /// Returns [`FjallStoreError::SnapshotHashMismatch`] when the stored payload
  /// is corrupt or its prefix hash mismatches, or a storage error on read.
  pub fn read_snapshot(
    &self,
    session_id: &str,
    source_seq: u64,
    expected_prefix_hash: &str,
  ) -> Result<Option<StoredSnapshot>, FjallStoreError> {
    let key = snapshot_key(session_id, source_seq);
    match self.snapshots.get(&key).map_err(FjallStoreError::from)? {
      None => Ok(None),
      Some(value) => {
        let stored: StoredSnapshot = serde_json::from_slice(value.as_ref()).map_err(|error| {
          FjallStoreError::SnapshotHashMismatch {
            session_id: session_id.to_string(),
            source_seq,
            expected: expected_prefix_hash.to_string(),
            actual: format!("corrupt: {error}"),
          }
        })?;
        if stored.prefix_hash != expected_prefix_hash {
          return Err(FjallStoreError::SnapshotHashMismatch {
            session_id: session_id.to_string(),
            source_seq,
            expected: expected_prefix_hash.to_string(),
            actual: stored.prefix_hash,
          });
        }
        Ok(Some(stored))
      }
    }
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
      let stored_event: StoredEvent =
        serde_json::from_slice(value.as_ref()).map_err(|error| FjallStoreError::Serialization {
          message: error.to_string(),
        })?;
      let event = stored_event.event;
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
      // §18A.1: verify the stored schema stamp and payload against
      // `schemas/events.cue`. Checked after the hash chain so tampered bytes
      // surface as corruption first. Sessions written before a schema revision
      // carry the prior stamp; those are tolerated (§18A.1 prior-hash list).
      if stored_event.schema_hash != events_schema_hash()
        && !PRIOR_EVENT_SCHEMA_HASHES.contains(&stored_event.schema_hash.as_str())
      {
        return Err(FjallStoreError::EventPayloadSchemaInvalid {
          seq: event.seq,
          reason: "stored schema_hash does not match schemas/events.cue".to_string(),
        });
      }
      validate_event_payload(&event.event_type, &event.payload).map_err(|reason| {
        FjallStoreError::EventPayloadSchemaInvalid {
          seq: event.seq,
          reason,
        }
      })?;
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

/// §18A.1 `gate_results` value: the latest gate outcome plus derived-record fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredGateResult {
  gate_id: String,
  passed: bool,
  evidence_event_ids: Vec<String>,
  source_seq: u64,
  schema_version: String,
  updated_at: String,
}

/// §18A.1 `gate_results` key: `[session_id_hash_16 | gate_id_u16_be]`.
#[must_use]
fn gate_result_key(session_id: &str, gate_idx: u16) -> Vec<u8> {
  let mut key = session_key_prefix(session_id);
  key.extend_from_slice(&gate_idx.to_be_bytes());
  key
}

/// §18A.1 `projection_status` value: the latest projection outcome plus
/// derived-record fields. Keyed by `[session_id_hash_16]` (one record per
/// session).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectionStatus {
  pub status: String,
  pub last_seq: Option<u64>,
  pub written_at: Option<String>,
  pub schema_version: String,
  pub updated_at: String,
}

/// §18A.1 `bd_mappings` value: the local-bead-to-bd mapping plus content hash.
/// Keyed by `[session_id_hash_16 | local_bead_id_hash_16]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BdMapping {
  pub local_bead_id: String,
  pub bd_id: String,
  pub content_hash: String,
  pub schema_version: String,
  pub updated_at: String,
}

/// §18A.1 `bd_mappings` key: `[session_id_hash_16 | sha256(local_bead_id)[..16]]`.
#[must_use]
fn bd_mapping_key(session_id: &str, local_bead_id: &str) -> Vec<u8> {
  let mut key = session_key_prefix(session_id);
  let hash = Sha256::digest(local_bead_id.as_bytes());
  key.extend_from_slice(
    &hash
      .iter()
      .take(SESSION_HASH_BYTES)
      .copied()
      .collect::<Vec<u8>>(),
  );
  key
}

/// §18A.1 `artifacts` value: artifact envelope plus payload hash, keyed by
/// `[session_id_hash_16 | artifact_kind_u8 | sha256(artifact_id)[..16]]`.
///
/// Field `source_seq` records the sequence of the event the artifact derived from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredArtifact {
  pub artifact_kind: u8,
  pub artifact_id: String,
  pub payload_hash: String,
  pub source_seq: u64,
  pub schema_version: String,
  pub created_at: String,
}

/// §18A.1 `artifacts` key: `[session_id_hash_16 | artifact_kind_u8 | sha256(artifact_id)[..16]]`.
#[must_use]
fn artifact_key(session_id: &str, artifact_kind: u8, artifact_id: &str) -> Vec<u8> {
  let mut key = session_key_prefix(session_id);
  key.push(artifact_kind);
  let hash = Sha256::digest(artifact_id.as_bytes());
  key.extend_from_slice(
    &hash
      .iter()
      .take(SESSION_HASH_BYTES)
      .copied()
      .collect::<Vec<u8>>(),
  );
  key
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredSnapshot {
  pub source_seq: u64,
  pub prefix_hash: String,
  pub payload: serde_json::Value,
  pub schema_version: String,
  pub created_at: String,
}

#[must_use]
fn snapshot_key(session_id: &str, source_seq: u64) -> Vec<u8> {
  let mut key = session_key_prefix(session_id);
  key.extend_from_slice(&source_seq.to_be_bytes());
  key
}

/// §18A.1 `gate_results` key suffix: the index of `gate_id` in the canonical gate
/// order ([`crate::reducer::REQUIRED_GATES`]).
#[must_use]
#[allow(clippy::cast_possible_truncation)] // REQUIRED_GATES is a fixed 7-entry const; the index never exceeds u16::MAX.
fn gate_id_to_u16(gate_id: &str) -> Option<u16> {
  crate::reducer::REQUIRED_GATES
    .iter()
    .position(|g| *g == gate_id)
    .map(|idx| idx as u16)
}

#[must_use]
pub fn canonical_sha256(bytes: &[u8]) -> String {
  let digest = Sha256::digest(bytes);
  format!("sha256:{digest:x}")
}

/// §18A.1 digest of the canonical event schema; every stored envelope is
/// stamped with it as `schema_hash` and re-verified at load.
static EVENTS_SCHEMA_HASH: LazyLock<String> =
  LazyLock::new(|| canonical_sha256(include_bytes!("../../../schemas/events.cue")));

#[must_use]
fn events_schema_hash() -> String {
  EVENTS_SCHEMA_HASH.clone()
}

/// §18A.1: schema stamps of `schemas/events.cue` revisions that predate the
/// current one. Sessions written under a prior revision remain loadable; the
/// payload validator still runs against the current schema at load.
static PRIOR_EVENT_SCHEMA_HASHES: &[&str] = &[
  "sha256:fbc39ca1cea78468c4a583759d0857d5388abe527e45001c94900f70431af0cd",
  "sha256:849b8a3c5a941182036a3940d756021fc7786db5c602b69ca4e2b5dd8d102a87",
];

/// §18A.1 stored-value cap for the named keyspace. Keysspaces without a
/// writer path yet are unbounded until their writer lands.
fn value_size_cap(keyspace: &str) -> usize {
  match keyspace {
    "events" => MAX_EVENT_VALUE_BYTES,
    "locks" => MAX_LOCK_VALUE_BYTES,
    "derived_index" => MAX_DERIVED_INDEX_VALUE_BYTES,
    _ => usize::MAX,
  }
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

/// §18A.1 stored-value record for one derived-index entry: schema version,
/// update stamp, originating sequence and a digest of the stored value.
fn derived_index_record(entry: &DerivedIndexEntry, source_seq: u64) -> serde_json::Value {
  serde_json::json!({
    "schema_version": DERIVED_INDEX_SCHEMA_VERSION,
    "updated_at": Utc::now().to_rfc3339(),
    "source_seq": source_seq,
    "payload_hash": canonical_sha256(entry.value.as_bytes()),
    "value": entry.value,
  })
}

/// `derived_index` key layout: session prefix, batch terminal sequence,
/// index and key, separated by 0x1f so entries sort index-first within one
/// decision batch.
fn derived_index_key(session_id: &str, source_seq: u64, entry: &DerivedIndexEntry) -> Vec<u8> {
  session_key_prefix(session_id)
    .into_iter()
    .chain(source_seq.to_be_bytes())
    .chain(entry.index.as_bytes().iter().copied())
    .chain([0x1f])
    .chain(entry.key.as_bytes().iter().copied())
    .collect()
}

/// §17A.9.1/§17A.5 closed event union: the `kind` discriminator each
/// `#EventType` member's `#EventEnvelope` branch requires in `#EventPayload`
/// (`schemas/events.cue`). The 11 closed payload families map as: `session` ←
/// `#SessionEventType` + `BdEmitStarted`; `answer` ← `UserAnswerRecorded`;
/// `lock` ← `#LockEventType`; `ai-call-requested` ← `AiCallRequested`;
/// `ai-terminal` ← `#AiTerminalEventType`; `gate` ← `#GateEventType` +
/// `#PmeEventType`; `reviewer` ← `#ReviewerEventType`; `artifact` ←
/// `#ArtifactEventType`; `projection` ← `#ProjectionEventType`;
/// `bd-create-requested` ← `BdCreateRequested`; `bd-terminal` ←
/// `#BdTerminalEventType`.
static EVENT_TYPE_KINDS: &[(&str, &str)] = &[
  ("InterviewStarted", "session"),
  ("SkipAttempted", "session"),
  ("PhaseCompleted", "session"),
  ("NormalQuestioningFrozen", "session"),
  ("InterviewExhausted", "session"),
  ("SpecCompleted", "session"),
  ("InterviewAborted", "session"),
  ("RepairQuestionsRequested", "session"),
  ("RecoveredDegraded", "session"),
  ("ArtifactCompileRequested", "session"),
  ("BeadGenerationRequested", "session"),
  ("BdEmitStarted", "session"),
  ("UserAnswerRecorded", "answer"),
  ("SessionLockAcquired", "lock"),
  ("SessionLockRefreshed", "lock"),
  ("SessionLockReleased", "lock"),
  ("SessionLockStolenAfterExpiry", "lock"),
  ("SessionLockRejected", "lock"),
  ("AiCallRequested", "ai-call-requested"),
  ("AiQuestionRecorded", "ai-terminal"),
  ("AiExtractionSucceeded", "ai-terminal"),
  ("AiReviewSucceeded", "ai-terminal"),
  ("AiSummarySucceeded", "ai-terminal"),
  ("AiJsonRepairSucceeded", "ai-terminal"),
  ("AiJsonRepairFailed", "ai-terminal"),
  ("AiCallFailed", "ai-terminal"),
  ("AiEffectAmbiguous", "ai-terminal"),
  ("GatePassed", "gate"),
  ("GateFailed", "gate"),
  ("GateRecheckRequested", "gate"),
  ("PmeVorpScored", "gate"),
  ("PmeFailureCategoriesMapped", "gate"),
  ("PmeHumanLimitationsModeled", "gate"),
  ("PmeCdiEvidenceRecorded", "gate"),
  ("PmeNfrTradeoffsRecorded", "gate"),
  ("ReviewerPanelStarted", "reviewer"),
  ("ReviewerOutputRecorded", "reviewer"),
  ("ReviewerPassed", "reviewer"),
  ("ReviewerFailed", "reviewer"),
  ("ReviewerOutputInvalid", "reviewer"),
  ("ReviewerRepairQuestionRecorded", "reviewer"),
  ("KirkCompiled", "artifact"),
  ("CueSpecCompiled", "artifact"),
  ("CueSpecValidated", "artifact"),
  ("EnhancedBeadsGenerated", "artifact"),
  ("EnhancedBeadsValidated", "artifact"),
  ("JsonlProjectionWritten", "projection"),
  ("JsonlProjectionFailed", "projection"),
  ("RawExportRequested", "projection"),
  ("PrivacyConsentRecorded", "projection"),
  ("RawExportWritten", "projection"),
  ("SanitizedExportWritten", "projection"),
  ("BdCreateRequested", "bd-create-requested"),
  ("BdBeadCreated", "bd-terminal"),
  ("BdBeadSkippedExisting", "bd-terminal"),
  ("BdEmitPartial", "bd-terminal"),
  ("BdEmitCompleted", "bd-terminal"),
  ("BdEmitFailed", "bd-terminal"),
];

/// §17A.5: the closed-union `kind` a known `#EventType` member requires. An
/// unknown event type fails closed instead of replaying as unconstrained
/// vocabulary.
fn expected_kind_for_event_type(event_type: &str) -> Result<&'static str, String> {
  EVENT_TYPE_KINDS
    .iter()
    .find(|(candidate, _)| *candidate == event_type)
    .map(|(_, kind)| *kind)
    .ok_or_else(|| {
      format!(
        "event_type {event_type:?} is not in the closed #EventType union (schemas/events.cue)"
      )
    })
}

/// §17A.5: the closed-union `kind` a `#EventType` member requires, for event
/// construction in the reducer. Falls back to `session` for types outside the
/// union so builders never panic; commit-time validation still fails closed.
pub(crate) fn event_kind_for(event_type: &str) -> &'static str {
  EVENT_TYPE_KINDS
    .iter()
    .find(|(candidate, _)| *candidate == event_type)
    .map_or("session", |(_, kind)| *kind)
}

/// Validate one stored envelope against the closed event union of
/// `schemas/events.cue` (`MASTER_DOC` §17A.5, §17A.9.1, §18A.1).
///
/// The `event_type` must be a member of the closed `#EventType` union and the
/// payload `kind` must be the discriminator its `#EventEnvelope` branch
/// requires — §17A.9.1 rejects a kind that does not match the event type
/// because it would launder untyped effects. CUE struct fields are open by
/// default, so the per-kind checks enforce the type, enum, digest-shape and
/// bound constraints of every field that is present and never require
/// optional fields. Every payload must carry its `kind` discriminator, and the
/// `answer` family is closed (§19A.3): undeclared keys and missing required
/// fields are rejected.
#[allow(clippy::too_many_lines)]
fn validate_event_payload(event_type: &str, payload: &serde_json::Value) -> Result<(), String> {
  let expected_kind = expected_kind_for_event_type(event_type)?;
  let Some(object) = payload.as_object() else {
    return Err("payload must be a JSON object".to_string());
  };
  let Some(kind) = object.get("kind") else {
    return Err("payload.kind is required".to_string());
  };
  let kind = kind
    .as_str()
    .ok_or_else(|| "payload.kind must be a string".to_string())?;
  if kind != expected_kind {
    return Err(format!(
      "payload.kind {kind:?} does not match event_type {event_type:?} (expected {expected_kind:?})"
    ));
  }
  match kind {
    "session" => {
      optional_str(object, "command")?;
      optional_str(object, "source_state")?;
      optional_str(object, "destination_state")?;
      optional_str(object, "profile")?;
      optional_str(object, "revision_of")?;
      optional_u64(object, "source_seq")?;
      optional_str(object, "changed_question")?;
    }
    "answer" => {
      reject_unknown_keys(object, ANSWER_PAYLOAD_KEYS)?;
      require_field(object, "command")?;
      require_field(object, "question_id")?;
      require_field(object, "question_kind")?;
      require_field(object, "normalized_answer_hash")?;
      require_field(object, "supported_gate_ids")?;
      optional_str(object, "command")?;
      optional_str(object, "destination_state")?;
      optional_str(object, "question_id")?;
      optional_enum(object, "question_kind", &["normal", "reviewer-repair"])?;
      optional_sha256(object, "normalized_answer_hash")?;
      optional_str(object, "raw_answer_ref")?;
      optional_str_array(object, "supported_gate_ids")?;
      optional_str(object, "answer")?;
      optional_str(object, "section")?;
      optional_str(object, "phase")?;
      optional_str(object, "source_event_id")?;
    }
    "gate" => {
      optional_str(object, "gate_id")?;
      optional_bool(object, "passed")?;
      optional_number(object, "threshold")?;
      optional_number(object, "score")?;
      optional_str(object, "evaluator_version")?;
      optional_str_array(object, "input_event_ids")?;
      optional_str_array(object, "failure_reasons")?;
    }
    "artifact" => {
      optional_enum(
        object,
        "artifact_kind",
        &["kirk16", "cue-spec", "enhanced-beads", "reviewer-output"],
      )?;
      optional_str(object, "artifact_id")?;
      optional_sha256(object, "schema_hash")?;
      optional_sha256(object, "payload_hash")?;
      optional_sha256(object, "source_event_prefix_hash")?;
      optional_bool(object, "validated")?;
    }
    "ai-call-requested" => {
      optional_str(object, "effect_id")?;
      optional_enum(
        object,
        "operation",
        &[
          "ask_question",
          "extract_fields",
          "suggest_field",
          "review_artifact",
          "repair_json",
          "summarize",
          "health_check",
        ],
      )?;
      optional_str(object, "provider")?;
      optional_str(object, "model")?;
      optional_positive_int(object, "attempt_no")?;
      optional_positive_int(object, "max_attempts")?;
      optional_str(object, "schema_hash")?;
      // schemas/events.cue #AiCallRequestedPayload requires both: the exact
      // prompt digest and the §22A.2 secret-gate result travel with every
      // pre-request audit event.
      required_sha256(object, "prompt_hash")?;
      optional_str(object, "redaction_policy_version")?;
      required_enum(object, "secret_scan_result", &["pass"])?;
      optional_str_array(object, "input_event_ids")?;
      optional_positive_int(object, "timeout_ms")?;
    }
    "ai-terminal" => {
      optional_str(object, "effect_id")?;
      optional_str(object, "request_event_id")?;
      optional_positive_int(object, "attempt_no")?;
      optional_sha256(object, "response_hash")?;
      optional_str(object, "failure_category")?;
      optional_enum(object, "validation_result", &["pass", "fail"])?;
    }
    "reviewer" => {
      optional_enum(
        object,
        "reviewer",
        &["sre", "architect", "wardley", "munger", "security", "test"],
      )?;
      optional_sha256(object, "reviewed_event_prefix_hash")?;
      optional_enum(object, "evidence_validation", &["pass", "fail", "not-run"])?;
    }
    "projection" => {
      optional_str(object, "destination_path_hash")?;
      optional_str(object, "redaction_policy_version")?;
      optional_u64(object, "source_seq")?;
      optional_sha256(object, "source_event_prefix_hash")?;
      optional_enum(object, "mode", &["raw", "sanitized"])?;
    }
    "lock" => {
      optional_str(object, "owner_token_hash")?;
      optional_str(object, "expires_at")?;
      optional_enum(object, "compare_and_set_result", &["accepted", "rejected"])?;
    }
    "bd-create-requested" => {
      optional_str(object, "local_bead_id")?;
      optional_str(object, "canonical_task_id")?;
      optional_sha256(object, "content_hash")?;
      optional_sha256(object, "schema_hash")?;
      optional_sha256(object, "bd_command_args_hash")?;
      optional_str(object, "idempotency_key")?;
      optional_str(object, "privacy_consent_event_id")?;
      optional_str(object, "redaction_policy_version")?;
    }
    "bd-terminal" => {
      optional_str(object, "request_event_id")?;
      optional_str(object, "local_bead_id")?;
      optional_str(object, "bd_id")?;
      optional_sha256(object, "content_hash")?;
      optional_enum(
        object,
        "result",
        &["created", "skipped", "partial", "failed"],
      )?;
    }
    // §17A.9.1: the closed tagged union fails closed. The mismatch check above
    // already rejects any kind outside the closed set for a known event type;
    // this arm is the fail-closed backstop should the map ever name a kind
    // without a matching branch.
    other => {
      return Err(format!(
        "unknown payload.kind {other:?} for event_type {event_type:?}"
      ));
    }
  }
  Ok(())
}

/// Keys the closed `#AnswerPayload` admits (`schemas/events.cue`). `answer`,
/// `section` and `phase` are written by the interview CLI; `source_event_id` by
/// `interview revise`.
const ANSWER_PAYLOAD_KEYS: &[&str] = &[
  "kind",
  "command",
  "destination_state",
  "question_id",
  "question_kind",
  "normalized_answer_hash",
  "raw_answer_ref",
  "supported_gate_ids",
  "answer",
  "section",
  "phase",
  "source_event_id",
];

/// §19A.1/§19A.3: a closed payload rejects any key its schema does not declare.
fn reject_unknown_keys(
  object: &serde_json::Map<String, serde_json::Value>,
  allowed: &[&str],
) -> Result<(), String> {
  object
    .keys()
    .find(|key| !allowed.contains(&key.as_str()))
    .map_or(Ok(()), |key| {
      Err(format!("payload.{key} is not a declared field"))
    })
}

/// §19A.1: a required payload field must be present.
fn require_field(
  object: &serde_json::Map<String, serde_json::Value>,
  field: &str,
) -> Result<(), String> {
  if object.contains_key(field) {
    Ok(())
  } else {
    Err(format!("payload.{field} is required"))
  }
}

fn optional_str(
  object: &serde_json::Map<String, serde_json::Value>,
  field: &str,
) -> Result<(), String> {
  match object.get(field) {
    None | Some(serde_json::Value::Null | serde_json::Value::String(_)) => Ok(()),
    Some(_) => Err(format!("payload.{field} must be a string")),
  }
}

fn optional_bool(
  object: &serde_json::Map<String, serde_json::Value>,
  field: &str,
) -> Result<(), String> {
  match object.get(field) {
    None | Some(serde_json::Value::Null | serde_json::Value::Bool(_)) => Ok(()),
    Some(_) => Err(format!("payload.{field} must be a boolean")),
  }
}

fn optional_u64(
  object: &serde_json::Map<String, serde_json::Value>,
  field: &str,
) -> Result<(), String> {
  match object.get(field) {
    None | Some(serde_json::Value::Null) => Ok(()),
    Some(value) if value.as_u64().is_some() => Ok(()),
    Some(_) => Err(format!("payload.{field} must be an unsigned integer")),
  }
}

fn optional_number(
  object: &serde_json::Map<String, serde_json::Value>,
  field: &str,
) -> Result<(), String> {
  match object.get(field) {
    None | Some(serde_json::Value::Null) => Ok(()),
    Some(value) if value.as_f64().is_some() => Ok(()),
    Some(_) => Err(format!("payload.{field} must be a number")),
  }
}

fn optional_positive_int(
  object: &serde_json::Map<String, serde_json::Value>,
  field: &str,
) -> Result<(), String> {
  match object.get(field) {
    None | Some(serde_json::Value::Null) => Ok(()),
    Some(value) if value.as_u64().is_some_and(|number| number >= 1) => Ok(()),
    Some(_) => Err(format!("payload.{field} must be an integer >= 1")),
  }
}

#[must_use]
fn is_sha256_shape(text: &str) -> bool {
  text.strip_prefix("sha256:").is_some_and(|hex| {
    hex.len() == 64
      && hex
        .bytes()
        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
  })
}

fn optional_sha256(
  object: &serde_json::Map<String, serde_json::Value>,
  field: &str,
) -> Result<(), String> {
  match object.get(field) {
    None | Some(serde_json::Value::Null) => Ok(()),
    Some(serde_json::Value::String(text)) if is_sha256_shape(text) => Ok(()),
    Some(_) => Err(format!(
      "payload.{field} must match ^sha256:[a-f0-9]{{64}}$"
    )),
  }
}

fn required_sha256(
  object: &serde_json::Map<String, serde_json::Value>,
  field: &str,
) -> Result<(), String> {
  match object.get(field) {
    Some(serde_json::Value::String(text)) if is_sha256_shape(text) => Ok(()),
    None | Some(serde_json::Value::Null) => Err(format!(
      "payload.{field} is required and must match ^sha256:[a-f0-9]{{64}}$"
    )),
    Some(_) => Err(format!(
      "payload.{field} must match ^sha256:[a-f0-9]{{64}}$"
    )),
  }
}

fn required_enum(
  object: &serde_json::Map<String, serde_json::Value>,
  field: &str,
  allowed: &[&str],
) -> Result<(), String> {
  match object.get(field) {
    Some(serde_json::Value::String(text)) if allowed.contains(&text.as_str()) => Ok(()),
    None | Some(serde_json::Value::Null) => Err(format!(
      "payload.{field} is required and must be one of: {}",
      allowed.join(", ")
    )),
    Some(_) => Err(format!(
      "payload.{field} must be one of: {}",
      allowed.join(", ")
    )),
  }
}

fn optional_enum(
  object: &serde_json::Map<String, serde_json::Value>,
  field: &str,
  allowed: &[&str],
) -> Result<(), String> {
  match object.get(field) {
    None | Some(serde_json::Value::Null) => Ok(()),
    Some(serde_json::Value::String(text)) if allowed.contains(&text.as_str()) => Ok(()),
    Some(_) => Err(format!(
      "payload.{field} must be one of: {}",
      allowed.join(", ")
    )),
  }
}

fn optional_str_array(
  object: &serde_json::Map<String, serde_json::Value>,
  field: &str,
) -> Result<(), String> {
  match object.get(field) {
    None | Some(serde_json::Value::Null) => Ok(()),
    Some(serde_json::Value::Array(items)) if items.iter().all(serde_json::Value::is_string) => {
      Ok(())
    }
    Some(_) => Err(format!("payload.{field} must be an array of strings")),
  }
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
      payload: serde_json::json!({"kind": "session", "blob": big}),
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
    // A session_id past the 16 KiB cap pushes the serialized lock over the limit;
    // `session_id` is stored verbatim (only the diagnostic hostname is capped),
    // so the oversized record trips the locks-keyspace cap at write time.
    let big_sid = "s".repeat(MAX_LOCK_VALUE_BYTES + 256);
    let err = store
      .acquire_session_lock(&big_sid, 4242)
      .expect_err("oversized lock must be rejected");
    assert!(matches!(err, FjallStoreError::LockValueTooLarge { .. }));
  }

  #[test]
  fn gate_results_round_trip_per_session_key() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = FjallEventStore::open(dir.path()).expect("open");
    let evidence = vec!["ev-1".to_string()];
    store
      .write_gate_result("gate-sess", "vorp", true, &evidence, 7)
      .expect("write gate result");
    // "vorp" is index 1 in REQUIRED_GATES.
    let stored = store
      .read_gate_result("gate-sess", 1)
      .expect("read gate result")
      .expect("gate result present");
    assert_eq!(stored.gate_id, "vorp");
    assert!(stored.passed);
    assert_eq!(stored.source_seq, 7);
    assert_eq!(stored.evidence_event_ids, evidence);
    assert_eq!(stored.schema_version, GATE_RESULT_SCHEMA_VERSION);
    // A different session has no gate result under its own prefix.
    assert!(store
      .read_gate_result("other-sess", 1)
      .expect("read")
      .is_none());
  }

  #[test]
  fn projection_status_round_trip_per_session_key() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = FjallEventStore::open(dir.path()).expect("open");
    store
      .write_projection_status(
        "proj-sess",
        "written",
        Some(9),
        Some("2026-12-15T00:00:00Z".into()),
      )
      .expect("write projection status");
    let stored = store
      .read_projection_status("proj-sess")
      .expect("read projection status")
      .expect("projection status present");
    assert_eq!(stored.status, "written");
    assert_eq!(stored.last_seq, Some(9));
    assert_eq!(stored.schema_version, PROJECTION_STATUS_SCHEMA_VERSION);
    // A different session has no projection status under its own prefix.
    assert!(store
      .read_projection_status("other-sess")
      .expect("read")
      .is_none());
  }

  #[test]
  fn corrupt_projection_status_fails_read_with_storage_corruption() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = FjallEventStore::open(dir.path()).expect("open");
    // §18A.1: inject a corrupt projection_status record so the read hits the
    // deserialization failure path; callers mark the projection unknown.
    let key = session_key_prefix("corrupt-proj");
    store
      .projection_status
      .insert(&key, b"not-valid-json".to_vec())
      .expect("inject corrupt projection status");
    let err = store
      .read_projection_status("corrupt-proj")
      .expect_err("corrupt projection status must fail");
    assert!(matches!(
      err,
      FjallStoreError::StorageCorruptionDetected { seq: 0, .. }
    ));
  }

  #[test]
  fn bd_mappings_round_trip_per_local_bead_key() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = FjallEventStore::open(dir.path()).expect("open");
    store
      .write_bd_mapping("bd-sess", "bead-1", "bd-99", "sha256:abc")
      .expect("write bd mapping");
    let stored = store
      .read_bd_mapping("bd-sess", "bead-1")
      .expect("read bd mapping")
      .expect("bd mapping present");
    assert_eq!(stored.local_bead_id, "bead-1");
    assert_eq!(stored.bd_id, "bd-99");
    assert_eq!(stored.content_hash, "sha256:abc");
    assert_eq!(stored.schema_version, BD_MAPPING_SCHEMA_VERSION);
    // A different local bead has no mapping under its own hash suffix.
    assert!(store
      .read_bd_mapping("bd-sess", "bead-2")
      .expect("read")
      .is_none());
  }

  #[test]
  fn corrupt_bd_mapping_fails_read_with_storage_corruption() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = FjallEventStore::open(dir.path()).expect("open");
    // §18A.1: inject a corrupt bd_mappings record so the read hits the
    // deserialization failure path; callers re-emit the bead.
    let key = bd_mapping_key("corrupt-bd", "bead-x");
    store
      .bd_mappings
      .insert(&key, b"not-valid-json".to_vec())
      .expect("inject corrupt bd mapping");
    let err = store
      .read_bd_mapping("corrupt-bd", "bead-x")
      .expect_err("corrupt bd mapping must fail");
    assert!(matches!(
      err,
      FjallStoreError::StorageCorruptionDetected { seq: 0, .. }
    ));
  }

  #[test]
  fn artifacts_round_trip_per_kind_and_id_key() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = FjallEventStore::open(dir.path()).expect("open");
    store
      .write_artifact("art-sess", 3, "artifact-1", "sha256:def", 42)
      .expect("write artifact");
    let stored = store
      .read_artifact("art-sess", 3, "artifact-1")
      .expect("read artifact")
      .expect("artifact present");
    assert_eq!(stored.artifact_kind, 3);
    assert_eq!(stored.artifact_id, "artifact-1");
    assert_eq!(stored.payload_hash, "sha256:def");
    assert_eq!(stored.source_seq, 42);
    assert_eq!(stored.schema_version, ARTIFACT_SCHEMA_VERSION);
    // A different kind has no artifact under its own kind byte.
    assert!(store
      .read_artifact("art-sess", 4, "artifact-1")
      .expect("read")
      .is_none());
  }

  #[test]
  fn artifact_kind_for_event_maps_canonical_event_types() {
    assert_eq!(
      artifact_kind_for_event("KirkCompiled"),
      Some(ARTIFACT_KIND_KIRK16)
    );
    assert_eq!(
      artifact_kind_for_event("CueSpecCompiled"),
      Some(ARTIFACT_KIND_CUE_SPEC)
    );
    assert_eq!(
      artifact_kind_for_event("EnhancedBeadsGenerated"),
      Some(ARTIFACT_KIND_ENHANCED_BEADS)
    );
    assert_eq!(
      artifact_kind_for_event("ReviewerPassed"),
      Some(ARTIFACT_KIND_REVIEWER_OUTPUT)
    );
    assert_eq!(artifact_kind_for_event("InterviewStarted"), None);
  }

  #[test]
  fn ai_call_requested_requires_prompt_hash_and_secret_scan_result() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = FjallEventStore::open(dir.path()).expect("open");
    // §18A.1: schemas/events.cue #AiCallRequestedPayload requires both the
    // prompt digest and the secret-gate result; append must reject payloads
    // missing either.
    let missing_prompt = EventEnvelope {
      session_id: "ai-sess".into(),
      seq: 1,
      event_id: "ev-missing-prompt".into(),
      event_type: "ai-call-requested".into(),
      payload: serde_json::json!({"kind": "ai-call-requested", "secret_scan_result": "pass"}),
      created_at: "2026-12-16T00:00:00Z".into(),
      idempotency_key: "ai-missing-prompt".into(),
      schema_version: "1.0.0".into(),
      actor: "System".into(),
      prev_event_hash: None,
      event_hash: None,
    };
    let err = store
      .append_event_sync_all(&missing_prompt)
      .expect_err("missing prompt_hash must be rejected");
    assert!(matches!(
      err,
      FjallStoreError::EventPayloadSchemaInvalid { seq: 1, .. }
    ));
    let missing_scan = EventEnvelope {
      session_id: "ai-sess".into(),
      seq: 1,
      event_id: "ev-missing-scan".into(),
      event_type: "ai-call-requested".into(),
      payload: serde_json::json!({
        "kind": "ai-call-requested",
        "prompt_hash": format!("sha256:{}", "a".repeat(64)),
      }),
      created_at: "2026-12-16T00:00:00Z".into(),
      idempotency_key: "ai-missing-scan".into(),
      schema_version: "1.0.0".into(),
      actor: "System".into(),
      prev_event_hash: None,
      event_hash: None,
    };
    let err = store
      .append_event_sync_all(&missing_scan)
      .expect_err("missing secret_scan_result must be rejected");
    assert!(matches!(
      err,
      FjallStoreError::EventPayloadSchemaInvalid { seq: 1, .. }
    ));
    // The complete payload commits and round-trips through load_events.
    let complete = EventEnvelope {
      session_id: "ai-sess".into(),
      seq: 1,
      event_id: "ev-complete".into(),
      event_type: "AiCallRequested".into(),
      payload: serde_json::json!({
        "kind": "ai-call-requested",
        "prompt_hash": format!("sha256:{}", "b".repeat(64)),
        "secret_scan_result": "pass",
      }),
      created_at: "2026-12-16T00:00:00Z".into(),
      idempotency_key: "ai-complete".into(),
      schema_version: "1.0.0".into(),
      actor: "System".into(),
      prev_event_hash: None,
      event_hash: None,
    };
    store
      .append_event_sync_all(&complete)
      .expect("complete payload must commit");
    let loaded = store.load_events("ai-sess").expect("load events");
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].event_type, "AiCallRequested");
  }

  #[test]
  fn corrupt_artifact_fails_read_with_storage_corruption() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = FjallEventStore::open(dir.path()).expect("open");
    // §18A.1: inject a corrupt artifacts record so the read hits the
    // deserialization failure path; callers recompile the artifact.
    let key = artifact_key("corrupt-art", 1, "artifact-x");
    store
      .artifacts
      .insert(&key, b"not-valid-json".to_vec())
      .expect("inject corrupt artifact");
    let err = store
      .read_artifact("corrupt-art", 1, "artifact-x")
      .expect_err("corrupt artifact must fail");
    assert!(matches!(
      err,
      FjallStoreError::StorageCorruptionDetected { seq: 0, .. }
    ));
  }

  #[test]
  fn snapshots_round_trip_with_prefix_hash_verification() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = FjallEventStore::open(dir.path()).expect("open");
    store
      .write_snapshot(
        "snap-sess",
        42,
        "sha256:prefix",
        serde_json::json!({ "event_count": 42 }),
      )
      .expect("write snapshot");
    let stored = store
      .read_snapshot("snap-sess", 42, "sha256:prefix")
      .expect("read snapshot")
      .expect("snapshot present");
    assert_eq!(stored.source_seq, 42);
    assert_eq!(stored.prefix_hash, "sha256:prefix");
    assert_eq!(stored.payload["event_count"], 42);
    assert_eq!(stored.schema_version, SNAPSHOT_SCHEMA_VERSION);
  }

  #[test]
  fn snapshot_prefix_hash_mismatch_fails_read() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = FjallEventStore::open(dir.path()).expect("open");
    store
      .write_snapshot(
        "mismatch-sess",
        7,
        "sha256:actual",
        serde_json::json!({ "event_count": 7 }),
      )
      .expect("write snapshot");
    let err = store
      .read_snapshot("mismatch-sess", 7, "sha256:expected")
      .expect_err("hash mismatch must fail");
    assert!(matches!(
      err,
      FjallStoreError::SnapshotHashMismatch { source_seq: 7, .. }
    ));
  }

  #[test]
  fn corrupt_snapshot_fails_read_with_hash_mismatch() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = FjallEventStore::open(dir.path()).expect("open");
    let key = snapshot_key("corrupt-snap", 3);
    store
      .snapshots
      .insert(&key, b"not-valid-json".to_vec())
      .expect("inject corrupt snapshot");
    let err = store
      .read_snapshot("corrupt-snap", 3, "sha256:any")
      .expect_err("corrupt snapshot must fail");
    assert!(matches!(
      err,
      FjallStoreError::SnapshotHashMismatch { source_seq: 3, .. }
    ));
  }

  #[test]
  fn corrupt_gate_result_fails_read_with_storage_corruption() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = FjallEventStore::open(dir.path()).expect("open");
    // §18A.1: inject a corrupt gate_results record so the read hits the
    // deserialization failure path instead of trusting the cache.
    let key = gate_result_key("corrupt-gate", 2);
    store
      .gate_results
      .insert(&key, b"not-valid-json".to_vec())
      .expect("inject corrupt gate result");
    let err = store
      .read_gate_result("corrupt-gate", 2)
      .expect_err("corrupt gate result must fail");
    assert!(matches!(
      err,
      FjallStoreError::StorageCorruptionDetected { seq: 0, .. }
    ));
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

  // §21 lock protocol completion (cl-168p): owner-token authority, CAS
  // lost-update prevention, expiry-during-command, release-on-error, and the
  // atomic lock+events+derived decision batch.

  /// §21 owner authority: a non-owner presenting a different `owner_token`
  /// must not release the lock; the stored record is untouched and the owner
  /// can still release it.
  #[test]
  fn release_with_wrong_owner_token_is_rejected() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = FjallEventStore::open(dir.path()).expect("open");
    let sid = "owner-release";
    let lock = store.acquire_session_lock(sid, 1111).expect("acquire");
    let mut imposter = lock.clone();
    imposter.owner_token = Uuid::new_v4().to_string();
    let err = store
      .release_session_lock(sid, &imposter)
      .expect_err("non-owner must not release");
    assert!(matches!(
      err,
      FjallStoreError::SessionLockOwnerMismatch { .. }
    ));
    // The live lock is still held by the original owner.
    let stored = store
      .read_session_lock(sid)
      .expect("read")
      .expect("still held");
    assert_eq!(stored.owner_token, lock.owner_token);
    // The owner releases successfully.
    store
      .release_session_lock(sid, &lock)
      .expect("owner release");
    assert!(store.read_session_lock(sid).expect("read").is_none());
  }

  /// §21 owner authority: a refresh presented by a non-owner token is rejected
  /// before any mutation is applied.
  #[test]
  fn refresh_with_wrong_owner_token_is_rejected() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = FjallEventStore::open(dir.path()).expect("open");
    let sid = "owner-refresh";
    let lock = store.acquire_session_lock(sid, 1111).expect("acquire");
    let mut imposter = lock.clone();
    imposter.owner_token = Uuid::new_v4().to_string();
    let err = store
      .refresh_session_lock(sid, &imposter, chrono::Duration::minutes(15))
      .expect_err("non-owner must not refresh");
    assert!(matches!(
      err,
      FjallStoreError::SessionLockOwnerMismatch { .. }
    ));
    // The stored record is unchanged (epoch not bumped).
    let stored = store.read_session_lock(sid).expect("read").expect("held");
    assert_eq!(stored.epoch, lock.epoch);
  }

  /// §8A.3: a lock that expired during the command fails closed with
  /// `SessionLockExpiredDuringCommand` instead of being refreshed.
  #[test]
  fn refresh_expired_lock_fails_with_expired_during_command() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = FjallEventStore::open(dir.path()).expect("open");
    let sid = "expired-refresh";
    let lock = store.acquire_session_lock(sid, 1111).expect("acquire");
    // Simulate the lock expiring mid-command: rewrite the stored record with a
    // past expiry while keeping owner_token and epoch so authority and CAS pass.
    let key = session_key_prefix(sid);
    let mut expired = lock.clone();
    expired.expires_at = (Utc::now() - chrono::Duration::minutes(5)).to_rfc3339();
    let value = serde_json::to_vec(&expired).expect("serialize");
    store
      .locks
      .insert(&key, value)
      .expect("inject expired lock");
    let err = store
      .refresh_session_lock(sid, &lock, chrono::Duration::minutes(15))
      .expect_err("expired lock must fail the command");
    assert!(matches!(
      err,
      FjallStoreError::SessionLockExpiredDuringCommand { .. }
    ));
  }

  /// §21 CAS lost-update prevention: a refresh built on a stale epoch is
  /// rejected when a concurrent writer bumped the stored epoch in the meantime.
  #[test]
  fn refresh_stale_epoch_is_rejected_cas() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = FjallEventStore::open(dir.path()).expect("open");
    let sid = "cas-refresh";
    let lock = store.acquire_session_lock(sid, 1111).expect("acquire");
    let stale_epoch = lock.epoch;
    // Simulate a concurrent writer bumping the epoch between our read and commit.
    let key = session_key_prefix(sid);
    let mut concurrent = lock.clone();
    concurrent.epoch = stale_epoch + 1;
    let value = serde_json::to_vec(&concurrent).expect("serialize");
    store
      .locks
      .insert(&key, value)
      .expect("inject concurrent epoch bump");
    let err = store
      .refresh_session_lock(sid, &lock, chrono::Duration::minutes(15))
      .expect_err("stale epoch must be rejected");
    assert!(matches!(
      err,
      FjallStoreError::SessionLockCasConflict {
        expected_epoch,
        actual_epoch,
        ..
      } if expected_epoch == stale_epoch && actual_epoch == stale_epoch + 1
    ));
  }

  /// §21 owner refresh happy path: the epoch bumps, `refreshed_at` is stamped,
  /// and the expiry is extended.
  #[test]
  fn refresh_owner_bumps_epoch_and_extends_expiry() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = FjallEventStore::open(dir.path()).expect("open");
    let sid = "refresh-happy";
    let lock = store.acquire_session_lock(sid, 1111).expect("acquire");
    let original_epoch = lock.epoch;
    let refreshed = store
      .refresh_session_lock(sid, &lock, chrono::Duration::minutes(30))
      .expect("owner refresh");
    assert_eq!(refreshed.epoch, original_epoch + 1);
    assert!(refreshed.refreshed_at.is_some());
    let original_expiry =
      chrono::DateTime::parse_from_rfc3339(&lock.expires_at).expect("parse original");
    let new_expiry =
      chrono::DateTime::parse_from_rfc3339(&refreshed.expires_at).expect("parse refreshed");
    assert!(new_expiry > original_expiry);
    let stored = store.read_session_lock(sid).expect("read").expect("held");
    assert_eq!(stored.epoch, original_epoch + 1);
  }

  /// §21 release-on-error: a command that acquires the lock then fails
  /// mid-flight releases the lock via the guard's `Drop` even though no
  /// explicit release runs on the error path.
  #[test]
  fn guard_releases_lock_on_error_path() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = FjallEventStore::open(dir.path()).expect("open");
    let sid = "guard-error";
    let lock = store.acquire_session_lock(sid, 1111).expect("acquire");
    assert!(store.read_session_lock(sid).expect("read").is_some());
    let outcome: Result<(), FjallStoreError> = {
      let _guard = SessionLockGuard::new(&store, lock);
      // Mid-flight failure: the command returns Err without an explicit release.
      Err(FjallStoreError::StorageCorruptionDetected {
        seq: 0,
        reason: "injected mid-flight failure".to_string(),
      })
    };
    assert!(outcome.is_err());
    // The guard released the lock on drop despite the error path.
    assert!(store.read_session_lock(sid).expect("read").is_none());
  }

  /// §21 atomic batch: a lock acquire, its decision events and derived-index
  /// updates commit in ONE Fjall batch, so the lock record, events and derived
  /// state are never observed half-committed.
  #[test]
  fn atomic_batch_commits_lock_events_and_derived_together() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = FjallEventStore::open(dir.path()).expect("open");
    let sid = "atomic-batch";
    let event = EventEnvelope {
      session_id: sid.into(),
      seq: 1,
      event_id: "atomic-1".into(),
      event_type: "InterviewStarted".into(),
      payload: serde_json::json!({"kind": "session", "profile": "rust-cli"}),
      created_at: "2026-01-01T00:00:00Z".into(),
      idempotency_key: "atomic-start".into(),
      schema_version: "1.0.0".into(),
      actor: "System".into(),
      prev_event_hash: None,
      event_hash: None,
    };
    let derived = vec![DerivedIndexEntry {
      index: "session_state".into(),
      key: "state".into(),
      value: "Interviewing".into(),
    }];
    let plan = LockMutation::Acquire {
      owner_pid: 1111,
      ttl: chrono::Duration::minutes(15),
    };
    store
      .append_lock_decision_batch_sync_all(&plan, std::slice::from_ref(&event), &derived)
      .expect("atomic batch commit");
    // The lock record, the event and the derived entry are all committed.
    let lock = store
      .read_session_lock(sid)
      .expect("read")
      .expect("lock committed");
    assert_eq!(lock.session_id, sid);
    assert!(!lock.owner_token.is_empty());
    let events = store.load_events(sid).expect("load events");
    assert_eq!(events.len(), 1);
    let derived_key = derived_index_key(sid, event.seq, &derived[0]);
    assert!(store
      .derived_index
      .contains_key(&derived_key)
      .expect("derived read"));
  }

  /// §21 corrupt `expires_at`: a lock record whose `expires_at` is not valid
  /// RFC 3339 is corruption, not an expired lock; the mutating command fails
  /// closed with `StorageCorruptionDetected`.
  #[test]
  fn corrupt_expires_at_fails_acquire_with_storage_corruption() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = FjallEventStore::open(dir.path()).expect("open");
    let sid = "corrupt-expires";
    let key = session_key_prefix(sid);
    let corrupt = serde_json::json!({
      "session_id": sid,
      "owner_token": Uuid::new_v4().to_string(),
      "epoch": 1,
      "owner_token_hash": "deadbeef",
      "owner_pid": 1111,
      "hostname": "test-host",
      "acquired_at": "2026-01-01T00:00:00Z",
      "refreshed_at": null,
      "expires_at": "not-a-valid-rfc3339-timestamp",
      "schema_version": "1.0.0"
    });
    store
      .locks
      .insert(&key, serde_json::to_vec(&corrupt).expect("serialize"))
      .expect("inject corrupt expires_at");
    let err = store
      .acquire_session_lock(sid, 1111)
      .expect_err("corrupt expires_at must fail closed");
    assert!(matches!(
      err,
      FjallStoreError::StorageCorruptionDetected { seq: 0, .. }
    ));
  }

  /// §21 owner authority on acquire: a live lock held under a different
  /// `owner_token` rejects a second acquirer with `SessionLockConflict`
  /// regardless of pid or hostname.
  #[test]
  fn acquire_live_lock_held_by_other_token_is_rejected() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = FjallEventStore::open(dir.path()).expect("open");
    let sid = "conflict-acquire";
    let _lock = store.acquire_session_lock(sid, 1111).expect("acquire");
    let err = store
      .acquire_session_lock(sid, 2222)
      .expect_err("live lock must reject a second acquirer");
    assert!(matches!(err, FjallStoreError::SessionLockConflict { .. }));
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
      payload: serde_json::json!({"kind": "session", "profile": "rust-cli"}),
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
    let result = store.append_with_sync(std::slice::from_ref(&event), &[], None, |_| {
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

  /// §18A.1: an event value over the 1 `MiB` cap is rejected before commit and
  /// publishes nothing.
  #[test]
  fn oversized_event_value_is_rejected_before_commit() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let store = FjallEventStore::open(dir.path())?;
    let mut event = fixture();
    event.payload = serde_json::json!({"kind": "session", "blob": "x".repeat(1_048_577)});
    let error = store
      .append_event_sync_all(&event)
      .expect_err("oversized event");
    assert!(matches!(
      error,
      FjallStoreError::EventValueTooLarge { seq: 1, .. }
    ));
    assert!(store.load_events("base")?.is_empty());
    Ok(())
  }

  /// §18A.1: a payload violating `schemas/events.cue` fails closed at append
  /// with the named schema variant.
  #[test]
  fn invalid_payload_fails_closed_with_schema_error() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let store = FjallEventStore::open(dir.path())?;
    let mut event = fixture();
    event.payload = serde_json::json!({"kind": "answer", "question_kind": "wrong"});
    let error = store
      .append_event_sync_all(&event)
      .expect_err("invalid payload");
    assert!(matches!(
      error,
      FjallStoreError::EventPayloadSchemaInvalid { seq: 1, .. }
    ));
    Ok(())
  }

  /// §18A.1: a stored envelope whose `schema_hash` stamp does not match
  /// `schemas/events.cue` is rejected at load, after the hash chain passes.
  #[test]
  fn tampered_schema_hash_fails_at_load() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let store = FjallEventStore::open(dir.path())?;
    store.append_event_sync_all(&fixture())?;
    let sealed = seal_event(&fixture(), None)?;
    let tampered = StoredEvent {
      event: sealed,
      schema_hash: "sha256:0000000000000000000000000000000000000000000000000000000000000000"
        .to_string(),
    };
    store.overwrite_event_raw("base", 1, serde_json::to_vec(&tampered)?)?;
    let error = store.load_events("base").err();
    assert!(matches!(
      error,
      Some(FjallStoreError::EventPayloadSchemaInvalid { seq: 1, .. })
    ));
    Ok(())
  }

  /// §18A.2: decision events and their derived-index updates commit in ONE
  /// batch; the derived record carries the §18A.1 stored-value fields.
  #[test]
  fn decision_batch_applies_derived_index_in_one_batch() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let store = FjallEventStore::open(dir.path())?;
    let entry = DerivedIndexEntry {
      index: "session_state".into(),
      key: "base".into(),
      value: "interviewing".into(),
    };
    store.append_decision_batch_sync_all(
      std::slice::from_ref(&fixture()),
      std::slice::from_ref(&entry),
    )?;
    assert_eq!(store.load_events("base")?.len(), 1);
    let record = store
      .derived_index
      .get(derived_index_key("base", 1, &entry))?
      .expect("derived record");
    let record: serde_json::Value = serde_json::from_slice(record.as_ref())?;
    assert_eq!(record["value"], serde_json::json!("interviewing"));
    assert_eq!(record["source_seq"], serde_json::json!(1));
    assert_eq!(
      record["schema_version"],
      serde_json::json!(DERIVED_INDEX_SCHEMA_VERSION)
    );
    assert!(record["payload_hash"]
      .as_str()
      .is_some_and(|hash| hash.starts_with("sha256:")));
    Ok(())
  }

  /// §17A.9.1: an unknown payload.kind fails closed — the master doc's invalid
  /// example, a generic kind laundering untyped provider effects.
  #[test]
  fn unknown_payload_kind_is_rejected() {
    let error = validate_event_payload(
      "AiCallRequested",
      &serde_json::json!({"kind": "generic", "description": "trust me"}),
    )
    .expect_err("unknown kind");
    assert!(error.contains("generic"));
  }

  /// §19A.1: `kind` is required on every payload, including answers.
  #[test]
  fn payload_without_kind_is_rejected() {
    let error = validate_event_payload("UserAnswerRecorded", &serde_json::json!({"answer": "x"}))
      .expect_err("missing kind");
    assert!(error.contains("payload.kind is required"));
  }

  /// §19A: an answer payload is a closed union branch; an undeclared key fails
  /// closed instead of riding along as unvalidated data.
  #[test]
  fn answer_payload_rejects_undeclared_key() {
    let hash = format!("sha256:{}", "a".repeat(64));
    let error = validate_event_payload(
      "UserAnswerRecorded",
      &serde_json::json!({
        "kind": "answer",
        "question_id": "q-1",
        "question_kind": "normal",
        "normalized_answer_hash": hash,
        "supported_gate_ids": [],
        "smuggled": true,
      }),
    )
    .expect_err("undeclared key");
    assert!(error.contains("payload.smuggled is not a declared field"));
  }

  /// §19A: a required answer field may not be omitted.
  #[test]
  fn answer_payload_requires_question_id() {
    let hash = format!("sha256:{}", "a".repeat(64));
    let error = validate_event_payload(
      "UserAnswerRecorded",
      &serde_json::json!({
        "kind": "answer",
        "command": "interview answer",
        "question_kind": "normal",
        "normalized_answer_hash": hash,
        "supported_gate_ids": [],
      }),
    )
    .expect_err("missing question_id");
    assert!(error.contains("payload.question_id is required"));
  }

  /// §19A: a complete answer payload with declared keys passes.
  #[test]
  fn well_formed_answer_payload_is_accepted() {
    let hash = format!("sha256:{}", "a".repeat(64));
    validate_event_payload(
      "UserAnswerRecorded",
      &serde_json::json!({
        "kind": "answer",
        "command": "interview answer",
        "question_id": "q-1",
        "question_kind": "normal",
        "normalized_answer_hash": hash,
        "supported_gate_ids": ["ears"],
        "raw_answer_ref": "raw/answer-1",
      }),
    )
    .expect("well formed answer");
  }

  /// §17A.9.1: a known kind that does not match the event type's closed-union
  /// branch fails closed.
  #[test]
  fn kind_event_type_mismatch_is_rejected() {
    let error = validate_event_payload("AiCallRequested", &serde_json::json!({"kind": "session"}))
      .expect_err("mismatched kind");
    assert!(error.contains("ai-call-requested"));
  }

  /// §17A.5: an event type outside the closed `#EventType` union fails replay
  /// instead of passing through as unconstrained vocabulary.
  #[test]
  fn unknown_event_type_is_rejected() {
    let error = validate_event_payload("BogusEvent", &serde_json::json!({"kind": "session"}))
      .expect_err("unknown event type");
    assert!(error.contains("BogusEvent"));
  }

  /// §17A.9.1: every member of the closed union accepts its own kind — the
  /// runtime mapping stays in agreement with `schemas/events.cue`.
  #[test]
  fn every_closed_union_pair_is_accepted() {
    assert!(!EVENT_TYPE_KINDS.is_empty());
    for (event_type, kind) in EVENT_TYPE_KINDS {
      let payload = if *kind == "answer" {
        serde_json::json!({
          "kind": "answer",
          "command": "interview answer",
          "question_id": "q-1",
          "question_kind": "normal",
          "normalized_answer_hash": format!("sha256:{}", "a".repeat(64)),
          "supported_gate_ids": [],
        })
      } else if *kind == "ai-call-requested" {
        serde_json::json!({
          "kind": "ai-call-requested",
          "prompt_hash": format!("sha256:{}", "b".repeat(64)),
          "secret_scan_result": "pass",
        })
      } else {
        serde_json::json!({"kind": kind})
      };
      assert!(
        validate_event_payload(event_type, &payload).is_ok(),
        "event_type {event_type} must accept kind {kind}"
      );
    }
  }

  /// §17A.5/§17A.9.1: the store rejects a mismatched envelope at append, and
  /// a tampered unknown event type fails replay with the schema variant.
  #[test]
  fn closed_union_violations_fail_append_and_replay() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let store = FjallEventStore::open(dir.path())?;
    let mut mismatched = fixture();
    mismatched.payload = serde_json::json!({"kind": "gate"});
    let error = store
      .append_event_sync_all(&mismatched)
      .expect_err("mismatched kind");
    assert!(matches!(
      error,
      FjallStoreError::EventPayloadSchemaInvalid { seq: 1, .. }
    ));
    assert!(store.load_events("base")?.is_empty());

    let mut tampered = fixture();
    tampered.event_type = "BogusEvent".to_string();
    tampered.payload = serde_json::json!({"kind": "session"});
    let stored = StoredEvent {
      event: seal_event(&tampered, None)?,
      schema_hash: events_schema_hash(),
    };
    store.overwrite_event_raw("base", 1, serde_json::to_vec(&stored)?)?;
    let error = store.load_events("base").err();
    assert!(matches!(
      error,
      Some(FjallStoreError::EventPayloadSchemaInvalid { seq: 1, .. })
    ));
    Ok(())
  }
}
