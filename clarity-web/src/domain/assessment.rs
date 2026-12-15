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
      score: score.clamp(0.0, 1.0),
      value_score: value_score.clamp(0.0, 1.0),
      obvious_score: obvious_score.clamp(0.0, 1.0),
      real_score: real_score.clamp(0.0, 1.0),
      possible_score: possible_score.clamp(0.0, 1.0),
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
    self.score >= 0.75 && self.weakest_dimension().1 >= 0.70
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
