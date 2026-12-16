//! Domain Newtypes
//!
//! Validated identifier types that make illegal states unrepresentable.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;
use thiserror::Error;

/// Error type for newtype parsing failures
#[derive(Debug, Clone, PartialEq, Eq, Error, Serialize, Deserialize)]
pub enum NewtypeError {
  /// The string was empty when it should contain content
  #[error("value cannot be empty")]
  Empty,
  /// The string did not match the format the newtype requires
  #[error("value does not match the required format: {expected}")]
  InvalidFormat { expected: &'static str },
}

// =============================================================================
// AnswerId - Non-empty identifier for answers
// =============================================================================

/// Unique identifier for an Answer.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct AnswerId(String);

impl AnswerId {
  /// Create a new `AnswerId`.
  ///
  /// # Errors
  /// Returns `NewtypeError::Empty` if the string is empty or whitespace-only.
  pub fn new(s: String) -> Result<Self, NewtypeError> {
    Self::try_from(s)
  }

  /// Get the inner string as a str slice.
  #[must_use]
  pub fn as_str(&self) -> &str {
    &self.0
  }
}

impl fmt::Display for AnswerId {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    self.0.fmt(f)
  }
}

impl From<AnswerId> for String {
  fn from(id: AnswerId) -> Self {
    id.0
  }
}

impl TryFrom<String> for AnswerId {
  type Error = NewtypeError;

  fn try_from(s: String) -> Result<Self, Self::Error> {
    if s.trim().is_empty() {
      return Err(NewtypeError::Empty);
    }
    Ok(Self(s))
  }
}

impl FromStr for AnswerId {
  type Err = NewtypeError;

  fn from_str(s: &str) -> Result<Self, Self::Err> {
    Self::try_from(s.to_string())
  }
}

// =============================================================================
// StepId - Non-empty identifier for steps
// =============================================================================

/// Unique identifier for a Step.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct StepId(String);

impl StepId {
  /// Create a new `StepId`.
  ///
  /// # Errors
  /// Returns `NewtypeError::Empty` if the string is empty or whitespace-only.
  pub fn new(s: String) -> Result<Self, NewtypeError> {
    Self::try_from(s)
  }

  /// Get the inner string as a str slice.
  #[must_use]
  pub fn as_str(&self) -> &str {
    &self.0
  }
}

impl fmt::Display for StepId {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    self.0.fmt(f)
  }
}

impl From<StepId> for String {
  fn from(id: StepId) -> Self {
    id.0
  }
}

impl TryFrom<String> for StepId {
  type Error = NewtypeError;

  fn try_from(s: String) -> Result<Self, Self::Error> {
    if s.trim().is_empty() {
      return Err(NewtypeError::Empty);
    }
    Ok(Self(s))
  }
}

impl FromStr for StepId {
  type Err = NewtypeError;

  fn from_str(s: &str) -> Result<Self, Self::Err> {
    Self::try_from(s.to_string())
  }
}

// =============================================================================
// BeadId - Non-empty identifier for beads
// =============================================================================

/// Unique identifier for a Bead.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct BeadId(String);

impl BeadId {
  /// Create a new `BeadId`.
  ///
  /// # Errors
  /// Returns `NewtypeError::Empty` if the string is empty or whitespace-only.
  pub fn new(s: String) -> Result<Self, NewtypeError> {
    Self::try_from(s)
  }

  /// Get the inner string as a str slice.
  #[must_use]
  pub fn as_str(&self) -> &str {
    &self.0
  }
}

impl fmt::Display for BeadId {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    self.0.fmt(f)
  }
}

impl From<BeadId> for String {
  fn from(id: BeadId) -> Self {
    id.0
  }
}

impl TryFrom<String> for BeadId {
  type Error = NewtypeError;

  fn try_from(s: String) -> Result<Self, Self::Error> {
    if s.trim().is_empty() {
      return Err(NewtypeError::Empty);
    }
    Ok(Self(s))
  }
}

impl FromStr for BeadId {
  type Err = NewtypeError;

  fn from_str(s: &str) -> Result<Self, Self::Err> {
    Self::try_from(s.to_string())
  }
}

// =============================================================================
// AnswerValue - Can be empty, represents user input
// =============================================================================

