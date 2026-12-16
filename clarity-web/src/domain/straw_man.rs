#![warn(clippy::unwrap_used)]
#![warn(clippy::expect_used)]
#![warn(clippy::panic)]
#![warn(clippy::pedantic)]
#![warn(clippy::nursery)]
#![forbid(unsafe_code)]

use crate::pme::discover::persona_forge::HumanLimitation;
use serde::{Deserialize, Serialize};

/// Minimum average severity of modeled human limitations for a persona to
/// count as realistic (§12 HumanLimitation↔StrawManTrap composition).
/// Mirrors the `PersonaForge` insufficiency floor.
pub const MIN_REALISM_SEVERITY: f64 = 0.3;

/// Straw Man trap types that indicate unrealistic user persona assumptions.
///
/// These traps help validate that persona descriptions represent realistic users
/// rather than idealized or impossible user behaviors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Hash)]
pub enum StrawManTrap {
  /// User acts against their own self-interest or motivations.
  /// Example: "Users will pay for features they don't need"
  IrrationalActor,

  /// User magically loves every feature without discernment.
  /// Example: "Users will be delighted by all notifications"
  ManicPixieDreamUser,

  /// User tolerates excessive friction without abandonment.
  /// Example: "Users will complete a 20-step onboarding flow"
  StoicMonk,

  /// User possesses the developer's system knowledge.
  /// Example: "Users will know to check the config file"
  YourClone,
}

impl StrawManTrap {
  /// All straw man trap variants.
  #[must_use]
  pub const fn all() -> &'static [Self] {
    &[
      Self::IrrationalActor,
      Self::ManicPixieDreamUser,
      Self::StoicMonk,
      Self::YourClone,
    ]
  }

  /// Short label for display in UI.
  #[must_use]
  pub const fn label(self) -> &'static str {
    match self {
      Self::IrrationalActor => "Irrational Actor",
      Self::ManicPixieDreamUser => "Manic Pixie Dream User",
      Self::StoicMonk => "Stoic Monk",
      Self::YourClone => "Your Clone",
    }
  }

  /// Detailed description of what this trap means.
  #[must_use]
  pub const fn description(self) -> &'static str {
    match self {
      Self::IrrationalActor => {
        "User acts against their own motivations or self-interest. \
                 Real users optimize for their own goals, not yours."
      }
      Self::ManicPixieDreamUser => {
        "User magically loves everything without discernment. \
                 Real users have preferences, constraints, and competing priorities."
      }
      Self::StoicMonk => {
        "User tolerates immense friction without complaint. \
                 Real users abandon products at the first sign of difficulty."
      }
      Self::YourClone => {
        "User has your system knowledge and mental models. \
                 Real users don't know what you know about how the system works."
      }
    }
  }

  /// Checkbox label for the trap check UI.
  #[must_use]
  pub const fn checkbox_label(self) -> &'static str {
    match self {
      Self::IrrationalActor => "acting against own motivations?",
      Self::ManicPixieDreamUser => "magically loves everything?",
      Self::StoicMonk => "tolerating immense friction?",
      Self::YourClone => "has your system knowledge?",
    }
  }

  /// Human limitations that contradict this trap (§12 `HumanLimitation`↔
  /// `StrawManTrap` composition): modeling any of them makes the trap
  /// behavior unrealistic for the persona.
  #[must_use]
  pub const fn contradicted_by(self) -> &'static [HumanLimitation] {
    match self {
      // A risk-averse user protects their own interests and resists change;
      // they neither act against them nor love everything without discernment.
      Self::IrrationalActor | Self::ManicPixieDreamUser => &[HumanLimitation::RiskAverse],
      // Lazy, distracted, and impatient users abandon friction; they are not
      // stoic monks.
      Self::StoicMonk => &[
        HumanLimitation::Lazy,
        HumanLimitation::Distracted,
        HumanLimitation::Impatient,
      ],
      // Forgetful users do not carry the developer's system knowledge.
      Self::YourClone => &[HumanLimitation::Forgetful],
    }
  }
}

/// Validate a persona's modeled human limitations against the straw man
/// traps (§12 `HumanLimitation`↔`StrawManTrap` composition).
///
/// The [`StrawManTrap::StoicMonk`] trap fires when no modeled friction
/// limitation contradicts it: [`StrawManTrap::contradicted_by`] names Lazy,
/// Distracted, and Impatient, and at least one of those must carry a severity
/// at or above [`MIN_REALISM_SEVERITY`]. A persona that models no friction at
/// all, whose friction limitations all sit below the realism floor, or whose
/// limitations average below the floor, falls into the `StoicMonk` trap: real
/// users abandon products at the first sign of difficulty, so insufficient
/// modeled friction is an unrealistic persona.
#[must_use]
pub fn validate_limitations(limitations: &[(HumanLimitation, f64)]) -> StrawManValidation {
  if limitations.is_empty() {
    return StrawManValidation::new(vec![StrawManTrap::StoicMonk]);
  }
  let total: f64 = limitations
    .iter()
    .map(|(_, severity)| severity.clamp(0.0, 1.0))
    .sum();
  // Slice lengths are far below 2^53, so the cast is exact in practice.
  #[allow(clippy::cast_precision_loss)]
  let average = total / limitations.len() as f64;
  let friction_contradicts_stoic_monk = limitations.iter().any(|(kind, severity)| {
    StrawManTrap::StoicMonk.contradicted_by().contains(kind)
      && severity.clamp(0.0, 1.0) >= MIN_REALISM_SEVERITY
  });
  if average < MIN_REALISM_SEVERITY || !friction_contradicts_stoic_monk {
    StrawManValidation::new(vec![StrawManTrap::StoicMonk])
  } else {
    StrawManValidation::passing()
  }
}

