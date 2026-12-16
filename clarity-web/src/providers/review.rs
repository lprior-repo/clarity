//! §14A reviewer prompt contract.
//!
//! Every reviewer prompt opens with the pinned [`REVIEW_PREFIX`] (§14A.1) and
//! carries only its own role scope (§14A.5): the role's focus, the reviewed
//! event-prefix hash, the eligible evidence event IDs, and the sanitized rubric.
//! The artifact under review is wrapped as untrusted user data by
//! [`OpenCodeProvider::prepare_with_instruction`].

use serde_json::Value;

use super::opencode::{OpenCodeProvider, PreparedProviderRequest, REVIEW_ARTIFACT_INSTRUCTION};
use super::ExtractionContext;
use crate::redaction::{self, SecretDetectedInProviderRequest};

/// §14A.1 pinned review prefix. Opens every reviewer prompt: reviewers cite
/// evidence only by exact eligible event ID and echo the reviewed prefix hash.
pub const REVIEW_PREFIX: &str = "CLARITY-REVIEW §14A.1: cite evidence only by the exact IDs under \
Eligible evidence event IDs. Echo Reviewed event prefix hash unchanged in the report. \
Confidence never substitutes for evidence.";

/// The six reviewer roles of §14A.6.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewerRole {
  Sre,
  Architect,
  Wardley,
  Munger,
  Security,
  Test,
}

impl ReviewerRole {
  /// Every reviewer role, in §14A.6 order.
  pub const ALL: [Self; 6] = [
    Self::Sre,
    Self::Architect,
    Self::Wardley,
    Self::Munger,
    Self::Security,
    Self::Test,
  ];

  /// Stable reviewer identifier used in reports (`reviewer` field).
  #[must_use]
  pub const fn name(self) -> &'static str {
    match self {
      Self::Sre => "sre",
      Self::Architect => "architect",
      Self::Wardley => "wardley",
      Self::Munger => "munger",
      Self::Security => "security",
      Self::Test => "test",
    }
  }

  /// The role's review focus, stated once in its prompt.
  #[must_use]
  pub const fn focus(self) -> &'static str {
    match self {
      Self::Sre => "Request crash recovery tests, lock histories and operational measurements.",
      Self::Architect => {
        "Trace invariants to the contract. Request reducer, boundary and dependency evidence."
      }
      Self::Wardley => {
        "Compare user value with alternatives, commodity assumptions and delivery order."
      }
      Self::Munger => {
        "Challenge assumptions and incentives. Check whether secondary failures are addressed."
      }
      Self::Security => {
        "Request privacy, redaction, path handling and consent evidence for this revision."
      }
      Self::Test => {
        "Trace acceptance criteria to tests. Request actual test results and property evidence."
      }
    }
  }
}

/// Evidence scope one reviewer receives (§14A.5): its role, the reviewed event
/// prefix, and the only event IDs it may cite.
#[derive(Debug, Clone, Copy)]
pub struct ReviewScope<'a> {
  pub reviewer: ReviewerRole,
  pub event_prefix_hash: &'a str,
  pub eligible_event_ids: &'a [String],
}