/// The value of an answer - can be empty.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(transparent)]
pub struct AnswerValue(String);

impl AnswerValue {
  /// Create a new `AnswerValue`.
  #[must_use]
  pub const fn new(s: String) -> Self {
    Self(s)
  }

  /// Check if the value is empty.
  #[must_use]
  pub const fn is_empty(&self) -> bool {
    self.0.is_empty()
  }

  /// Get the inner string as a str slice.
  #[must_use]
  pub fn as_str(&self) -> &str {
    &self.0
  }
}

impl fmt::Display for AnswerValue {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    self.0.fmt(f)
  }
}

impl From<String> for AnswerValue {
  fn from(s: String) -> Self {
    Self(s)
  }
}

impl From<&str> for AnswerValue {
  fn from(s: &str) -> Self {
    Self(s.to_string())
  }
}

impl From<AnswerValue> for String {
  fn from(v: AnswerValue) -> Self {
    v.0
  }
}

// =============================================================================
// Timestamp - ISO-8601 formatted timestamp
// =============================================================================

/// An ISO-8601 / RFC 3339 formatted timestamp.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Timestamp(String);

impl Timestamp {
  /// Create a new `Timestamp`, validating ISO-8601 format.
  ///
  /// # Errors
  /// Returns `NewtypeError::Empty` if the string is empty, whitespace-only, or not valid ISO-8601.
  pub fn new(s: String) -> Result<Self, NewtypeError> {
    Self::try_from(s)
  }

  /// Create a Timestamp from a canonical RFC 3339 string without observing a
  /// clock (§28: the domain core stays side-effect free; wall-clock reads live
  /// in `crate::storage::clock::now_timestamp`).
  #[must_use]
  pub fn epoch() -> Self {
    Self(String::from("1970-01-01T00:00:00Z"))
  }

  /// Get the inner string as a str slice.
  #[must_use]
  pub fn as_str(&self) -> &str {
    &self.0
  }
}

impl fmt::Display for Timestamp {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    self.0.fmt(f)
  }
}

impl From<Timestamp> for String {
  fn from(ts: Timestamp) -> Self {
    ts.0
  }
}

impl TryFrom<String> for Timestamp {
  type Error = NewtypeError;

  fn try_from(s: String) -> Result<Self, Self::Error> {
    if s.trim().is_empty() {
      return Err(NewtypeError::Empty);
    }
    chrono::DateTime::parse_from_rfc3339(&s)
      .map(|_| Self(s))
      .map_err(|_| NewtypeError::Empty)
  }
}

impl FromStr for Timestamp {
  type Err = NewtypeError;

  fn from_str(s: &str) -> Result<Self, Self::Err> {
    Self::try_from(s.to_string())
  }
}

impl Default for Timestamp {
  fn default() -> Self {
    Self::epoch()
  }
}

// =============================================================================
// §22A.6 Safe Newtypes: boundary-validated identifiers and profiles
// =============================================================================

/// Maximum length of the token after the `clarity-` session prefix.
const MAX_SESSION_TOKEN_LEN: usize = 120;
/// Maximum length of generic printable identifier tokens.
const MAX_ID_LEN: usize = 128;
/// Maximum length of kebab-case slugs (gates, questions, artifacts).
const MAX_SLUG_LEN: usize = 64;
/// Maximum length of provider identifiers.
const MAX_PROVIDER_LEN: usize = 64;
/// Prefix every `canonical_sha256` digest carries (§23 local bead identity).
const SHA256_PREFIX: &str = "sha256:";

/// §7 canonical Rust profiles; the only values `RustProfile` accepts.
pub const CANONICAL_RUST_PROFILES: [&str; 7] = [
  "rust-cli",
  "rust-library",
  "rust-web-service",
  "rust-async-service",
  "rust-storage",
  "rust-ui",
  "rust-refactor",
];

/// Printable non-whitespace token check used by `SessionId`/`EventId`.
fn is_printable_token(value: &str, max_len: usize) -> bool {
  !value.is_empty()
    && value.len() <= max_len
    && value.chars().all(|c| !c.is_whitespace() && !c.is_control())
}

/// Kebab-case slug check (`[a-z0-9-]`) used by gates, questions, artifacts.
fn is_kebab_slug(value: &str, max_len: usize) -> bool {
  !value.is_empty()
    && value.len() <= max_len
    && value
      .bytes()
      .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-'))
}

