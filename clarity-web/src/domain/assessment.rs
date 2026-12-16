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

/// One parsed risk point: failure category, normalized text, specificity score.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ParsedRisk {
  /// The failure category the risk maps to.
  pub category: FailureCategory,
  /// The normalized risk text (lowercased, whitespace-collapsed).
  pub point: String,
  /// Heuristic specificity score in `[0.0, 1.0]`.
  pub specificity: f64,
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

fn risk_point(part: &str) -> Option<(FailureCategory, String, f64)> {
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
  Some((category, normalized, score(point, calculate_specificity)))
}

/// Parse the three pipe-separated `category: point` risks into distinct points.
#[must_use]
pub fn parse_risks(text: &str) -> Option<[ParsedRisk; 3]> {
  let mut parts = text.split('|');
  let (c1, p1, s1) = risk_point(parts.next()?)?;
  let (c2, p2, s2) = risk_point(parts.next()?)?;
  let (c3, p3, s3) = risk_point(parts.next()?)?;
  let distinct = p1 != p2 && p2 != p3 && p1 != p3;
  (parts.next().is_none() && distinct).then_some([
    ParsedRisk {
      category: c1,
      point: p1,
      specificity: s1,
    },
    ParsedRisk {
      category: c2,
      point: p2,
      specificity: s2,
    },
    ParsedRisk {
      category: c3,
      point: p3,
      specificity: s3,
    },
  ])
}

/// Parse the four pipe-separated VORP dimensions into a [`VorpScore`].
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

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn pass_requires_the_dimension_floor_and_mean() {
    assert!(!VorpScore::new(0.70, 0.70, 0.70, 0.70).passes());
    assert!(!VorpScore::new(1.0, 0.68, 1.0, 1.0).passes());
    assert!(VorpScore::new(0.70, 0.80, 0.75, 0.75).passes());
  }
}