/// Result of validating a persona description against straw man traps.
///
/// Tracks which traps were detected and whether the validation passed.
/// A validation passes only when no traps are detected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StrawManValidation {
  /// Traps detected in the persona description.
  pub traps_detected: Vec<StrawManTrap>,

  /// Whether the validation passed (no traps detected).
  /// This is true only when `traps_detected` is empty.
  pub passed: bool,
}

impl StrawManValidation {
  /// Create a new validation result.
  #[must_use]
  pub const fn new(traps_detected: Vec<StrawManTrap>) -> Self {
    let passed = traps_detected.is_empty();
    Self {
      traps_detected,
      passed,
    }
  }

  /// Create a passing validation (no traps detected).
  #[must_use]
  pub const fn passing() -> Self {
    Self {
      traps_detected: Vec::new(),
      passed: true,
    }
  }

  /// Check if a specific trap was detected.
  #[must_use]
  pub fn has_trap(&self, trap: StrawManTrap) -> bool {
    self.traps_detected.contains(&trap)
  }

  /// Get the count of detected traps.
  #[must_use]
  pub const fn trap_count(&self) -> usize {
    self.traps_detected.len()
  }

  /// Check if validation is valid (passed field matches `traps_detected.is_empty()`).
  /// This enforces the invariant that passed is true only when `traps_detected` is empty.
  #[must_use]
  pub const fn is_valid(&self) -> bool {
    self.passed == self.traps_detected.is_empty()
  }
}