/// `sha256:<64 lowercase hex>` digest check matching `canonical_sha256`.
fn validate_sha256_digest(value: &str) -> Result<(), NewtypeError> {
  if value.trim().is_empty() {
    return Err(NewtypeError::Empty);
  }
  let hex = value
    .strip_prefix(SHA256_PREFIX)
    .ok_or(NewtypeError::InvalidFormat {
      expected: "sha256:<64 lowercase hex chars>",
    })?;
  if hex.len() != 64 || !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
    return Err(NewtypeError::InvalidFormat {
      expected: "sha256:<64 lowercase hex chars>",
    });
  }
  Ok(())
}

fn validate_session_id(value: &str) -> Result<(), NewtypeError> {
  if value.trim().is_empty() {
    return Err(NewtypeError::Empty);
  }
  let token = value
    .strip_prefix("clarity-")
    .ok_or(NewtypeError::InvalidFormat {
      expected: "clarity-<identifier>",
    })?;
  if is_printable_token(token, MAX_SESSION_TOKEN_LEN) {
    Ok(())
  } else {
    Err(NewtypeError::InvalidFormat {
      expected: "clarity-<printable token, max 120 chars>",
    })
  }
}

fn validate_event_id(value: &str) -> Result<(), NewtypeError> {
  if value.trim().is_empty() {
    return Err(NewtypeError::Empty);
  }
  if is_printable_token(value, MAX_ID_LEN) {
    Ok(())
  } else {
    Err(NewtypeError::InvalidFormat {
      expected: "printable token, max 128 chars",
    })
  }
}

fn validate_kebab(value: &str, max_len: usize) -> Result<(), NewtypeError> {
  if value.trim().is_empty() {
    return Err(NewtypeError::Empty);
  }
  if is_kebab_slug(value, max_len) {
    Ok(())
  } else {
    Err(NewtypeError::InvalidFormat {
      expected: "kebab-case [a-z0-9-]",
    })
  }
}

fn validate_provider_name(value: &str) -> Result<(), NewtypeError> {
  if value.trim().is_empty() {
    return Err(NewtypeError::Empty);
  }
  if value.len() <= MAX_PROVIDER_LEN
    && value
      .bytes()
      .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
  {
    Ok(())
  } else {
    Err(NewtypeError::InvalidFormat {
      expected: "lowercase [a-z0-9_-], max 64 chars",
    })
  }
}

fn validate_rust_profile(value: &str) -> Result<(), NewtypeError> {
  if value.trim().is_empty() {
    return Err(NewtypeError::Empty);
  }
  if CANONICAL_RUST_PROFILES.contains(&value) {
    Ok(())
  } else {
    Err(NewtypeError::InvalidFormat {
      expected: "one of the §7 canonical Rust profiles",
    })
  }
}

fn validate_artifact_id(value: &str) -> Result<(), NewtypeError> {
  validate_kebab(value, MAX_SLUG_LEN)
}

fn validate_gate_id(value: &str) -> Result<(), NewtypeError> {
  validate_kebab(value, MAX_SLUG_LEN)
}

fn validate_question_id(value: &str) -> Result<(), NewtypeError> {
  validate_kebab(value, MAX_SLUG_LEN)
}

/// Boilerplate for a validated `String`-backed newtype: constructor, accessors,
/// `Display`/`AsRef<str>`, `String` round trips, `FromStr`, and serde that runs
/// the validating constructor on deserialize.
macro_rules! string_newtype {
  ($name:ident, $doc:literal, $validate:path) => {
    #[doc = $doc]
    #[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
    #[serde(try_from = "String", into = "String")]
    pub struct $name(String);

    impl $name {
      /// Create a validated `$name`.
      ///
      /// # Errors
      /// Returns `NewtypeError` when the value violates the newtype constraint.
      pub fn new(s: String) -> Result<Self, NewtypeError> {
        Self::try_from(s)
      }

      /// The validated string.
      #[must_use]
      pub fn as_str(&self) -> &str {
        &self.0
      }
    }

    impl fmt::Display for $name {
      fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
      }
    }

    impl AsRef<str> for $name {
      fn as_ref(&self) -> &str {
        &self.0
      }
    }

    impl From<$name> for String {
      fn from(value: $name) -> Self {
        value.0
      }
    }

    impl TryFrom<String> for $name {
      type Error = NewtypeError;

      fn try_from(s: String) -> Result<Self, Self::Error> {
        $validate(&s).map(|()| Self(s))
      }
    }

    impl FromStr for $name {
      type Err = NewtypeError;

      fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::try_from(s.to_string())
      }
    }
  };
}

