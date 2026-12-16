//! Verus proof crate root.
//!
//! Each `*_verus.rs` file is a standalone `verus!` artifact (verbatim mirror of a
//! production function + closed specs), anchored to `clarity-web/src/...`. They are
//! wired here as modules so `cargo verus` has a crate root to verify against.
//! The per-file `fn main()` is a scratch entrypoint, never invoked from proofs.
#![allow(dead_code, unused_imports, unused_macros)]

// behavior_verus.rs:43 uses `assume_specification [crate::Behavior::...]`; the
// crate root must expose it. Only crate:: reference across all 8 artifacts.
pub use behavior_verus::Behavior;

// Single crate-level entrypoint; the per-artifact scratch `fn main()`s in the
// modules below are dead code (allowed above) and never invoked by proofs.
fn main() {}

#[path = "../behavior_verus.rs"]
pub mod behavior_verus;
#[path = "../scenario_verus.rs"]
pub mod scenario_verus;
#[path = "../straw_man_verus.rs"]
pub mod straw_man_verus;
#[path = "../types_verus.rs"]
pub mod types_verus;
#[path = "../newtypes_verus.rs"]
pub mod newtypes_verus;
#[path = "../parser_verus.rs"]
pub mod parser_verus;
#[path = "../lattice_quality_verus.rs"]
pub mod lattice_quality_verus;
#[path = "../fjall_event_store_verus.rs"]
pub mod fjall_event_store_verus;