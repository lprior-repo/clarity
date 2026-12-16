//! Shared planning types used by the CLI and product management engine.
use serde::{Deserialize, Serialize};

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
    let score = (value_score + obvious_score + real_score + possible_score) / 4.0;

    Self {
      score: round_score(score.clamp(0.0, 1.0)),
      value_score: round_score(value_score.clamp(0.0, 1.0)),
      obvious_score: round_score(obvious_score.clamp(0.0, 1.0)),
      real_score: round_score(real_score.clamp(0.0, 1.0)),
      possible_score: round_score(possible_score.clamp(0.0, 1.0)),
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

    if round_score(self.value_score) < 0.70 {
      recommendations.push("Focus on demonstrating clear, measurable value to users".to_string());
    }
    if round_score(self.obvious_score) < 0.70 {
      recommendations
        .push("Make the value proposition immediately apparent to new users".to_string());
    }
    if round_score(self.real_score) < 0.70 {
      recommendations.push("Validate that users and problem are real through research".to_string());
    }
    if round_score(self.possible_score) < 0.70 {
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

#[cfg(test)]
#[allow(clippy::float_cmp)]
mod tests {
  use super::*;

  #[test]
  fn pass_requires_the_dimension_floor_and_mean() {
    assert!(!VorpScore::new(0.70, 0.70, 0.70, 0.70).passes());
    assert!(!VorpScore::new(1.0, 0.68, 1.0, 1.0).passes());
    assert!(VorpScore::new(0.70, 0.80, 0.75, 0.75).passes());
  }

  #[test]
  fn borderline_dimension_scores_do_not_spuriously_fail_the_gate() {
    // One ULP below the 0.70 dimension floor: mathematically 0.70, but a
    // raw `>= 0.70` comparison rejects it.
    let below = f64::from_bits(0.7f64.to_bits() - 1);
    assert!(below < 0.7);

    let score = VorpScore::new(below, 0.8, 0.75, 0.75);
    // The stored dimension is the clean value, not the artifact.
    assert_eq!(score.value_score, 0.7);
    // Mean 0.75 and weakest 0.70: both gates met.
    assert!(score.passes());
    // Genuinely below the floor: still fails.
    assert!(!VorpScore::new(0.69, 0.8, 0.75, 0.75).passes());
  }

  #[test]
  fn vorp_scores_emit_clean_values() {
    // 0.1 + 0.2 leaves the 0.30000000000000004 artifact; the constructor
    // rounds it away so serialized scores carry no raw f64 artifacts.
    let score = VorpScore::new(0.1 + 0.2, 0.3, 0.3, 0.3);
    assert_eq!(score.value_score, 0.3);
    assert_eq!(score.score, 0.3);
  }

  #[test]
  fn directly_constructed_scores_round_at_comparison() {
    // Fields are public, so artifacts can arrive without going through new().
    let below_floor = f64::from_bits(0.7f64.to_bits() - 1);
    let below_mean = f64::from_bits(0.75f64.to_bits() - 1);
    let direct = VorpScore {
      score: below_mean,
      value_score: below_floor,
      obvious_score: 0.8,
      real_score: 0.75,
      possible_score: 0.75,
      replacement_comparison: String::new(),
      justification: String::new(),
    };
    // Raw comparisons would reject both; rounded comparisons accept.
    assert!(below_mean < 0.75);
    assert!(below_floor < 0.7);
    assert!(direct.passes());
  }
}
