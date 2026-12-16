//! Domain module (Foundation)
//!
//! This module contains the canonical, shared data structures and traits
//! for the Clarity project. It is strictly side-effect free and
//! isolated from the lattice and intent crates.

#![deny(clippy::unwrap_used)]
#![deny(clippy::expect_used)]
#![deny(clippy::panic)]
#![warn(clippy::pedantic)]
#![warn(clippy::nursery)]
#![forbid(unsafe_code)]

pub mod assessment;
pub mod error;
pub mod newtypes;
pub mod pme_adapter;
pub mod quality;
pub mod scenario;
pub mod straw_man;
pub mod types;

pub mod paths;

pub use error::ClarityError;
pub use newtypes::{
  AnswerId, AnswerValue, ArtifactId, BeadId, ContentHash, EventId, GateId, LocalBeadId,
  NewtypeError, ProviderName, QuestionId, RustProfile, SessionId, StepId, Timestamp,
};
pub use paths::{SafeExportPath, SafeProjectPath};
pub use pme_adapter::{AntithesisPoint, CdiEvidence, NfrTradeoffs, PmeEvidence};
pub use scenario::{Hole, HolePunchingResults, HoleType, ScenarioField};
pub use straw_man::{validate_limitations, StrawManTrap, StrawManValidation};
pub use types::{Answer, Behavior, Feature, Spec};
