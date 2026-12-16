//! Shared planning types used by the CLI and product management engine.
use crate::server::{
  calculate_specificity, validate_o_dimension, validate_p_dimension, validate_r_dimension,
  validate_v_dimension,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Categories of potential failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FailureCategory {
  /// Users don't have the problem (problem risk)
  ProblemDoesntExist,
  /// Users won't adopt the solution (solution risk)
  NoAdoption,
  /// Business model doesn't work (business risk)
  BusinessModelFailure,
  /// Technical feasibility issues (technical risk)
  TechnicalInfeasibility,
  /// Market timing is wrong (timing risk)
  WrongTiming,
  /// Competition is too strong (competitive risk)
  CompetitiveThreat,
  /// Resource constraints (resource risk)
  ResourceConstraints,
}

impl FailureCategory {
  /// Get a description of this failure category.
  #[must_use]
  pub const fn description(&self) -> &'static str {
    match self {
      Self::ProblemDoesntExist => {
        "The problem you're solving may not actually exist or be important enough"
      }
      Self::NoAdoption => "Users may not adopt your solution despite having the problem",
      Self::BusinessModelFailure => "The business model may not be sustainable or profitable",
      Self::TechnicalInfeasibility => "The solution may be technically impossible or too complex",
      Self::WrongTiming => "The market timing may be wrong - too early or too late",
      Self::CompetitiveThreat => "Competition may prevent success",
      Self::ResourceConstraints => "Insufficient resources to execute successfully",
    }
  }

  /// Get all failure categories.
  #[must_use]
  pub const fn all() -> [Self; 7] {
    [
      Self::ProblemDoesntExist,
      Self::NoAdoption,
      Self::BusinessModelFailure,
      Self::TechnicalInfeasibility,
      Self::WrongTiming,
      Self::CompetitiveThreat,
      Self::ResourceConstraints,
    ]
  }
}

/// Scale used to clean heuristic scores to a fixed decimal precision.
const SCORE_SCALE: f64 = 1_000_000.0;

/// Round a heuristic score to six decimal places.
///
/// Scores built from word counts and keyword boosts are simple fractions,
/// but binary arithmetic can leave a value one ULP away from the intended
/// score (for example `0.29999999999999993` where `0.3` is meant, or
/// `0.30000000000000004` from `0.1 + 0.2`). Rounding before emission keeps
/// serialized scores free of raw f64 artifacts, and rounding before gate
/// comparison keeps borderline values from spuriously failing `>=` gates.
/// Rounding an already-rounded value is a no-op.
#[must_use]
pub fn round_score(value: f64) -> f64 {
  (value * SCORE_SCALE).round() / SCORE_SCALE
}

/// VORP (Value Over Replacement Product) score.
///
/// Measures how much better your product is compared to the next best alternative.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VorpScore {
  /// Overall VORP score (0.0-1.0)
  pub score: f64,
  /// Value dimension score
  pub value_score: f64,
  /// Obvious dimension score
  pub obvious_score: f64,
  /// Real dimension score
  pub real_score: f64,
  /// Possible dimension score
  pub possible_score: f64,
  /// Comparison to replacement product
  pub replacement_comparison: String,
  /// Justification for the score
  pub justification: String,
}

impl VorpScore {
  /// Create a new VORP score.
  #[must_use]
  pub fn new(value_score: f64, obvious_score: f64, real_score: f64, possible_score: f64) -> Self {
    // Clamp each dimension first so `score` is the mean of the same clamped values
    // exposed via `weakest_dimension()`/`passes()` (F8: previously the mean was
    // taken over raw dims while the per-dimension fields were clamped, which
    // diverged whenever a heuristic dim exceeded 1.0).
    let value_score = round_score(value_score.clamp(0.0, 1.0));
    let obvious_score = round_score(obvious_score.clamp(0.0, 1.0));
    let real_score = round_score(real_score.clamp(0.0, 1.0));
    let possible_score = round_score(possible_score.clamp(0.0, 1.0));
    let score = round_score((value_score + obvious_score + real_score + possible_score) / 4.0);

    Self {
      score,
      value_score,
      obvious_score,
      real_score,
      possible_score,
      replacement_comparison: String::new(),
      justification: String::new(),
    }
  }

  /// Add replacement product comparison.
  #[must_use]
  pub fn with_replacement(mut self, comparison: String) -> Self {
    self.replacement_comparison = comparison;
    self
  }

  /// Add justification.
  #[must_use]
  pub fn with_justification(mut self, justification: String) -> Self {
    self.justification = justification;
    self
  }

  /// Require at least 0.70 in each dimension and a 0.75 mean.
  ///
  /// Comparisons use [`round_score`] so a value one ULP below a floor does
  /// not spuriously fail the gate (cl-klw).
  #[must_use]
  pub fn passes(&self) -> bool {
    round_score(self.score) >= 0.75 && round_score(self.weakest_dimension().1) >= 0.70
  }

