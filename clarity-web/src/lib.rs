#![warn(clippy::pedantic)]
#![allow(clippy::suspicious_else_formatting)]
#![warn(clippy::nursery)]
#![forbid(unsafe_code)]
// Library crate - public items may not be used internally but are part of the public API
#![allow(dead_code)]

//! # clarity-web
//!
//! Requirements engineering library for the Clarity Planner: spec parsing and
//! validation, AI-assisted field extraction, quality scoring, and
//! planning-bead generation.
//!
//! ## Modules
//!
//! - [`config`] — AI provider configuration loading
//!   (`~/.config/clarity/ai.toml`)
//! - [`domain`] — canonical, side-effect-free planning types and error taxonomy
//! - [`intent`] — spec parsing, interview sessions, execution planning, and
//!   bead generation
//! - [`kirk`] — KIRK (Keep Invariants Regular and Known) contract types and
//!   type registry
//! - [`lattice`] — requirements pattern recognition (EARS, quality algebra,
//!   conflicts and gaps)
//! - [`providers`] — AI extraction provider trait and implementations
//! - [`server`] — plain server-side AI and planning entry points
//! - [`storage`] — XDG-compliant paths and event-sourced storage (fjall)
//! - [`types`] — shared phase and tab definitions, answer types, and prompt
//!   templates

pub mod config;
pub mod domain;
#[doc(hidden)]
pub mod input;
pub mod intent;
pub mod kirk;
pub mod lattice;
pub mod pme;
pub mod providers;
pub mod redaction;
pub mod reducer;
pub mod server;
pub mod storage;
pub mod types;

// Kani key-space harnesses for the fjall event store (beads cl-d7w / cl-kse).
// `cargo kani` sets `--cfg kani` and compiles this module, exposing the
// harnesses as `kani_proofs::verify_*`; normal builds/tests/clippy skip it.
#[cfg(kani)]
#[path = "../../proofs/fjall_event_store_kani.rs"]
mod kani_proofs;
