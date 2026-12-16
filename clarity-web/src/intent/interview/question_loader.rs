//! Question Loader
//!
//! Loads interview questions from CUE files in the repository-root
//! `schemas/` directory. Both the built-in question bank and the custom
//! question overrides are resolved against the workspace root, so loading
//! does not depend on the process working directory.
//!
//! Ported from intent-cli/src/intent/question_loader.gleam

#![warn(clippy::unwrap_used)]
#![warn(clippy::expect_used)]
#![warn(clippy::panic)]
#![warn(clippy::pedantic)]
#![warn(clippy::nursery)]
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use thiserror::Error;

use super::types::{
  GateRef, Perspective, Question, QuestionCategory, QuestionPriority, RustProfile,
};
use crate::intent::interview::question_types::{
  QuestionCategoryType, QuestionPerspective, QuestionPriorityType,
};

/// Workspace-root-relative path to the built-in question bank schema.
const QUESTIONS_SCHEMA_PATH: &str = "schemas/questions.cue";

/// Workspace-root-relative path to the custom question overrides schema.
const CUSTOM_QUESTIONS_SCHEMA_PATH: &str = "schemas/custom-questions.cue";

/// Workspace-root-relative path to the canonical schema trust manifest.
const MANIFEST_PATH: &str = "schemas/manifest.json";

/// Resolve a workspace-root-relative path (e.g. `schemas/questions.cue`)
/// against the workspace root.
///
/// The workspace root is derived from `CARGO_MANIFEST_DIR` (the directory of
/// the `clarity-web` crate) at compile time, so resolution is deterministic
/// and independent of the process working directory.
///
/// # Examples
///
/// ```
/// use clarity_web::intent::interview::question_loader::resolve_schema_path;
///
/// let path = resolve_schema_path("schemas/questions.cue");
/// assert!(path.ends_with("schemas/questions.cue"));
/// ```
#[must_use]
pub fn resolve_schema_path(relative: &str) -> PathBuf {
  let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
  let workspace_root = manifest_dir
    .parent()
    .map_or_else(|| manifest_dir.to_path_buf(), Path::to_path_buf);
  workspace_root.join(relative)
}

/// Errors for question loading
#[derive(Debug, Clone, Error)]
pub enum QuestionLoadError {
  #[error("file not found: {path}")]
  FileNotFound { path: String },

  #[error("CUE export failed: {message}")]
  CueExportError { message: String },

  #[error("JSON parse error: {message}")]
  JsonParseError { message: String },

  #[error("question parse error: {message}")]
  QuestionParseError { message: String },

  #[error("security error: {message}")]
  SecurityError { message: String },

  /// §17A.6: the override's declared canonical schema hash is absent,
  /// mismatched, or the manifest itself is untrustworthy.
  #[error("schema trust manifest mismatch for {schema_path}: declared {declared}, manifest expects {expected}")]
  SchemaTrustManifestMismatch {
    schema_path: String,
    declared: String,
    expected: String,
  },

  /// §17A.9.5: a custom override weakened a canonical question gate.
  #[error("custom question override weakens canonical gate: {detail}")]
  OverrideWeakensGate { detail: String },
}

/// Loaded questions database
#[derive(Debug, Clone, Default)]
pub struct QuestionsDatabase {
  pub profiles: HashMap<RustProfile, ProfileQuestions>,
  pub common: CommonQuestions,
}

impl QuestionsDatabase {
  /// Mutable access to one profile's questions, inserting an empty entry if absent
  pub fn profile_mut(&mut self, profile: RustProfile) -> &mut ProfileQuestions {
    self.profiles.entry(profile).or_default()
  }
}

/// Questions for a specific profile by round
#[derive(Debug, Clone, Default)]
pub struct ProfileQuestions {
  pub round_1: Vec<Question>,
  pub round_2: Vec<Question>,
}

/// Common questions shared across all profiles
#[derive(Debug, Clone, Default)]
pub struct CommonQuestions {
  pub round_3: Vec<Question>,
  pub round_4: Vec<Question>,
  pub round_5: Vec<Question>,
}

/// Custom questions - optional overrides/additions
#[derive(Debug, Clone, Default)]
pub struct CustomQuestions {
  pub profiles: HashMap<RustProfile, CustomProfileQuestions>,
  pub common: Option<CustomCommonQuestions>,
}

/// Custom profile questions
#[derive(Debug, Clone, Default)]
pub struct CustomProfileQuestions {
  pub round_1: Option<Vec<Question>>,
  pub round_2: Option<Vec<Question>>,
}

/// Custom common questions
#[derive(Debug, Clone, Default)]
pub struct CustomCommonQuestions {
  pub round_3: Option<Vec<Question>>,
  pub round_4: Option<Vec<Question>>,
  pub round_5: Option<Vec<Question>>,
}

/// Load questions from a CUE file
///
/// # Errors
/// Returns `QuestionLoadError` if the file cannot be read or parsed.
pub fn load_questions(path: &str) -> Result<QuestionsDatabase, QuestionLoadError> {
  if path.is_empty() {
    return Err(QuestionLoadError::FileNotFound {
      path: path.to_string(),
    });
  }

  let contents = std::fs::read_to_string(path).map_err(|_| QuestionLoadError::FileNotFound {
    path: path.to_string(),
  })?;

  parse_questions_json(&contents)
}