string_newtype!(
  SessionId,
  "Session identifier: `clarity-` prefix plus a printable token (§22A.6).",
  validate_session_id
);

string_newtype!(
  EventId,
  "Event identifier: a printable token of at most 128 characters (§22A.6).",
  validate_event_id
);

string_newtype!(
  ArtifactId,
  "Artifact identifier: kebab-case `[a-z0-9-]` of at most 64 characters (§22A.6).",
  validate_artifact_id
);

string_newtype!(
  GateId,
  "Gate identifier: kebab-case `[a-z0-9-]` of at most 64 characters (§22A.6).",
  validate_gate_id
);

string_newtype!(
  QuestionId,
  "Question identifier: kebab-case `[a-z0-9-]` of at most 64 characters (§22A.6).",
  validate_question_id
);

string_newtype!(
  LocalBeadId,
  "Local bead identity: `sha256:<64 lowercase hex>` per §23 (§22A.6).",
  validate_sha256_digest
);

string_newtype!(
  SchemaHash,
  "Schema hash: `sha256:<64 lowercase hex>` (§22A.6).",
  validate_sha256_digest
);

string_newtype!(
  ContentHash,
  "Content hash: `sha256:<64 lowercase hex>` (§22A.6).",
  validate_sha256_digest
);

string_newtype!(
  ProviderName,
  "AI provider identifier: lowercase `[a-z0-9_-]` of at most 64 characters (§22A.6).",
  validate_provider_name
);

string_newtype!(
  RustProfile,
  "Canonical Rust profile from §7 (§22A.6).",
  validate_rust_profile
);

#[cfg(test)]
mod tests {
  #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

  use super::*;

  const UUID: &str = "550e8400-e29b-41d4-a716-446655440000";
  const HEX64: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

  fn prefixed_hash() -> String {
    format!("sha256:{HEX64}")
  }

  // -- SessionId -----------------------------------------------------------

  #[test]
  fn session_id_accepts_clarity_prefixed_tokens() {
    let id = SessionId::new(format!("clarity-{UUID}")).expect("valid uuid session");
    assert_eq!(id.as_str(), format!("clarity-{UUID}"));
    assert_eq!(
      SessionId::new("clarity-recovery-test".to_string())
        .expect("valid token session")
        .as_str(),
      "clarity-recovery-test"
    );
  }

  #[test]
  fn session_id_rejects_missing_prefix() {
    assert!(SessionId::new(UUID.to_string()).is_err());
    assert!(SessionId::new("session-1".to_string()).is_err());
  }

  #[test]
  fn session_id_rejects_empty_blank_and_bare_prefix() {
    assert!(SessionId::new(String::new()).is_err());
    assert!(SessionId::new("   ".to_string()).is_err());
    assert!(SessionId::new("clarity-".to_string()).is_err());
  }

  #[test]
  fn session_id_rejects_whitespace_control_and_overlong_tokens() {
    assert!(SessionId::new("clarity-has space".to_string()).is_err());
    assert!(SessionId::new("clarity-tab\tid".to_string()).is_err());
    assert!(SessionId::new(format!("clarity-{}", "a".repeat(121))).is_err());
  }

  // -- EventId -------------------------------------------------------------

  #[test]
  fn event_id_accepts_uuid_and_short_tokens() {
    assert!(EventId::new(UUID.to_string()).is_ok());
    assert!(EventId::new("event-1".to_string()).is_ok());
  }

  #[test]
  fn event_id_rejects_blank_whitespace_and_overlong() {
    assert!(EventId::new(String::new()).is_err());
    assert!(EventId::new("has space".to_string()).is_err());
    assert!(EventId::new("a".repeat(129)).is_err());
  }

  // -- ArtifactId / GateId / QuestionId (kebab) -----------------------------

