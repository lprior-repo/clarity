//! Domain Error Taxonomy
//!
//! Unified error variants for the entire system.
//!
//! §20A AI errors: provider-boundary failures carry the logical effect id and
//! attempt evidence so the event log (`ai-terminal` payloads) and the CLI
//! exit-8 envelope (§6A.2) agree on one identity per AI effect.

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error, Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(tag = "type", content = "data")]
pub enum ClarityError {
  #[error("I/O Error: {0}")]
  Io(String),

  #[error("Serialization Error: {0}")]
  Serialization(String),

  #[error("Internal Error: {0}")]
  Internal(String),

  /// §20A: the provider could not serve the operation at all (authentication,
  /// configuration, network, or 5xx). Maps to exit 8 (§6A.2).
  #[error("AI provider unavailable ({provider}/{operation}): {detail}")]
  AiProviderUnavailable {
    detail: String,
    provider: String,
    operation: String,
  },

  /// §20A: every attempt in the retry budget failed. `attempts` is the number
  /// of provider attempts actually made; `last_error` is the final failure text.
  #[error("AI call failed after {attempts} attempt(s) ({provider}/{operation}, effect {effect_id}): {last_error}")]
  AiCallFailed {
    provider: String,
    operation: String,
    effect_id: String,
    attempts: u32,
    last_error: String,
  },

  /// §20A: a request was committed but no terminal result was observed (the
  /// process died between request and terminal). §13: retry as a new attempt
  /// under the same logical `effect_id`, preserving all attempts as evidence.
  #[error("AI effect ambiguous: effect {effect_id}, request event {request_event_id}")]
  AiEffectAmbiguous {
    effect_id: String,
    request_event_id: String,
  },

  /// §20A: the provider response exceeded the byte cap before parsing.
  #[error("AI response too large: effect {effect_id}, {bytes} bytes > max {max_bytes}")]
  AiResponseTooLarge {
    effect_id: String,
    bytes: u64,
    max_bytes: u64,
  },

  /// §20A: the response parsed but violated the expected schema.
  #[error(
    "AI response schema invalid: effect {effect_id}, schema {schema_hash}: {validation_errors}"
  )]
  AiResponseSchemaInvalid {
    effect_id: String,
    schema_hash: String,
    validation_errors: String,
  },

  /// §20A: the §13 `repair_json` recovery attempt failed.
  #[error(
    "AI repair failed: effect {effect_id}, {repair_attempts} repair attempt(s): {last_error}"
  )]
  AiRepairFailed {
    effect_id: String,
    repair_attempts: u32,
    last_error: String,
  },

  /// §21: another command holds a live session lock.
  #[error("Session lock {session_id} is already held by {holder} until {expires_at}")]
  SessionLockAlreadyHeld {
    session_id: String,
    holder: String,
    expires_at: String,
  },

  /// §21: a non-owner presented an `owner_token` that does not match the stored
  /// session lock record. The token is the sole owner authority (§21); `pid`
  /// and `hostname` are diagnostic hints and never grant release/refresh
  /// rights. Maps to exit 6 (§6A.2 lock/concurrency failure family).
  #[error("Session lock {session_id} is owned by another writer")]
  SessionLockOwnerMismatch {
    session_id: String,
    attempted_owner_token: String,
  },

  /// §8A.3/§21: the session lock expired during a command before it could
  /// commit. The command fails closed with no mutation events; the caller must
  /// re-acquire the lock and retry. Maps to exit 6 (§6A.2 lock/concurrency).
  #[error("Session lock for {session_id} expired during the command at {expired_at}")]
  SessionLockExpiredDuringCommand {
    session_id: String,
    owner_token: String,
    expired_at: String,
  },

  #[error("Session lock refresh failed for {session_id}: {reason}")]
  SessionLockRefreshFailed {
    session_id: String,
    owner_token: String,
    reason: String,
  },

  #[error(
    "Clock moved backwards during lock validation: {observed_at} before {previous_observed_at}"
  )]
  ClockMovedBackwards {
    previous_observed_at: String,
    observed_at: String,
  },

  #[error("Another process has the Clarity database open at {path}")]
  DatabaseAlreadyOpen { path: String, pid_hint: Option<u32> },

  /// §22A.6: a filesystem path failed the safe-path contract (non-canonical
  /// root containment, `..` traversal escape, symlink escape, special-file
  /// export target, missing/unsafe parent directory). Maps to exit 9 (§6A.2
  /// security/privacy failure family) and the `UnsafePathRejected` error code.
  #[error("Unsafe path rejected ({path}): {reason}")]
  UnsafePathRejected { path: String, reason: String },
}