  /// Get the weakest dimension.
  #[must_use]
  pub fn weakest_dimension(&self) -> (&'static str, f64) {
    let dimensions = [
      ("Value", self.value_score),
      ("Obvious", self.obvious_score),
      ("Real", self.real_score),
      ("Possible", self.possible_score),
    ];

    dimensions
      .iter()
      .min_by(|a, b| {
        a.1
          .partial_cmp(&b.1)
          .map_or(std::cmp::Ordering::Equal, |v| v)
      })
      .map(|&(name, score)| (name, score))
      .map_or(("Value", 0.0), |v| v)
  }

  /// Get recommendations based on weak dimensions.
  #[must_use]
  pub fn recommendations(&self) -> Vec<String> {
    let mut recommendations = Vec::new();

    if self.value_score < 0.70 {
      recommendations.push("Focus on demonstrating clear, measurable value to users".to_string());
    }
    if self.obvious_score < 0.70 {
      recommendations
        .push("Make the value proposition immediately apparent to new users".to_string());
    }
    if self.real_score < 0.70 {
      recommendations.push("Validate that users and problem are real through research".to_string());
    }
    if self.possible_score < 0.70 {
      recommendations.push("Assess technical and resource feasibility more carefully".to_string());
    }

    recommendations
  }
}

impl Default for VorpScore {
  fn default() -> Self {
    Self::new(0.0, 0.0, 0.0, 0.0)
  }
}

// ============================================================================
// Interview answer heuristics (the single copy shared by the interview bin,
// the §12 PME adapter, and the gate derivation)
// ============================================================================

/// One parsed antithesis risk point.
///
/// §12 `PmeFailureCategoriesMapped` maps each of the three points to its
/// category; the point text is the user-visible statement.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Risk {
  /// PME failure category the point maps to.
  pub category: FailureCategory,
  /// Normalized point text (the statement emitted with the PME event).
  /// Skipped from the advisory gates report so raw risk reasoning never leaks
  /// into draft output; the PME antithesis event carries it as statement text.
  #[serde(skip)]
  pub point: String,
  /// Heuristic specificity score for the point (0.0-1.0).
  pub specificity: f64,
}

/// Assessment derived from the committed interview answers by text heuristics.
/// `None` means missing or unstructured evidence — never invented evidence.
#[derive(Clone, Debug, Serialize)]
pub struct Assessment {
  /// Three distinct categorized risks from the Antithesis Points answer.
  pub risks: Option<[Risk; 3]>,
  /// VORP score from the VORP Justification answer, with the Straw Man
  /// workarounds as the replacement comparison.
  pub vorp: Option<VorpScore>,
  /// Method label surfaced with the assessment.
  pub method: &'static str,
}

fn words(text: &str) -> impl Iterator<Item = String> + '_ {
  text
    .split(|c: char| !c.is_alphanumeric())
    .filter(|word| !word.is_empty())
    .map(str::to_lowercase)
}

// Word-count and keyword boosts cannot turn repeated filler into evidence.
fn score(text: &str, heuristic: fn(&str) -> f64) -> f64 {
  let distinct = words(text).collect::<BTreeSet<_>>();
  if distinct.len() < 4 {
    0.0
  } else {
    heuristic(text)
  }
}

fn risk_part(part: &str) -> Option<(Risk, String)> {
  let (label, point) = part.split_once(':')?;
  let category = match label.trim().to_ascii_lowercase().as_str() {
    "problem" => FailureCategory::ProblemDoesntExist,
    "adoption" => FailureCategory::NoAdoption,
    "business" => FailureCategory::BusinessModelFailure,
    "technical" => FailureCategory::TechnicalInfeasibility,
    "timing" => FailureCategory::WrongTiming,
    "competition" => FailureCategory::CompetitiveThreat,
    "resources" => FailureCategory::ResourceConstraints,
    _ => return None,
  };
  if point.trim().is_empty() {
    return None;
  }
  let normalized = words(point).collect::<Vec<_>>().join(" ");
  Some((
    Risk {
      category,
      point: normalized.clone(),
      specificity: score(point, calculate_specificity),
    },
    normalized,
  ))
}

/// Parse three distinct categorized risks separated by `|`
/// (`category: reason | category: reason | category: reason`).
#[must_use]
pub fn parse_risks(text: &str) -> Option<[Risk; 3]> {
  let mut parts = text.split('|');
  let (first, a) = risk_part(parts.next()?)?;
  let (second, b) = risk_part(parts.next()?)?;
  let (third, c) = risk_part(parts.next()?)?;
  (parts.next().is_none() && a != b && b != c && a != c).then_some([first, second, third])
}