/// Load questions from the default schema path, merging with custom questions
///
/// # Errors
/// Returns `QuestionLoadError` if questions cannot be loaded.
pub fn load_default_questions() -> Result<QuestionsDatabase, QuestionLoadError> {
  // Load built-in questions first
  let db = load_questions(&resolve_schema_path(QUESTIONS_SCHEMA_PATH).to_string_lossy())?;

  // Merge project-local overrides; only a missing custom file is tolerated.
  // §17A.6/§17A.8: trust-manifest and strengthening failures fail closed.
  match load_custom_questions(&resolve_schema_path(CUSTOM_QUESTIONS_SCHEMA_PATH).to_string_lossy())
  {
    Ok(custom) => merge_custom_questions(&db, &custom),
    Err(QuestionLoadError::FileNotFound { .. }) => Ok(db),
    Err(error) => Err(error),
  }
}

/// Load custom questions from a path
///
/// # Errors
/// Returns `QuestionLoadError` if the file cannot be read or parsed.
pub fn load_custom_questions(path: &str) -> Result<CustomQuestions, QuestionLoadError> {
  if path.is_empty() {
    return Err(QuestionLoadError::FileNotFound {
      path: path.to_string(),
    });
  }

  let contents = std::fs::read_to_string(path).map_err(|_| QuestionLoadError::FileNotFound {
    path: path.to_string(),
  })?;

  // §17A.6: fail closed unless the override declares the canonical
  // questions.cue hash recorded in schemas/manifest.json.
  validate_schema_hash(&contents)?;

  parse_custom_questions_json(&contents)
}

/// Parse JSON content into questions database
fn parse_questions_json(json_str: &str) -> Result<QuestionsDatabase, QuestionLoadError> {
  let value: serde_json::Value =
    serde_json::from_str(json_str).map_err(|error| QuestionLoadError::JsonParseError {
      message: error.to_string(),
    })?;

  parse_database(&value)
}

/// Parse database from JSON value
fn parse_database(value: &serde_json::Value) -> Result<QuestionsDatabase, QuestionLoadError> {
  let obj = value
    .as_object()
    .ok_or_else(|| QuestionLoadError::QuestionParseError {
      message: "Root must be an object".to_string(),
    })?;

  let profiles = RustProfile::ALL
    .into_iter()
    .map(|profile| {
      parse_profile_questions(obj.get(profile.as_str())).map(|questions| (profile, questions))
    })
    .collect::<Result<HashMap<_, _>, _>>()?;

  Ok(QuestionsDatabase {
    profiles,
    common: parse_common_questions(obj.get("common"))?,
  })
}

/// Parse profile questions from JSON value
fn parse_profile_questions(
  value: Option<&serde_json::Value>,
) -> Result<ProfileQuestions, QuestionLoadError> {
  match value {
    Some(v) => {
      let obj = v
        .as_object()
        .ok_or_else(|| QuestionLoadError::QuestionParseError {
          message: "Profile questions must be an object".to_string(),
        })?;

      Ok(ProfileQuestions {
        round_1: parse_question_list(obj.get("round_1"))?,
        round_2: parse_question_list(obj.get("round_2"))?,
      })
    }
    None => Ok(ProfileQuestions::default()),
  }
}

/// Parse common questions from JSON value
fn parse_common_questions(
  value: Option<&serde_json::Value>,
) -> Result<CommonQuestions, QuestionLoadError> {
  match value {
    Some(v) => {
      let obj = v
        .as_object()
        .ok_or_else(|| QuestionLoadError::QuestionParseError {
          message: "Common questions must be an object".to_string(),
        })?;

      Ok(CommonQuestions {
        round_3: parse_question_list(obj.get("round_3"))?,
        round_4: parse_question_list(obj.get("round_4"))?,
        round_5: parse_question_list(obj.get("round_5"))?,
      })
    }
    None => Ok(CommonQuestions::default()),
  }
}

/// Parse a list of questions from JSON value
fn parse_question_list(
  value: Option<&serde_json::Value>,
) -> Result<Vec<Question>, QuestionLoadError> {
  match value {
    Some(serde_json::Value::Array(arr)) => arr.iter().map(parse_question).collect(),
    _ => Ok(Vec::new()),
  }
}

/// Parse a single question from JSON value
fn parse_question(value: &serde_json::Value) -> Result<Question, QuestionLoadError> {
  let obj = value
    .as_object()
    .ok_or_else(|| QuestionLoadError::QuestionParseError {
      message: "Question must be an object".to_string(),
    })?;

  let id = get_string_field(obj, "id")?;
  let round = get_u32_field(obj, "round")?;
  let perspective_str = get_string_field(obj, "perspective")?;
  let category_str = get_string_field(obj, "category")?;
  let priority_str = get_string_field(obj, "priority")?;
  let question_text = get_string_field(obj, "question")?;
  let context = get_string_field(obj, "context")?;
  let example = get_string_field(obj, "example")?;

  // Convert string types to enum types
  let perspective = convert_perspective(&perspective_str);
  let category = convert_category(&category_str);
  let priority = convert_priority(&priority_str);

  Ok(Question {
    id,
    round,
    perspective,
    category,
    priority,
    question: question_text,
    context,
    example,
    expected_type: get_optional_string_field(obj, "expected_type")
      .unwrap_or_else(|| "text".to_string()),
    extract_into: get_optional_string_list(obj, "extract_into").unwrap_or_default(),
    depends_on: get_optional_string_list(obj, "depends_on").unwrap_or_default(),
    blocks: get_optional_string_list(obj, "blocks").unwrap_or_default(),
    gates: parse_gate_list(obj.get("gates")),
  })
}

