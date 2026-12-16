//! §10 question bank loader: reads the canonical `schemas/questions.cue` through
//! the `cue` CLI, which enforces the `#Question` constraints, then checks the
//! structure the schema does not express (profile/round placement, unique ids,
//! non-empty rounds, seven profiles).

use serde::Deserialize;
use std::{
  collections::{BTreeMap, BTreeSet},
  path::Path,
  process::Command,
};
use thiserror::Error;

/// §10: the seven Rust profiles the canonical bank covers.
pub const PROFILE_COUNT: usize = 7;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum QuestionLoadError {
  #[error("cue is unavailable: {0}")]
  CueUnavailable(String),
  #[error("cue export failed: {0}")]
  CueExport(String),
  #[error("question bank is malformed: {0}")]
  Malformed(String),
  #[error("question bank has {found} profiles; expected {PROFILE_COUNT}")]
  ProfileCount { found: usize },
  #[error("profile {profile} round {round} has no questions")]
  EmptyRound { profile: String, round: u8 },
  #[error("question {id} is misplaced: {reason}")]
  Misplaced { id: String, reason: &'static str },
  #[error("question id {0} appears more than once")]
  DuplicateId(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GateRef {
  pub gate_id: String,
  pub required: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(clippy::struct_field_names)]
pub struct Question {
  pub id: String,
  pub profile: String,
  pub round: u8,
  pub perspective: String,
  pub category: String,
  pub priority: String,
  pub question: String,
  pub context: String,
  pub example: String,
  pub expected_type: String,
  pub extract_into: Vec<String>,
  pub depends_on: Vec<String>,
  pub blocks: Vec<String>,
  pub gates: Vec<GateRef>,
}

#[allow(clippy::struct_field_names)]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawProfile {
  round_1: Vec<Question>,
  round_2: Vec<Question>,
  round_3: Vec<Question>,
  round_4: Vec<Question>,
  round_5: Vec<Question>,
}

impl RawProfile {
  fn into_rounds(self) -> [(u8, Vec<Question>); 5] {
    [
      (1, self.round_1),
      (2, self.round_2),
      (3, self.round_3),
      (4, self.round_4),
      (5, self.round_5),
    ]
  }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawBank {
  schema_version: String,
  profiles: BTreeMap<String, RawProfile>,
}

/// A validated question bank: every question sits in its declared profile and
/// round, and ids are unique across the bank.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuestionBank {
  pub schema_version: String,
  questions: Vec<Question>,
}

impl QuestionBank {
  /// Load and validate the canonical bank through `cue export`.
  pub fn load(path: &Path) -> Result<Self, QuestionLoadError> {
    let out = Command::new("cue")
      .arg("export")
      .arg(path)
      .args(["-e", "question_bank", "--out", "json"])
      .output()
      .map_err(|e| QuestionLoadError::CueUnavailable(e.to_string()))?;
    if !out.status.success() {
      return Err(QuestionLoadError::CueExport(
        String::from_utf8_lossy(&out.stderr).trim().to_string(),
      ));
    }
    let json =
      String::from_utf8(out.stdout).map_err(|e| QuestionLoadError::Malformed(e.to_string()))?;
    Self::from_json(&json)
  }

  /// Parse and validate an exported `question_bank` JSON document.
  pub fn from_json(json: &str) -> Result<Self, QuestionLoadError> {
    let raw: RawBank =
      serde_json::from_str(json).map_err(|e| QuestionLoadError::Malformed(e.to_string()))?;
    if raw.profiles.len() != PROFILE_COUNT {
      return Err(QuestionLoadError::ProfileCount {
        found: raw.profiles.len(),
      });
    }
    let mut ids = BTreeSet::new();
    let mut questions = Vec::new();
    for (profile, rounds) in raw.profiles {
      for (round, batch) in rounds.into_rounds() {
        if batch.is_empty() {
          return Err(QuestionLoadError::EmptyRound { profile, round });
        }
        for question in batch {
          if question.profile != profile {
            return Err(QuestionLoadError::Misplaced {
              id: question.id,
              reason: "profile does not match its bank key",
            });
          }
          if question.round != round {
            return Err(QuestionLoadError::Misplaced {
              id: question.id,
              reason: "round does not match its bank key",
            });
          }
          if !ids.insert(question.id.clone()) {
            return Err(QuestionLoadError::DuplicateId(question.id));
          }
          questions.push(question);
        }
      }
    }
    Ok(Self {
      schema_version: raw.schema_version,
      questions,
    })
  }

  pub fn questions(&self) -> &[Question] {
    &self.questions
  }

  pub fn for_profile<'a>(&'a self, profile: &'a str) -> impl Iterator<Item = &'a Question> + 'a {
    self.questions.iter().filter(move |q| q.profile == profile)
  }
}

#[cfg(test)]
mod tests {
  #![allow(clippy::expect_used)]
  use super::*;
  use serde_json::{json, Value};

  const PROFILES: [&str; PROFILE_COUNT] = [
    "rust-cli",
    "rust-library",
    "rust-web-service",
    "rust-async-service",
    "rust-storage",
    "rust-ui",
    "rust-refactor",
  ];

  fn question(id: &str, profile: &str, round: u8) -> Value {
    json!({
      "id": id, "profile": profile, "round": round,
      "perspective": "user", "category": "happy_path", "priority": "critical",
      "question": "What is the scope?", "context": "c", "example": "e",
      "expected_type": "text", "extract_into": [], "depends_on": [], "blocks": [],
      "gates": [{"gate_id": "ears", "required": true}],
    })
  }

  /// A complete bank with one question per profile round, then `edit` applied.
  fn bank(edit: impl FnOnce(&mut Value)) -> String {
    let mut profiles = serde_json::Map::new();
    for profile in PROFILES {
      let mut rounds = serde_json::Map::new();
      for round in 1..=5u8 {
        let id = format!("q-{profile}-r{round}");
        rounds.insert(
          format!("round_{round}"),
          json!([question(&id, profile, round)]),
        );
      }
      profiles.insert(profile.to_string(), Value::Object(rounds));
    }
    let mut doc = json!({"schema_version": "1.0.0", "profiles": profiles});
    edit(&mut doc);
    doc.to_string()
  }

  #[test]
  fn loads_the_canonical_cue_bank() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../schemas/questions.cue");
    let bank = QuestionBank::load(&path).expect("canonical bank loads through cue");
    assert_eq!(bank.questions().len(), 35);
    for profile in PROFILES {
      assert_eq!(bank.for_profile(profile).count(), 5, "{profile}");
    }
    let mut ids: Vec<&str> = bank.questions().iter().map(|q| q.id.as_str()).collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), 35, "ids are unique");
  }

  #[test]
  fn accepts_a_well_placed_bank() {
    let bank = QuestionBank::from_json(&bank(|_| {})).expect("valid bank");
    assert_eq!(bank.questions().len(), PROFILE_COUNT * 5);
  }

  #[test]
  fn rejects_unknown_question_field() {
    let json = bank(|doc| doc["profiles"]["rust-cli"]["round_1"][0]["bogus"] = json!(1));
    assert!(matches!(
      QuestionBank::from_json(&json),
      Err(QuestionLoadError::Malformed(_))
    ));
  }

  #[test]
  fn rejects_question_in_wrong_round() {
    let json = bank(|doc| doc["profiles"]["rust-cli"]["round_1"][0]["round"] = json!(2));
    assert_eq!(
      QuestionBank::from_json(&json),
      Err(QuestionLoadError::Misplaced {
        id: "q-rust-cli-r1".into(),
        reason: "round does not match its bank key",
      })
    );
  }

  #[test]
  fn rejects_question_in_wrong_profile() {
    let json = bank(|doc| doc["profiles"]["rust-cli"]["round_1"][0]["profile"] = json!("rust-ui"));
    assert!(matches!(
      QuestionBank::from_json(&json),
      Err(QuestionLoadError::Misplaced {
        reason: "profile does not match its bank key",
        ..
      })
    ));
  }

  #[test]
  fn rejects_duplicate_question_id() {
    let json = bank(|doc| {
      doc["profiles"]["rust-cli"]["round_2"][0]["id"] = json!("q-rust-cli-r1");
    });
    assert_eq!(
      QuestionBank::from_json(&json),
      Err(QuestionLoadError::DuplicateId("q-rust-cli-r1".into()))
    );
  }

  #[test]
  fn rejects_empty_round() {
    let json = bank(|doc| doc["profiles"]["rust-cli"]["round_3"] = json!([]));
    assert_eq!(
      QuestionBank::from_json(&json),
      Err(QuestionLoadError::EmptyRound {
        profile: "rust-cli".into(),
        round: 3,
      })
    );
  }

  #[test]
  fn rejects_missing_profile() {
    let json = bank(|doc| {
      doc["profiles"]
        .as_object_mut()
        .expect("profiles")
        .remove("rust-cli");
    });
    assert_eq!(
      QuestionBank::from_json(&json),
      Err(QuestionLoadError::ProfileCount { found: 6 })
    );
  }
}