/// Parse the four-part VORP justification (`value | obvious | real | possible`).
/// Freeform answers and unstructured splits yield `None`.
#[must_use]
pub fn parse_vorp(text: &str) -> Option<VorpScore> {
  if text.trim_start().starts_with("freeform:") {
    return None;
  }
  let mut parts = text.split('|').map(str::trim);
  let (v, o, r, p) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
  if parts.next().is_some() || [v, o, r, p].contains(&"") {
    return None;
  }
  Some(
    VorpScore::new(
      score(v, validate_v_dimension),
      score(o, validate_o_dimension),
      score(r, validate_r_dimension),
      score(p, validate_p_dimension),
    )
    .with_justification(text.trim().to_string()),
  )
}

/// Validate a structured answer for question `index` (§26.8).
///
/// Question 2 requires the three-part antithesis format and question 6 the
/// four-part VORP format when the answer uses pipes; freeform answers pass.
///
/// # Errors
/// Returns the remediation string when a piped answer breaks the required
/// structure for its question.
pub fn validate(index: usize, text: &str) -> Result<(), &'static str> {
  // A single shell pipeline or a boolean OR can occur in freeform prose.
  let pipes = text.matches('|').count();
  if text.trim_start().starts_with("freeform:")
    || pipes == 0
    || (pipes == 2 && text.contains("||"))
    || (pipes == 1 && (index != 2 || text.split('|').next().and_then(risk_part).is_none()))
  {
    return Ok(());
  }
  match index {
    2 if parse_risks(text).is_none() => {
      Err("Provide three distinct categorized risks separated by |. Example prefix: technical: ")
    }
    6 if parse_vorp(text).is_none() => {
      Err("Separate four nonempty descriptions with | in Value, Obvious, Real, Possible order.")
    }
    _ => Ok(()),
  }
}

impl Assessment {
  /// Derive the assessment from a committed log by answer order: question
  /// index 2 is the Antithesis Points answer, index 4 the Straw Man
  /// workarounds (the de facto replacement comparison), index 6 the VORP
  /// Justification answer. Answers are filtered to `UserAnswerRecorded`, so
  /// leading lock/start artifacts cannot shift the question slots.
  #[must_use]
  pub fn from_events(events: &[crate::storage::EventEnvelope]) -> Self {
    let answers: Vec<&crate::storage::EventEnvelope> = events
      .iter()
      .filter(|e| e.event_type == "UserAnswerRecorded")
      .collect();
    let answer = |n: usize| {
      answers
        .get(n)
        .and_then(|e| e.payload.get("answer"))
        .and_then(serde_json::Value::as_str)
    };
    let replacement = answer(4)
      .map(|workaround| format!("Current workarounds users rely on instead: {workaround}"));
    Self {
      risks: answer(2).and_then(parse_risks),
      vorp: answer(6)
        .and_then(parse_vorp)
        .map(|score| match replacement {
          Some(comparison) => score.with_replacement(comparison),
          None => score,
        }),
      method: "Text heuristics only. Null indicates missing or unstructured evidence.",
    }
  }

  /// §15 antithesis gate: each point at or above the 0.30 specificity floor
  /// (rounded) and a mean at or above 0.60.
  #[must_use]
  pub fn risks_pass(&self) -> bool {
    self.risks.as_ref().is_some_and(|points| {
      points.iter().all(|r| round_score(r.specificity) >= 0.30)
        && round_score(points.iter().map(|r| r.specificity).sum::<f64>() / 3.0) >= 0.60
    })
  }