/// Convert perspective string to enum
fn convert_perspective(s: &str) -> Perspective {
  match QuestionPerspective::parse(s) {
    Ok(QuestionPerspective::Developer) => Perspective::Developer,
    Ok(QuestionPerspective::Ops) => Perspective::Ops,
    Ok(QuestionPerspective::Security) => Perspective::Security,
    Ok(QuestionPerspective::Business) => Perspective::Business,
    Ok(QuestionPerspective::Reviewer) => Perspective::Reviewer,
    Ok(QuestionPerspective::User) | Err(_) => Perspective::User,
  }
}

/// Convert category string to enum
fn convert_category(s: &str) -> QuestionCategory {
  match QuestionCategoryType::parse(s) {
    Ok(QuestionCategoryType::ErrorCase) => QuestionCategory::ErrorCase,
    Ok(QuestionCategoryType::EdgeCase) => QuestionCategory::EdgeCase,
    Ok(QuestionCategoryType::Constraint) => QuestionCategory::Constraint,
    Ok(QuestionCategoryType::Dependency) => QuestionCategory::Dependency,
    Ok(QuestionCategoryType::NonFunctional) => QuestionCategory::NonFunctional,
    Ok(QuestionCategoryType::Security) => QuestionCategory::Security,
    Ok(QuestionCategoryType::Verification) => QuestionCategory::Verification,
    Ok(QuestionCategoryType::Recovery) => QuestionCategory::Recovery,
    Ok(QuestionCategoryType::HappyPath) | Err(_) => QuestionCategory::HappyPath,
  }
}

/// Convert priority string to enum
fn convert_priority(s: &str) -> QuestionPriority {
  match QuestionPriorityType::parse(s) {
    Ok(QuestionPriorityType::Critical) => QuestionPriority::Critical,
    Ok(QuestionPriorityType::NiceToHave) => QuestionPriority::NiceToHave,
    Ok(QuestionPriorityType::Important) | Err(_) => QuestionPriority::Important,
  }
}

/// Get required string field from object
fn get_string_field(
  obj: &serde_json::Map<String, serde_json::Value>,
  key: &str,
) -> Result<String, QuestionLoadError> {
  obj
    .get(key)
    .and_then(|v| v.as_str())
    .map(String::from)
    .ok_or_else(|| QuestionLoadError::QuestionParseError {
      message: format!("Missing or invalid field: {key}"),
    })
}

/// Get required u32 field from object
fn get_u32_field(
  obj: &serde_json::Map<String, serde_json::Value>,
  key: &str,
) -> Result<u32, QuestionLoadError> {
  obj
    .get(key)
    .and_then(serde_json::Value::as_u64)
    .map(|n| u32::try_from(n).map_or(1, |v| v))
    .ok_or_else(|| QuestionLoadError::QuestionParseError {
      message: format!("Missing or invalid field: {key}"),
    })
}

/// Get optional string field from object
fn get_optional_string_field(
  obj: &serde_json::Map<String, serde_json::Value>,
  key: &str,
) -> Option<String> {
  obj.get(key).and_then(|v| v.as_str()).map(String::from)
}

/// Get optional string list field from object
fn get_optional_string_list(
  obj: &serde_json::Map<String, serde_json::Value>,
  key: &str,
) -> Option<Vec<String>> {
  obj.get(key).and_then(|v| {
    v.as_array().map(|arr| {
      arr
        .iter()
        .filter_map(|item| item.as_str().map(String::from))
        .collect()
    })
  })
}

/// Parse the canonical `gates` list from a question object, mirroring
/// `#GateRef` in schemas/questions.cue. Missing gates parse as empty.
fn parse_gate_list(value: Option<&serde_json::Value>) -> Vec<GateRef> {
  value
    .and_then(|v| v.as_array())
    .map_or_else(Vec::new, |arr| {
      arr.iter().filter_map(parse_gate_ref).collect()
    })
}

/// Parse one `#GateRef` entry; `required` defaults to true per the schema.
fn parse_gate_ref(value: &serde_json::Value) -> Option<GateRef> {
  let obj = value.as_object()?;
  let gate_id = obj.get("gate_id")?.as_str()?;
  let required = obj
    .get("required")
    .and_then(serde_json::Value::as_bool)
    .unwrap_or(true);
  Some(GateRef {
    gate_id: gate_id.to_string(),
    required,
  })
}

