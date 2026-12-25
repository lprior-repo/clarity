use serde::{Deserialize, Serialize};
use std::str::FromStr;

use super::ProfileParseError;

/// Canonical Rust profile (spec §7 / §17A.2). Determines which questions to ask and required fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
#[value(rename_all = "kebab-case")]
#[derive(Default)]
pub enum RustProfile {
  RustCli,
  RustLibrary,
  #[default]
  RustWebService,
  RustAsyncService,
  RustStorage,
  RustUi,
  RustRefactor,
}

impl RustProfile {
  /// Every canonical profile, in master-doc §17A.2 order.
  pub const ALL: [Self; 7] = [
    Self::RustCli,
    Self::RustLibrary,
    Self::RustWebService,
    Self::RustAsyncService,
    Self::RustStorage,
    Self::RustUi,
    Self::RustRefactor,
  ];

  #[must_use]
  pub const fn as_str(&self) -> &'static str {
    match self {
      Self::RustCli => "rust-cli",
      Self::RustLibrary => "rust-library",
      Self::RustWebService => "rust-web-service",
      Self::RustAsyncService => "rust-async-service",
      Self::RustStorage => "rust-storage",
      Self::RustUi => "rust-ui",
      Self::RustRefactor => "rust-refactor",
    }
  }

  #[must_use]
  pub const fn required_fields(&self) -> &'static [&'static str] {
    match self {
      Self::RustCli => &["command_name", "happy_path", "help_text", "exit_codes"],
      Self::RustLibrary => &["public_api", "type_contracts", "semver_policy", "examples"],
      Self::RustWebService => &[
        "base_url",
        "auth_method",
        "happy_path",
        "error_cases",
        "response_format",
      ],
      Self::RustAsyncService => &["event_type", "payload_schema", "trigger"],
      Self::RustStorage => &["data_model", "access_patterns", "retention"],
      Self::RustUi => &["user_flows", "happy_path", "states"],
      Self::RustRefactor => &["steps", "happy_path", "error_recovery"],
    }
  }
}

impl FromStr for RustProfile {
  type Err = ProfileParseError;

  fn from_str(s: &str) -> Result<Self, Self::Err> {
    let normalized = s.trim().to_ascii_lowercase();
    match normalized.as_str() {
      "rust-cli" => Ok(Self::RustCli),
      "rust-library" => Ok(Self::RustLibrary),
      "rust-web-service" => Ok(Self::RustWebService),
      "rust-async-service" => Ok(Self::RustAsyncService),
      "rust-storage" => Ok(Self::RustStorage),
      "rust-ui" => Ok(Self::RustUi),
      "rust-refactor" => Ok(Self::RustRefactor),
      _ => Err(ProfileParseError::UnknownProfile {
        input: s.to_string(),
      }),
    }
  }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[derive(Default)]
pub enum InterviewStage {
  #[default]
  Discovery,
  Refinement,
  Validation,
  Complete,
  Paused,
}

impl InterviewStage {
  #[must_use]
  pub const fn as_str(&self) -> &'static str {
    match self {
      Self::Discovery => "discovery",
      Self::Refinement => "refinement",
      Self::Validation => "validation",
      Self::Complete => "complete",
      Self::Paused => "paused",
    }
  }

  /// Whether the stage may move to `next`. Complete is terminal; Paused may
  /// resume to any non-complete stage.
  #[must_use]
  pub const fn can_transition_to(&self, next: Self) -> bool {
    match self {
      Self::Discovery | Self::Paused => !matches!(next, Self::Complete),
      Self::Refinement => !matches!(next, Self::Discovery),
      Self::Validation => matches!(next, Self::Validation | Self::Complete | Self::Paused),
      Self::Complete => matches!(next, Self::Complete),
    }
  }

  /// Move to `next` if the transition is allowed.
  ///
  /// # Errors
  /// Returns `InterviewStageError::InvalidTransition` if the transition is not allowed.
  pub fn transition_to(self, next: Self) -> Result<Self, InterviewStageError> {
    if self.can_transition_to(next) {
      Ok(next)
    } else {
      Err(InterviewStageError::InvalidTransition {
        from: self.as_str().to_string(),
        to: next.as_str().to_string(),
      })
    }
  }

  /// Check if this stage is terminal (Complete).
  #[must_use]
  pub const fn is_terminal(&self) -> bool {
    matches!(self, Self::Complete)
  }

  /// Check if this stage is active (not Complete or Paused).
  #[must_use]
  pub const fn is_active(&self) -> bool {
    matches!(self, Self::Discovery | Self::Refinement | Self::Validation)
  }

  /// Check if this stage is paused.
  #[must_use]
  pub const fn is_paused(&self) -> bool {
    matches!(self, Self::Paused)
  }
}

/// Errors for interview stage transitions.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InterviewStageError {
  #[error("invalid stage transition from '{from}' to '{to}'")]
  InvalidTransition { from: String, to: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[derive(Default)]
pub enum Perspective {
  #[default]
  User,
  Developer,
  Ops,
  Security,
  Business,
  Reviewer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[derive(Default)]
pub enum QuestionPriority {
  Critical,
  #[default]
  Important,
  NiceToHave,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[derive(Default)]
pub enum QuestionCategory {
  #[default]
  HappyPath,
  ErrorCase,
  EdgeCase,
  Constraint,
  Dependency,
  NonFunctional,
  Security,
  Verification,
  Recovery,
}