  /// §15 VORP gate: per-dimension floor and mean from [`VorpScore::passes`].
  #[must_use]
  pub fn vorp_pass(&self) -> bool {
    self.vorp.as_ref().is_some_and(VorpScore::passes)
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn pass_requires_the_dimension_floor_and_mean() {
    assert!(!VorpScore::new(0.70, 0.70, 0.70, 0.70).passes());
    assert!(!VorpScore::new(1.0, 0.68, 1.0, 1.0).passes());
    assert!(VorpScore::new(0.70, 0.80, 0.75, 0.75).passes());
  }

  fn answer_event(seq: u64, text: &str) -> crate::storage::EventEnvelope {
    crate::storage::EventEnvelope {
      session_id: "session".to_string(),
      seq,
      event_id: format!("event-{seq}"),
      event_type: "UserAnswerRecorded".to_string(),
      payload: serde_json::json!({"answer": text}),
      created_at: String::new(),
      idempotency_key: String::new(),
      schema_version: "1.0.0".to_string(),
      actor: "test".to_string(),
      prev_event_hash: None,
      event_hash: None,
    }
  }

  fn full_log() -> Vec<crate::storage::EventEnvelope> {
    let mut events = vec![crate::storage::EventEnvelope {
      session_id: "session".to_string(),
      seq: 0,
      event_id: "event-start".to_string(),
      event_type: "InterviewStarted".to_string(),
      payload: serde_json::json!({"profile": "test"}),
      created_at: String::new(),
      idempotency_key: String::new(),
      schema_version: "1.0.0".to_string(),
      actor: "test".to_string(),
      prev_event_hash: None,
      event_hash: None,
    }];
    for seq in 1..=7u64 {
      events.push(answer_event(seq, &format!("answer for question {seq}")));
    }
    events
  }

  #[test]
  fn borderline_risk_scores_do_not_spuriously_fail_the_gate() {
    // One ULP below the intended 0.30 floor: binary arithmetic (0.1 + 0.2)
    // lands on 0.29999999999999993 instead of 0.30. Unrounded it fails the
    // `>= 0.30` gate; after round_score it is exactly 0.30 and passes.
    let ulp_below_floor = 0.299_999_999_999_999_93_f64;
    assert!(ulp_below_floor < 0.30, "raw ULP value sits below the gate");
    // Rounding maps the ULP-below value onto the 0.30 floor exactly.
    assert!((round_score(ulp_below_floor) - 0.30).abs() < 1e-9);

    let passes = |scores: [f64; 3]| {
      let mut result = Assessment::from_events(&[]);
      result.risks = Some(scores.map(|specificity| Risk {
        category: FailureCategory::NoAdoption,
        point: String::new(),
        specificity,
      }));
      result.risks_pass()
    };
    assert!(passes([ulp_below_floor, 1.0, 1.0]));
    // A genuinely-below value still fails after rounding.
    assert!(!passes([0.29, 1.0, 1.0]));
  }

  #[test]
  fn risk_thresholds_require_both_minimum_and_mean() {
    let passes = |scores: [f64; 3]| {
      let mut result = Assessment::from_events(&[]);
      result.risks = Some(scores.map(|specificity| Risk {
        category: FailureCategory::NoAdoption,
        point: String::new(),
        specificity,
      }));
      result.risks_pass()
    };
    assert!(passes([0.30, 0.75, 0.75]));
    assert!(!passes([0.29, 1.0, 1.0]));
    assert!(!passes([0.30, 0.75, 0.74]));
  }

  #[test]
  fn vorp_thresholds_require_both_minimum_and_mean() {
    let passes = |scores: [f64; 4]| {
      let mut result = Assessment::from_events(&[]);
      let [v, o, r, p] = scores;
      result.vorp = Some(VorpScore::new(v, o, r, p));
      result.vorp_pass()
    };
    assert!(passes([0.7, 0.8, 0.75, 0.75]));
    assert!(!passes([0.69, 1.0, 1.0, 1.0]));
    assert!(!passes([0.7, 0.7, 0.7, 0.7]));
  }

  #[test]
  fn risk_points_must_be_distinct_even_across_categories() {
    let point = "Two operators lose their work because only one session can be saved at a time";
    let duplicate = format!(
      "technical: {point} | adoption: {}. | timing: {point}",
      point.to_uppercase()
    );
    assert!(validate(2, &duplicate).is_err());
    assert!(parse_risks(&duplicate).is_none());
  }

  #[test]
  fn repetition_alone_cannot_pass() {
    let filler = "save 42 ".repeat(12);
    let explanation = format!("{filler} | clear {filler} | research {filler} | team {filler}");
    let mut result = Assessment::from_events(&[]);
    result.vorp = parse_vorp(&explanation);
    result.risks = parse_risks(&format!(
      "technical: {filler} | timing: slow {filler} | adoption: costly {filler}"
    ));
    assert!(!result.vorp_pass());
    assert!(!result.risks_pass());
  }

  #[test]
  #[allow(clippy::expect_used)]
  fn status_vorp_carries_justification_and_replacement_evidence() {
    let mut events = full_log();
    // Question index 4 (Straw Man workarounds) is answer slot 4; question
    // index 6 (VORP) is answer slot 6. Filtered answer indexing keeps these
    // stable regardless of leading lock/start artifacts.
    events[5].payload["answer"] = serde_json::json!("Operators export JSON by hand today");
    events[7].payload["answer"] = serde_json::json!(
      "Saves ten minutes a day per operator | Obvious in usage analytics | Real operators confirmed it | Possible with the existing export pipeline"
    );
    let assessment = Assessment::from_events(&events);
    let vorp = assessment.vorp.expect("structured VORP answer");
    assert_eq!(
      vorp.replacement_comparison,
      "Current workarounds users rely on instead: Operators export JSON by hand today"
    );
    assert!(!vorp.justification.is_empty());
  }
}