/// §17A.6: fail closed unless the override declares the canonical
/// questions.cue hash recorded in schemas/manifest.json.
fn validate_schema_hash(contents: &str) -> Result<(), QuestionLoadError> {
  let expected = canonical_questions_schema_hash()?;
  let declared = extract_declared_schema_hash(contents);
  match declared.as_deref().map(normalize_schema_hash) {
    Some(declared_hash) if declared_hash == expected => Ok(()),
    _ => Err(QuestionLoadError::SchemaTrustManifestMismatch {
      schema_path: QUESTIONS_SCHEMA_PATH.to_string(),
      declared: declared.unwrap_or_else(|| "<absent>".to_string()),
      expected,
    }),
  }
}

/// Read the canonical questions.cue SHA-256 from schemas/manifest.json.
/// An unreadable or entry-less manifest fails closed as a trust mismatch.
fn canonical_questions_schema_hash() -> Result<String, QuestionLoadError> {
  let trust_failure = |declared: &str| QuestionLoadError::SchemaTrustManifestMismatch {
    schema_path: QUESTIONS_SCHEMA_PATH.to_string(),
    declared: declared.to_string(),
    expected: "<unavailable: manifest untrusted>".to_string(),
  };

  let manifest_path = resolve_schema_path(MANIFEST_PATH);
  let text =
    std::fs::read_to_string(&manifest_path).map_err(|_| trust_failure("<manifest unreadable>"))?;
  let manifest: serde_json::Value =
    serde_json::from_str(&text).map_err(|_| trust_failure("<manifest invalid>"))?;

  let entries: Vec<serde_json::Value> = manifest
    .get("schemas")
    .and_then(|value| value.as_array())
    .cloned()
    .unwrap_or_default();

  for entry in entries {
    let rel = entry
      .get("path")
      .and_then(|value| value.as_str())
      .unwrap_or("");
    if rel == QUESTIONS_SCHEMA_PATH {
      if let Some(hash) = entry.get("sha256").and_then(|value| value.as_str()) {
        return Ok(normalize_schema_hash(hash));
      }
    }
  }

  Err(QuestionLoadError::SchemaTrustManifestMismatch {
    schema_path: QUESTIONS_SCHEMA_PATH.to_string(),
    declared: "<absent>".to_string(),
    expected: "<absent from manifest>".to_string(),
  })
}

/// Extract the declared `schema_hash` from override content, tolerating both
/// JSON (`"schema_hash": "..."`) and CUE text (`schema_hash: "..."`) shapes.
/// Comment lines are skipped so prose cannot spoof the declaration.
fn extract_declared_schema_hash(contents: &str) -> Option<String> {
  if let Ok(value) = serde_json::from_str::<serde_json::Value>(contents) {
    if let Some(hash) = value.get("schema_hash").and_then(|value| value.as_str()) {
      return Some(hash.to_string());
    }
  }

  for line in contents.lines() {
    let trimmed = line.trim_start();
    if trimmed.starts_with("//") {
      continue;
    }
    let value_part = if let Some(rest) = trimmed.strip_prefix("schema_hash:") {
      rest
    } else if let Some(rest) = trimmed.strip_prefix("\"schema_hash\":") {
      rest
    } else {
      continue;
    };

    let after = value_part.trim_start();
    if let Some(quoted) = after.strip_prefix('"') {
      if let Some(end) = quoted.find('"') {
        return Some(quoted[..end].to_string());
      }
    }

    let end = after.find(['\n', ',', '}']).unwrap_or(after.len());
    let token = after[..end].trim();
    if token.len() == 64 && token.chars().all(|c| c.is_ascii_hexdigit()) {
      return Some(token.to_string());
    }
  }
  None
}

/// Normalize a schema hash: strip a `sha256:` prefix, trim, lowercase.
fn normalize_schema_hash(hash: &str) -> String {
  hash
    .strip_prefix("sha256:")
    .unwrap_or(hash)
    .trim()
    .to_lowercase()
}

/// Parse custom questions JSON
fn parse_custom_questions_json(json_str: &str) -> Result<CustomQuestions, QuestionLoadError> {
  let value: serde_json::Value =
    serde_json::from_str(json_str).map_err(|error| QuestionLoadError::JsonParseError {
      message: error.to_string(),
    })?;

  parse_custom_database(&value)
}

/// Parse custom database from JSON value
fn parse_custom_database(value: &serde_json::Value) -> Result<CustomQuestions, QuestionLoadError> {
  let obj = value.as_object();

  match obj {
    Some(obj) => {
      let mut profiles = HashMap::new();
      for profile in RustProfile::ALL {
        if let Some(questions) = parse_custom_profile_questions(obj.get(profile.as_str()))? {
          profiles.insert(profile, questions);
        }
      }
      Ok(CustomQuestions {
        profiles,
        common: parse_custom_common_questions(obj.get("common"))?,
      })
    }
    None => Ok(CustomQuestions::default()),
  }
}

/// Parse custom profile questions
fn parse_custom_profile_questions(
  value: Option<&serde_json::Value>,
) -> Result<Option<CustomProfileQuestions>, QuestionLoadError> {
  match value {
    Some(v) if v.is_object() => {
      let obj = v
        .as_object()
        .ok_or_else(|| QuestionLoadError::QuestionParseError {
          message: "Custom profile questions must be an object".to_string(),
        })?;

      Ok(Some(CustomProfileQuestions {
        round_1: parse_question_list(obj.get("round_1")).ok(),
        round_2: parse_question_list(obj.get("round_2")).ok(),
      }))
    }
    _ => Ok(None),
  }
}

