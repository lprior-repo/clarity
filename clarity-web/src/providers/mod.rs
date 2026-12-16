#![warn(clippy::unwrap_used)]
#![warn(clippy::expect_used)]
#![warn(clippy::panic)]
#![warn(clippy::pedantic)]
#![warn(clippy::nursery)]
#![forbid(unsafe_code)]

//! Extraction provider trait and implementations
//!
//! This module defines the interface for extracting structured fields from
//! unstructured text using various AI providers (`OpenAI`, `Claude`, local models, etc.).

#[cfg(not(target_arch = "wasm32"))]
mod opencode;
#[cfg(not(target_arch = "wasm32"))]
pub mod resolution;
mod r#trait;

#[cfg(not(target_arch = "wasm32"))]
<<<<<<< HEAD
pub use opencode::{
  OpenCodeProvider, OpenCodeProviderOptions, PreparedProviderRequest, ASK_QUESTION_INSTRUCTION,
  EXTRACTION_INSTRUCTION, REPAIR_JSON_INSTRUCTION, REVIEW_ARTIFACT_INSTRUCTION,
=======
pub use opencode::{OpenCodeProvider, OpenCodeProviderOptions, PreparedProviderRequest};
#[cfg(not(target_arch = "wasm32"))]
pub use opencode::{
  ASK_QUESTION_INSTRUCTION, REPAIR_JSON_INSTRUCTION, REVIEW_ARTIFACT_INSTRUCTION,
>>>>>>> f43559c (clarity-web: implement §13 AI provider boundary)
  SUMMARIZE_INSTRUCTION,
};
pub use r#trait::{
  AiProvider, AiQuestion, AiQuestionKind, ExtractedFields, ExtractionContext, ExtractionError,
  ExtractionMetadata, ExtractionProvider, FieldExtraction, FieldType, JsonRepairResult,
  ProviderStatus, ReviewFinding, ReviewReport, ReviewSeverity, SchemaField, Summary,
};
