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
<<<<<<< HEAD
  #[error("AI provider unavailable ({provider}/{operation}): {message}")]
  AiProviderUnavailable {
    message: String,
=======
  #[error("AI provider unavailable ({provider}/{operation}): {detail}")]
  AiProviderUnavailable {
    detail: String,
>>>>>>> f43559c (clarity-web: implement §13 AI provider boundary)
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
<<<<<<< HEAD
  AiEffectAmbiguous { effect_id: String, request_event_id: String },
=======
  AiEffectAmbiguous {
    effect_id: String,
    request_event_id: String,
  },
>>>>>>> f43559c (clarity-web: implement §13 AI provider boundary)

  /// §20A: the provider response exceeded the byte cap before parsing.
  #[error("AI response too large: effect {effect_id}, {bytes} bytes > max {max_bytes}")]
  AiResponseTooLarge {
    effect_id: String,
    bytes: u64,
    max_bytes: u64,
  },

  /// §20A: the response parsed but violated the expected schema.
<<<<<<< HEAD
  #[error("AI response schema invalid: effect {effect_id}, schema {schema_hash}: {validation_errors}")]
=======
  #[error(
    "AI response schema invalid: effect {effect_id}, schema {schema_hash}: {validation_errors}"
  )]
>>>>>>> f43559c (clarity-web: implement §13 AI provider boundary)
  AiResponseSchemaInvalid {
    effect_id: String,
    schema_hash: String,
    validation_errors: String,
  },

<<<<<<< HEAD
  /// §20A: the §13 repair_json recovery attempt failed.
  #[error("AI repair failed: effect {effect_id}, {repair_attempts} repair attempt(s): {last_error}")]
=======
  /// §20A: the §13 `repair_json` recovery attempt failed.
  #[error(
    "AI repair failed: effect {effect_id}, {repair_attempts} repair attempt(s): {last_error}"
  )]
>>>>>>> f43559c (clarity-web: implement §13 AI provider boundary)
  AiRepairFailed {
    effect_id: String,
    repair_attempts: u32,
    last_error: String,
  },
}