/// Parse custom common questions
fn parse_custom_common_questions(
  value: Option<&serde_json::Value>,
) -> Result<Option<CustomCommonQuestions>, QuestionLoadError> {
  match value {
    Some(v) if v.is_object() => {
      let obj = v
        .as_object()
        .ok_or_else(|| QuestionLoadError::QuestionParseError {
          message: "Custom common questions must be an object".to_string(),
        })?;

      Ok(Some(CustomCommonQuestions {
        round_3: parse_question_list(obj.get("round_3")).ok(),
        round_4: parse_question_list(obj.get("round_4")).ok(),
        round_5: parse_question_list(obj.get("round_5")).ok(),
      }))
    }
    _ => Ok(None),
  }
}

/// Merge custom questions with built-in questions
/// Custom questions with same ID override built-ins; new IDs are added
///
/// # Errors
/// Returns `QuestionLoadError::OverrideWeakensGate` (§17A.9.5) when an
/// override weakens a canonical question.
fn merge_custom_questions(
  db: &QuestionsDatabase,
  custom: &CustomQuestions,
) -> Result<QuestionsDatabase, QuestionLoadError> {
  let mut profiles = HashMap::with_capacity(RustProfile::ALL.len());
  for profile in RustProfile::ALL {
    let base = db.profiles.get(&profile).cloned().unwrap_or_default();
    profiles.insert(
      profile,
      merge_profile(&base, custom.profiles.get(&profile))?,
    );
  }
  Ok(QuestionsDatabase {
    profiles,
    common: merge_common(&db.common, custom.common.as_ref())?,
  })
}

/// Merge profile questions
fn merge_profile(
  base: &ProfileQuestions,
  custom: Option<&CustomProfileQuestions>,
) -> Result<ProfileQuestions, QuestionLoadError> {
  match custom {
    None => Ok(base.clone()),
    Some(c) => Ok(ProfileQuestions {
      round_1: merge_question_list(&base.round_1, c.round_1.as_deref())?,
      round_2: merge_question_list(&base.round_2, c.round_2.as_deref())?,
    }),
  }
}

/// Merge common questions
fn merge_common(
  base: &CommonQuestions,
  custom: Option<&CustomCommonQuestions>,
) -> Result<CommonQuestions, QuestionLoadError> {
  match custom {
    None => Ok(base.clone()),
    Some(c) => Ok(CommonQuestions {
      round_3: merge_question_list(&base.round_3, c.round_3.as_deref())?,
      round_4: merge_question_list(&base.round_4, c.round_4.as_deref())?,
      round_5: merge_question_list(&base.round_5, c.round_5.as_deref())?,
    }),
  }
}

/// Merge question lists, with custom overriding by ID.
///
/// §17A.9.5 strengthening-only: overriding a canonical question may
/// strengthen gates, but shall not weaken them.
fn merge_question_list(
  base: &[Question],
  custom: Option<&[Question]>,
) -> Result<Vec<Question>, QuestionLoadError> {
  let Some(custom_questions) = custom else {
    return Ok(base.to_vec());
  };

  let mut merged = Vec::with_capacity(base.len() + custom_questions.len());
  for base_question in base {
    match custom_questions.iter().find(|cq| cq.id == base_question.id) {
      Some(override_question) => {
        validate_override(base_question, override_question)?;
        merged.push(override_question.clone());
      }
      None => merged.push(base_question.clone()),
    }
  }
  for custom_question in custom_questions {
    if !base.iter().any(|bq| bq.id == custom_question.id) {
      merged.push(custom_question.clone());
    }
  }
  Ok(merged)
}

/// §17A.9.5: reject overrides that weaken a canonical question.
///
/// Weakening forms: blanked question text, dropped required gates, priority
/// downgrade, or swapping a security/verification category.
fn validate_override(base: &Question, custom: &Question) -> Result<(), QuestionLoadError> {
  if !base.question.trim().is_empty() && custom.question.trim().is_empty() {
    return Err(QuestionLoadError::OverrideWeakensGate {
      detail: format!("question {}: override blanks the question text", base.id),
    });
  }

  for gate in &base.gates {
    if !gate.required {
      continue;
    }
    let kept = custom
      .gates
      .iter()
      .any(|g| g.gate_id == gate.gate_id && g.required);
    if !kept {
      return Err(QuestionLoadError::OverrideWeakensGate {
        detail: format!(
          "question {}: override drops required gate {}",
          base.id, gate.gate_id
        ),
      });
    }
  }

  if priority_rank(base.priority) > priority_rank(custom.priority) {
    return Err(QuestionLoadError::OverrideWeakensGate {
      detail: format!(
        "question {}: override downgrades priority from {:?} to {:?}",
        base.id, base.priority, custom.priority
      ),
    });
  }

  if matches!(
    base.category,
    QuestionCategory::Security | QuestionCategory::Verification
  ) && base.category != custom.category
  {
    return Err(QuestionLoadError::OverrideWeakensGate {
      detail: format!(
        "question {}: override swaps {:?} category for {:?}",
        base.id, base.category, custom.category
      ),
    });
  }

  Ok(())
}

