//! Interview Submodule
//!
//! Core interview session management including:
//! - Session creation and lifecycle
//! - Gap detection (profile-specific required fields)
//! - Conflict detection (CAP theorem, anonymous+audit, perspective conflicts)
//! - JSONL storage and session diffing

pub mod answer_file;
pub mod interview_questions;
pub mod question_loader;
pub mod question_types;
pub mod storage;
pub mod types;

// Engine module will be added in WP12
// pub mod engine;

// Re-export types
pub use storage::*;
pub use types::*;