impl Default for StrawManValidation {
  fn default() -> Self {
    Self::passing()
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
  fn test_straw_man_trap_all_returns_four_variants() {
    let all = StrawManTrap::all();
    assert_eq!(all.len(), 4);
    assert!(all.contains(&StrawManTrap::IrrationalActor));
    assert!(all.contains(&StrawManTrap::ManicPixieDreamUser));
    assert!(all.contains(&StrawManTrap::StoicMonk));
    assert!(all.contains(&StrawManTrap::YourClone));
  }

  #[test]
  fn test_straw_man_trap_labels() {
    assert_eq!(StrawManTrap::IrrationalActor.label(), "Irrational Actor");
    assert_eq!(
      StrawManTrap::ManicPixieDreamUser.label(),
      "Manic Pixie Dream User"
    );
    assert_eq!(StrawManTrap::StoicMonk.label(), "Stoic Monk");
    assert_eq!(StrawManTrap::YourClone.label(), "Your Clone");
  }

  #[test]
  fn test_straw_man_trap_descriptions_are_helpful() {
    for trap in StrawManTrap::all() {
      let desc = trap.description();
      assert!(
        !desc.is_empty(),
        "Description should not be empty for {trap:?}"
      );
      assert!(
        desc.len() > 20,
        "Description should be detailed for {trap:?}: {desc}"
      );
    }
  }

  #[test]
  fn test_straw_man_trap_checkbox_labels() {
    for trap in StrawManTrap::all() {
      let label = trap.checkbox_label();
      assert!(
        !label.is_empty(),
        "Checkbox label should not be empty for {trap:?}"
      );
      assert!(
        label.ends_with('?'),
        "Checkbox label should be a question for {trap:?}: {label}"
      );
    }
  }

  #[test]
  fn test_default_validation_passes() {
    let validation = StrawManValidation::default();
    assert!(validation.passed);
    assert!(validation.traps_detected.is_empty());
    assert!(validation.is_valid());
  }

  #[test]
  fn test_passing_validation() {
    let validation = StrawManValidation::passing();
    assert!(validation.passed);
    assert!(validation.traps_detected.is_empty());
    assert_eq!(validation.trap_count(), 0);
  }

  #[test]
  fn test_detected_traps_fails_validation() {
    let traps = vec![StrawManTrap::IrrationalActor, StrawManTrap::YourClone];
    let validation = StrawManValidation::new(traps);

    assert!(!validation.passed);
    assert_eq!(validation.traps_detected.len(), 2);
    assert_eq!(validation.trap_count(), 2);
    assert!(validation.is_valid()); // invariant holds
  }

  #[test]
  fn test_has_trap() {
    let traps = vec![StrawManTrap::StoicMonk];
    let validation = StrawManValidation::new(traps);

    assert!(validation.has_trap(StrawManTrap::StoicMonk));
    assert!(!validation.has_trap(StrawManTrap::IrrationalActor));
    assert!(!validation.has_trap(StrawManTrap::ManicPixieDreamUser));
    assert!(!validation.has_trap(StrawManTrap::YourClone));
  }

  #[test]
  fn test_validation_invariant_passed_matches_empty() {
    // Test that passed is always equal to traps_detected.is_empty()
    let passing = StrawManValidation::new(vec![]);
    assert_eq!(passing.passed, passing.traps_detected.is_empty());
    assert!(passing.is_valid());

    let failing = StrawManValidation::new(vec![StrawManTrap::IrrationalActor]);
    assert_eq!(failing.passed, failing.traps_detected.is_empty());
    assert!(failing.is_valid());

    // Multiple traps
    let multi = StrawManValidation::new(vec![
      StrawManTrap::IrrationalActor,
      StrawManTrap::ManicPixieDreamUser,
      StrawManTrap::StoicMonk,
      StrawManTrap::YourClone,
    ]);
    assert_eq!(multi.passed, multi.traps_detected.is_empty());
    assert!(multi.is_valid());
  }

  #[test]
  fn test_trap_serialization() -> Result<(), serde_json::Error> {
    let trap = StrawManTrap::ManicPixieDreamUser;
    let json = serde_json::to_string(&trap)?;

    let parsed: StrawManTrap = serde_json::from_str(&json)?;
    assert_eq!(parsed, StrawManTrap::ManicPixieDreamUser);
    Ok(())
  }

  #[test]
  fn test_validation_serialization() -> Result<(), serde_json::Error> {
    let validation =
      StrawManValidation::new(vec![StrawManTrap::IrrationalActor, StrawManTrap::StoicMonk]);

    let json = serde_json::to_string(&validation)?;

    let parsed: StrawManValidation = serde_json::from_str(&json)?;

    assert_eq!(parsed.traps_detected.len(), 2);
    assert!(!parsed.passed);
    Ok(())
  }

  #[test]
  fn test_contradicted_by_maps_limitations_to_traps() {
    assert!(StrawManTrap::StoicMonk
      .contradicted_by()
      .contains(&HumanLimitation::Lazy));
    assert!(StrawManTrap::StoicMonk
      .contradicted_by()
      .contains(&HumanLimitation::Distracted));
    assert!(StrawManTrap::StoicMonk
      .contradicted_by()
      .contains(&HumanLimitation::Impatient));
    assert!(StrawManTrap::IrrationalActor
      .contradicted_by()
      .contains(&HumanLimitation::RiskAverse));
    assert!(StrawManTrap::YourClone
      .contradicted_by()
      .contains(&HumanLimitation::Forgetful));
    // Every trap names at least one contradicting limitation.
    for trap in StrawManTrap::all() {
      assert!(
        !trap.contradicted_by().is_empty(),
        "trap {trap:?} should be contradictable"
      );
    }
  }

  #[test]
  fn test_validate_limitations_empty_fails_as_stoic_monk() {
    let validation = validate_limitations(&[]);
    assert!(!validation.passed);
    assert!(validation.has_trap(StrawManTrap::StoicMonk));
    assert!(validation.is_valid());
  }

  #[test]
  fn test_validate_limitations_below_floor_fails() {
    let limitations = [
      (HumanLimitation::Lazy, 0.1),
      (HumanLimitation::Distracted, 0.2),
      (HumanLimitation::Impatient, 0.1),
    ];
    let validation = validate_limitations(&limitations);
    assert!(!validation.passed);
    assert!(validation.has_trap(StrawManTrap::StoicMonk));
  }

  #[test]
  fn test_validate_limitations_realistic_passes() {
    let limitations = [
      (HumanLimitation::Lazy, 0.8),
      (HumanLimitation::Distracted, 0.6),
      (HumanLimitation::RiskAverse, 0.7),
    ];
    let validation = validate_limitations(&limitations);
    assert!(validation.passed);
    assert_eq!(validation.trap_count(), 0);
  }

  #[test]
  fn test_validate_limitations_friction_below_floor_fails() {
    // Severities average above the floor, but no friction limitation that
    // contradicts StoicMonk clears it: the persona is still a StoicMonk.
    let limitations = [
      (HumanLimitation::RiskAverse, 0.9),
      (HumanLimitation::Forgetful, 0.9),
      (HumanLimitation::Lazy, 0.0),
    ];
    let validation = validate_limitations(&limitations);
    assert!(!validation.passed);
    assert!(validation.has_trap(StrawManTrap::StoicMonk));
  }

  #[test]
  fn test_validate_limitations_friction_above_floor_passes() {
    let limitations = [
      (HumanLimitation::Distracted, 0.5),
      (HumanLimitation::RiskAverse, 0.5),
      (HumanLimitation::Impatient, 0.1),
    ];
    let validation = validate_limitations(&limitations);
    assert!(validation.passed);
    assert_eq!(validation.trap_count(), 0);
  }
  #[test]
  fn test_validate_limitations_clamps_severities() {
    // Out-of-range severities are clamped before averaging; a persona of
    // extreme values still averages above the floor.
    let limitations = [(HumanLimitation::Lazy, 5.0), (HumanLimitation::Lazy, -3.0)];
    let validation = validate_limitations(&limitations);
    assert!(validation.passed);
  }
}