/// Severity rank for priority-downgrade detection: higher is stronger.
const fn priority_rank(priority: QuestionPriority) -> u8 {
  match priority {
    QuestionPriority::Critical => 3,
    QuestionPriority::Important => 2,
    QuestionPriority::NiceToHave => 1,
  }
}

/// Get questions for a specific profile and round from a loaded database
#[must_use]
pub fn get_questions(db: &QuestionsDatabase, profile: RustProfile, round: u32) -> Vec<Question> {
  let profile_questions = db.profiles.get(&profile);
  match round {
    1 => profile_questions.map_or_else(Vec::new, |p| p.round_1.clone()),
    2 => profile_questions.map_or_else(Vec::new, |p| p.round_2.clone()),
    3 => db.common.round_3.clone(),
    4 => db.common.round_4.clone(),
    5 => db.common.round_5.clone(),
    _ => Vec::new(),
  }
}

/// Format a `QuestionLoadError` as a human-readable string
#[must_use]
pub fn format_error(error: &QuestionLoadError) -> String {
  match error {
    QuestionLoadError::FileNotFound { path } => format!("Questions file not found: {path}"),
    QuestionLoadError::CueExportError { message } => format!("CUE export failed:\n{message}"),
    QuestionLoadError::JsonParseError { message } => format!("JSON parse error: {message}"),
    QuestionLoadError::QuestionParseError { message } => {
      format!("Question parse error: {message}")
    }
    QuestionLoadError::SecurityError { message } => message.clone(),
    QuestionLoadError::SchemaTrustManifestMismatch {
      schema_path,
      declared,
      expected,
    } => {
      format!(
        "Schema trust manifest mismatch for {schema_path}: declared {declared}, manifest expects {expected}"
      )
    }
    QuestionLoadError::OverrideWeakensGate { detail } => {
      format!("Custom question override weakens canonical gates: {detail}")
    }
  }
}

#[cfg(test)]
#[allow(
  clippy::unwrap_used,
  clippy::expect_used,
  clippy::panic,
  clippy::float_cmp,
  clippy::needless_collect,
  clippy::unnecessary_debug_formatting,
  clippy::match_same_arms,
  clippy::option_if_let_else,
  clippy::suspicious_else_formatting,
  clippy::manual_let_else,
  clippy::match_wild_err_arm,
  clippy::match_like_matches_macro,
  clippy::needless_pass_by_value
)]
mod tests {

  use super::*;

  #[test]
  fn test_parse_questions_json_empty() {
    let json = r"{}";
    let db = parse_questions_json(json).unwrap();
    assert!(get_questions(&db, RustProfile::RustWebService, 1).is_empty());
    assert!(db.common.round_3.is_empty());
  }