impl OpenCodeProvider {
  /// Prepare one reviewer prompt: the pinned prefix, the role scope, the
  /// sanitized rubric, and the artifact as untrusted data.
  ///
  /// # Errors
  ///
  /// Returns [`SecretDetectedInProviderRequest`] when the artifact or the
  /// assembled prompt carries an unredactable secret.
  pub(crate) fn prepare_review(
    scope: &ReviewScope<'_>,
    artifact: &str,
    rubric: &Value,
  ) -> Result<PreparedProviderRequest, SecretDetectedInProviderRequest> {
    let mut rubric = rubric.clone();
    redaction::redact_value(&mut rubric);
    let ids = Value::Array(
      scope
        .eligible_event_ids
        .iter()
        .cloned()
        .map(Value::String)
        .collect(),
    );
    let instruction = format!(
      "{REVIEW_PREFIX}\n{REVIEW_ARTIFACT_INSTRUCTION}\n\
Reviewer: {name}\n\
Reviewer focus: {focus}\n\
Reviewed event prefix hash: {hash}\n\
Eligible evidence event IDs: {ids}\n\
Rubric JSON: {rubric}",
      name = scope.reviewer.name(),
      focus = scope.reviewer.focus(),
      hash = scope.event_prefix_hash,
    );
    Self::prepare_with_instruction(artifact, &ExtractionContext::default(), None, &instruction)
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use serde_json::json;

  const PREFIX_HASH: &str =
    "sha256:0000000000000000000000000000000000000000000000000000000000000001";

  fn ids() -> Vec<String> {
    vec!["ev-1".to_string(), "ev-2".to_string()]
  }

  fn prepare(role: ReviewerRole, rubric: &Value) -> PreparedProviderRequest {
    let ids = ids();
    let scope = ReviewScope {
      reviewer: role,
      event_prefix_hash: PREFIX_HASH,
      eligible_event_ids: &ids,
    };
    match OpenCodeProvider::prepare_review(&scope, "artifact body", rubric) {
      Ok(prepared) => prepared,
      Err(e) => panic!("clean review prepares: {e:?}"),
    }
  }

  /// §14A.1: the pinned prefix opens every reviewer prompt, and the reviewed
  /// prefix hash is stated verbatim so reports can echo it.
  #[test]
  fn review_prompt_opens_with_pinned_prefix_and_prefix_hash() {
    let prepared = prepare(ReviewerRole::Sre, &json!({ "recovery": "pass" }));

    assert!(prepared.prompt.starts_with(REVIEW_PREFIX));
    assert!(prepared
      .prompt
      .contains(&format!("Reviewed event prefix hash: {PREFIX_HASH}")));
  }

  /// §14A.5: each reviewer prompt names exactly its own role and focus, never
  /// another role's focus.
  #[test]
  fn review_prompt_scopes_each_role_to_its_own_focus() {
    for role in ReviewerRole::ALL {
      let prepared = prepare(role, &json!({}));
      assert!(prepared
        .prompt
        .contains(&format!("Reviewer: {}\n", role.name())));
      assert!(prepared.prompt.contains(role.focus()));
      for other in ReviewerRole::ALL.into_iter().filter(|other| *other != role) {
        assert!(
          !prepared.prompt.contains(other.focus()),
          "{} prompt leaked {} focus",
          role.name(),
          other.name()
        );
      }
    }
  }

  /// §14A.5: the prompt lists the eligible event IDs for citation, as data.
  #[test]
  fn review_prompt_lists_eligible_event_ids() {
    let prepared = prepare(ReviewerRole::Test, &json!({}));

    assert!(prepared
      .prompt
      .contains("Eligible evidence event IDs: [\"ev-1\",\"ev-2\"]"));
  }

  /// §14A.5: rubric leaves are redacted before they reach the prompt.
  #[test]
  fn review_prompt_redacts_rubric_secrets() {
    let token = "ghp_0123456789abcdef0123456789abcdefABCD";
    let prepared = prepare(
      ReviewerRole::Security,
      &json!({ "secrets": format!("key={token}") }),
    );

    assert!(!prepared.prompt.contains(token));
    assert!(prepared.prompt.contains("REDACTED_SECRET"));
  }

  /// §22A.2: an artifact carrying an unredactable secret is refused.
  #[test]
  fn review_prompt_refuses_secret_in_artifact() {
    let ids = ids();
    let scope = ReviewScope {
      reviewer: ReviewerRole::Architect,
      event_prefix_hash: PREFIX_HASH,
      eligible_event_ids: &ids,
    };
    let result = OpenCodeProvider::prepare_review(
      &scope,
      "use sk-live-abcdefghijklmnopqrst0123456 now",
      &json!({}),
    );

    assert!(result.is_err());
  }

  /// §14A.6: the reviewer roles and their wire names are the six named roles.
  #[test]
  fn reviewer_roles_match_section_14a6() {
    let names: Vec<&str> = ReviewerRole::ALL
      .into_iter()
      .map(ReviewerRole::name)
      .collect();

    assert_eq!(
      names,
      ["sre", "architect", "wardley", "munger", "security", "test"]
    );
  }
}