  #[test]
  fn artifact_id_accepts_session_prefixed_kebab() {
    assert!(ArtifactId::new(format!("clarity-{UUID}-kirk")).is_ok());
    assert!(ArtifactId::new("cue-spec-validated".to_string()).is_ok());
  }

  #[test]
  fn artifact_id_rejects_non_kebab() {
    assert!(ArtifactId::new(String::new()).is_err());
    assert!(ArtifactId::new("Clarity-Kirk".to_string()).is_err());
    assert!(ArtifactId::new("has space".to_string()).is_err());
    assert!(ArtifactId::new("under_score".to_string()).is_err());
  }

  #[test]
  fn gate_id_validates_kebab() {
    assert!(GateId::new("interview-coverage".to_string()).is_ok());
    assert!(GateId::new("ears".to_string()).is_ok());
    assert!(GateId::new(String::new()).is_err());
    assert!(GateId::new("Interview Coverage".to_string()).is_err());
    assert!(GateId::new("a".repeat(65)).is_err());
  }

  #[test]
  fn question_id_validates_kebab() {
    assert!(QuestionId::new("original-prompt".to_string()).is_ok());
    assert!(QuestionId::new("q-rust-cli-problem".to_string()).is_ok());
    assert!(QuestionId::new(String::new()).is_err());
    assert!(QuestionId::new("Original Prompt".to_string()).is_err());
  }

  // -- Hash newtypes ---------------------------------------------------------

  #[test]
  fn sha256_newtypes_accept_prefixed_lowercase_hex() {
    let hash = prefixed_hash();
    assert!(LocalBeadId::new(hash.clone()).is_ok());
    assert!(SchemaHash::new(hash.clone()).is_ok());
    assert!(ContentHash::new(hash).is_ok());
  }

  #[test]
  fn sha256_newtypes_reject_bad_formats() {
    assert!(LocalBeadId::new(format!("sha256:{}", &HEX64[..63])).is_err());
    assert!(SchemaHash::new(format!("sha256:{}", HEX64.to_uppercase())).is_err());
    assert!(ContentHash::new(HEX64.to_string()).is_err());
    assert!(LocalBeadId::new(format!("sha512:{HEX64}")).is_err());
    assert!(SchemaHash::new(String::new()).is_err());
  }

  // -- ProviderName / RustProfile -------------------------------------------

  #[test]
  fn provider_name_validates_identifier_charset() {
    assert!(ProviderName::new("opencode".to_string()).is_ok());
    assert!(ProviderName::new("custom_provider".to_string()).is_ok());
    assert!(ProviderName::new(String::new()).is_err());
    assert!(ProviderName::new("OpenCode".to_string()).is_err());
    assert!(ProviderName::new("has space".to_string()).is_err());
    assert!(ProviderName::new("a".repeat(65)).is_err());
  }

  #[test]
  fn rust_profile_accepts_canonical_profiles_only() {
    for profile in CANONICAL_RUST_PROFILES {
      assert!(
        RustProfile::new((*profile).to_string()).is_ok(),
        "{profile}"
      );
    }
    assert!(RustProfile::new("rust-web".to_string()).is_err());
    assert!(RustProfile::new("RUST-CLI".to_string()).is_err());
    assert!(RustProfile::new(String::new()).is_err());
  }

  // -- Cross-cutting: Display, AsRef, String roundtrip, serde ---------------

  #[test]
  fn newtypes_round_trip_through_string_and_serde() {
    let id = SessionId::new(format!("clarity-{UUID}")).expect("valid");
    assert_eq!(id.to_string(), format!("clarity-{UUID}"));
    assert_eq!(AsRef::<str>::as_ref(&id), format!("clarity-{UUID}"));
    let back: String = id.into();
    assert_eq!(back, format!("clarity-{UUID}"));
    let parsed: SessionId = format!("clarity-{UUID}").parse().expect("FromStr");
    assert_eq!(parsed.as_str(), format!("clarity-{UUID}"));
    let deserialized: SessionId =
      serde_json::from_str(&format!("\"clarity-{UUID}\"")).expect("serde");
    assert_eq!(deserialized.as_str(), format!("clarity-{UUID}"));
    let profile = RustProfile::new("rust-cli".to_string()).expect("valid");
    assert_eq!(profile.to_string(), "rust-cli");
  }
}