  #[test]
  fn test_parse_questions_json_with_questions() {
    let json = r#"{
      "rust-web-service": {
        "round_1": [
          {
            "id": "q1",
            "round": 1,
            "perspective": "user",
            "category": "happy_path",
            "priority": "critical",
            "question": "What should this API do?",
            "context": "Core purpose",
            "example": "Describe the API"
          }
        ]
      }
    }"#;
    let db = parse_questions_json(json).unwrap();
    let questions = get_questions(&db, RustProfile::RustWebService, 1);
    assert_eq!(questions.len(), 1);
    assert_eq!(questions[0].id, "q1");
  }

  #[test]
  fn test_parse_questions_json_legacy_profile_key_is_not_loaded() {
    let json = r#"{ "api": { "round_1": [ { "id": "q1" } ] } }"#;
    let db = parse_questions_json(json).unwrap();
    assert!(get_questions(&db, RustProfile::RustWebService, 1).is_empty());
  }

  #[test]
  fn test_get_questions_web_service_round_1() {
    let mut db = QuestionsDatabase::default();
    db.profile_mut(RustProfile::RustWebService).round_1 = vec![Question {
      id: "test".to_string(),
      ..Question::default()
    }];
    let questions = get_questions(&db, RustProfile::RustWebService, 1);
    assert_eq!(questions.len(), 1);
    assert!(get_questions(&db, RustProfile::RustCli, 1).is_empty());
  }

  #[test]
  fn test_get_questions_common_rounds() {
    let db = QuestionsDatabase {
      common: CommonQuestions {
        round_3: vec![Question {
          id: "common-q".to_string(),
          ..Question::default()
        }],
        ..CommonQuestions::default()
      },
      ..QuestionsDatabase::default()
    };
    let questions = get_questions(&db, RustProfile::RustWebService, 3);
    assert_eq!(questions.len(), 1);
  }

  #[test]
  fn test_merge_question_list_no_custom() {
    let base = vec![Question {
      id: "base".to_string(),
      ..Question::default()
    }];
    let merged = merge_question_list(&base, None).unwrap();
    assert_eq!(merged.len(), 1);
  }

  #[test]
  fn test_merge_question_list_with_override() {
    let base = vec![Question {
      id: "q1".to_string(),
      question: "base question".to_string(),
      ..Question::default()
    }];
    let custom = vec![Question {
      id: "q1".to_string(),
      question: "custom question".to_string(),
      ..Question::default()
    }];
    let merged = merge_question_list(&base, Some(&custom)).unwrap();
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].question, "custom question");
  }

  #[test]
  fn test_merge_question_list_with_new() {
    let base = vec![Question {
      id: "q1".to_string(),
      ..Question::default()
    }];
    let custom = vec![Question {
      id: "q2".to_string(),
      ..Question::default()
    }];
    let merged = merge_question_list(&base, Some(&custom)).unwrap();
    assert_eq!(merged.len(), 2);
  }

  #[test]
  fn test_format_error_file_not_found() {
    let error = QuestionLoadError::FileNotFound {
      path: "test.cue".to_string(),
    };
    assert!(format_error(&error).contains("test.cue"));
  }

  #[test]
  fn test_load_questions_empty_path() {
    let result = load_questions("");
    assert!(matches!(
      result,
      Err(QuestionLoadError::FileNotFound { path }) if path.is_empty()
    ));
  }

  #[test]
  fn test_parse_questions_json_invalid_json_has_typed_payload() {
    let result = parse_questions_json("not json");

    assert!(matches!(
      result,
      Err(QuestionLoadError::JsonParseError { message }) if !message.is_empty()
    ));
  }

  #[test]
  fn test_parse_questions_json_non_object_root_has_typed_payload() {
    let result = parse_questions_json("[]");

    assert!(matches!(
      result,
      Err(QuestionLoadError::QuestionParseError { message })
        if message == "Root must be an object"
    ));
  }

  #[test]
  fn test_default_questions_database() {
    let db = QuestionsDatabase::default();
    assert!(get_questions(&db, RustProfile::RustWebService, 1).is_empty());
    assert!(db.common.round_3.is_empty());
  }

  #[test]
  fn test_resolve_schema_path_questions_cue_exists() {
    let path = resolve_schema_path(QUESTIONS_SCHEMA_PATH);
    assert!(path.ends_with("schemas/questions.cue"));
    assert!(
      path.is_file(),
      "questions schema not found at {}",
      path.display()
    );
  }

  #[test]
  fn test_resolve_schema_path_custom_questions_cue_exists() {
    let path = resolve_schema_path(CUSTOM_QUESTIONS_SCHEMA_PATH);
    assert!(path.ends_with("schemas/custom-questions.cue"));
    assert!(
      path.is_file(),
      "custom questions schema not found at {}",
      path.display()
    );
  }

  #[test]
  fn test_resolve_schema_path_is_absolute_and_under_schemas_dir() {
    // Absolute resolution must not depend on the process working directory:
    // a cwd-relative resolution would land under clarity-web/, which has no
    // schemas/ directory, and the file-existence tests above would fail.
    let path = resolve_schema_path(QUESTIONS_SCHEMA_PATH);
    assert!(path.is_absolute());
    assert!(path.parent().is_some_and(|dir| dir.ends_with("schemas")));
  }

  /// SHA-256 of the canonical questions.cue as recorded in manifest.json.
  fn manifest_questions_sha256() -> String {
    let manifest_path = resolve_schema_path(MANIFEST_PATH);
    let text = std::fs::read_to_string(&manifest_path).unwrap();
    let manifest: serde_json::Value = serde_json::from_str(&text).unwrap();
    let entries = manifest.get("schemas").and_then(|v| v.as_array()).unwrap();
    for entry in entries {
      if entry.get("path").and_then(|v| v.as_str()) == Some(QUESTIONS_SCHEMA_PATH) {
        return entry
          .get("sha256")
          .and_then(|v| v.as_str())
          .unwrap()
          .to_string();
      }
    }
    panic!("questions.cue absent from manifest");
  }

  fn write_temp_custom(name: &str, body: &str) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!("clarity-question-loader-{name}.json"));
    std::fs::write(&path, body).unwrap();
    path
  }

  fn security_base_question() -> Question {
    Question {
      id: "q-rust-web-service-security".to_string(),
      round: 4,
      perspective: Perspective::Security,
      category: QuestionCategory::Security,
      priority: QuestionPriority::Critical,
      question: "Which secret boundary must this service never violate?".to_string(),
      context: "Security gate".to_string(),
      example: "No raw keys in prompts".to_string(),
      gates: vec![GateRef {
        gate_id: "security".to_string(),
        required: true,
      }],
      ..Question::default()
    }
  }

  #[test]
  fn test_load_custom_questions_schema_hash_mismatch_fails_closed() {
    let path = write_temp_custom(
      "hash-mismatch",
      r#"{"schema_hash": "0000000000000000000000000000000000000000000000000000000000000000"}"#,
    );
    let result = load_custom_questions(path.to_str().unwrap());
    std::fs::remove_file(&path).ok();
    assert!(matches!(
      result,
      Err(QuestionLoadError::SchemaTrustManifestMismatch { .. })
    ));
  }

  #[test]
  fn test_load_custom_questions_missing_schema_hash_fails_closed() {
    let path = write_temp_custom("hash-absent", r#"{"rust-web-service": {"round_1": []}}"#);
    let result = load_custom_questions(path.to_str().unwrap());
    std::fs::remove_file(&path).ok();
    assert!(matches!(
      result,
      Err(QuestionLoadError::SchemaTrustManifestMismatch { .. })
    ));
  }

  #[test]
  fn test_load_custom_questions_matching_schema_hash_succeeds() {
    let expected = manifest_questions_sha256();
    let body = format!(r#"{{"schema_hash": "{expected}", "rust-web-service": {{"round_1": []}}}}"#);
    let path = write_temp_custom("hash-match", &body);
    let result = load_custom_questions(path.to_str().unwrap());
    std::fs::remove_file(&path).ok();
    let custom = result.unwrap();
    assert!(custom.profiles.contains_key(&RustProfile::RustWebService));
  }

  #[test]
  fn test_questions_schema_bytes_match_manifest_hash() {
    let path = resolve_schema_path(QUESTIONS_SCHEMA_PATH);
    let bytes = std::fs::read(&path).unwrap();
    let actual = crate::storage::canonical_sha256(&bytes);
    let actual_hex = actual.strip_prefix("sha256:").unwrap_or(&actual);
    assert_eq!(actual_hex, manifest_questions_sha256());
  }

  #[test]
  fn test_merge_rejects_blank_security_override() {
    let base = vec![security_base_question()];
    let custom = vec![Question {
      id: "q-rust-web-service-security".to_string(),
      question: "   ".to_string(),
      gates: vec![GateRef {
        gate_id: "security".to_string(),
        required: true,
      }],
      ..Question::default()
    }];
    let result = merge_question_list(&base, Some(&custom));
    assert!(matches!(
      result,
      Err(QuestionLoadError::OverrideWeakensGate { .. })
    ));
  }

  #[test]
  fn test_merge_rejects_dropped_required_gate() {
    let base = vec![security_base_question()];
    let custom = vec![Question {
      id: "q-rust-web-service-security".to_string(),
      question: "Sharper security question text".to_string(),
      gates: vec![GateRef {
        gate_id: "ears".to_string(),
        required: true,
      }],
      ..Question::default()
    }];
    let result = merge_question_list(&base, Some(&custom));
    assert!(matches!(
      result,
      Err(QuestionLoadError::OverrideWeakensGate { detail }) if detail.contains("security")
    ));
  }

  #[test]
  fn test_merge_rejects_priority_downgrade() {
    let base = vec![security_base_question()]; // Critical
    let custom = vec![Question {
      id: "q-rust-web-service-security".to_string(),
      priority: QuestionPriority::NiceToHave,
      question: "Same text kept".to_string(),
      gates: vec![GateRef {
        gate_id: "security".to_string(),
        required: true,
      }],
      ..Question::default()
    }];
    let result = merge_question_list(&base, Some(&custom));
    assert!(matches!(
      result,
      Err(QuestionLoadError::OverrideWeakensGate { .. })
    ));
  }

  #[test]
  fn test_merge_rejects_security_category_swap() {
    let base = vec![security_base_question()];
    let custom = vec![Question {
      id: "q-rust-web-service-security".to_string(),
      category: QuestionCategory::HappyPath,
      question: "Same text kept".to_string(),
      gates: vec![GateRef {
        gate_id: "security".to_string(),
        required: true,
      }],
      ..Question::default()
    }];
    let result = merge_question_list(&base, Some(&custom));
    assert!(matches!(
      result,
      Err(QuestionLoadError::OverrideWeakensGate { .. })
    ));
  }

  #[test]
  fn test_merge_accepts_strengthening_override() {
    let base = vec![security_base_question()];
    let custom = vec![Question {
      id: "q-rust-web-service-security".to_string(),
      question: "Sharper security question text".to_string(),
      priority: QuestionPriority::Critical,
      category: QuestionCategory::Security,
      gates: vec![
        GateRef {
          gate_id: "security".to_string(),
          required: true,
        },
        GateRef {
          gate_id: "kirk16".to_string(),
          required: true,
        },
      ],
      ..Question::default()
    }];
    let merged = merge_question_list(&base, Some(&custom)).unwrap();
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].gates.len(), 2);
    assert_eq!(merged[0].question, "Sharper security question text");
  }

  #[test]
  fn test_custom_questions_schema_aliases_canonical_question() {
    let path = resolve_schema_path(CUSTOM_QUESTIONS_SCHEMA_PATH);
    let text = std::fs::read_to_string(&path).unwrap();
    // §17A.1: the override schema must not define a competing #Question.
    assert!(
      !text.contains("#Question: {"),
      "custom-questions.cue must not redefine #Question"
    );
    // §17A.6: the declared canonical hash must match the manifest.
    assert!(
      text.contains(&manifest_questions_sha256()),
      "custom-questions.cue schema_hash must match manifest.json"
    );
    // Overrides must bind the canonical contract.
    assert!(
      text.contains("[...#Question]"),
      "custom-questions.cue must reference the canonical #Question"
    );
  }

  #[test]
  fn test_format_error_schema_trust_mismatch() {
    let error = QuestionLoadError::SchemaTrustManifestMismatch {
      schema_path: "schemas/questions.cue".to_string(),
      declared: "abc".to_string(),
      expected: "def".to_string(),
    };
    let text = format_error(&error);
    assert!(text.contains("Schema trust manifest mismatch"));
    assert!(text.contains("abc"));
    assert!(text.contains("def"));
  }
}
