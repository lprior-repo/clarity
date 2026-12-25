#![warn(clippy::unwrap_used)]
#![warn(clippy::expect_used)]
#![warn(clippy::panic)]
#![warn(clippy::pedantic)]
#![warn(clippy::nursery)]
#![forbid(unsafe_code)]

//! Lattice pattern implementations for requirements analysis.
//!
//! This module contains various pattern recognition and parsing modules
//! for requirements engineering patterns.

mod compact;
pub mod conflict_detection;
mod coverage;
pub mod ears;
pub mod effects;
pub mod gap_detection;
pub mod inversion;
pub mod premortem;
#[cfg(test)]
mod premortem_demo;
pub mod quality;

pub use compact::{
  clean_text, compact_artifacts, CompactAnswer, CompactError, CompactOutput, CompactSummary, Phase,
};
pub use coverage::{
  analyze_coverage, Component, CoverageError, CoverageGap, CoverageOutput, CoveredComponent, Task,
  UseCase,
};
pub use ears::*;
pub use effects::{
  detect_cycles, trace_effects, trace_effects_with_patterns, CausalPattern, DependencyEdge,
  DependencyNode, Effect, EffectsError, EffectsOutput,
};
pub use inversion::{
  apply_counterexample, apply_edge_case, apply_negation, apply_reversal, extract_assumptions,
  generate_challenges, invert, ChallengePattern, InversionChallenge, InversionError,
  InversionOutput, Severity,
};
pub use premortem::{
  generate_premortem, FailureCategory, FailureScenario, Likelihood, PremortemOutput,
};
pub use quality::*;

/// Mental Lattice invariants for quality assurance
///
/// These represent KIRK (Keep Invariants Regular and Known) patterns:
/// - Completeness: All required fields present
/// - Consistency: No contradictory requirements
/// - Testability: Acceptance criteria present
/// - Clarity: Minimal jargon and complexity
/// - Security: Auth/encryption/validation considered
pub type LatticeInvariants = quality::QualityScore;
