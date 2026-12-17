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
  path::{Path, PathBuf},
  sync::{LazyLock, Mutex},
};

use chrono::{DateTime, SecondsFormat, TimeDelta, Utc};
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
const DEFAULT_LOCK_TTL: TimeDelta = TimeDelta::minutes(15);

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

fn parse_cursor(cursor: &str) -> Result<(DateTime<Utc>, &str), FjallStoreError> {
  if cursor.len() > 512 {
    return Err(FjallStoreError::InvalidPage);
  }
  let (stamp, id) = cursor
    .split_once('/')
    .filter(|(_, id)| !id.is_empty() && !id.chars().any(|c| c.is_whitespace() || c.is_control()))
    .ok_or(FjallStoreError::InvalidPage)?;
  let instant = DateTime::parse_from_rfc3339(stamp)
    .ok()
    .filter(|instant| {
      instant.offset().local_minus_utc() == 0
        && instant.to_rfc3339_opts(SecondsFormat::AutoSi, stamp.ends_with('Z')) == stamp
    })
    .ok_or(FjallStoreError::InvalidPage)?;
  Ok((instant.to_utc(), id))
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

  #[error("session lock {session_id} is already held by {holder} until {expires_at}")]
  SessionLockAlreadyHeld {
    session_id: String,
    holder: String,
    expires_at: String,
  },

  /// §21: a non-owner presented an `owner_token` that does not match the stored
  /// lock record. The token is the sole owner authority; `owner_pid` and
  /// `hostname` are diagnostic and never grant release/refresh rights.
  #[error("session lock {session_id} is owned by another writer")]
  SessionLockOwnerMismatch {
    session_id: String,
    attempted_owner_token: String,
  },

  /// §8A.3: the lock expired during a command before commit. The command fails
  /// with this error and appends no mutation events; the caller must re-acquire.
  #[error("session lock for {session_id} expired during the command at {expired_at}")]
  SessionLockExpiredDuringCommand {
    session_id: String,
    owner_token: String,
    expired_at: String,
  },

  /// §21: the lock refresh could not be applied (no lock held, or the record
  /// moved out from under the mutation).
  #[error("session lock refresh failed for {session_id}: {reason}")]
  SessionLockRefreshFailed {
    session_id: String,
    owner_token: String,
    reason: String,
  },

  /// §21: the observed wall clock moved backwards between mutation planning and commit.
  #[error("clock moved backwards between lock validation and commit: observed {observed_at} before {previous_observed_at}")]
  ClockMovedBackwards {
    previous_observed_at: String,
    observed_at: String,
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

impl FjallStoreError {
  /// §21/§24: retain the typed lock failure at command and provider boundaries.
  #[must_use]
  pub fn domain_lock_error(&self) -> Option<crate::domain::error::ClarityError> {
    use crate::domain::error::ClarityError;

    Some(match self {
      Self::SessionLockAlreadyHeld {
        session_id,
        holder,
        expires_at,
      } => ClarityError::SessionLockAlreadyHeld {
        session_id: session_id.clone(),
        holder: holder.clone(),
        expires_at: expires_at.clone(),
      },
      Self::SessionLockOwnerMismatch {
        session_id,
        attempted_owner_token,
      } => ClarityError::SessionLockOwnerMismatch {
        session_id: session_id.clone(),
        attempted_owner_token: attempted_owner_token.clone(),
      },
      Self::SessionLockExpiredDuringCommand {
        session_id,
        owner_token,
        expired_at,
      } => ClarityError::SessionLockExpiredDuringCommand {
        session_id: session_id.clone(),
        owner_token: owner_token.clone(),
        expired_at: expired_at.clone(),
      },
      Self::SessionLockRefreshFailed {
        session_id,
        owner_token,
        reason,
      } => ClarityError::SessionLockRefreshFailed {
        session_id: session_id.clone(),
        owner_token: owner_token.clone(),
        reason: reason.clone(),
      },
      Self::ClockMovedBackwards {
        previous_observed_at,
        observed_at,
      } => ClarityError::ClockMovedBackwards {
        previous_observed_at: previous_observed_at.clone(),
        observed_at: observed_at.clone(),
      },
      Self::DatabaseAlreadyOpen { path, pid_hint } => ClarityError::DatabaseAlreadyOpen {
        path: path.clone(),
        pid_hint: *pid_hint,
      },
      _ => return None,
    })
  }
}

impl From<FjallStoreError> for crate::domain::error::ClarityError {
  fn from(error: FjallStoreError) -> Self {
    error
      .domain_lock_error()
      .unwrap_or_else(|| Self::Internal(error.to_string()))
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
/// the compare-and-set version: each acquire or refresh increments it. A
/// stale snapshot cannot overwrite or release a more recent lock.
///
/// `session_id`, `owner_token`, `epoch` and `refreshed_at` are `serde(default)`
/// so lock records written before §21 (which carried only the hash/pid/hostname
/// and timestamps) still decode; legacy records have the nil token and epoch
/// 0 until they expire and can be replaced by a fresh owner.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionLock {
  /// §21: the session this lock guards (diagnostic; the keyspace key is the
  /// authoritative binding).
  #[serde(default)]
  pub session_id: String,
  /// §21: only this token may authorize refresh or release.
  #[serde(default, deserialize_with = "decode_owner_token")]
  pub owner_token: Uuid,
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
  root: PathBuf,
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
  if value.len() > MAX_LOCK_VALUE_BYTES {
    return Err(FjallStoreError::StorageCorruptionDetected {
      seq: 0,
      reason: "stored lock exceeds the locks keyspace value cap".to_string(),
    });
  }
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

fn decode_owner_token<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Uuid, D::Error> {
  let encoded = String::deserialize(deserializer)?;
  if encoded.is_empty() {
    return Ok(Uuid::nil());
  }
  Uuid::parse_str(&encoded).map_err(serde::de::Error::custom)
}

impl SessionLock {
  /// A decoded lock expires at its recorded deadline, including subsecond precision.
  #[must_use]
  pub fn is_expired_at(&self, now: DateTime<Utc>) -> bool {
    DateTime::parse_from_rfc3339(&self.expires_at).is_ok_and(|instant| instant <= now)
  }

  fn payload(&self) -> serde_json::Value {
    serde_json::json!({
      "kind": "lock",
      "owner_token_hash": self.owner_token_hash,
      "acquired_at": self.acquired_at,
      "expires_at": self.expires_at,
      "hostname_hash": canonical_sha256(self.hostname.as_bytes()),
      "pid_hint": self.owner_pid,
      "compare_and_set_result": "accepted",
    })
  }
}

fn ensure_lock_clock(
  previous: DateTime<Utc>,
  observed: DateTime<Utc>,
) -> Result<(), FjallStoreError> {
  if observed < previous {
    return Err(FjallStoreError::ClockMovedBackwards {
      previous_observed_at: previous.to_rfc3339(),
      observed_at: observed.to_rfc3339(),
    });
  }
  Ok(())
}

fn ensure_acquirable(
  session_id: &str,
  stored: Option<&SessionLock>,
  now: DateTime<Utc>,
) -> Result<(), FjallStoreError> {
  if let Some(lock) = stored.filter(|lock| !lock.is_expired_at(now)) {
    return Err(FjallStoreError::SessionLockAlreadyHeld {
      session_id: session_id.to_string(),
      holder: format!("pid {} on {}", lock.owner_pid, lock.hostname),
      expires_at: lock.expires_at.clone(),
    });
  }
  Ok(())
}

fn next_lock_epoch(epoch: u64) -> Result<u64, FjallStoreError> {
  epoch
    .checked_add(1)
    .ok_or_else(|| FjallStoreError::StorageCorruptionDetected {
      seq: 0,
      reason: "session lock epoch overflow".to_string(),
    })
}

fn lock_deadline(now: DateTime<Utc>, ttl: TimeDelta) -> Result<String, FjallStoreError> {
  now
    .checked_add_signed(ttl)
    .map(|expires_at| expires_at.to_rfc3339())
    .ok_or_else(|| FjallStoreError::StorageCorruptionDetected {
      seq: 0,
      reason: "session lock expiry exceeds clock range".to_string(),
    })
}

/// §21: stage a new owner and CAS epoch for an absent or expired lock.
fn compute_acquire(
  session_id: &str,
  owner_pid: u32,
  stored: Option<&SessionLock>,
  now: DateTime<Utc>,
  ttl: TimeDelta,
) -> Result<SessionLock, FjallStoreError> {
  ensure_acquirable(session_id, stored, now)?;
  let owner_token = Uuid::new_v4();
  let mut hostname = std::env::var("HOSTNAME").unwrap_or_else(|_| "unknown".to_string());
  hostname.truncate(hostname.floor_char_boundary(MAX_LOCK_HOSTNAME_BYTES));
  Ok(SessionLock {
    session_id: session_id.into(),
    epoch: next_lock_epoch(stored.map_or(0, |lock| lock.epoch))?,
    owner_token,
    owner_token_hash: canonical_sha256(owner_token.as_bytes()),
    owner_pid,
    hostname,
    acquired_at: now.to_rfc3339(),
    refreshed_at: None,
    expires_at: lock_deadline(now, ttl)?,
    schema_version: LOCK_SCHEMA_VERSION.into(),
  })
}

/// §21 release-on-error guard.
///
/// Holds an acquired session lock and releases it when the guard drops — on
/// every return path, including `?` error propagation and panics. A command
/// that fails mid-flight must not leave the lock held (§8A.2 abort row commits
/// `SessionLockReleased`; this is the error-path equivalent). Release errors
/// are best-effort because `Drop` cannot return them.
pub struct SessionLockGuard<'a> {
  store: &'a FjallEventStore,
  lock: SessionLock,
}

impl SessionLockGuard<'_> {
  fn validate_events(&self, events: &[EventEnvelope]) -> Result<(), FjallStoreError> {
    if events
      .iter()
      .any(|event| event.session_id != self.lock.session_id)
    {
      return Err(FjallStoreError::InvalidBatch);
    }
    Ok(())
  }

  /// Append decision events and derived-index entries in ONE Fjall batch while
  /// refreshing the lock this guard holds (§21). The CAS expects the guard's
  /// current epoch; on success the guard adopts the refreshed record.
  ///
  /// # Errors
  ///
  /// Rejects stale, expired, or foreign locks and failed event batches.
  pub fn append_refreshing(
    &mut self,
    events: &[EventEnvelope],
    derived: &[DerivedIndexEntry],
  ) -> Result<(), FjallStoreError> {
    self.validate_events(events)?;
    let mutation = LockMutation::Refresh {
      owner_token: self.lock.owner_token,
      expected_epoch: self.lock.epoch,
      ttl: DEFAULT_LOCK_TTL,
    };
    self.lock = self
      .store
      .append_lock_decision_batch_sync_all(&mutation, events, derived)?;
    Ok(())
  }
}

impl Drop for SessionLockGuard<'_> {
  fn drop(&mut self) {
    if let Err(error) = self.store.release_session_lock(&self.lock) {
      tracing::debug!(session_id = %self.lock.session_id, %error, "session lock cleanup did not run");
    }
  }
}

/// §21: a committed acquire or refresh always returns its record; a missing one
/// is corruption to fail closed on, never a panic.
fn lock_record_missing() -> FjallStoreError {
  FjallStoreError::StorageCorruptionDetected {
    seq: 0,
    reason: "session lock record missing after a committed lock mutation".to_string(),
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
#[derive(Clone, Copy)]
enum LockMutation {
  Acquire {
    owner_pid: u32,
    ttl: TimeDelta,
  },
  /// Abort acquires authority for the decision but releases it in that batch.
  AcquireAndRelease,
  Refresh {
    owner_token: Uuid,
    expected_epoch: u64,
    ttl: TimeDelta,
  },
}

struct SessionLockPlan {
  mutation: LockMutation,
  previous: Option<SessionLock>,
  authority: SessionLock,
  observed_at: DateTime<Utc>,
}

impl LockMutation {
  fn plan(
    self,
    session_id: &str,
    stored: Option<&SessionLock>,
    now: DateTime<Utc>,
  ) -> Result<SessionLock, FjallStoreError> {
    match self {
      Self::Acquire { owner_pid, ttl } => compute_acquire(session_id, owner_pid, stored, now, ttl),
      Self::AcquireAndRelease => compute_acquire(
        session_id,
        std::process::id(),
        stored,
        now,
        DEFAULT_LOCK_TTL,
      ),
      Self::Refresh {
        owner_token,
        expected_epoch,
        ttl,
      } => {
        let existing = owned_live_lock(session_id, stored, owner_token, expected_epoch, now)?;
        Ok(SessionLock {
          epoch: next_lock_epoch(existing.epoch)?,
          expires_at: lock_deadline(now, ttl)?,
          refreshed_at: Some(now.to_rfc3339()),
          schema_version: LOCK_SCHEMA_VERSION.to_string(),
          ..existing.clone()
        })
      }
    }
  }
}

impl SessionLockPlan {
  fn audit_event(&self, event: &EventEnvelope) -> Option<EventEnvelope> {
    let matches_mutation = match self.mutation {
      LockMutation::Acquire { .. } => event.event_type == "SessionLockAcquired",
      LockMutation::AcquireAndRelease => event.event_type == "SessionLockReleased",
      LockMutation::Refresh { .. } => event.event_type == "SessionLockRefreshed",
    };
    matches_mutation.then(|| {
      let mut payload = self.authority.payload();
      match self.mutation {
        LockMutation::AcquireAndRelease => {
          payload["released_at"] = serde_json::json!(self.observed_at.to_rfc3339());
        }
        LockMutation::Refresh { .. } => {
          payload["refreshed_at"] = serde_json::json!(self.authority.refreshed_at);
        }
        LockMutation::Acquire { .. } => {}
      }
      EventEnvelope {
        payload,
        ..event.clone()
      }
    })
  }

  fn stage(
    &self,
    locks: &fjall::Keyspace,
    batch: &mut fjall::OwnedWriteBatch,
  ) -> Result<(), FjallStoreError> {
    let key = session_key_prefix(&self.authority.session_id);
    if matches!(self.mutation, LockMutation::AcquireAndRelease) {
      batch.remove(locks, key);
    } else {
      let value =
        serde_json::to_vec(&self.authority).map_err(|error| FjallStoreError::Serialization {
          message: error.to_string(),
        })?;
      if value.len() > MAX_LOCK_VALUE_BYTES {
        return Err(FjallStoreError::LockValueTooLarge {
          size_bytes: value.len(),
        });
      }
      batch.insert(locks, key, value);
    }
    Ok(())
  }

  fn validate_commit(
    &self,
    current: Option<&SessionLock>,
    now: DateTime<Utc>,
  ) -> Result<(), FjallStoreError> {
    ensure_lock_clock(self.observed_at, now)?;
    let lock = &self.authority;
    let session_id = &lock.session_id;
    match self.mutation {
      LockMutation::Acquire { .. } | LockMutation::AcquireAndRelease => {
        ensure_acquirable(session_id, current, now)?;
      }
      LockMutation::Refresh {
        owner_token,
        expected_epoch,
        ..
      } => {
        owned_live_lock(session_id, current, owner_token, expected_epoch, now)?;
      }
    }
    if self.previous.as_ref() != current {
      return Err(FjallStoreError::SessionLockRefreshFailed {
        session_id: session_id.clone(),
        owner_token: lock.owner_token.to_string(),
        reason: "lock changed during the event batch".to_string(),
      });
    }
    ensure_live_lock(session_id, lock, now)
  }
}

fn check_owner(
  session_id: &str,
  existing: &SessionLock,
  owner_token: Uuid,
  expected_epoch: u64,
) -> Result<(), FjallStoreError> {
  if existing.owner_token != owner_token {
    return Err(FjallStoreError::SessionLockOwnerMismatch {
      session_id: session_id.to_string(),
      attempted_owner_token: owner_token.to_string(),
    });
  }
  if existing.epoch != expected_epoch {
    return Err(FjallStoreError::SessionLockRefreshFailed {
      session_id: session_id.to_string(),
      owner_token: owner_token.to_string(),
      reason: format!(
        "stale lock epoch: expected {expected_epoch}, found {}",
        existing.epoch
      ),
    });
  }
  Ok(())
}

fn ensure_live_lock(
  session_id: &str,
  lock: &SessionLock,
  now: DateTime<Utc>,
) -> Result<(), FjallStoreError> {
  if lock.is_expired_at(now) {
    return Err(FjallStoreError::SessionLockExpiredDuringCommand {
      session_id: session_id.to_string(),
      owner_token: lock.owner_token.to_string(),
      expired_at: lock.expires_at.clone(),
    });
  }
  Ok(())
}

fn owned_live_lock<'a>(
  session_id: &str,
  stored: Option<&'a SessionLock>,
  owner_token: Uuid,
  expected_epoch: u64,
  now: DateTime<Utc>,
) -> Result<&'a SessionLock, FjallStoreError> {
  let existing = stored.ok_or_else(|| FjallStoreError::SessionLockRefreshFailed {
    session_id: session_id.to_string(),
    owner_token: owner_token.to_string(),
    reason: "no lock is held".to_string(),
  })?;
  check_owner(session_id, existing, owner_token, expected_epoch)?;
  ensure_live_lock(session_id, existing, now)?;
  Ok(existing)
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
    let root = path_ref
      .canonicalize()
      .map_err(|error| FjallStoreError::Fjall {
        message: error.to_string(),
      })?;
    Ok(Self {
      root,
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

  pub(crate) fn root(&self) -> &Path {
    &self.root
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
    self
      .append_with_sync(events, &[], None, Utc::now, |db| {
        db.persist(fjall::PersistMode::SyncAll)
      })
      .map(|_| ())
  }

  fn append_lock_decision_batch_sync_all(
    &self,
    mutation: &LockMutation,
    events: &[EventEnvelope],
    derived: &[DerivedIndexEntry],
  ) -> Result<SessionLock, FjallStoreError> {
    self
      .append_with_sync(events, derived, Some(mutation), Utc::now, |db| {
        db.persist(fjall::PersistMode::SyncAll)
      })?
      .ok_or_else(lock_record_missing)
  }

  /// Acquire the session lock and commit `events` plus their derived-index
  /// entries in ONE Fjall batch (§21), returning a guard that releases the lock
  /// on drop. The owner is this process and the TTL is 15 minutes.
  ///
  /// # Errors
  ///
  /// [`FjallStoreError::SessionLockAlreadyHeld`] when a live lock is held by
  /// another owner, or any rejection of the lock-plus-events commit.
  pub fn append_acquiring_lock_sync_all(
    &self,
    events: &[EventEnvelope],
    derived: &[DerivedIndexEntry],
  ) -> Result<SessionLockGuard<'_>, FjallStoreError> {
    let mutation = LockMutation::Acquire {
      owner_pid: std::process::id(),
      ttl: DEFAULT_LOCK_TTL,
    };
    let lock = self.append_lock_decision_batch_sync_all(&mutation, events, derived)?;
    Ok(SessionLockGuard { store: self, lock })
  }

  /// Commit an abort decision under fresh lock authority without leaving a
  /// lock held. The release event and removal of any expired lock are atomic.
  ///
  /// # Errors
  ///
  /// Rejects a live lock held by another command and failed event batches.
  pub fn append_abort_sync_all(
    &self,
    events: &[EventEnvelope],
    derived: &[DerivedIndexEntry],
  ) -> Result<(), FjallStoreError> {
    self
      .append_lock_decision_batch_sync_all(&LockMutation::AcquireAndRelease, events, derived)
      .map(|_| ())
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

  // Keep commit-boundary time and persistence injectable for fault tests.
  #[allow(clippy::too_many_lines, clippy::too_many_arguments)]
  fn append_with_sync(
    &self,
    events: &[EventEnvelope],
    derived: &[DerivedIndexEntry],
    mutation: Option<&LockMutation>,
    clock: impl Fn() -> DateTime<Utc>,
    sync: impl FnOnce(&fjall::Database) -> Result<(), fjall::Error>,
  ) -> Result<Option<SessionLock>, FjallStoreError> {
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
    let lock_plan = if let Some(mutation) = mutation {
      Some(self.plan_lock(&event.session_id, *mutation, clock())?)
    } else {
      // Direct fixture/import appends carry no owner authority and must not
      // write through a live lock acquired by another caller on this handle.
      ensure_acquirable(
        &event.session_id,
        self.load_lock_record(&event.session_id)?.as_ref(),
        clock(),
      )?;
      None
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
      // Bind reducer-emitted lock audit events to the actual authority rather
      // than persisting speculative owner information from the caller.
      let lock_event = lock_plan.as_ref().and_then(|plan| plan.audit_event(item));
      let item = lock_event.as_ref().unwrap_or(item);
      // §18A.1/§17A.5: payloads are validated against `schemas/events.cue`
      // (closed event union + kind constraints) before anything is committed.
      validate_current_event_payload(&item.event_type, &item.payload).map_err(|reason| {
        FjallStoreError::EventPayloadSchemaInvalid {
          seq: item.seq,
          reason,
        }
      })?;
      self.stage_bd_mapping(&mut batch, item)?;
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
    if let Some(plan) = &lock_plan {
      plan.stage(&self.locks, &mut batch)?;
      let current = self.load_lock_record(&event.session_id)?;
      plan.validate_commit(current.as_ref(), clock())?;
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
    Ok(lock_plan.map(|plan| plan.authority))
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
    let _writable = self
      .writer
      .lock()
      .map_err(|_| FjallStoreError::WriterUnavailable)?;
    self.load_lock_record(session_id)
  }

  fn load_lock_record(&self, session_id: &str) -> Result<Option<SessionLock>, FjallStoreError> {
    self
      .locks
      .get(session_key_prefix(session_id))?
      .map(|value| decode_lock(value.as_ref()))
      .transpose()
  }

  fn plan_lock(
    &self,
    session_id: &str,
    mutation: LockMutation,
    now: DateTime<Utc>,
  ) -> Result<SessionLockPlan, FjallStoreError> {
    let previous = self.load_lock_record(session_id)?;
    let authority = mutation.plan(session_id, previous.as_ref(), now)?;
    Ok(SessionLockPlan {
      mutation,
      previous,
      authority,
      observed_at: now,
    })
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
  fn release_session_lock(&self, expected: &SessionLock) -> Result<(), FjallStoreError> {
    let session_id = &expected.session_id;
    let key = session_key_prefix(session_id);
    let mut writable = self
      .writer
      .lock()
      .map_err(|_| FjallStoreError::WriterUnavailable)?;
    if !*writable {
      return Err(FjallStoreError::WriterUnavailable);
    }
    // An expired owner may clean up its own record, but cannot remove a
    // replacement owner or any newer epoch.
    let Some(existing) = self.load_lock_record(session_id)? else {
      return Ok(());
    };
    check_owner(session_id, &existing, expected.owner_token, expected.epoch)?;
    if let Err(error) = self
      .locks
      .remove(&key)
      .and_then(|()| self.db.persist(fjall::PersistMode::SyncAll))
    {
      *writable = false;
      drop(writable);
      return Err(error.into());
    }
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

  fn stage_bd_mapping(
    &self,
    batch: &mut fjall::OwnedWriteBatch,
    receipt: &EventEnvelope,
  ) -> Result<(), FjallStoreError> {
    if !matches!(
      receipt.event_type.as_str(),
      "BdBeadCreated" | "BdBeadSkippedExisting"
    ) {
      return Ok(());
    }
    let field = |name: &str| {
      receipt
        .payload
        .get(name)
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| FjallStoreError::EventPayloadSchemaInvalid {
          seq: receipt.seq,
          reason: format!("{} requires a nonempty {name}", receipt.event_type),
        })
    };
    let local_id = field("local_bead_id")?;
    let value = encode_bd_mapping(
      local_id,
      field("bd_id")?,
      field("content_hash")?,
      &receipt.created_at,
    )?;
    batch.insert(
      &self.bd_mappings,
      bd_mapping_key(&receipt.session_id, local_id),
      value,
    );
    Ok(())
  }

  /// §18A.1: persist the local-bead-to-bd mapping under the `bd_mappings`
  /// keyspace, keyed by `[session_id_hash_16 | local_bead_id_hash_16]`.
  ///
  /// # Errors
  ///
  /// Returns [`FjallStoreError::BdMappingValueTooLarge`] when the record exceeds
  /// the 64 `KiB` cap, or a storage error on serialization/write failure.
  pub fn backfill_bd_mapping(
    &self,
    session_id: &str,
    local_bead_id: &str,
    bd_id: &str,
    content_hash: &str,
  ) -> Result<(), FjallStoreError> {
    let key = bd_mapping_key(session_id, local_bead_id);
    let mut writable = self
      .writer
      .lock()
      .map_err(|_| FjallStoreError::WriterUnavailable)?;
    if !*writable {
      return Err(FjallStoreError::WriterUnavailable);
    }
    if self.bd_mappings.contains_key(&key)? {
      return Ok(());
    }
    let value = encode_bd_mapping(local_bead_id, bd_id, content_hash, &Utc::now().to_rfc3339())?;
    let persisted = self
      .bd_mappings
      .insert(key, value)
      .and_then(|()| self.db.persist(fjall::PersistMode::SyncAll));
    *writable = persisted.is_ok();
    drop(writable);
    persisted.map_err(FjallStoreError::from)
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
    if !(1..=1000).contains(&limit) {
      return Err(FjallStoreError::InvalidPage);
    }
    let after = after.map(parse_cursor).transpose()?;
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
      let at = DateTime::parse_from_rfc3339(&event.created_at)
        .map_err(|_| FjallStoreError::StorageCorruptionDetected {
          seq: event.seq,
          reason: "invalid session head timestamp".into(),
        })?
        .to_utc();
      if after.is_some_and(|upper| (at, event.session_id.as_str()) >= upper) {
        continue;
      }
      event.payload = serde_json::Value::Null;
      page.insert((at, std::mem::take(&mut event.session_id)), event);
      if page.len() > limit {
        more = true;
        page.pop_first();
      }
    }
    let next = page
      .first_key_value()
      .filter(|_| more)
      .map(|((at, id), _)| format!("{}/{id}", at.to_rfc3339_opts(SecondsFormat::AutoSi, true)));
    let heads = page
      .into_iter()
      .rev()
      .map(|((_, id), mut event)| {
        event.session_id = id;
        event
      })
      .collect();
    Ok((heads, next))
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
      let current_schema = stored_event.schema_hash == EVENTS_SCHEMA_HASH.as_str();
      if !current_schema && !PRIOR_EVENT_SCHEMA_HASHES.contains(&stored_event.schema_hash.as_str())
      {
        return Err(FjallStoreError::EventPayloadSchemaInvalid {
          seq: event.seq,
          reason: "stored schema_hash does not match schemas/events.cue".to_string(),
        });
      }
      let validate = if current_schema {
        validate_current_event_payload
      } else {
        validate_event_payload
      };
      validate(&event.event_type, &event.payload).map_err(|reason| {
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
pub struct BdMapping<S = String> {
  pub local_bead_id: S,
  pub bd_id: S,
  pub content_hash: S,
  pub schema_version: S,
  pub updated_at: S,
}

fn encode_bd_mapping(
  local_bead_id: &str,
  bd_id: &str,
  content_hash: &str,
  updated_at: &str,
) -> Result<Vec<u8>, FjallStoreError> {
  let value = serde_json::to_vec(&BdMapping {
    local_bead_id,
    bd_id,
    content_hash,
    schema_version: BD_MAPPING_SCHEMA_VERSION,
    updated_at,
  })
  .map_err(|error| FjallStoreError::Serialization {
    message: error.to_string(),
  })?;
  if value.len() > MAX_BD_MAPPING_VALUE_BYTES {
    return Err(FjallStoreError::BdMappingValueTooLarge {
      size_bytes: value.len(),
    });
  }
  Ok(value)
}

/// §18A.1 `bd_mappings` key: `[session_id_hash_16 | sha256(local_bead_id)[..16]]`.
#[must_use]
fn bd_mapping_key(session_id: &str, local_bead_id: &str) -> Vec<u8> {
  let mut key = session_key_prefix(session_id);
  let hash = Sha256::digest(local_bead_id.as_bytes());
  key.extend(hash.iter().copied().take(SESSION_HASH_BYTES));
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
  "sha256:552983610dd574619889c833eb7bf98cb295b2554c3a493255b30a7b4b33b67c",
  "sha256:5bfcea046309eaf3e49bad5595705494ed2f40420c2dd81c82fd871fd99fd48b",
  "sha256:cd2511ce9c762ad7e7510c44cc8da0c9b8403fef1ca892108111d1409dd475a9",
  "sha256:fbc39ca1cea78468c4a583759d0857d5388abe527e45001c94900f70431af0cd",
  "sha256:849b8a3c5a941182036a3940d756021fc7786db5c602b69ca4e2b5dd8d102a87",
  "sha256:b4f6c3b08af90e8de0690f4d987ab2c10940df4a3ff0600a9265abbe0964731b",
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
  ("RawExportFailed", "projection"),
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
      optional_str_array(object, "repair_questions")?;
      optional_str(object, "repair_question_id")?;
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
      optional_sha256(object, "content_hash")?;
      optional_u64(object, "size_bytes")?;
      optional_u64(object, "secrets_detected")?;
      optional_u64(object, "secrets_redacted")?;
      optional_bool(object, "consent_granted")?;
    }
    "lock" => {
      optional_str(object, "owner_token_hash")?;
      optional_str(object, "acquired_at")?;
      optional_str(object, "refreshed_at")?;
      optional_str(object, "released_at")?;
      optional_str(object, "expires_at")?;
      optional_sha256(object, "hostname_hash")?;
      optional_u64(object, "pid_hint")?;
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

fn validate_current_event_payload(
  event_type: &str,
  payload: &serde_json::Value,
) -> Result<(), String> {
  validate_event_payload(event_type, payload)?;
  match event_type {
    "BdEmitPartial" | "BdEmitCompleted" => validate_bd_summary(event_type, payload),
    "BdBeadSkippedExisting" => {
      if payload["result"] != "skipped"
        || !payload["bd_id"].is_string()
        || !payload["content_hash"].is_string()
      {
        return Err("skipped receipt requires a matching issue ID and content hash".into());
      }
      validate_bd_scan(&payload["scan_evidence"])
    }
    "BdBeadCreated" => payload
      .get("scan_evidence")
      .map_or(Ok(()), validate_bd_scan),
    _ => Ok(()),
  }
}

fn validate_bd_scan(evidence: &serde_json::Value) -> Result<(), String> {
  let evidence = evidence
    .as_object()
    .ok_or_else(|| "payload.scan_evidence must be an object".to_string())?;
  reject_unknown_keys(
    evidence,
    &[
      "bd_command_args_hash",
      "response_hash",
      "matching_issue_count",
    ],
  )?;
  required_sha256(evidence, "bd_command_args_hash")?;
  required_sha256(evidence, "response_hash")?;
  if evidence
    .get("matching_issue_count")
    .and_then(serde_json::Value::as_u64)
    != Some(1)
  {
    return Err("payload.scan_evidence must record exactly one matching issue".into());
  }
  Ok(())
}

fn validate_bd_summary(event_type: &str, payload: &serde_json::Value) -> Result<(), String> {
  if !payload["request_event_id"].is_string() {
    return Err("payload.request_event_id is required and must be a string".into());
  }
  for (list, count) in [
    ("succeeded_local_bead_ids", Some("created")),
    ("skipped_local_bead_ids", Some("skipped")),
    ("failed_local_bead_ids", Some("failed")),
    ("pending_local_bead_ids", None),
  ] {
    let ids = payload[list]
      .as_array()
      .filter(|ids| ids.iter().all(serde_json::Value::is_string))
      .ok_or_else(|| format!("payload.{list} is required and must be an array of strings"))?;
    if let Some(count) = count {
      let actual = payload[count]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok());
      if actual != Some(ids.len()) {
        return Err(format!(
          "payload.{count} must equal the number of IDs in {list}"
        ));
      }
    }
  }
  let completed = event_type == "BdEmitCompleted";
  if completed != (payload["failed"].as_u64() == Some(0))
    || (completed
      && payload["pending_local_bead_ids"]
        .as_array()
        .is_some_and(|ids| !ids.is_empty()))
  {
    return Err(format!("payload outcome does not match {event_type}"));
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
    let result = store.append_acquiring_lock_sync_all(&[lock_test_event(&big_sid, 1)], &[]);
    assert!(matches!(
      result,
      Err(FjallStoreError::LockValueTooLarge { .. })
    ));
    assert!(store.load_events(&big_sid).expect("load").is_empty());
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
      .backfill_bd_mapping("bd-sess", "bead-1", "bd-99", "sha256:abc")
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
    let result = store.append_acquiring_lock_sync_all(&[lock_test_event("corrupt-lock", 1)], &[]);
    assert!(matches!(
      result,
      Err(FjallStoreError::StorageCorruptionDetected { seq: 0, .. })
    ));
  }

  fn lock_test_event(sid: &str, seq: u64) -> EventEnvelope {
    EventEnvelope {
      session_id: sid.into(),
      seq,
      event_id: format!("{sid}-{seq}"),
      idempotency_key: format!("{sid}:{seq}"),
      ..fixture()
    }
  }

  fn overwrite_lock(store: &FjallEventStore, lock: &SessionLock) {
    store
      .locks
      .insert(
        session_key_prefix(&lock.session_id),
        serde_json::to_vec(lock).expect("serialize lock"),
      )
      .expect("write test lock");
  }

  #[test]
  fn lock_refresh_and_cleanup_reject_a_foreign_owner() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = FjallEventStore::open(dir.path()).expect("open");
    let sid = "owner-authority";
    let mut guard = store
      .append_acquiring_lock_sync_all(&[lock_test_event(sid, 1)], &[])
      .expect("acquire");
    let mut foreign = guard.lock.clone();
    foreign.owner_token = Uuid::nil();
    overwrite_lock(&store, &foreign);

    let err = guard
      .append_refreshing(&[lock_test_event(sid, 2)], &[])
      .expect_err("foreign lock");
    assert!(
      matches!(err, FjallStoreError::SessionLockOwnerMismatch { session_id, .. } if session_id == sid)
    );
    drop(guard);
    assert_eq!(store.read_session_lock(sid).expect("read"), Some(foreign));
    assert_eq!(store.load_events(sid).expect("load").len(), 1);
  }

  #[test]
  fn stale_epoch_cannot_refresh_or_release_newer_record() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = FjallEventStore::open(dir.path()).expect("open");
    let sid = "cas-refresh";
    let mut guard = store
      .append_acquiring_lock_sync_all(&[lock_test_event(sid, 1)], &[])
      .expect("acquire");
    let newer = SessionLock {
      epoch: guard.lock.epoch + 1,
      ..guard.lock.clone()
    };
    overwrite_lock(&store, &newer);

    let err = guard
      .append_refreshing(&[lock_test_event(sid, 2)], &[])
      .expect_err("stale lock");
    assert!(
      matches!(err, FjallStoreError::SessionLockRefreshFailed { reason, .. } if reason == "stale lock epoch: expected 1, found 2")
    );
    drop(guard);
    assert_eq!(store.read_session_lock(sid).expect("read"), Some(newer));
    assert_eq!(store.load_events(sid).expect("load").len(), 1);
  }

  #[test]
  fn expired_owner_cannot_refresh_or_remove_a_successor() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = FjallEventStore::open(dir.path()).expect("open");
    let sid = "expired-acquire";
    let mut first = store
      .append_acquiring_lock_sync_all(&[lock_test_event(sid, 1)], &[])
      .expect("acquire");
    let expired = SessionLock {
      expires_at: first.lock.acquired_at.clone(),
      ..first.lock.clone()
    };
    overwrite_lock(&store, &expired);

    let next = lock_test_event(sid, 2);
    let err = first
      .append_refreshing(std::slice::from_ref(&next), &[])
      .expect_err("expired lock");
    assert!(
      matches!(err, FjallStoreError::SessionLockExpiredDuringCommand { expired_at, .. } if expired_at == expired.expires_at)
    );
    let mut successor = store
      .append_acquiring_lock_sync_all(&[next], &[])
      .expect("steal expired lock");
    assert_ne!(successor.lock.owner_token, expired.owner_token);
    assert_eq!(successor.lock.epoch, expired.epoch + 1);

    let third = lock_test_event(sid, 3);
    let err = first
      .append_refreshing(std::slice::from_ref(&third), &[])
      .expect_err("old owner");
    assert!(matches!(
      err,
      FjallStoreError::SessionLockOwnerMismatch { .. }
    ));
    drop(first);
    assert_eq!(
      store.read_session_lock(sid).expect("read").as_ref(),
      Some(&successor.lock)
    );
    successor
      .append_refreshing(&[third], &[])
      .expect("new owner can refresh");
    assert_eq!(store.load_events(sid).expect("load").len(), 3);
  }

  #[test]
  fn clock_regression_prevents_stale_lock_steal_and_event_commit() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = FjallEventStore::open(dir.path()).expect("open");
    let sid = "clock-backwards";
    let old = store
      .append_acquiring_lock_sync_all(&[lock_test_event(sid, 1)], &[])
      .expect("acquire");
    let deadline = old
      .lock
      .expires_at
      .parse::<DateTime<Utc>>()
      .expect("deadline");
    let commit_time = deadline - TimeDelta::milliseconds(1);
    let reading = std::cell::Cell::new(deadline);
    let result = store.append_with_sync(
      &[lock_test_event(sid, 2)],
      &[],
      Some(&LockMutation::Acquire {
        owner_pid: 1111,
        ttl: DEFAULT_LOCK_TTL,
      }),
      || reading.replace(commit_time),
      |db| db.persist(fjall::PersistMode::SyncAll),
    );
    assert!(
      matches!(result, Err(FjallStoreError::ClockMovedBackwards { previous_observed_at, observed_at })
      if previous_observed_at == deadline.to_rfc3339() && observed_at == commit_time.to_rfc3339())
    );
    assert_eq!(
      store.read_session_lock(sid).expect("read").as_ref(),
      Some(&old.lock)
    );
    assert_eq!(store.load_events(sid).expect("load").len(), 1);
  }

  #[test]
  fn refresh_live_at_planning_but_expired_at_commit_is_rejected() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = FjallEventStore::open(dir.path()).expect("open");
    let sid = "refresh-commit-expiry";
    let old = store
      .append_acquiring_lock_sync_all(&[lock_test_event(sid, 1)], &[])
      .expect("acquire");
    let deadline = old
      .lock
      .expires_at
      .parse::<DateTime<Utc>>()
      .expect("deadline");
    let reading = std::cell::Cell::new(deadline - TimeDelta::milliseconds(1));
    let result = store.append_with_sync(
      &[lock_test_event(sid, 2)],
      &[],
      Some(&LockMutation::Refresh {
        owner_token: old.lock.owner_token,
        expected_epoch: old.lock.epoch,
        ttl: DEFAULT_LOCK_TTL,
      }),
      || reading.replace(deadline),
      |db| db.persist(fjall::PersistMode::SyncAll),
    );
    assert!(
      matches!(result, Err(FjallStoreError::SessionLockExpiredDuringCommand { expired_at, .. }) if expired_at == old.lock.expires_at)
    );
    assert_eq!(
      store.read_session_lock(sid).expect("read").as_ref(),
      Some(&old.lock)
    );
    assert_eq!(store.load_events(sid).expect("load").len(), 1);
  }

  #[test]
  fn epoch_overflow_prevents_refresh_and_takeover() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = FjallEventStore::open(dir.path()).expect("open");
    let sid = "lock-epoch-overflow";
    let mut old = store
      .append_acquiring_lock_sync_all(&[lock_test_event(sid, 1)], &[])
      .expect("acquire");
    old.lock.epoch = u64::MAX;
    overwrite_lock(&store, &old.lock);
    let next = lock_test_event(sid, 2);
    let err = old
      .append_refreshing(std::slice::from_ref(&next), &[])
      .expect_err("epoch exhausted");
    assert!(
      matches!(err, FjallStoreError::StorageCorruptionDetected { reason, .. } if reason == "session lock epoch overflow")
    );
    old.lock.expires_at.clone_from(&old.lock.acquired_at);
    overwrite_lock(&store, &old.lock);
    let result = store.append_acquiring_lock_sync_all(&[next], &[]);
    assert!(
      matches!(result, Err(FjallStoreError::StorageCorruptionDetected { reason, .. }) if reason == "session lock epoch overflow")
    );
    assert_eq!(
      store.read_session_lock(sid).expect("read").as_ref(),
      Some(&old.lock)
    );
    assert_eq!(store.load_events(sid).expect("load").len(), 1);
  }

  #[test]
  fn guard_does_not_clear_lock_after_uncertain_refresh() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = FjallEventStore::open(dir.path()).expect("open");
    let sid = "guard-unknown-refresh";
    let guard = store
      .append_acquiring_lock_sync_all(&[lock_test_event(sid, 1)], &[])
      .expect("acquire");
    let result = store.append_with_sync(
      &[lock_test_event(sid, 2)],
      &[],
      Some(&LockMutation::Refresh {
        owner_token: guard.lock.owner_token,
        expected_epoch: guard.lock.epoch,
        ttl: DEFAULT_LOCK_TTL,
      }),
      Utc::now,
      |_| Err(std::io::Error::other("injected sync failure").into()),
    );
    assert!(matches!(
      result,
      Err(FjallStoreError::CommitOutcomeUnknown {
        previous: 1,
        attempted: 2,
        ..
      })
    ));
    let seen = store
      .read_session_lock(sid)
      .expect("read")
      .expect("refreshed lock");
    assert_eq!(seen.epoch, guard.lock.epoch + 1);
    drop(guard);
    assert_eq!(store.read_session_lock(sid).expect("read"), Some(seen));
    assert_eq!(store.load_events(sid).expect("load").len(), 2);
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
    assert!(!lock.owner_token.is_nil());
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
    let result = store.append_acquiring_lock_sync_all(&[lock_test_event(sid, 1)], &[]);
    assert!(matches!(
      result,
      Err(FjallStoreError::StorageCorruptionDetected { seq: 0, .. })
    ));
  }

  #[test]
  fn start_lock_audit_binds_to_committed_owner_and_expiry() -> Result<(), Box<dyn std::error::Error>>
  {
    let dir = tempfile::tempdir()?;
    let store = FjallEventStore::open(dir.path())?;
    let sid = "batch-lock-audit";
    let events = [
      EventEnvelope {
        event_type: "SessionLockAcquired".into(),
        ..lock_test_event(sid, 1)
      },
      lock_test_event(sid, 2),
    ];
    let guard = store.append_acquiring_lock_sync_all(&events, &[])?;
    let held = store.read_session_lock(sid)?.ok_or("missing lock")?;
    let committed = store.load_events(sid)?;
    assert_eq!(committed.len(), 2);
    let audit = &committed[0];
    assert_eq!(
      audit.payload["owner_token_hash"],
      canonical_sha256(held.owner_token.as_bytes())
    );
    assert_eq!(audit.payload["expires_at"], held.expires_at);
    assert_eq!(audit.payload["acquired_at"], held.acquired_at);
    assert_eq!(
      audit.payload["hostname_hash"],
      canonical_sha256(held.hostname.as_bytes())
    );
    assert_eq!(audit.payload["pid_hint"], held.owner_pid);
    assert_eq!(audit.payload["compare_and_set_result"], "accepted");
    assert!(!audit
      .payload
      .to_string()
      .contains(&held.owner_token.to_string()));
    assert_eq!(committed[1].prev_event_hash, audit.event_hash);
    let result = store.append_acquiring_lock_sync_all(&[lock_test_event(sid, 5)], &[]);
    assert!(
      matches!(result, Err(FjallStoreError::SessionLockAlreadyHeld { session_id, holder, expires_at })
      if session_id == sid && holder.starts_with(&format!("pid {} ", held.owner_pid)) && expires_at == held.expires_at)
    );
    assert_eq!(store.load_events(sid)?, committed);
    drop(guard);
    assert_eq!(store.read_session_lock(sid)?, None);
    Ok(())
  }

  #[test]
  fn failed_decision_batch_leaves_no_lock_behind() -> Result<(), FjallStoreError> {
    let dir = tempfile::tempdir().map_err(|error| FjallStoreError::Fjall {
      message: error.to_string(),
    })?;
    let store = FjallEventStore::open(dir.path())?;
    let sid = "batch-lock-sequence-failure";
    let mut event = fixture();
    event.session_id = sid.into();
    event.seq = 5;
    event.event_id = "batch-lock-sequence-failure-5".into();
    event.idempotency_key = "batch-lock-sequence-failure-event".into();
    let err = store
      .append_lock_decision_batch_sync_all(
        &LockMutation::Acquire {
          owner_pid: 1111,
          ttl: chrono::Duration::minutes(15),
        },
        std::slice::from_ref(&event),
        &[],
      )
      .expect_err("out-of-sequence batch must be rejected");
    assert!(matches!(
      err,
      FjallStoreError::SequenceConflict { received: 5 }
    ));
    assert!(store.read_session_lock(sid)?.is_none());
    assert!(store.load_events(sid)?.is_empty());
    let guard = store.append_acquiring_lock_sync_all(&[lock_test_event(sid, 1)], &[])?;
    assert_eq!(store.load_events(sid)?.len(), 1);
    drop(guard);
    Ok(())
  }
  #[test]
  fn failed_batch_with_derived_entry_leaves_no_derived_index(
  ) -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let store = FjallEventStore::open(dir.path())?;
    let sid = "batch-derived-sequence-failure";
    let mut event = fixture();
    event.session_id = sid.into();
    event.seq = 5;
    event.event_id = "batch-derived-sequence-failure-5".into();
    event.idempotency_key = "batch-derived-sequence-failure-event".into();
    let entry = DerivedIndexEntry {
      index: "session_state".into(),
      key: "base".into(),
      value: "interviewing".into(),
    };
    let derived_key = derived_index_key(sid, event.seq, &entry);

    let err = store
      .append_lock_decision_batch_sync_all(
        &LockMutation::Acquire {
          owner_pid: 1111,
          ttl: chrono::Duration::minutes(15),
        },
        std::slice::from_ref(&event),
        std::slice::from_ref(&entry),
      )
      .expect_err("out-of-sequence batch must be rejected");
    assert!(matches!(
      err,
      FjallStoreError::SequenceConflict { received: 5 }
    ));
    assert!(store.read_session_lock(sid)?.is_none());
    assert!(store.load_events(sid)?.is_empty());
    assert!(store.derived_index.get(&derived_key)?.is_none());

    event.seq = 1;
    event.event_id = "batch-derived-sequence-success-1".into();
    event.idempotency_key = "batch-derived-sequence-success-event".into();
    let _guard = store
      .append_acquiring_lock_sync_all(std::slice::from_ref(&event), std::slice::from_ref(&entry))?;
    let record = store
      .derived_index
      .get(derived_index_key(sid, event.seq, &entry))?
      .expect("derived record from successful batch");
    let record: serde_json::Value = serde_json::from_slice(record.as_ref())?;
    assert_eq!(record["value"], serde_json::json!("interviewing"));
    assert_eq!(record["source_seq"], serde_json::json!(1));
    Ok(())
  }

  #[test]
  fn abort_batch_does_not_replace_live_lock_and_removes_expired_lock(
  ) -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let store = FjallEventStore::open(dir.path())?;
    let sid = "batch-lock-release";
    let old = store.append_acquiring_lock_sync_all(&[lock_test_event(sid, 1)], &[])?;
    let abort = [
      EventEnvelope {
        event_type: "InterviewAborted".into(),
        ..lock_test_event(sid, 2)
      },
      EventEnvelope {
        event_type: "SessionLockReleased".into(),
        ..lock_test_event(sid, 3)
      },
    ];
    assert!(matches!(
      store.append_abort_sync_all(&abort, &[]),
      Err(FjallStoreError::SessionLockAlreadyHeld { .. })
    ));
    assert_eq!(store.load_events(sid)?.len(), 1);
    let expired = SessionLock {
      expires_at: old.lock.acquired_at.clone(),
      ..old.lock.clone()
    };
    overwrite_lock(&store, &expired);
    store.append_abort_sync_all(&abort, &[])?;
    let events = store.load_events(sid)?;
    assert_eq!(events.len(), 3);
    assert_eq!(events[1].event_type, "InterviewAborted");
    assert_eq!(events[2].event_type, "SessionLockReleased");
    assert_eq!(events[2].payload["compare_and_set_result"], "accepted");
    assert_ne!(
      events[2].payload["owner_token_hash"],
      old.lock.owner_token_hash
    );
    assert_eq!(store.read_session_lock(sid)?, None);
    Ok(())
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

  fn bead_receipt(event_type: &str, result: &str, bd_id: &str) -> EventEnvelope {
    let mut payload = serde_json::json!({
      "kind": "bd-terminal",
      "request_event_id": "issue-request",
      "local_bead_id": "local-1",
      "content_hash": format!("sha256:{}", "a".repeat(64)),
      "bd_id": bd_id,
      "result": result,
    });
    if result == "skipped" {
      payload["scan_evidence"] = serde_json::json!({
        "bd_command_args_hash": canonical_sha256(b"list args"),
        "response_hash": canonical_sha256(b"list response"),
        "matching_issue_count": 1,
      });
    }
    EventEnvelope {
      event_type: event_type.into(),
      payload,
      ..lock_test_event("bead-receipt", 2)
    }
  }

  #[test]
  fn invalid_current_bead_outcomes_do_not_commit() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let store = FjallEventStore::open(dir.path())?;
    let mut skip = bead_receipt("BdBeadSkippedExisting", "skipped", "tracker-1");
    let sid = skip.session_id.clone();
    store.append_event_sync_all(&lock_test_event(&sid, 1))?;
    let evidence = skip.payload["scan_evidence"].take();
    assert!(matches!(
      store.append_event_sync_all(&skip),
      Err(FjallStoreError::EventPayloadSchemaInvalid { seq: 2, .. })
    ));
    assert!(store.read_bd_mapping(&sid, "local-1")?.is_none());
    let invalid_summary = EventEnvelope {
      event_type: "BdEmitPartial".into(),
      payload: serde_json::json!({
        "kind": "bd-terminal",
        "request_event_id": "emission",
        "created": 0,
        "skipped": 0,
        "failed": 1,
        "succeeded_local_bead_ids": [],
        "skipped_local_bead_ids": [],
        "failed_local_bead_ids": [],
        "pending_local_bead_ids": ["local-1"],
      }),
      ..skip.clone()
    };
    assert!(matches!(
      store.append_event_sync_all(&invalid_summary),
      Err(FjallStoreError::EventPayloadSchemaInvalid { seq: 2, .. })
    ));
    assert_eq!(store.load_events(&sid)?.last().expect("prior event").seq, 1);
    skip.payload["scan_evidence"] = evidence;
    store.append_event_sync_all(&skip)?;
    assert_eq!(
      store
        .read_bd_mapping(&sid, "local-1")?
        .expect("valid receipt mapping")
        .bd_id,
      "tracker-1"
    );
    Ok(())
  }

  #[test]
  fn bead_receipts_and_mappings_survive_a_lost_sync_reply() -> Result<(), Box<dyn std::error::Error>>
  {
    for (event_type, disposition) in [
      ("BdBeadCreated", "created"),
      ("BdBeadSkippedExisting", "skipped"),
    ] {
      let dir = tempfile::tempdir()?;
      let store = FjallEventStore::open(dir.path())?;
      let receipt = bead_receipt(event_type, disposition, "tracker-1");
      let sid = &receipt.session_id;
      let guard = store.append_acquiring_lock_sync_all(&[lock_test_event(sid, 1)], &[])?;
      let refresh = LockMutation::Refresh {
        owner_token: guard.lock.owner_token,
        expected_epoch: guard.lock.epoch,
        ttl: DEFAULT_LOCK_TTL,
      };
      let result = store.append_with_sync(
        std::slice::from_ref(&receipt),
        &[],
        Some(&refresh),
        Utc::now,
        |db| {
          db.persist(fjall::PersistMode::SyncAll)?;
          Err(std::io::Error::other("lost sync reply").into())
        },
      );
      assert!(matches!(
        result,
        Err(FjallStoreError::CommitOutcomeUnknown {
          previous: 1,
          attempted: 2,
          ..
        })
      ));
      drop(guard);
      drop(store);

      let reopened = FjallEventStore::open(dir.path())?;
      let events = reopened.load_events(sid)?;
      let committed = events.last().expect("confirmed receipt");
      assert_eq!(committed.event_type, event_type);
      assert_eq!(committed.payload, receipt.payload);
      reopened.backfill_bd_mapping(sid, "local-1", "older-issue", "older-hash")?;
      let mapping = reopened
        .read_bd_mapping(sid, "local-1")?
        .expect("atomic mapping");
      assert_eq!(mapping.local_bead_id, "local-1");
      assert_eq!(mapping.bd_id, "tracker-1");
      assert_eq!(mapping.content_hash, format!("sha256:{}", "a".repeat(64)));
      assert_eq!(mapping.updated_at, receipt.created_at);
    }
    Ok(())
  }

  #[test]
  fn oversized_bead_mapping_leaves_no_receipt() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let store = FjallEventStore::open(dir.path())?;
    let receipt = bead_receipt(
      "BdBeadCreated",
      "created",
      &"x".repeat(MAX_BD_MAPPING_VALUE_BYTES),
    );
    let sid = &receipt.session_id;
    let mut guard = store.append_acquiring_lock_sync_all(&[lock_test_event(sid, 1)], &[])?;
    let before = store.load_events(sid)?;
    let original_lock = store.read_session_lock(sid)?;
    assert!(matches!(
      guard.append_refreshing(std::slice::from_ref(&receipt), &[]),
      Err(FjallStoreError::BdMappingValueTooLarge { .. })
    ));
    assert_eq!(store.load_events(sid)?, before);
    assert_eq!(store.read_session_lock(sid)?, original_lock);
    assert!(store.read_bd_mapping(sid, "local-1")?.is_none());
    Ok(())
  }

  #[test]
  fn sync_failure_requires_reconciliation() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let store = FjallEventStore::open(dir.path())?;
    let event = fixture();
    let result = store.append_with_sync(std::slice::from_ref(&event), &[], None, Utc::now, |_| {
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
    let _guard = store.append_acquiring_lock_sync_all(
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
