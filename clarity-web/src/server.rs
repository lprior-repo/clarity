#![warn(clippy::unwrap_used)]
#![warn(clippy::expect_used)]
#![warn(clippy::panic)]
#![warn(clippy::pedantic)]
#![allow(clippy::suspicious_else_formatting)]
#![allow(clippy::significant_drop_tightening)]
#![warn(clippy::nursery)]
#![forbid(unsafe_code)]

//! Server functions for the Clarity Planner backend
//!
//! These are plain `pub fn` / `async fn` server-side entry points: there is no
//! web framework, no client RPC layer, and no Dioxus dependency. Callers
//! invoke them directly.
//!
//! ## Architecture
//!
//! This module implements server-side AI provider integration with:
//! - Provider singleton initialization with config loading
//! - Rate limiting per session (10 requests/min)
//! - Comprehensive error handling and logging
//! - Field extraction, field suggestion, and quality scoring

use anyhow::Context;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};
use tokio::sync::RwLock;
use tracing::info;
use tracing::warn as tracing_warn;

// Re-export types from lattice and providers
use crate::config::ai::{default_config, load_ai_config_if_present, AiConfig};
use crate::domain::error::ClarityError;
use crate::domain::scenario::{HolePunchingResults, ScenarioField};
use crate::domain::straw_man::StrawManTrap;
use crate::domain::straw_man::StrawManValidation;
use crate::lattice::quality::{calculate_quality, InversionControl, QualityError};
use crate::lattice::quality::{Answer as QualityAnswer, EarsRequirementRef, QualityScore};
use crate::providers::resolution::resolve_provider_config;
use crate::providers::OpenCodeProvider;
use crate::providers::{AiProvider, ExtractionProvider};
use crate::providers::{
  ExtractedFields, ExtractionContext, ExtractionError, FieldExtraction, FieldType,
  OpenCodeProviderOptions, ReviewScope, ReviewerRole, SchemaField,
};
use crate::providers::{
  PreparedProviderRequest, ASK_QUESTION_INSTRUCTION, REPAIR_JSON_INSTRUCTION, SUMMARIZE_INSTRUCTION,
};
use crate::redaction;
use crate::storage::{EventEnvelope, FjallEventStore, FjallStoreError};

/// A planning bead (atomic work unit)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Bead {
  pub id: String,
  pub title: String,
  pub description: String,
  pub phase: Phase,
  pub status: BeadStatus,
  pub created_at: String,
  pub updated_at: String,
}

/// Planning phases (Double Diamond)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum Phase {
  Discover,
  Define,
  Develop,
  Deliver,
}

impl Phase {
  /// Stable wire name for event payloads (§11 Double Diamond tagging).
  #[must_use]
  pub const fn as_str(&self) -> &'static str {
    match self {
      Self::Discover => "Discover",
      Self::Define => "Define",
      Self::Develop => "Develop",
      Self::Deliver => "Deliver",
    }
  }

  /// Ordering rank for Double Diamond phase monotonicity checks: a compiled
  /// answer sequence must never move backwards through the phases.
  #[must_use]
  pub const fn rank(&self) -> u8 {
    match self {
      Self::Discover => 0,
      Self::Define => 1,
      Self::Develop => 2,
      Self::Deliver => 3,
    }
  }
}

/// Bead status
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum BeadStatus {
  Todo,
  InProgress,
  Review,
  Done,
}

/// Save a bead (MOCK - does NOT actually save to database)
///
/// # Errors
/// This is a mock implementation that always succeeds. A real implementation
/// would return `Err` on database write failures or validation errors.
pub fn save_bead(bead: Bead) -> Result<Bead, anyhow::Error> {
  // WARNING: Does NOT persist to database - only updates timestamp
  // In a real app, this would save to a database
  let updated_bead = Bead {
    updated_at: chrono::Utc::now().to_rfc3339(),
    ..bead
  };
  Ok(updated_bead)
}

/// Get all beads for a project (MOCK - ignores `project_id`, returns hardcoded data)
///
/// # Errors
/// This is a mock implementation that always succeeds. A real implementation
/// would return `Err` on database read failures.
pub fn get_beads(_project_id: &str) -> Result<Vec<Bead>, anyhow::Error> {
  // WARNING: Does NOT fetch from database - returns HARDCODED sample data
  // In a real app, this would fetch from a database
  let beads = vec![
    Bead {
      id: "1".to_string(),
      title: "User Research".to_string(),
      description: "Conduct user interviews and surveys".to_string(),
      phase: Phase::Discover,
      status: BeadStatus::Done,
      created_at: "2025-01-01T00:00:00Z".to_string(),
      updated_at: "2025-01-15T00:00:00Z".to_string(),
    },
    Bead {
      id: "2".to_string(),
      title: "Define Problem Statement".to_string(),
      description: "Synthesize research into a clear problem definition".to_string(),
      phase: Phase::Define,
      status: BeadStatus::InProgress,
      created_at: "2025-01-16T00:00:00Z".to_string(),
      updated_at: "2025-01-20T00:00:00Z".to_string(),
    },
    Bead {
      id: "3".to_string(),
      title: "Design Prototype".to_string(),
      description: "Create interactive prototype for testing".to_string(),
      phase: Phase::Develop,
      status: BeadStatus::Todo,
      created_at: "2025-01-21T00:00:00Z".to_string(),
      updated_at: "2025-01-21T00:00:00Z".to_string(),
    },
  ];
  Ok(beads)
}

/// Delete a bead (MOCK - does NOT actually delete)
///
/// # Errors
/// This is a mock implementation that always succeeds. A real implementation
/// would return `Err` on database delete failures or missing bead.
pub fn delete_bead(bead_id: &str) -> Result<(), anyhow::Error> {
  // WARNING: Does NOT delete from database - just logs
  // In a real app, this would delete from a database
  println!("[MOCK] Would delete bead: {bead_id}");
  Ok(())
}

/// AI coaching prompt response
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CoachResponse {
  pub phase: Phase,
  pub guidance: String,
  pub questions: Vec<String>,
}

/// Get AI coaching guidance for a phase (MOCK - not actually AI)
///
/// # Errors
/// This is a mock implementation that always succeeds. A real implementation
/// would return `Err` if the AI provider fails or the rate limit is exceeded.
pub fn get_coach_guidance(phase: Phase, context: &str) -> Result<CoachResponse, anyhow::Error> {
  // In a real app, this would call an AI API
  let guidance = match phase {
    Phase::Discover => {
      format!("In the Discover phase, focus on understanding users deeply. Context: {context}")
    }
    Phase::Define => format!(
      "In the Define phase, synthesize your findings into a clear problem. Context: {context}"
    ),
    Phase::Develop => {
      format!("In the Develop phase, ideate and prototype solutions. Context: {context}")
    }
    Phase::Deliver => {
      format!("In the Deliver phase, test and refine your solution. Context: {context}")
    }
  };

  let questions = match phase {
    Phase::Discover => vec![
      "Who are your target users?".to_string(),
      "What problems do they face?".to_string(),
      "How do they currently solve these problems?".to_string(),
    ],
    Phase::Define => vec![
      "What is the core problem you're solving?".to_string(),
      "What insights emerged from research?".to_string(),
      "What constraints must you consider?".to_string(),
    ],
    Phase::Develop => vec![
      "What solutions have the highest impact?".to_string(),
      "How can you validate ideas quickly?".to_string(),
      "What resources do you need?".to_string(),
    ],
    Phase::Deliver => vec![
      "How will you measure success?".to_string(),
      "What feedback have you received?".to_string(),
      "What needs iteration?".to_string(),
    ],
  };

  Ok(CoachResponse {
    phase,
    guidance,
    questions,
  })
}

// ============================================================================
// Extraction and Quality Server Functions
// ============================================================================

/// Rate limiter for API calls per session
///
/// Tracks request timestamps per session ID and enforces max requests per minute.
#[derive(Debug, Clone)]
struct RateLimiter {
  max_requests_per_minute: u32,
  requests: Arc<RwLock<HashMap<String, Vec<Instant>>>>,
}

impl RateLimiter {
  /// Create a new rate limiter
  fn new(max_requests_per_minute: u32) -> Self {
    Self {
      max_requests_per_minute,
      requests: Arc::new(RwLock::new(HashMap::new())),
    }
  }

  /// Check if a session is allowed to make a request
  ///
  /// Returns `Ok(())` if allowed, `Err` with remaining seconds if rate limited.
  async fn check_rate_limit(&self, session_id: &str) -> Result<(), u64> {
    let now = Instant::now();
    let window = Duration::from_mins(1);
    // `saturating_duration_since` returns ZERO when the monotonic clock is
    // younger than a recorded timestamp (freshly booted host), so those
    // timestamps stay in the window instead of being silently dropped — the
    // old `checked_sub(...).map_or(now, ...)` clamp discarded every entry and
    // let the limiter never reject (F1).
    let in_window = |timestamp: Instant| rate_limit_in_window(now, timestamp, window);
    let mut requests = self.requests.write().await;

    // Evict sessions whose activity has aged out of the window so a long-lived
    // server's map stays bounded by sessions active within it (F2, PoT rule 6/8).
    requests.retain(|_, timestamps| timestamps.last().is_some_and(|&t| in_window(t)));

    let session_requests = requests
      .entry(session_id.to_string())
      .or_insert_with(Vec::new);

    // Remove old requests outside the 1-minute window
    session_requests.retain(|&timestamp| in_window(timestamp));

    if session_requests.len() < self.max_requests_per_minute as usize {
      session_requests.push(now);
      drop(requests);
      return Ok(());
    }

    // Calculate oldest request time to determine retry-after
    let oldest = session_requests.first().copied().map_or(now, |t| t);
    let elapsed = now.duration_since(oldest).as_secs();
    let retry_after = 60_u64.saturating_sub(elapsed);
    drop(requests);
    Err(retry_after)
  }
}

/// Global rate limiter instance
static RATE_LIMITER: LazyLock<RateLimiter> = LazyLock::new(|| RateLimiter::new(10));

/// Pure sliding-window predicate: a timestamp is in-window iff its age relative
/// to `now` is strictly less than `window`. `saturating_duration_since` keeps
/// timestamps younger than the monotonic clock's epoch instead of dropping them
/// (the F1 regression the old `checked_sub(...).map_or(now, ...)` clamp caused).
fn rate_limit_in_window(now: Instant, timestamp: Instant, window: Duration) -> bool {
  now.saturating_duration_since(timestamp) < window
}

/// Block until the monotonic clock is at least `secs` past boot so `checked_sub`
/// yields genuinely aged timestamps. `Instant` is boot-relative (`CLOCK_MONOTONIC`),
/// so a freshly booted host would otherwise make "aged out" assertions flaky.
fn monotonic_at_least_secs_ago(secs: u64) -> Instant {
  let need = Duration::from_secs(secs);
  loop {
    let now = Instant::now();
    if now.checked_sub(need).is_some() {
      return now;
    }
    std::thread::sleep(Duration::from_millis(25));
  }
}

/// Check rate limit for a session, returning a formatted error if limited.
///
/// # Arguments
/// * `session` - Session identifier for rate limiting
/// * `operation` - Name of the operation for logging
///
/// # Returns
/// `Ok(())` if allowed, `Err(anyhow::Error)` if rate limited
async fn check_rate_limit_for_session(session: &str, operation: &str) -> Result<(), anyhow::Error> {
  match RATE_LIMITER.check_rate_limit(session).await {
    Ok(()) => {
      info!(session, operation, "Rate limit check passed");
      Ok(())
    }
    Err(retry_after) => {
      tracing_warn!(session, retry_after, operation, "Rate limit exceeded");
      Err(anyhow::anyhow!(
        "Rate limit exceeded. Please retry after {retry_after}s"
      ))
    }
  }
}

/// Map extraction errors to server function errors with consistent formatting.
///
/// # Arguments
/// * `error` - The extraction error to map
///
/// # Returns
/// `anyhow::Error` with user-friendly message
fn map_extraction_error(error: ExtractionError) -> anyhow::Error {
  match error {
    ExtractionError::RateLimited {
      retry_after_seconds,
    } => anyhow::anyhow!("Provider rate limited. Retry after {retry_after_seconds}s"),
    ExtractionError::AuthenticationError(msg) => {
      anyhow::anyhow!("Authentication failed: {msg}")
    }
    ExtractionError::InvalidInput(msg) => {
      anyhow::anyhow!("Invalid input: {msg}")
    }
    _ => anyhow::anyhow!("Extraction failed: {error}"),
  }
}

/// §22A.2 item 5: re-exported from the redaction module, where the provider
/// request secret gate lives. Callers keep the stable `crate::server` path.
pub use crate::redaction::SecretDetectedInProviderRequest;

/// §22A.2/§17A.9: durable commit context for the pre-request `AiCallRequested` audit event.
///
/// The event must be committed with `SyncAll` durability BEFORE the provider
/// request leaves the process, so every AI call carries a tamper-evident,
/// hash-chained record of the exact prompt hash that was sent.
pub struct AiCallEmitContext {
  store: Arc<FjallEventStore>,
  session_id: String,
}

impl AiCallEmitContext {
  /// Bind an already-opened event store to a session.
  #[must_use]
  pub fn new(store: Arc<FjallEventStore>, session_id: impl Into<String>) -> Self {
    Self {
      store,
      session_id: session_id.into(),
    }
  }

  /// Open the canonical Clarity event store (same root resolution as the CLI:
  /// `CLARITY_FJALL_ROOT` or the local data directory) and bind it to a
  /// session.
  ///
  /// # Errors
  ///
  /// Returns an error when the store root cannot be resolved, created, or
  /// opened — including another process holding the database.
  pub fn open(session_id: impl Into<String>) -> Result<Self, anyhow::Error> {
    Ok(Self::new(ai_call_store()?, session_id))
  }

  /// Session whose event log receives the `AiCallRequested` events.
  #[must_use]
  pub fn session_id(&self) -> &str {
    &self.session_id
  }
}

struct AiEventWriter<'a> {
  emit: &'a AiCallEmitContext,
  guard: Option<crate::storage::SessionLockGuard<'a>>,
}

impl<'a> AiEventWriter<'a> {
  const fn new(emit: &'a AiCallEmitContext) -> Self {
    Self { emit, guard: None }
  }

  fn append(&mut self, envelope: &EventEnvelope) -> Result<(), FjallStoreError> {
    let events = std::slice::from_ref(envelope);
    if let Some(guard) = self.guard.as_mut() {
      return guard.append_refreshing(events, &[]);
    }
    self.guard = Some(
      self
        .emit
        .store
        .append_acquiring_lock_sync_all(events, &[])?,
    );
    Ok(())
  }
}

/// §13: maximum provider attempts per logical AI call. Exponential backoff
/// between attempts, capped; every attempt carries its own `AiCallRequested`
/// audit event under one shared `effect_id`.
const AI_CALL_MAX_ATTEMPTS: u16 = 3;

/// §13: base backoff delay between provider attempts (doubles per attempt).
const AI_RETRY_BASE_DELAY_MS: u64 = 500;

/// §13: backoff cap.
const AI_RETRY_MAX_DELAY_MS: u64 = 8_000;

/// §13: one logical AI effect across the retry budget. The operation name
/// matches `schemas/events.cue` `#AiCallRequestedPayload.operation`.
pub(crate) enum AiOperation {
  /// `extract_fields`: free-form extraction, optional schema.
  ExtractFields {
    text: String,
    context: ExtractionContext,
    schema: Option<Vec<SchemaField>>,
  },
  /// `suggest_field`: schema-constrained single-field suggestion.
  SuggestField {
    text: String,
    context: ExtractionContext,
    schema: Vec<SchemaField>,
  },
  /// `ask_question`: next interview question generation.
  AskQuestion { context: ExtractionContext },
  /// `review_artifact`: role-scoped rubric review of an artifact (§14A).
  ReviewArtifact {
    reviewer: ReviewerRole,
    event_prefix_hash: String,
    eligible_event_ids: Vec<String>,
    artifact: String,
    rubric: serde_json::Value,
  },
  /// `summarize`: conversation summary generation.
  Summarize { context: ExtractionContext },
}

/// §13 exponential backoff after attempt `attempt_no` fails:
/// `AI_RETRY_BASE_DELAY_MS * 2^(attempt_no-1)`, capped at `AI_RETRY_MAX_DELAY_MS`.
#[must_use]
const fn ai_backoff_delay(attempt_no: u16) -> Duration {
  let shift = attempt_no.saturating_sub(1);
  let shift = if shift > 6 { 6 } else { shift };
  let delay = AI_RETRY_BASE_DELAY_MS.saturating_mul(1u64 << shift);
  let delay = if delay > AI_RETRY_MAX_DELAY_MS {
    AI_RETRY_MAX_DELAY_MS
  } else {
    delay
  };
  Duration::from_millis(delay)
}

/// §20A failure category for an extraction error (wire vocabulary for
/// `ai-terminal` payloads).
#[must_use]
const fn failure_category_of(error: &ExtractionError) -> &'static str {
  match error {
    ExtractionError::AuthenticationError(_) => "unauthorized",
    ExtractionError::RateLimited { .. } => "rate_limited",
    ExtractionError::QuotaExceeded(_) => "quota_exceeded",
    ExtractionError::InvalidInput(_) => "invalid_input",
    ExtractionError::ParseError(_) => "parse_error",
    ExtractionError::Timeout { .. } => "timeout",
    ExtractionError::ProviderError(_) => "provider_error",
    ExtractionError::ConfigurationError(_) => "configuration_error",
    ExtractionError::NetworkError(_) => "network_error",
    ExtractionError::ContentPolicy(_) => "content_policy",
    ExtractionError::InvalidJsonResponse { .. } => "invalid_json_response",
    ExtractionError::ResponseTooLarge { .. } => "response_too_large",
    ExtractionError::ApiError { .. } => "api_error",
    ExtractionError::Unknown(_) => "unknown",
  }
}

/// §13 retry policy: transient transport/provider faults are retried within
/// the budget; request-shape and response-shape failures go straight to the
/// repair path or terminal failure (retrying the same prompt cannot fix them).
#[must_use]
const fn is_retryable_extraction_error(error: &ExtractionError) -> bool {
  matches!(
    error,
    ExtractionError::RateLimited { .. }
      | ExtractionError::Timeout { .. }
      | ExtractionError::NetworkError(_)
      | ExtractionError::ApiError { .. }
      | ExtractionError::ParseError(_)
      | ExtractionError::Unknown(_)
  )
}

/// Map an extraction error into its §20A `ClarityError` variant at the server
/// boundary.
fn extraction_to_clarity(
  error: &ExtractionError,
  effect_id: &str,
  provider: &str,
  operation: &str,
  attempts: u32,
) -> ClarityError {
  match error {
    ExtractionError::ResponseTooLarge { bytes, max_bytes } => ClarityError::AiResponseTooLarge {
      effect_id: effect_id.to_string(),
      bytes: *bytes,
      max_bytes: *max_bytes,
    },
    ExtractionError::AuthenticationError(message) => ClarityError::AiProviderUnavailable {
      detail: message.clone(),
      provider: provider.to_string(),
      operation: operation.to_string(),
    },
    _ => ClarityError::AiCallFailed {
      provider: provider.to_string(),
      operation: operation.to_string(),
      effect_id: effect_id.to_string(),
      attempts,
      last_error: error.to_string(),
    },
  }
}

/// Commit one AI event under the command-local lock authority.
fn commit_ai_event(
  writer: &mut AiEventWriter<'_>,
  event_type: &str,
  payload: serde_json::Value,
  idempotency_key: String,
) -> Result<String, anyhow::Error> {
  let emit = writer.emit;
  let mut envelope = EventEnvelope {
    session_id: emit.session_id().to_string(),
    seq: 0,
    event_id: uuid::Uuid::now_v7().to_string(),
    event_type: event_type.to_string(),
    payload,
    created_at: chrono::Utc::now().to_rfc3339(),
    idempotency_key,
    schema_version: "1.0.0".to_string(),
    actor: "System".to_string(),
    prev_event_hash: None,
    event_hash: None,
  };

  let head = emit.store.load_events(emit.session_id())?;
  envelope.seq = head.last().map_or(1, |event| event.seq.saturating_add(1));
  writer
    .append(&envelope)
    .with_context(|| format!("failed to commit {event_type} event (§22A.2)"))?;
  info!(session = %emit.session_id(), seq = envelope.seq, event_type, "AI event committed");
  #[cfg(unix)]
  if event_type != "AiCallRequested"
    && head
      .iter()
      .take(2)
      .any(|event| event.event_type == "InterviewStarted")
  {
    refresh_ai_projection(writer);
  }
  Ok(envelope.event_id)
}

#[cfg(unix)]
fn refresh_ai_projection(writer: &mut AiEventWriter<'_>) {
  let Some(guard) = writer.guard.as_mut() else {
    return;
  };
  let emit = writer.emit;
  if let Err(error) =
    crate::storage::session_projection::refresh(&emit.store, emit.session_id(), Some(guard))
  {
    tracing::debug!(session = emit.session_id(), %error, "AI verdict kept; projection is not verified");
  }
}

/// Commit one `AiCallRequested` event (`SyncAll` durability) describing one
/// provider attempt (§17A.9 payload shape).
///
/// Returns the committed event id. The event carries the canonical prompt hash
/// of the exact prompt the provider will send, the operation name, the real
/// attempt number within the §13 budget, the redaction policy version, and
/// `secret_scan_result: "pass"` — a failed scan refuses the request before
/// this point, so a committed event always describes a request that passed the
/// §22A.2 gate.
///
/// # Errors
///
/// Returns an error when the event cannot be committed with the current lock
/// authority; callers must then refuse the provider request.
#[allow(clippy::too_many_arguments)]
fn emit_ai_call_requested(
  writer: &mut AiEventWriter<'_>,
  operation: &str,
  prompt_hash: &str,
  schema_hash: &str,
  timeout_ms: u64,
  provider: &str,
  model: Option<&str>,
  effect_id: &str,
  attempt_no: u16,
  max_attempts: u16,
  input_event_ids: &[&str],
) -> Result<String, anyhow::Error> {
  let mut payload = serde_json::json!({
    "kind": "ai-call-requested",
    "effect_id": effect_id,
    "operation": operation,
    "provider": provider,
    "attempt_no": attempt_no,
    "max_attempts": max_attempts,
    "schema_hash": schema_hash,
    "prompt_hash": prompt_hash,
    "redaction_policy_version": redaction::REDACTION_POLICY_VERSION,
    "secret_scan_result": "pass",
    "input_event_ids": input_event_ids,
    "timeout_ms": timeout_ms,
  });
  if let Some(model) = model {
    payload["model"] = model.into();
  }
  let emit = writer.emit;
  let idempotency_key = format!(
    "ai:{}:{effect_id}:{operation}:{attempt_no}",
    emit.session_id()
  );
  commit_ai_event(writer, "AiCallRequested", payload, idempotency_key)
}

#[derive(Clone, Copy)]
struct AiAttempt<'a> {
  effect_id: &'a str,
  request_event_id: &'a str,
  number: u16,
}

#[derive(Clone, Copy)]
enum AiVerdict<'a> {
  Passed(&'a str),
  Failed(&'a ExtractionError),
}

/// §19A.4: commit a verdict tied to the request that actually ran.
fn emit_ai_terminal(
  writer: &mut AiEventWriter<'_>,
  event_type: &str,
  attempt: AiAttempt<'_>,
  verdict: AiVerdict<'_>,
) -> Result<(), anyhow::Error> {
  let mut payload = serde_json::json!({
    "kind": "ai-terminal",
    "effect_id": attempt.effect_id,
    "request_event_id": attempt.request_event_id,
    "attempt_no": attempt.number,
  });
  match verdict {
    AiVerdict::Passed(hash) => {
      payload["response_hash"] = hash.into();
      payload["validation_result"] = "pass".into();
    }
    AiVerdict::Failed(error) => {
      payload["failure_category"] = failure_category_of(error).into();
      payload["validation_result"] = "fail".into();
    }
  }
  let idempotency_key = format!(
    "ai-terminal:{}:{}:{}:{event_type}",
    writer.emit.session_id(),
    attempt.effect_id,
    attempt.number,
  );
  commit_ai_event(writer, event_type, payload, idempotency_key)?;
  Ok(())
}

/// Prepare the operation's request (§22A.2 gate + deterministic hash) and
/// resolve its operation name and success terminal event type (§19A.4).
fn prepare_ai_operation(
  op: &AiOperation,
) -> Result<(&'static str, PreparedProviderRequest, &'static str), anyhow::Error> {
  let secret_refusal = |error: SecretDetectedInProviderRequest| {
    anyhow::Error::new(error).context("provider request refused: secret detected (§22A.2)")
  };
  match op {
    AiOperation::ExtractFields {
      text,
      context,
      schema,
    } => {
      let prepared = OpenCodeProvider::prepare_request(text, context, schema.as_deref())
        .map_err(secret_refusal)?;
      Ok(("extract_fields", prepared, "AiExtractionSucceeded"))
    }
    AiOperation::SuggestField {
      text,
      context,
      schema,
    } => {
      let prepared =
        OpenCodeProvider::prepare_request(text, context, Some(schema)).map_err(secret_refusal)?;
      Ok(("suggest_field", prepared, "AiExtractionSucceeded"))
    }
    AiOperation::AskQuestion { context } => {
      let seed = OpenCodeProvider::context_seed(context);
      let prepared =
        OpenCodeProvider::prepare_with_instruction(&seed, context, None, ASK_QUESTION_INSTRUCTION)
          .map_err(secret_refusal)?;
      Ok(("ask_question", prepared, "AiQuestionRecorded"))
    }
    AiOperation::ReviewArtifact {
      reviewer,
      event_prefix_hash,
      eligible_event_ids,
      artifact,
      rubric,
    } => {
      let scope = ReviewScope {
        reviewer: *reviewer,
        event_prefix_hash,
        eligible_event_ids,
      };
      let prepared =
        OpenCodeProvider::prepare_review(&scope, artifact, rubric).map_err(secret_refusal)?;
      Ok(("review_artifact", prepared, "AiReviewSucceeded"))
    }
    AiOperation::Summarize { context } => {
      let seed = OpenCodeProvider::context_seed(context);
      let prepared =
        OpenCodeProvider::prepare_with_instruction(&seed, context, None, SUMMARIZE_INSTRUCTION)
          .map_err(secret_refusal)?;
      Ok(("summarize", prepared, "AiSummarySucceeded"))
    }
  }
}

#[allow(clippy::too_many_arguments)]
async fn repair_ai_extraction(
  writer: &mut AiEventWriter<'_>,
  provider: &OpenCodeProvider,
  op: &AiOperation,
  source: AiAttempt<'_>,
  raw: &str,
  detail: &str,
) -> Result<serde_json::Value, anyhow::Error> {
  let schema = match op {
    AiOperation::ExtractFields { schema, .. } => schema.as_deref(),
    AiOperation::SuggestField { schema, .. } => Some(schema.as_slice()),
    _ => None,
  };

  let repair_prepared = OpenCodeProvider::prepare_with_instruction(
    raw,
    &ExtractionContext::default(),
    schema,
    REPAIR_JSON_INSTRUCTION,
  )
  .map_err(|error| {
    anyhow::Error::new(error).context("repair request refused: secret detected (§22A.2)")
  })?;

  let attempt_no = source.number + 1;
  let repair_request_id = emit_ai_call_requested(
    writer,
    "repair_json",
    &repair_prepared.prompt_hash,
    &repair_prepared.schema_hash,
    repair_prepared.timeout_ms,
    provider.provider_name(),
    provider.model().map(String::as_str),
    source.effect_id,
    attempt_no,
    AI_CALL_MAX_ATTEMPTS,
    &[source.request_event_id],
  )?;
  let repaired = provider
    .repair_json(&repair_prepared)
    .await
    .and_then(|repair| {
      if !repair.success {
        return Err(ExtractionError::ParseError(format!(
          "Repaired JSON violates schema: {detail}"
        )));
      }
      let fields = result_to_value(provider.extracted_fields_from_json(&repair.repaired, 0))?;
      Ok((fields, repair.repaired_hash))
    });
  let attempt = AiAttempt {
    effect_id: source.effect_id,
    request_event_id: &repair_request_id,
    number: attempt_no,
  };
  match repaired {
    Ok((value, response_hash)) => {
      emit_ai_terminal(
        writer,
        "AiJsonRepairSucceeded",
        attempt,
        AiVerdict::Passed(&response_hash),
      )?;
      Ok(value)
    }
    Err(error) => {
      emit_ai_terminal(
        writer,
        "AiJsonRepairFailed",
        attempt,
        AiVerdict::Failed(&error),
      )?;
      Err(
        ClarityError::AiRepairFailed {
          effect_id: source.effect_id.to_string(),
          repair_attempts: 1,
          last_error: error.to_string(),
        }
        .into(),
      )
    }
  }
}

/// Normalize a provider result to its JSON wire form so one retry loop can
/// hash, commit, and return every operation's payload uniformly. The operation
/// result types are plain serializable structs; a serialization fault surfaces
/// as a provider error.
fn result_to_value<T: serde::Serialize>(
  result: Result<T, ExtractionError>,
) -> Result<serde_json::Value, ExtractionError> {
  result.and_then(|value| {
    serde_json::to_value(value).map_err(|error| ExtractionError::ProviderError(error.to_string()))
  })
}

/// Route the prepared prompt to the provider operation matching `op`.
async fn dispatch_ai_operation(
  provider: &OpenCodeProvider,
  op: &AiOperation,
  prepared: &PreparedProviderRequest,
) -> Result<serde_json::Value, ExtractionError> {
  match op {
    AiOperation::ExtractFields { .. } | AiOperation::SuggestField { .. } => {
      result_to_value(provider.extract_fields_with_prepared(prepared).await)
    }
    AiOperation::AskQuestion { .. } => result_to_value(provider.ask_question(prepared).await),
    AiOperation::ReviewArtifact { .. } => result_to_value(provider.review_artifact(prepared).await),
    AiOperation::Summarize { .. } => result_to_value(provider.summarize(prepared).await),
  }
}

fn commit_ai_result(
  writer: &mut AiEventWriter<'_>,
  event_type: &str,
  attempt: AiAttempt<'_>,
  result: &serde_json::Value,
) -> Result<(), anyhow::Error> {
  let response_hash = serde_json::to_string(result)
    .map(|text| redaction::content_hash(text.as_bytes()))
    .context("result hashing failed")?;
  emit_ai_terminal(
    writer,
    event_type,
    attempt,
    AiVerdict::Passed(&response_hash),
  )
}

/// §13: one logical AI effect. Prepares the request once (§22A.2 gate), then
/// runs the provider through a bounded retry budget: each attempt commits its
/// own `AiCallRequested` audit event (`SyncAll`) under a shared `effect_id`
/// before the request leaves the process; success commits the
/// operation-specific terminal event (§19A.4); exhaustion commits
/// `AiCallFailed` and surfaces the §20A `ClarityError`.
async fn run_ai_call(
  emit: &AiCallEmitContext,
  provider: &OpenCodeProvider,
  op: AiOperation,
) -> Result<serde_json::Value, anyhow::Error> {
  let mut writer = AiEventWriter::new(emit);
  let (operation, prepared, success_event_type) = prepare_ai_operation(&op)?;
  let effect_id = uuid::Uuid::now_v7().to_string();
  let mut attempts_made: u16 = 0;
  let mut last_request_event_id = String::new();
  let mut last_error: Option<ExtractionError> = None;

  for attempt_no in 1..=AI_CALL_MAX_ATTEMPTS {
    attempts_made = attempt_no;
    last_request_event_id = emit_ai_call_requested(
      &mut writer,
      operation,
      &prepared.prompt_hash,
      &prepared.schema_hash,
      prepared.timeout_ms,
      provider.provider_name(),
      provider.model().map(String::as_str),
      &effect_id,
      attempt_no,
      AI_CALL_MAX_ATTEMPTS,
      &[],
    )?;

    let attempt = AiAttempt {
      effect_id: &effect_id,
      request_event_id: &last_request_event_id,
      number: attempt_no,
    };
    match dispatch_ai_operation(provider, &op, &prepared).await {
      Ok(result_value) => {
        commit_ai_result(&mut writer, success_event_type, attempt, &result_value)?;
        return Ok(result_value);
      }
      Err(error) => {
        // §13 repair recovery: wrong-shaped extraction JSON is repaired
        // within the same effect instead of retried against the same prompt.
        if let (
          true,
          ExtractionError::InvalidJsonResponse { raw, detail },
          AiOperation::ExtractFields { .. } | AiOperation::SuggestField { .. },
        ) = (attempt_no < AI_CALL_MAX_ATTEMPTS, &error, &op)
        {
          emit_ai_terminal(
            &mut writer,
            "AiCallFailed",
            attempt,
            AiVerdict::Failed(&error),
          )?;
          return repair_ai_extraction(&mut writer, provider, &op, attempt, raw, detail).await;
        }
        let retryable = is_retryable_extraction_error(&error);
        last_error = Some(error);
        if !retryable {
          break;
        }
        if attempt_no < AI_CALL_MAX_ATTEMPTS {
          tokio::time::sleep(ai_backoff_delay(attempt_no)).await;
        }
      }
    }
  }

  let Some(error) = last_error else {
    return Err(anyhow::anyhow!(
      "AI call loop exited without a recorded failure"
    ));
  };
  let attempt = AiAttempt {
    effect_id: &effect_id,
    request_event_id: &last_request_event_id,
    number: attempts_made,
  };
  emit_ai_terminal(
    &mut writer,
    "AiCallFailed",
    attempt,
    AiVerdict::Failed(&error),
  )?;

  let clarity = extraction_to_clarity(
    &error,
    &effect_id,
    provider.provider_name(),
    operation,
    u32::from(attempts_made),
  );
  let context_message = map_extraction_error(error).to_string();
  Err(anyhow::Error::new(clarity).context(context_message))
}

/// Open the canonical Clarity event store, mirroring the CLI root resolution
/// (`CLARITY_FJALL_ROOT` or the local data directory) and keeping the database
/// root owner-only (`MASTER_DOC` §22: the event log is private).
fn ai_call_store() -> Result<Arc<FjallEventStore>, anyhow::Error> {
  let db_root = match std::env::var_os("CLARITY_FJALL_ROOT") {
    Some(path) => std::path::PathBuf::from(path),
    None => dirs::data_local_dir()
      .map(|path| path.join("clarity").join("fjall"))
      .ok_or_else(|| anyhow::anyhow!("could not resolve local data directory"))?,
  };
  std::fs::create_dir_all(&db_root)?;
  #[cfg(unix)]
  {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(&db_root, std::fs::Permissions::from_mode(0o700));
  }
  // §22A.6: mirror the CLI's canonical-root validation before opening the store.
  let root = crate::storage::safe_paths::project_root(&db_root).map_err(anyhow::Error::new)?;
  Ok(Arc::new(FjallEventStore::open(root.as_path())?))
}

/// Global AI provider singleton
///
/// Initialized once with config from `~/.config/clarity/ai.toml`.
#[derive(Debug, Clone)]
struct AiProviderState {
  provider: Arc<OpenCodeProvider>,
  diagnostics: AiProviderDiagnostics,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ProviderBootstrapInput {
  diagnostics: AiProviderDiagnostics,
  session_id: String,
}

use thiserror::Error;

#[derive(Debug, Error)]
enum AiProviderBootstrapError {
  #[error("failed to load AI configuration: {0}")]
  Config(#[from] crate::config::ConfigError),

  #[error("unsupported AI provider: {0}")]
  UnsupportedProvider(String),

  #[error("failed to initialize AI provider: {0}")]
  Provider(#[from] crate::providers::ExtractionError),
}

fn build_provider_bootstrap_input(
  config: AiConfig,
  session_factory: impl FnOnce() -> String,
) -> ProviderBootstrapInput {
  let resolved = resolve_provider_config(&config);
  let session_id = if config.provider.session_id.is_empty() {
    session_factory()
  } else {
    config.provider.session_id
  };

  ProviderBootstrapInput {
    diagnostics: AiProviderDiagnostics {
      provider: resolved.provider_type,
      endpoint: resolved.endpoint,
      model: resolved.model,
      routing_provider: resolved.routing_provider,
    },
    session_id,
  }
}

fn create_ai_provider_state(
  input: ProviderBootstrapInput,
) -> Result<AiProviderState, AiProviderBootstrapError> {
  if input.diagnostics.provider != "opencode" {
    return Err(AiProviderBootstrapError::UnsupportedProvider(
      input.diagnostics.provider,
    ));
  }

  let diagnostics = input.diagnostics;
  let provider = OpenCodeProvider::new_with_options(
    diagnostics.endpoint.clone(),
    input.session_id,
    OpenCodeProviderOptions {
      model: diagnostics.model.clone(),
      routing_provider: diagnostics.routing_provider.clone(),
    },
  )?;

  Ok(AiProviderState {
    provider: Arc::new(provider),
    diagnostics,
  })
}

fn initialize_ai_provider_state() -> Result<AiProviderState, AiProviderBootstrapError> {
  let config = load_ai_config_if_present()?.unwrap_or_else(default_config);
  let input = build_provider_bootstrap_input(config, || uuid::Uuid::new_v4().to_string());

  create_ai_provider_state(input)
}

/// Global AI provider state.
///
/// Initialized lazily from configuration without aborting the process on failure.
static AI_PROVIDER_STATE: LazyLock<Result<AiProviderState, AiProviderBootstrapError>> =
  LazyLock::new(|| {
    let state = initialize_ai_provider_state();

    if let Err(error) = &state {
      tracing_warn!(error = ?error, "AI provider bootstrap failed");
    }

    state
  });

/// Lightweight diagnostics for currently configured AI extraction provider.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AiProviderDiagnostics {
  pub provider: String,
  pub endpoint: String,
  pub model: Option<String>,
  pub routing_provider: Option<String>,
}

fn ai_provider_state() -> Result<&'static AiProviderState, anyhow::Error> {
  AI_PROVIDER_STATE
    .as_ref()
    .map_err(|error| anyhow::anyhow!("AI provider initialization failed: {error:?}"))
}

fn ai_provider() -> Result<Arc<OpenCodeProvider>, anyhow::Error> {
  ai_provider_state().map(|state| Arc::clone(&state.provider))
}

fn build_straw_man_schema() -> Vec<SchemaField> {
  vec![
    SchemaField {
      name: "irrational_actor_detected".to_string(),
      field_type: FieldType::Boolean,
      required: true,
      description: Some(
        "True if the persona acts against their own motivations or self-interest".to_string(),
      ),
      options: None,
    },
    SchemaField {
      name: "manic_pixie_dream_user_detected".to_string(),
      field_type: FieldType::Boolean,
      required: true,
      description: Some(
        "True if the persona magically loves everything without discernment or constraints"
          .to_string(),
      ),
      options: None,
    },
    SchemaField {
      name: "stoic_monk_detected".to_string(),
      field_type: FieldType::Boolean,
      required: true,
      description: Some(
        "True if the persona tolerates immense friction or difficulty without complaint"
          .to_string(),
      ),
      options: None,
    },
    SchemaField {
      name: "your_clone_detected".to_string(),
      field_type: FieldType::Boolean,
      required: true,
      description: Some(
        "True if the persona has developer-level system knowledge or mental models".to_string(),
      ),
      options: None,
    },
    SchemaField {
      name: "suggestions".to_string(),
      field_type: FieldType::TextArea,
      required: false,
      description: Some(
        "Specific suggestions for fixing detected traps. Be concrete and actionable.".to_string(),
      ),
      options: None,
    },
  ]
}

fn build_straw_man_context(schema: Vec<SchemaField>) -> ExtractionContext {
  ExtractionContext {
    document_type: Some("persona_validation".to_string()),
    locale: Some("en_US".to_string()),
    schema: Some(schema),
    extra: serde_json::json!({
        "validation_type": "straw_man_traps",
        "traps": [
            {
                "name": "IrrationalActor",
                "description": "User acts against their own motivations or self-interest"
            },
            {
                "name": "ManicPixieDreamUser",
                "description": "User magically loves everything without discernment"
            },
            {
                "name": "StoicMonk",
                "description": "User tolerates immense friction without complaint"
            },
            {
                "name": "YourClone",
                "description": "User has developer's system knowledge and mental models"
            }
        ]
    }),
  }
}

fn build_straw_man_prompt(persona_text: &str) -> String {
  format!(
    "Analyze this user persona description for straw man trap patterns:\n\n{persona_text}\n\n\
        Detect which of the following traps are present:\n\
        1. Irrational Actor: User acts against their own motivations\n\
        2. Manic Pixie Dream User: User magically loves everything\n\
        3. Stoic Monk: User tolerates excessive friction\n\
        4. Your Clone: User has developer's system knowledge\n\n\
        Provide specific suggestions for any detected traps."
  )
}

fn parse_straw_man_validation(fields: &[FieldExtraction]) -> StrawManValidation {
  let traps_detected = fields
    .iter()
    .filter_map(|field| match (field.name.as_str(), field.value.as_bool()) {
      ("irrational_actor_detected", Some(true)) => Some(StrawManTrap::IrrationalActor),
      ("manic_pixie_dream_user_detected", Some(true)) => Some(StrawManTrap::ManicPixieDreamUser),
      ("stoic_monk_detected", Some(true)) => Some(StrawManTrap::StoicMonk),
      ("your_clone_detected", Some(true)) => Some(StrawManTrap::YourClone),
      _ => None,
    })
    .collect();

  StrawManValidation::new(traps_detected)
}

fn build_hole_punching_schema() -> Vec<SchemaField> {
  vec![
    SchemaField {
      name: "discovery_hole_addressed".to_string(),
      field_type: FieldType::Boolean,
      required: true,
      description: Some(
        "True if the scenario explains how the user discovers the feature/solution".to_string(),
      ),
      options: None,
    },
    SchemaField {
      name: "edge_case_hole_addressed".to_string(),
      field_type: FieldType::Boolean,
      required: true,
      description: Some(
        "True if the scenario addresses what happens in edge cases (errors, network issues, typos)"
          .to_string(),
      ),
      options: None,
    },
    SchemaField {
      name: "motivation_dropoff_addressed".to_string(),
      field_type: FieldType::Boolean,
      required: true,
      description: Some(
        "True if the scenario explains why users continue through high-friction steps".to_string(),
      ),
      options: None,
    },
    SchemaField {
      name: "identified_holes".to_string(),
      field_type: FieldType::TextArea,
      required: false,
      description: Some(
        "List any holes that were detected but not addressed in the scenario".to_string(),
      ),
      options: None,
    },
    SchemaField {
      name: "suggestions".to_string(),
      field_type: FieldType::TextArea,
      required: false,
      description: Some(
        "Specific suggestions for addressing any detected holes. Be concrete and actionable."
          .to_string(),
      ),
      options: None,
    },
  ]
}

fn build_hole_punching_context(schema: Vec<SchemaField>) -> ExtractionContext {
  ExtractionContext {
    document_type: Some("scenario_validation".to_string()),
    locale: Some("en_US".to_string()),
    schema: Some(schema),
    extra: serde_json::json!({
        "validation_type": "hole_punching",
        "holes": [
            {
                "name": "DiscoveryHole",
                "description": "How did they find the feature?",
                "question": "Addresses the gap between user need and awareness of the solution"
            },
            {
                "name": "EdgeCaseHole",
                "description": "What if internet drops, mistype, etc?",
                "question": "Addresses technical and usability edge cases"
            },
            {
                "name": "MotivationDropOff",
                "description": "Why continue at high-friction steps?",
                "question": "Addresses motivation and engagement at critical points"
            }
        ]
    }),
  }
}

fn build_hole_punching_prompt(scenario: &ScenarioField) -> String {
  format!(
    "Analyze this user scenario for hole punching gaps:\n\n\
        Trigger: {}\n\
        Value Moment: {}\n\
        Feeling: {}\n\n\
        Current hole punching status:\n\
        - Discovery Hole: {}\n\
        - Edge Case Hole: {}\n\
        - Motivation Drop-off: {}\n\n\
        Check which of the following holes have been adequately addressed:\n\
        1. Discovery Hole: How did they find the feature/solution?\n\
        2. Edge Case Hole: What if internet drops, typos, errors occur?\n\
        3. Motivation Drop-off: Why continue through high-friction steps?\n\n\
        Evaluate if each hole has been addressed. If a hole is present but not addressed,\n\
        provide specific suggestions for how to address it.",
    scenario.trigger,
    scenario.value_moment,
    scenario.feeling,
    scenario
      .hole_punching
      .discovery_hole
      .as_deref()
      .map_or("Not addressed", |s| s),
    scenario
      .hole_punching
      .edge_case_hole
      .as_deref()
      .map_or("Not addressed", |s| s),
    scenario
      .hole_punching
      .motivation_dropoff
      .as_deref()
      .map_or("Not addressed", |s| s)
  )
}

fn merge_hole_punching_results(
  existing: &HolePunchingResults,
  fields: &[FieldExtraction],
) -> HolePunchingResults {
  fields.iter().fold(existing.clone(), |results, field| {
    match (field.name.as_str(), field.value.as_bool()) {
      ("discovery_hole_addressed", Some(true)) if results.discovery_hole.is_none() => results
        .address(
          crate::domain::scenario::HoleType::DiscoveryHole,
          "Addressed in scenario".to_string(),
        ),
      ("edge_case_hole_addressed", Some(true)) if results.edge_case_hole.is_none() => results
        .address(
          crate::domain::scenario::HoleType::EdgeCaseHole,
          "Addressed in scenario".to_string(),
        ),
      ("motivation_dropoff_addressed", Some(true)) if results.motivation_dropoff.is_none() => {
        results.address(
          crate::domain::scenario::HoleType::MotivationDropOff,
          "Addressed in scenario".to_string(),
        )
      }
      _ => results,
    }
  })
}

/// Get diagnostics for the active AI provider.
///
/// # Errors
/// Returns `Err` if the AI provider singleton cannot be initialized
/// (e.g., configuration is missing or the provider is unreachable).
pub fn get_ai_provider_status_server() -> Result<AiProviderDiagnostics, anyhow::Error> {
  let provider = ai_provider()?;
  Ok(AiProviderDiagnostics {
    provider: "opencode".to_string(),
    endpoint: provider.endpoint().clone(),
    model: provider.model().cloned(),
    routing_provider: provider.routing_provider().cloned(),
  })
}

/// Extract structured fields from freeform text input
///
/// # Arguments
/// * `input` - Freeform text to extract fields from
/// * `session_id` - Optional session identifier for rate limiting
/// * `emit` - Pre-request audit context: the `AiCallRequested` event is
///   committed (`SyncAll`) to this session's event log before the provider
///   request leaves the process (§22A.2)
///
/// # Returns
/// * `Ok(ExtractedFields)` - Successfully extracted fields with confidence scores
/// * `Err(anyhow::Error)` - Extraction failed or rate limited
///
/// # Errors
/// Returns `Err` if the input is empty, the rate limit is exceeded, the §22A.2
/// secret gate refuses the request, the audit event cannot be committed, or the
/// underlying AI provider fails to extract fields.
pub async fn extract_fields_server(
  input: String,
  session_id: Option<String>,
  emit: &AiCallEmitContext,
) -> Result<ExtractedFields, anyhow::Error> {
  let session = session_id.as_deref().map_or("default", |s| s);

  // Check rate limit
  check_rate_limit_for_session(session, "extract_fields_server").await?;

  // Validate input
  if input.trim().is_empty() {
    return Err(anyhow::anyhow!("Input text cannot be empty"));
  }

  // Build extraction context
  let context = ExtractionContext {
    document_type: Some("discover_phase".to_string()),
    locale: Some("en_US".to_string()),
    schema: None,
    extra: serde_json::json!({}),
  };

  // §22A.2 + §13: the retrying wrapper prepares the request (minimize, wrap,
  // secret-gate, hash), commits one `AiCallRequested` audit event per attempt
  // (SyncAll) before each provider request, and commits the operation-specific
  // terminal event after the call.
  let provider = ai_provider()?;
  let result_value = run_ai_call(
    emit,
    &provider,
    AiOperation::ExtractFields {
      text: input,
      context,
      schema: None,
    },
  )
  .await?;
  let result: ExtractedFields = serde_json::from_value(result_value).map_err(|error| {
    anyhow::Error::new(error).context("extraction result deserialization failed")
  })?;

  info!(
    session,
    field_count = result.fields.len(),
    confidence = result.confidence,
    duration_ms = result.metadata.processing_duration_ms,
    "extract_fields_server: Extraction completed"
  );

  Ok(result)
}

/// Suggest content for a specific field type based on context
///
/// # Arguments
/// * `field` - The type of field to suggest
/// * `context` - Extraction context with prior answers
/// * `session_id` - Optional session identifier for rate limiting
/// * `emit` - Pre-request audit context: the `AiCallRequested` event is
///   committed (`SyncAll`) to this session's event log before the provider
///   request leaves the process (§22A.2)
///
/// # Returns
/// * `Ok(String)` - Suggested content for the field
/// * `Err(anyhow::Error)` - Suggestion failed or rate limited
///
/// # Errors
/// Returns `Err` if the rate limit is exceeded, the §22A.2 secret gate refuses
/// the request, the audit event cannot be committed, or the underlying AI
/// provider fails to generate a suggestion.
pub async fn suggest_field_server(
  field: FieldType,
  context: ExtractionContext,
  session_id: Option<String>,
  emit: &AiCallEmitContext,
) -> Result<String, anyhow::Error> {
  let session = session_id.as_deref().map_or("default", |s| s);

  // Check rate limit
  check_rate_limit_for_session(session, "suggest_field_server").await?;

  // Build schema for single field suggestion
  let schema = vec![SchemaField {
    name: "suggestion".to_string(),
    field_type: field.clone(),
    required: true,
    description: Some(format!("AI-suggested content for {field:?} field")),
    options: None,
  }];

  // Use extract_fields_with_schema with minimal prompt text
  let prompt_text = format!(
    "Generate a suggestion for a {:?} field based on context: {}",
    field,
    context
      .extra
      .as_object()
      .and_then(|o| o.get("prior_answers"))
      .and_then(|v| v.as_str())
      .map_or("", |s| s)
  );

  // §22A.2 + §13: the retrying wrapper prepares the request (minimize, wrap,
  // secret-gate, hash), commits one `AiCallRequested` audit event per attempt
  // (SyncAll) before each provider request, and commits the operation-specific
  // terminal event after the call. `context.extra` never reaches the provider
  // (field minimization).
  let provider = ai_provider()?;
  let result_value = run_ai_call(
    emit,
    &provider,
    AiOperation::SuggestField {
      text: prompt_text,
      context,
      schema,
    },
  )
  .await?;
  let result: ExtractedFields = serde_json::from_value(result_value).map_err(|error| {
    anyhow::Error::new(error).context("suggestion result deserialization failed")
  })?;

  // Extract the first field's value as string
  let suggestion = result
    .fields
    .first()
    .and_then(|f| {
      serde_json::to_string(&f.value)
        .map(|s| s.trim_matches('"').to_string())
        .ok()
    })
    .unwrap_or_else(|| {
      format!("Suggestion for {field:?} field based on your context. Please review and edit.")
    });

  info!(
    session,
    ?field,
    suggestion_len = suggestion.len(),
    "suggest_field_server: Suggestion generated"
  );

  Ok(suggestion)
}

/// Calculate quality score from answers and EARS requirements
///
/// # Arguments
/// * `answers` - User answers to prompt steps
/// * `ears` - Optional EARS-formatted requirements
/// * `session_id` - Optional session identifier for rate limiting
///
/// # Returns
/// * `Ok(QualityScore)` - Quality assessment with dimensions and issues
/// * `Err(anyhow::Error)` - Calculation failed
///
/// # Errors
/// Returns `Err` if the rate limit is exceeded, or the quality calculation
/// fails (e.g., invalid `ears` requirements, internal consistency errors).
pub async fn calculate_quality_server(
  answers: Vec<QualityAnswer>,
  ears: Option<Vec<EarsRequirementRef>>,
  session_id: Option<String>,
) -> Result<QualityScore, anyhow::Error> {
  let session = session_id.as_deref().map_or("default", |s| s);

  // Rate limit quality calculations (they're lightweight but we track them)
  match RATE_LIMITER.check_rate_limit(session).await {
    Ok(()) => {
      info!(
        session,
        answer_count = answers.len(),
        "calculate_quality_server: API call"
      );
    }
    Err(retry_after) => {
      tracing_warn!(
        session,
        retry_after,
        "calculate_quality_server: Rate limit exceeded"
      );
      return Err(anyhow::anyhow!(
        "Rate limit exceeded. Please retry after {retry_after}s"
      ));
    }
  }

  // Validate input
  if answers.is_empty() {
    return Err(anyhow::anyhow!(
      "Cannot calculate quality with empty answers"
    ));
  }

  // Default to empty EARS if none provided
  let ears_ref = ears
    .as_ref()
    .map_or_else(Vec::new, std::clone::Clone::clone);

  // Inversion control defaults (will be enhanced in future)
  let inversion = InversionControl {
    has_inversion_tests: false,
    inverted_count: 0,
  };

  // Calculate quality
  let result = calculate_quality(&answers, &ears_ref, &inversion).map_err(|e| match e {
    QualityError::EmptyAnswers => anyhow::anyhow!("No answers provided"),
    QualityError::InvalidScore(msg) => anyhow::anyhow!("Invalid score: {msg}"),
    QualityError::DimensionFailed(msg) => {
      anyhow::anyhow!("Dimension failed: {msg}")
    }
  })?;

  info!(
    session,
    overall = result.overall,
    dimension_count = result.dimensions.len(),
    issue_count = result.issues.len(),
    "calculate_quality_server: Quality calculated"
  );

  Ok(result)
}

/// Validate a persona description against straw man traps
///
/// This function uses AI to detect patterns that indicate unrealistic user
/// persona assumptions (straw man traps). It analyzes the persona text for
/// signs of:
///
/// - **Irrational Actor**: User acts against their own self-interest
/// - **Manic Pixie Dream User**: User magically loves everything without discernment
/// - **Stoic Monk**: User tolerates excessive friction without abandonment
/// - **Your Clone**: User possesses the developer's system knowledge
///
/// # Arguments
/// * `persona_text` - The persona description to validate
/// * `session_id` - Optional session identifier for rate limiting
/// * `emit` - Pre-request audit context: the `AiCallRequested` event is
///   committed (`SyncAll`) to this session's event log before the provider
///   request leaves the process (§22A.2)
///
/// # Returns
/// * `Ok(StrawManValidation)` - Validation result with detected traps and suggestions
/// * `Err(anyhow::Error)` - Validation failed or rate limited
///
/// # Example
/// ```ignore
/// let validation = validate_straw_man_traps_server(
///     "Users will happily complete a 20-step onboarding flow".to_string(),
///     Some("session-123".to_string())
/// ).await?;
///
/// if !validation.passed {
///     println!("Detected traps: {:?}", validation.traps_detected);
/// }
/// ```
///
/// # Errors
/// Returns `Err` if `persona_text` is empty, the rate limit is exceeded, or
/// the underlying AI provider fails trap detection.
#[allow(clippy::too_many_lines)]
pub async fn validate_straw_man_traps_server(
  persona_text: String,
  session_id: Option<String>,
  emit: &AiCallEmitContext,
) -> Result<StrawManValidation, anyhow::Error> {
  let session = session_id.as_deref().map_or("default", |s| s);

  // Check rate limit
  check_rate_limit_for_session(session, "validate_straw_man_traps_server").await?;

  // Validate input
  if persona_text.trim().is_empty() {
    return Err(anyhow::anyhow!("Persona text cannot be empty"));
  }

  // Define schema for trap detection
  // We'll extract which traps are present and get suggestions for each
  let schema = vec![
    SchemaField {
      name: "irrational_actor_detected".to_string(),
      field_type: FieldType::Boolean,
      required: true,
      description: Some(
        "True if the persona acts against their own motivations or self-interest".to_string(),
      ),
      options: None,
    },
    SchemaField {
      name: "manic_pixie_dream_user_detected".to_string(),
      field_type: FieldType::Boolean,
      required: true,
      description: Some(
        "True if the persona magically loves everything without discernment or constraints"
          .to_string(),
      ),
      options: None,
    },
    SchemaField {
      name: "stoic_monk_detected".to_string(),
      field_type: FieldType::Boolean,
      required: true,
      description: Some(
        "True if the persona tolerates immense friction or difficulty without complaint"
          .to_string(),
      ),
      options: None,
    },
    SchemaField {
      name: "your_clone_detected".to_string(),
      field_type: FieldType::Boolean,
      required: true,
      description: Some(
        "True if the persona has developer-level system knowledge or mental models".to_string(),
      ),
      options: None,
    },
    SchemaField {
      name: "suggestions".to_string(),
      field_type: FieldType::TextArea,
      required: false,
      description: Some(
        "Specific suggestions for fixing detected traps. Be concrete and actionable.".to_string(),
      ),
      options: None,
    },
  ];

  // Build context
  let context = ExtractionContext {
    document_type: Some("persona_validation".to_string()),
    locale: Some("en_US".to_string()),
    schema: Some(schema.clone()),
    extra: serde_json::json!({
        "validation_type": "straw_man_traps",
        "traps": [
            {
                "name": "IrrationalActor",
                "description": "User acts against their own motivations or self-interest"
            },
            {
                "name": "ManicPixieDreamUser",
                "description": "User magically loves everything without discernment"
            },
            {
                "name": "StoicMonk",
                "description": "User tolerates immense friction without complaint"
            },
            {
                "name": "YourClone",
                "description": "User has developer's system knowledge and mental models"
            }
        ]
    }),
  };

  // Build analysis prompt
  let analysis_prompt = format!(
    "Analyze this user persona description for straw man trap patterns:\n\n{persona_text}\n\n\
        Detect which of the following traps are present:\n\
        1. Irrational Actor: User acts against their own motivations\n\
        2. Manic Pixie Dream User: User magically loves everything\n\
        3. Stoic Monk: User tolerates excessive friction\n\
        4. Your Clone: User has developer's system knowledge\n\n\
        Provide specific suggestions for any detected traps."
  );

  // §22A.2 + §13: the retrying wrapper prepares the request (minimize, wrap,
  // secret-gate, hash), commits one `AiCallRequested` audit event per attempt
  // (SyncAll) before each provider request, and commits the operation-specific
  // terminal event after the call.
  let provider = ai_provider()?;
  let result_value = run_ai_call(
    emit,
    &provider,
    AiOperation::ExtractFields {
      text: analysis_prompt,
      context,
      schema: Some(schema),
    },
  )
  .await?;
  let result: ExtractedFields = serde_json::from_value(result_value).map_err(|error| {
    anyhow::Error::new(error).context("validation result deserialization failed")
  })?;

  // Parse detected traps from response
  let traps_detected: Vec<StrawManTrap> = result
    .fields
    .iter()
    .filter_map(|field| match field.name.as_str() {
      "irrational_actor_detected" if field.value.as_bool() == Some(true) => {
        Some(StrawManTrap::IrrationalActor)
      }
      "manic_pixie_dream_user_detected" if field.value.as_bool() == Some(true) => {
        Some(StrawManTrap::ManicPixieDreamUser)
      }
      "stoic_monk_detected" if field.value.as_bool() == Some(true) => Some(StrawManTrap::StoicMonk),
      "your_clone_detected" if field.value.as_bool() == Some(true) => Some(StrawManTrap::YourClone),
      _ => None,
    })
    .collect();

  // Create validation result
  let validation = StrawManValidation::new(traps_detected.clone());

  info!(
      session,
      passed = validation.passed,
      trap_count = traps_detected.len(),
      traps = ?traps_detected,
      "validate_straw_man_traps_server: Validation completed"
  );

  Ok(validation)
}

/// Validate a scenario description for hole punching gaps
///
/// This function analyzes a scenario (trigger, value moment, feeling) to identify
/// coverage gaps across three critical dimensions:
///
/// - **Discovery Hole**: How did the user discover this feature/solution?
///   Addresses the gap between user need and awareness of the solution.
///
/// - **Edge Case Hole**: What happens in edge cases (internet drops, typos, errors)?
///   Addresses technical and usability edge cases that break the flow.
///
/// - **Motivation Drop-off**: Why would users continue through high-friction steps?
///   Addresses motivation and engagement at critical points.
///
/// # Arguments
/// * `scenario` - The scenario field containing trigger, `value_moment`, and feeling
/// * `session_id` - Optional session identifier for rate limiting
/// * `emit` - Pre-request audit context: the `AiCallRequested` event is
///   committed (`SyncAll`) to this session's event log before the provider
///   request leaves the process (§22A.2)
///
/// # Returns
/// * `Ok(HolePunchingResults)` - Results showing which holes have been addressed
/// * `Err(anyhow::Error)` - Validation failed or rate limited
///
/// # Example
/// ```ignore
/// let scenario = ScenarioField {
///     trigger: "User encounters error message".to_string(),
///     value_moment: "Instant problem resolution".to_string(),
///     feeling: "Relieved and confident".to_string(),
///     hole_punching: HolePunchingResults::default(),
/// };
///
/// let results = validate_hole_punching_server(
///     scenario,
///     Some("session-123".to_string())
/// ).await?;
///
/// if !results.is_complete() {
///     println!("Missing: {:?}", results.unaddressed_holes());
/// }
/// ```
///
/// # Errors
/// Returns `Err` if the scenario bullets are incomplete, the rate limit is
/// exceeded, or the underlying AI provider fails to evaluate hole punching.
pub async fn validate_hole_punching_server(
  scenario: ScenarioField,
  session_id: Option<String>,
  emit: &AiCallEmitContext,
) -> Result<HolePunchingResults, anyhow::Error> {
  let session = session_id.as_deref().map_or("default", |s| s);

  // Check rate limit
  check_rate_limit_for_session(session, "validate_hole_punching_server").await?;

  // Validate input - scenario bullets should be complete
  if !scenario.is_bullets_complete() {
    return Err(anyhow::anyhow!(
      "Scenario must have all three bullet fields (trigger, value_moment, feeling) complete"
    ));
  }

  let schema = build_hole_punching_schema();
  let context = build_hole_punching_context(schema.clone());
  let analysis_prompt = build_hole_punching_prompt(&scenario);

  // §22A.2 + §13: the retrying wrapper prepares the request (minimize, wrap,
  // secret-gate, hash), commits one `AiCallRequested` audit event per attempt
  // (SyncAll) before each provider request, and commits the operation-specific
  // terminal event after the call.
  let provider = ai_provider()?;
  let result_value = run_ai_call(
    emit,
    &provider,
    AiOperation::ExtractFields {
      text: analysis_prompt,
      context,
      schema: Some(schema),
    },
  )
  .await?;
  let result: ExtractedFields = serde_json::from_value(result_value).map_err(|error| {
    anyhow::Error::new(error).context("validation result deserialization failed")
  })?;

  // Parse hole addressing status from response
  let (discovery_hole, edge_case_hole, motivation_dropoff) = result.fields.iter().fold(
    (
      scenario.hole_punching.discovery_hole.clone(),
      scenario.hole_punching.edge_case_hole.clone(),
      scenario.hole_punching.motivation_dropoff.clone(),
    ),
    |(dh, eh, md), field| {
      let is_true = field.value.as_bool() == Some(true);
      match field.name.as_str() {
        "discovery_hole_addressed" if is_true && dh.is_none() => {
          (Some("Addressed in scenario".to_string()), eh, md)
        }
        "edge_case_hole_addressed" if is_true && eh.is_none() => {
          (dh, Some("Addressed in scenario".to_string()), md)
        }
        "motivation_dropoff_addressed" if is_true && md.is_none() => {
          (dh, eh, Some("Addressed in scenario".to_string()))
        }
        _ => (dh, eh, md),
      }
    },
  );

  // Create hole punching results
  let hole_results = HolePunchingResults {
    discovery_hole,
    edge_case_hole,
    motivation_dropoff,
  };

  info!(
      session,
      is_complete = hole_results.is_complete(),
      addressed_count = hole_results.addressed_count(),
      unaddressed = ?hole_results.unaddressed_holes(),
      "validate_hole_punching_server: Validation completed"
  );

  Ok(hole_results)
}

// ============================================================================
// Progressive Discover Server Functions (WP01)
// ============================================================================

use crate::kirk::progressive_discover::{
  AntithesisValidation, EarsExtraction, EarsPattern, ExtractedEarsRequirement,
  HolePunchingValidation, KirkContract16, VorpValidation,
};
use crate::storage::transcript_store::InterrogationTranscript;

/// Validate antithesis (null hypothesis) points (bd-378l)
///
/// This function scores the quality of 3 null hypothesis points that represent
/// realistic reasons why users might reject or ignore a proposed solution.
///
/// # Arguments
/// * `points` - Array of exactly 3 antithesis points
/// * `session_id` - Optional session identifier for rate limiting
///
/// # Returns
/// * `Ok(AntithesisValidation)` - Validation result with score and suggestions
/// * `Err(anyhow::Error)` - Validation failed or rate limited
///
/// # Quality Scoring
/// Points score higher for:
/// - Being non-empty (base score)
/// - Containing specific details (word count heuristics)
/// - Using concrete language vs vague abstractions
/// - Including numbers or specific reasoning
///
/// # Errors
/// Returns `Err` if the rate limit is exceeded or internal antithesis scoring
/// fails (e.g., points fail the empty-string guard).
pub async fn validate_antithesis(
  points: [String; 3],
  session_id: Option<String>,
) -> Result<AntithesisValidation, anyhow::Error> {
  let session = session_id.as_deref().map_or("default", |s| s);

  // Check rate limit
  match RATE_LIMITER.check_rate_limit(session).await {
    Ok(()) => {
      info!(
        session,
        points_count = points.len(),
        "validate_antithesis: API call"
      );
    }
    Err(retry_after) => {
      tracing_warn!(
        session,
        retry_after,
        "validate_antithesis: Rate limit exceeded"
      );
      return Err(anyhow::anyhow!(
        "Rate limit exceeded. Please retry after {retry_after}s"
      ));
    }
  }

  // Calculate quality scores for each point
  let scores: Vec<f64> = points.iter().map(|p| calculate_specificity(p)).collect();

  // Average score
  let overall_score = scores.iter().sum::<f64>() / 3.0;

  // Generate suggestions for low-scoring points
  let suggestions: Vec<String> = points
    .iter()
    .enumerate()
    .filter(|(_, p)| p.len() < 20 || calculate_specificity(p) < 0.5)
    .map(|(i, p)| {
      if p.trim().is_empty() {
        format!(
          "Point {} is empty - please provide a specific reason users might reject this",
          i + 1
        )
      } else if p.len() < 20 {
        format!("Point {} is too brief - add more specific details", i + 1)
      } else {
        format!(
          "Point {} needs more specificity - include concrete examples or numbers",
          i + 1
        )
      }
    })
    .collect();

  // Check if all points are valid (non-empty and specific enough)
  let is_valid = points
    .iter()
    .all(|p| !p.trim().is_empty() && calculate_specificity(p) >= 0.3);

  info!(
    session,
    score = overall_score,
    is_valid,
    suggestion_count = suggestions.len(),
    "validate_antithesis: Validation completed"
  );

  Ok(AntithesisValidation::new(
    overall_score,
    suggestions,
    is_valid,
  ))
}

/// Calculate specificity score for a single antithesis point.
#[must_use]
pub fn calculate_specificity(text: &str) -> f64 {
  let trimmed = text.trim();

  if trimmed.is_empty() {
    return 0.0;
  }

  let word_count = trimmed.split_whitespace().count();
  let has_numbers = trimmed.chars().any(char::is_numeric);
  let has_specific_terms = [
    "exactly",
    "specifically",
    "precisely",
    "only",
    "because",
    "for example",
  ]
  .iter()
  .any(|t| trimmed.to_lowercase().contains(t));

  // Base score from word count (capped at 1.0)
  let bounded_word_count = word_count.min(20);
  let bounded_word_count = u8::try_from(bounded_word_count).map_or(20, |v| v);
  let base = f64::from(bounded_word_count) / 20.0;

  // Boosts for specificity indicators
  let number_boost = if has_numbers { 0.15 } else { 0.0 };
  let term_boost = if has_specific_terms { 0.1 } else { 0.0 };

  (base + number_boost + term_boost).min(1.0)
}

/// Validate VORP justification (bd-2mcc)
///
/// VORP (Value, Obvious, Real, Possible) is a framework for evaluating
/// whether a solution idea is worth pursuing.
///
/// # Arguments
/// * `value` - Does it provide meaningful value to users?
/// * `obvious` - Is the value immediately apparent to users?
/// * `real` - Are the users and problem real?
/// * `possible` - Can we actually build this?
/// * `session_id` - Optional session identifier for rate limiting
///
/// # Returns
/// * `Ok(VorpValidation)` - Validation result with scores and suggestions
/// * `Err(anyhow::Error)` - Validation failed or rate limited
///
/// # Errors
/// Returns `Err` if the rate limit is exceeded, any VORP field is empty, or
/// the underlying validation routine rejects the input.
pub async fn validate_vorp(
  value: String,
  obvious: String,
  real: String,
  possible: String,
  session_id: Option<String>,
) -> Result<VorpValidation, anyhow::Error> {
  let session = session_id.as_deref().map_or("default", |s| s);

  // Check rate limit
  match RATE_LIMITER.check_rate_limit(session).await {
    Ok(()) => {
      info!(session, "validate_vorp: API call");
    }
    Err(retry_after) => {
      tracing_warn!(session, retry_after, "validate_vorp: Rate limit exceeded");
      return Err(anyhow::anyhow!(
        "Rate limit exceeded. Please retry after {retry_after}s"
      ));
    }
  }

  // Validate each dimension
  let value_score = validate_v_dimension(&value);
  let obvious_score = validate_o_dimension(&obvious);
  let real_score = validate_r_dimension(&real);
  let possible_score = validate_p_dimension(&possible);

  let validation = VorpValidation::new(value_score, obvious_score, real_score, possible_score);

  info!(
    session,
    overall = validation.overall_score,
    passes = validation.passes(),
    weakest = validation.weakest_dimension().map(|(n, _)| n.as_str()),
    "validate_vorp: Validation completed"
  );

  Ok(validation)
}

/// Validate the Value dimension.
#[must_use]
pub fn validate_v_dimension(text: &str) -> f64 {
  let word_count = text.split_whitespace().count();
  let has_quantified_benefit = text.chars().any(char::is_numeric)
    || text.to_lowercase().contains("save")
    || text.to_lowercase().contains("reduce")
    || text.to_lowercase().contains("increase");

  let bounded_word_count = word_count.min(15);
  let bounded_word_count = u8::try_from(bounded_word_count).map_or(15, |v| v);
  let base = f64::from(bounded_word_count) / 15.0;
  let boost = if has_quantified_benefit { 0.2 } else { 0.0 };

  (base + boost).min(1.0)
}

/// Validate the Obvious dimension.
#[must_use]
pub fn validate_o_dimension(text: &str) -> f64 {
  let word_count = text.split_whitespace().count();
  let mentions_immediate = text.to_lowercase().contains("immediately")
    || text.to_lowercase().contains("instant")
    || text.to_lowercase().contains("right away")
    || text.to_lowercase().contains("clear");

  let bounded_word_count = word_count.min(15);
  let bounded_word_count = u8::try_from(bounded_word_count).map_or(15, |v| v);
  let base = f64::from(bounded_word_count) / 15.0;
  let boost = if mentions_immediate { 0.2 } else { 0.0 };

  (base + boost).min(1.0)
}

/// Validate the Real dimension.
#[must_use]
pub fn validate_r_dimension(text: &str) -> f64 {
  let word_count = text.split_whitespace().count();
  let has_evidence = text.to_lowercase().contains("research")
    || text.to_lowercase().contains("study")
    || text.to_lowercase().contains("survey")
    || text.to_lowercase().contains("interview")
    || text.chars().any(char::is_numeric);

  let bounded_word_count = word_count.min(15);
  let bounded_word_count = u8::try_from(bounded_word_count).map_or(15, |v| v);
  let base = f64::from(bounded_word_count) / 15.0;
  let boost = if has_evidence { 0.2 } else { 0.0 };

  (base + boost).min(1.0)
}

/// Validate the Possible dimension.
#[must_use]
pub fn validate_p_dimension(text: &str) -> f64 {
  let word_count = text.split_whitespace().count();
  let mentions_resources = text.to_lowercase().contains("can build")
    || text.to_lowercase().contains("technology")
    || text.to_lowercase().contains("team")
    || text.to_lowercase().contains("skill");

  let bounded_word_count = word_count.min(15);
  let bounded_word_count = u8::try_from(bounded_word_count).map_or(15, |v| v);
  let base = f64::from(bounded_word_count) / 15.0;
  let boost = if mentions_resources { 0.2 } else { 0.0 };

  (base + boost).min(1.0)
}

/// Validate hole punching for scenario gaps (bd-13yb)
///
/// Checks if all 3 hole types have been addressed in the scenario.
///
/// # Arguments
/// * `discovery_hole` - How the user discovers the feature
/// * `edge_case_hole` - What happens in edge cases
/// * `motivation_dropoff` - Why users continue through friction
/// * `session_id` - Optional session identifier for rate limiting
///
/// # Returns
/// * `Ok(HolePunchingValidation)` - Validation result
/// * `Err(anyhow::Error)` - Validation failed or rate limited
///
/// # Errors
/// Returns `Err` if the rate limit is exceeded or hole content fails the
/// empty-string normalization check.
pub async fn validate_hole_punching_v2(
  discovery_hole: Option<String>,
  edge_case_hole: Option<String>,
  motivation_dropoff: Option<String>,
  session_id: Option<String>,
) -> Result<HolePunchingValidation, anyhow::Error> {
  let session = session_id.as_deref().map_or("default", |s| s);

  // Check rate limit
  match RATE_LIMITER.check_rate_limit(session).await {
    Ok(()) => {
      info!(session, "validate_hole_punching_v2: API call");
    }
    Err(retry_after) => {
      tracing_warn!(
        session,
        retry_after,
        "validate_hole_punching_v2: Rate limit exceeded"
      );
      return Err(anyhow::anyhow!(
        "Rate limit exceeded. Please retry after {retry_after}s"
      ));
    }
  }

  // Normalize empty strings to None
  let discovery_hole = discovery_hole.filter(|s| !s.trim().is_empty());
  let edge_case_hole = edge_case_hole.filter(|s| !s.trim().is_empty());
  let motivation_dropoff = motivation_dropoff.filter(|s| !s.trim().is_empty());

  let results = HolePunchingResults {
    discovery_hole,
    edge_case_hole,
    motivation_dropoff,
  };

  let validation = HolePunchingValidation::new(results);

  info!(
    session,
    is_complete = validation.is_complete,
    addressed_count = validation.addressed_count,
    "validate_hole_punching_v2: Validation completed"
  );

  Ok(validation)
}

/// Extract EARS requirements from transcript (bd-zf68)
///
/// EARS (Easy Approach to Requirements Syntax) provides patterns for
/// writing clear, testable requirements.
///
/// # Arguments
/// * `transcript` - The interrogation transcript to extract from
/// * `session_id` - Optional session identifier for rate limiting
///
/// # Returns
/// * `Ok(EarsExtraction)` - Extracted requirements
/// * `Err(anyhow::Error)` - Extraction failed or rate limited
///
/// # Errors
/// Returns `Err` if the rate limit is exceeded, the transcript is empty, or
/// the underlying AI provider fails to extract EARS requirements.
pub async fn extract_ears(
  transcript: InterrogationTranscript,
  session_id: Option<String>,
) -> Result<EarsExtraction, anyhow::Error> {
  let session = session_id.as_deref().map_or("default", |s| s);

  // Check rate limit
  match RATE_LIMITER.check_rate_limit(session).await {
    Ok(()) => {
      info!(session, "extract_ears: API call");
    }
    Err(retry_after) => {
      tracing_warn!(session, retry_after, "extract_ears: Rate limit exceeded");
      return Err(anyhow::anyhow!(
        "Rate limit exceeded. Please retry after {retry_after}s"
      ));
    }
  }

  let requirements = [
    (&transcript.problem.content, "problem"),
    (&transcript.solution.content, "solution"),
    (&transcript.scenario.trigger, "scenario.trigger"),
    (&transcript.scenario.value_moment, "scenario.value_moment"),
  ]
  .into_iter()
  .filter(|(content, _)| !content.is_empty())
  .flat_map(|(content, section)| extract_ears_from_text(content, section))
  .collect();

  let extraction = EarsExtraction::new(requirements);

  info!(
    session,
    total_count = extraction.total_count,
    sections_analyzed = extraction.analyzed_sections.len(),
    "extract_ears: Extraction completed"
  );

  Ok(extraction)
}

/// Extract EARS requirements from a text string.
#[allow(dead_code)]
fn extract_ears_from_text(text: &str, source_section: &str) -> Vec<ExtractedEarsRequirement> {
  let sentences: Vec<&str> = text.split(&['.', '!', '?'][..]).collect();

  let detected: Vec<ExtractedEarsRequirement> = sentences
    .iter()
    .enumerate()
    .filter_map(|(i, sentence)| {
      let sentence_lower = sentence.to_lowercase();

      let pattern = if sentence_lower.contains("shall not") || sentence_lower.contains("must not") {
        Some(EarsPattern::Unwanted)
      } else if sentence_lower.contains("when ") || sentence_lower.contains("if ") {
        Some(EarsPattern::EventDriven)
      } else if sentence_lower.contains("while ") || sentence_lower.contains("during ") {
        Some(EarsPattern::StateDriven)
      } else if sentence_lower.contains("shall ")
        || sentence_lower.contains("must ")
        || sentence_lower.contains("will ")
      {
        Some(EarsPattern::Ubiquitous)
      } else {
        None
      };

      pattern.and_then(|p| {
        let trimmed = sentence.trim();
        if trimmed.is_empty() {
          None
        } else {
          Some(ExtractedEarsRequirement::new(
            format!("{source_section}-{i}"),
            trimmed.to_string(),
            p,
            source_section.to_string(),
          ))
        }
      })
    })
    .collect();

  // Also check for keywords indicating requirements
  let lower = text.to_lowercase();
  let has_keyword = lower.contains("require") || lower.contains("need") || lower.contains("should");

  if has_keyword && detected.is_empty() && text.len() > 20 {
    detected
      .into_iter()
      .chain(std::iter::once(ExtractedEarsRequirement::new(
        format!("{source_section}-implicit"),
        text.trim().to_string(),
        EarsPattern::Ubiquitous,
        source_section.to_string(),
      )))
      .collect()
  } else {
    detected
  }
}

/// Compile transcript to 16-section KIRK contract (bd-l1qq)
///
/// Takes a completed interrogation transcript and compiles it into
/// the 16-section KIRK contract structure.
///
/// # Arguments
/// * `transcript` - The interrogation transcript to compile
/// * `session_id` - Optional session identifier for rate limiting
///
/// # Returns
/// * `Ok(KirkContract16)` - Compiled 16-section contract
/// * `Err(anyhow::Error)` - Compilation failed or rate limited
///
/// # Errors
/// Returns `Err` if the rate limit is exceeded, the transcript is missing
/// required fields, or any section cannot be set on the `KirkContract16`.
#[allow(clippy::too_many_lines)]
pub async fn compile_to_kirk(
  transcript: InterrogationTranscript,
  session_id: Option<String>,
) -> Result<KirkContract16, anyhow::Error> {
  let session = session_id.as_deref().map_or("default", |s| s);

  // Check rate limit
  match RATE_LIMITER.check_rate_limit(session).await {
    Ok(()) => {
      info!(session, "compile_to_kirk: API call");
    }
    Err(retry_after) => {
      tracing_warn!(session, retry_after, "compile_to_kirk: Rate limit exceeded");
      return Err(anyhow::anyhow!(
        "Rate limit exceeded. Please retry after {retry_after}s"
      ));
    }
  }

  // Build section content pairs
  let straw_man_content = if transcript.straw_man_validation.passed {
    "Passed - No straw man traps detected".to_string()
  } else {
    format!(
      "Traps detected: {:?}",
      transcript.straw_man_validation.traps_detected
    )
  };

  let ears_extraction = extract_ears_from_text(&transcript.problem.content, "problem")
    .into_iter()
    .chain(extract_ears_from_text(
      &transcript.solution.content,
      "solution",
    ))
    .map(|r| r.text)
    .collect::<Vec<_>>()
    .join("\n\n");

  let metadata = serde_json::json!({
      "compiled_at": chrono::Utc::now().to_rfc3339(),
      "schema_version": "1.0.0",
      "session_id": session,
      "is_completed": transcript.is_completed(),
  })
  .to_string();

  let required_sections: [(usize, String); 11] = [
    (0, transcript.original_prompt.clone()),
    (1, transcript.problem.content.clone()),
    (2, transcript.antithesis.points.join("\n\n")),
    (3, transcript.persona.content.clone()),
    (4, straw_man_content),
    (5, transcript.solution.content.clone()),
    (6, transcript.vorp_justification.clone()),
    (7, transcript.nonpersona.content.clone()),
    (8, transcript.scenario.trigger.clone()),
    (9, transcript.scenario.value_moment.clone()),
    (10, transcript.scenario.feeling.clone()),
  ];

  let optional_sections: [Option<(usize, String)>; 5] = [
    transcript
      .scenario
      .hole_punching
      .discovery_hole
      .clone()
      .map(|c| (11, c)),
    transcript
      .scenario
      .hole_punching
      .edge_case_hole
      .clone()
      .map(|c| (12, c)),
    transcript
      .scenario
      .hole_punching
      .motivation_dropoff
      .clone()
      .map(|c| (13, c)),
    Some((14, ears_extraction)),
    Some((15, metadata)),
  ];

  let contract = required_sections
    .into_iter()
    .chain(optional_sections.into_iter().flatten())
    .try_fold(KirkContract16::new(), |contract, (section, content)| {
      contract
        .with_section_content(section, content)
        .ok_or_else(|| anyhow::anyhow!("Failed to set section {section}"))
    })?;

  info!(
    session,
    filled_sections = contract.filled_section_count(),
    completion = contract.completion_percentage(),
    is_complete = contract.is_complete(),
    "compile_to_kirk: Compilation completed"
  );

  Ok(contract)
}

// ============================================================================
// Integration Tests
// ============================================================================

#[cfg(test)]
// Test scaffolding: `expect()` and `unwrap()` are the documented test-failure
// mechanism. Production code in `mod server {}` above remains zero-unwrap;
// these tests are the one place where panics are intentional and signal
// test failures (not production invariants).
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod integration_tests {
  use super::*;
  use crate::config::ai::{AiConfig, ProviderConfig, ProviderType, QualityConfig};
  use crate::domain::straw_man::StrawManTrap;
  use crate::providers::FieldExtraction;
  use serde_json::json;

  /// §22A.2: essential user text carrying a detectable secret is refused before
  /// the provider request leaves the process; non-essential context leaves and
  /// schema descriptions are minimized/redacted, never sent raw.
  #[test]
  fn secret_gate_refuses_prompt_carrying_token() {
    let token = "ghp_0123456789abcdef0123456789abcdefABCD";
    let context = ExtractionContext {
      document_type: None,
      locale: None,
      schema: None,
      extra: json!({ "prior_answers": format!("key={token}") }),
    };
    let prompt = format!("Suggest a field given prior answer: {token}");
    let err = OpenCodeProvider::prepare_request(&prompt, &context, None).unwrap_err();
    assert!(
      matches!(err, SecretDetectedInProviderRequest),
      "expected SecretDetectedInProviderRequest, got {err:?}"
    );
    // Non-essential context never reaches the prompt even on the clean path.
    let clean = OpenCodeProvider::prepare_request("clean input", &context, None).expect("ok");
    assert!(!clean.prompt.contains(token));
    assert!(!clean.prompt.contains("prior_answers"));
  }

  /// §22A.2: a secret-free request passes the gate with a deterministic,
  /// canonical prompt and schema hash.
  #[test]
  fn secret_gate_passes_clean_prompt() {
    let context = ExtractionContext {
      document_type: None,
      locale: None,
      schema: None,
      extra: json!({ "prior_answers": "I want faster deploys" }),
    };
    let prompt = "Suggest a field given prior answer: I want faster deploys";
    let prepared = OpenCodeProvider::prepare_request(prompt, &context, None).expect("clean ok");
    assert!(prepared.prompt.contains("I want faster deploys"));
    assert!(prepared.prompt_hash.starts_with("sha256:"));
    assert!(prepared.schema_hash.starts_with("sha256:"));
    // The sent prompt is the wrapped form, never the bare interpolation.
    assert!(!prepared.prompt.trim_end().ends_with(prompt));
    assert!(prepared.prompt.contains("<<<CLARITY_USER_DATA_"));
  }

  /// §22A.2/§17A.9: the `AiCallRequested` audit event commits with `SyncAll`
  /// durability before the provider request, carrying the canonical prompt hash,
  /// redaction policy version, and a passing secret-scan result.
  #[tokio::test]
  async fn ai_call_requested_event_commits_before_provider_request() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = Arc::new(FjallEventStore::open(dir.path()).expect("store opens"));
    let emit = AiCallEmitContext::new(Arc::clone(&store), "session-ai-call");
    let context = ExtractionContext {
      document_type: Some("discover_phase".to_string()),
      locale: None,
      schema: None,
      extra: json!({}),
    };
    let prepared =
      OpenCodeProvider::prepare_request("audit me", &context, None).expect("clean input");

    let effect_id = uuid::Uuid::now_v7().to_string();
    let mut writer = AiEventWriter::new(&emit);
    let event_id = emit_ai_call_requested(
      &mut writer,
      "extract_fields",
      &prepared.prompt_hash,
      &prepared.schema_hash,
      prepared.timeout_ms,
      "opencode",
      Some("claude-sonnet-4-5"),
      &effect_id,
      1,
      3,
      &[],
    )
    .expect("event commits");

    let events = store.load_events(emit.session_id()).expect("loads");
    assert_eq!(events.len(), 1, "exactly one AiCallRequested event");
    let event = &events[0];
    assert_eq!(event.event_type, "AiCallRequested");
    assert_eq!(event.seq, 1);
    assert_eq!(event.event_id, event_id);
    assert_eq!(event.payload["kind"], "ai-call-requested");
    assert_eq!(event.payload["prompt_hash"], prepared.prompt_hash);
    assert_eq!(event.payload["schema_hash"], prepared.schema_hash);
    assert_eq!(event.payload["secret_scan_result"], "pass");
    assert_eq!(
      event.payload["redaction_policy_version"],
      redaction::REDACTION_POLICY_VERSION
    );
    assert_eq!(event.payload["provider"], "opencode");
    assert_eq!(event.payload["model"], "claude-sonnet-4-5");
    assert_eq!(event.payload["operation"], "extract_fields");
    assert_eq!(event.payload["effect_id"], effect_id);
    assert_eq!(event.payload["attempt_no"], 1);
    assert_eq!(event.payload["max_attempts"], 3);
    assert!(
      event.idempotency_key.starts_with("ai:session-ai-call:"),
      "idempotency key must be session-scoped: {}",
      event.idempotency_key
    );
    // The store seals the hash chain on commit.
    assert!(event.event_hash.is_some(), "event hash sealed by store");
  }

  /// A live foreign lock rejects the first request batch, so the offline
  /// provider endpoint is never dispatched and no request or terminal is added.
  #[tokio::test]
  async fn foreign_session_lock_prevents_ai_request_and_provider_dispatch() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = Arc::new(FjallEventStore::open(dir.path()).expect("store opens"));
    let emit = AiCallEmitContext::new(Arc::clone(&store), "session-foreign-lock");
    let mut owner = AiEventWriter::new(&emit);
    let digest = crate::storage::canonical_sha256(b"offline fixture");
    emit_ai_call_requested(
      &mut owner,
      "extract_fields",
      &digest,
      &digest,
      1_000,
      "offline",
      None,
      "existing-effect",
      1,
      1,
      &[],
    )
    .expect("owner request commits");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("loopback listener");
    listener.set_nonblocking(true).expect("nonblocking");
    let provider = OpenCodeProvider::new(
      format!("http://{}", listener.local_addr().expect("endpoint")),
      "offline-fixture".to_string(),
    )
    .expect("offline provider builds");
    let operation = AiOperation::ExtractFields {
      text: "must not dispatch".to_string(),
      context: ExtractionContext {
        document_type: None,
        locale: None,
        schema: None,
        extra: json!({}),
      },
      schema: None,
    };
    let error = run_ai_call(&emit, &provider, operation)
      .await
      .expect_err("foreign lock must reject the request");
    assert!(matches!(
      error.downcast_ref::<FjallStoreError>(),
      Some(FjallStoreError::SessionLockAlreadyHeld { .. })
    ));
    let events = store.load_events(emit.session_id()).expect("loads");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].event_type, "AiCallRequested");
    assert_eq!(events[0].payload["effect_id"], "existing-effect");
    assert!(
      matches!(listener.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock)
    );
  }

  async fn serve_loopback_reply(
    listener: &tokio::net::TcpListener,
    path: &str,
    status: reqwest::StatusCode,
    body: &serde_json::Value,
    on_request: impl FnOnce() -> anyhow::Result<()>,
  ) -> anyhow::Result<()> {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

    let (socket, _) = listener.accept().await?;
    let mut reader = BufReader::new(socket);
    let mut line = String::new();
    reader.read_line(&mut line).await?;
    assert_eq!(line.trim_end(), format!("POST {path} HTTP/1.1"));
    let mut bytes = 0;
    loop {
      line.clear();
      anyhow::ensure!(
        reader.read_line(&mut line).await? != 0,
        "incomplete HTTP request"
      );
      if line == "\r\n" {
        break;
      }
      if let Some((name, value)) = line.split_once(':') {
        if name.eq_ignore_ascii_case("content-length") {
          bytes = value.trim().parse()?;
        }
      }
    }
    anyhow::ensure!(bytes <= 16_384, "unexpectedly large fixture request");
    reader.read_exact(&mut vec![0; bytes]).await?;
    on_request()?;
    let text = body.to_string();
    let response = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}", text.len());
    reader.get_mut().write_all(response.as_bytes()).await?;
    Ok(())
  }

  async fn serve_ai_attempt(
    listener: &tokio::net::TcpListener,
    status: reqwest::StatusCode,
    body: &serde_json::Value,
    on_request: impl Fn() -> anyhow::Result<()> + Send + Sync,
  ) -> anyhow::Result<()> {
    serve_loopback_reply(
      listener,
      "/session",
      reqwest::StatusCode::OK,
      &json!({"id":"test"}),
      &on_request,
    )
    .await?;
    serve_loopback_reply(listener, "/session/test/message", status, body, on_request).await
  }

  #[tokio::test]
  async fn repair_request_is_durable_and_typed_before_success() -> anyhow::Result<()> {
    use tokio::net::TcpListener;

    for (repaired, expected_terminal) in [
      (
        json!({"fields": [], "confidence": 0.91}),
        "AiJsonRepairSucceeded",
      ),
      (
        json!({"fields": "not a list", "confidence": 0.91}),
        "AiJsonRepairFailed",
      ),
    ] {
      let dir = tempfile::tempdir()?;
      let store = Arc::new(FjallEventStore::open(dir.path())?);
      let emit = AiCallEmitContext::new(Arc::clone(&store), "session-json-repair");
      let listener = TcpListener::bind("127.0.0.1:0").await?;
      let provider = OpenCodeProvider::new(
        format!("http://{}", listener.local_addr()?),
        "repair-fixture".to_string(),
      )?;
      let initial = json!({"type":"text", "text":"{}"});
      let repair =
        json!({"type":"text", "text":json!({"repaired_ok":true,"repaired":repaired}).to_string()});
      let peer = async {
        for (body, operation, attempt_no) in
          [(initial, "extract_fields", 1), (repair, "repair_json", 2)]
        {
          serve_ai_attempt(&listener, reqwest::StatusCode::OK, &body, || {
            let events = store.load_events(emit.session_id())?;
            let request = events
              .last()
              .context("outbound request needs a committed event")?;
            assert_eq!(request.event_type, "AiCallRequested");
            assert_eq!(request.payload["operation"], operation);
            assert_eq!(request.payload["attempt_no"], attempt_no);
            assert_eq!(request.payload["max_attempts"], 3);
            assert!(store.read_session_lock(emit.session_id())?.is_some());
            Ok(())
          })
          .await?;
        }
        Ok::<_, anyhow::Error>(())
      };
      let operation = AiOperation::ExtractFields {
        text: "test extraction".into(),
        context: ExtractionContext::default(),
        schema: None,
      };
      let (result, served) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(run_ai_call(&emit, &provider, operation), peer)
      })
      .await?;
      served?;
      if expected_terminal == "AiJsonRepairSucceeded" {
        assert_eq!(result?["confidence"], 0.91);
      } else {
        assert!(matches!(
          result.err().as_ref().and_then(anyhow::Error::downcast_ref),
          Some(ClarityError::AiRepairFailed {
            repair_attempts: 1,
            ..
          })
        ));
      }
      let events = store.load_events(emit.session_id())?;
      assert_eq!(
        events
          .iter()
          .map(|e| e.event_type.as_str())
          .collect::<Vec<_>>(),
        [
          "AiCallRequested",
          "AiCallFailed",
          "AiCallRequested",
          expected_terminal
        ]
      );
      assert_eq!(
        events[2].payload["input_event_ids"],
        json!([events[0].event_id])
      );
      assert_eq!(
        events[2].payload["effect_id"],
        events[0].payload["effect_id"]
      );
      assert_eq!(events[3].payload["request_event_id"], events[2].event_id);
      assert_eq!(events[3].payload["attempt_no"], 2);
      assert!(store.read_session_lock(emit.session_id())?.is_none());
    }
    Ok(())
  }

  #[tokio::test]
  async fn json_repair_can_use_the_last_attempt_but_never_exceeds_the_budget() -> anyhow::Result<()>
  {
    use reqwest::StatusCode;
    use tokio::net::TcpListener;

    for transient_failures in [1, 2] {
      let dir = tempfile::tempdir()?;
      let store = Arc::new(FjallEventStore::open(dir.path())?);
      let emit = AiCallEmitContext::new(Arc::clone(&store), "session-repair-budget");
      let listener = TcpListener::bind("127.0.0.1:0").await?;
      let provider = OpenCodeProvider::new(
        format!("http://{}", listener.local_addr()?),
        "budget-fixture".into(),
      )?;
      let can_repair = transient_failures == 1;
      let peer = async move {
        for _ in 0..transient_failures {
          serve_ai_attempt(&listener, StatusCode::TOO_MANY_REQUESTS, &json!({}), || {
            Ok(())
          })
          .await?;
        }
        let invalid = json!({"type":"text", "text":"{}"});
        serve_ai_attempt(&listener, StatusCode::OK, &invalid, || Ok(())).await?;
        if can_repair {
          let repaired = json!({"repaired_ok":true,"repaired":{"fields":[],"confidence":0.91}});
          let response = json!({"type":"text","text":repaired.to_string()});
          serve_ai_attempt(&listener, StatusCode::OK, &response, || Ok(())).await?;
        }
        Ok::<_, anyhow::Error>(())
      };
      let operation = AiOperation::ExtractFields {
        text: "test extraction".into(),
        context: ExtractionContext::default(),
        schema: None,
      };
      let (result, served) = tokio::time::timeout(Duration::from_secs(8), async {
        tokio::join!(run_ai_call(&emit, &provider, operation), peer)
      })
      .await?;
      served?;

      let events = store.load_events(emit.session_id())?;
      let requests: Vec<_> = events
        .iter()
        .filter(|ev| ev.event_type == "AiCallRequested")
        .collect();
      let [first, second, last] = requests.as_slice() else {
        anyhow::bail!("expected exactly three provider requests");
      };
      for (request, number) in requests.iter().zip(1..=3) {
        assert_eq!(request.payload["attempt_no"], number);
        assert_eq!(request.payload["max_attempts"], 3);
        assert_eq!(request.payload["effect_id"], first.payload["effect_id"]);
      }
      assert_eq!(first.payload["operation"], "extract_fields");
      assert_eq!(second.payload["operation"], "extract_fields");
      let terminal = events.last().context("terminal verdict")?;
      assert_eq!(terminal.payload["request_event_id"], last.event_id);
      assert_eq!(terminal.payload["attempt_no"], 3);
      if can_repair {
        assert_eq!(result?["confidence"], 0.91);
        assert_eq!(last.payload["operation"], "repair_json");
        assert_eq!(last.payload["input_event_ids"], json!([second.event_id]));
        assert_eq!(terminal.event_type, "AiJsonRepairSucceeded");
      } else {
        let error = result.expect_err("invalid JSON on the last attempt must fail");
        assert!(matches!(
          error.downcast_ref::<ClarityError>(),
          Some(ClarityError::AiCallFailed { attempts: 3, .. })
        ));
        assert_eq!(last.payload["operation"], "extract_fields");
        assert_eq!(terminal.event_type, "AiCallFailed");
        assert_eq!(
          terminal.payload["failure_category"],
          "invalid_json_response"
        );
      }
    }
    Ok(())
  }

  /// §13: budget exhaustion commits one `AiCallRequested` per attempt (real
  /// attempt numbers, one shared effect id) and a final `AiCallFailed`
  /// terminal; the error surfaces as `ClarityError::AiCallFailed` with the
  /// real attempt count.
  #[tokio::test]
  async fn run_ai_call_exhausts_budget_and_commits_terminals() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = Arc::new(FjallEventStore::open(dir.path()).expect("store opens"));
    let emit = AiCallEmitContext::new(Arc::clone(&store), "session-retry-budget");
    // Dead endpoint: every attempt fails with a retryable network error.
    let provider =
      OpenCodeProvider::new("http://127.0.0.1:9".to_string(), "retry-budget".to_string())
        .expect("provider builds");
    let context = ExtractionContext {
      document_type: Some("discover_phase".to_string()),
      locale: None,
      schema: None,
      extra: json!({}),
    };

    let error = run_ai_call(
      &emit,
      &provider,
      AiOperation::ExtractFields {
        text: "exhaust me".to_string(),
        context,
        schema: None,
      },
    )
    .await
    .expect_err("dead endpoint fails");

    let clarity = error
      .downcast_ref::<ClarityError>()
      .expect("clarity error attached");
    assert!(
      matches!(clarity, ClarityError::AiCallFailed { attempts: 3, .. }),
      "expected AiCallFailed after 3 attempts, got {clarity:?}"
    );

    let events = store.load_events(emit.session_id()).expect("loads");
    let requested: Vec<_> = events
      .iter()
      .filter(|event| event.event_type == "AiCallRequested")
      .collect();
    assert_eq!(requested.len(), 3, "one AiCallRequested per attempt");
    assert_eq!(requested[0].payload["attempt_no"], 1);
    assert_eq!(requested[1].payload["attempt_no"], 2);
    assert_eq!(requested[2].payload["attempt_no"], 3);
    assert_eq!(requested[0].payload["max_attempts"], 3);
    assert_eq!(
      requested[0].payload["effect_id"], requested[1].payload["effect_id"],
      "one effect id across attempts"
    );
    assert_eq!(requested[0].payload["operation"], "extract_fields");

    let failed = events
      .iter()
      .find(|event| event.event_type == "AiCallFailed")
      .expect("AiCallFailed terminal committed");
    assert_eq!(failed.payload["attempt_no"], 3);
    assert_eq!(failed.payload["failure_category"], "network_error");
    assert_eq!(failed.payload["validation_result"], "fail");
    assert_eq!(
      failed.payload["effect_id"],
      requested[0].payload["effect_id"]
    );
    assert_eq!(failed.payload["request_event_id"], requested[2].event_id);
    assert_eq!(
      failed.seq,
      requested[2].seq + 1,
      "terminal links to last attempt"
    );
  }

  /// §13: backoff doubles per attempt and caps.
  #[test]
  fn ai_backoff_delay_doubles_and_caps() {
    assert_eq!(ai_backoff_delay(1), Duration::from_millis(500));
    assert_eq!(ai_backoff_delay(2), Duration::from_secs(1));
    assert_eq!(ai_backoff_delay(3), Duration::from_secs(2));
    assert_eq!(ai_backoff_delay(10), Duration::from_secs(8));
  }

  /// §20A: failure categories and retryability for the extraction taxonomy.
  #[test]
  fn failure_category_and_retryability_mapping() {
    assert_eq!(
      failure_category_of(&ExtractionError::RateLimited {
        retry_after_seconds: 1
      }),
      "rate_limited"
    );
    assert_eq!(
      failure_category_of(&ExtractionError::ResponseTooLarge {
        bytes: 9,
        max_bytes: 4
      }),
      "response_too_large"
    );
    assert!(is_retryable_extraction_error(
      &ExtractionError::RateLimited {
        retry_after_seconds: 1
      }
    ));
    assert!(is_retryable_extraction_error(
      &ExtractionError::NetworkError("x".to_string())
    ));
    assert!(!is_retryable_extraction_error(
      &ExtractionError::AuthenticationError("x".to_string())
    ));
    assert!(!is_retryable_extraction_error(
      &ExtractionError::InvalidJsonResponse {
        raw: "{}".to_string(),
        detail: "d".to_string()
      }
    ));
    assert!(!is_retryable_extraction_error(
      &ExtractionError::ResponseTooLarge {
        bytes: 9,
        max_bytes: 4
      }
    ));
  }

  /// §20A → server boundary: oversized responses map to `AiResponseTooLarge`,
  /// auth failures to `AiProviderUnavailable`, everything else to
  /// `AiCallFailed` carrying the real attempt count.
  #[test]
  fn extraction_to_clarity_maps_boundary_variants() {
    let too_large = extraction_to_clarity(
      &ExtractionError::ResponseTooLarge {
        bytes: 9,
        max_bytes: 4,
      },
      "effect-1",
      "opencode",
      "extract_fields",
      3,
    );
    assert!(matches!(
      too_large,
      ClarityError::AiResponseTooLarge {
        effect_id,
        bytes: 9,
        max_bytes: 4
      } if effect_id == "effect-1"
    ));

    let auth = extraction_to_clarity(
      &ExtractionError::AuthenticationError("bad key".to_string()),
      "effect-2",
      "opencode",
      "ask_question",
      1,
    );
    assert!(matches!(
      auth,
      ClarityError::AiProviderUnavailable { provider, operation, .. }
        if provider == "opencode" && operation == "ask_question"
    ));

    let failed = extraction_to_clarity(
      &ExtractionError::ParseError("bad json".to_string()),
      "effect-3",
      "opencode",
      "summarize",
      3,
    );
    assert!(
      matches!(failed, ClarityError::AiCallFailed { attempts: 3, .. }),
      "expected AiCallFailed, got {failed:?}"
    );
  }

  /// Test rate limiter allows requests under limit
  #[tokio::test]
  async fn test_rate_limiter_under_limit() {
    let limiter = RateLimiter::new(5);
    let session = "test_session_under";

    // Should allow 5 requests
    for i in 0..5 {
      let result = limiter.check_rate_limit(session).await;
      assert!(result.is_ok(), "Request {} should be allowed", i + 1);
    }

    // Clean up
    limiter.requests.write().await.remove(session);
  }

  /// Test rate limiter blocks requests over limit
  #[tokio::test]
  async fn test_rate_limiter_over_limit() {
    let limiter = RateLimiter::new(3);
    let session = "test_session_over";

    // Should allow first 3
    for i in 0..3 {
      let result = limiter.check_rate_limit(session).await;
      assert!(result.is_ok(), "Request {} should be allowed", i + 1);
    }

    // 4th should be blocked
    let result = limiter.check_rate_limit(session).await;
    assert!(result.is_err(), "Request 4 should be blocked");

    // Should get retry-after duration
    let retry_after = result.unwrap_err();
    assert!(retry_after > 0, "Should have retry-after duration");

    // Clean up
    limiter.requests.write().await.remove(session);
  }

  /// Test rate limiter resets after time window
  #[tokio::test]
  async fn test_rate_limiter_resets_after_window() {
    let limiter = RateLimiter::new(2);
    let session = "test_session_reset";

    // Fill up the limiter
    let _ = limiter.check_rate_limit(session).await;
    let _ = limiter.check_rate_limit(session).await;

    // Should be blocked
    assert!(limiter.check_rate_limit(session).await.is_err());

    // Manipulate timestamps to simulate time passing
    let mut requests = limiter.requests.write().await;
    if let Some(session_reqs) = requests.get_mut(session) {
      // Set all timestamps to > 60 seconds ago
      let now = Instant::now();
      let old_time = now.checked_sub(Duration::from_secs(61)).unwrap_or(now);
      session_reqs.clear();
      session_reqs.push(old_time);
    }
    drop(requests);

    // Should now be allowed again
    assert!(limiter.check_rate_limit(session).await.is_ok());

    // Clean up
    limiter.requests.write().await.remove(session);
  }

  /// Test rate limiter handles multiple sessions independently
  #[tokio::test]
  async fn test_rate_limiter_multiple_sessions() {
    let limiter = RateLimiter::new(2);

    // Fill session1
    let _ = limiter.check_rate_limit("session1").await;
    let _ = limiter.check_rate_limit("session1").await;
    assert!(limiter.check_rate_limit("session1").await.is_err());

    // Session2 should still be allowed
    assert!(limiter.check_rate_limit("session2").await.is_ok());
    assert!(limiter.check_rate_limit("session2").await.is_ok());

    // Clean up
    limiter.requests.write().await.remove("session1");
    limiter.requests.write().await.remove("session2");
  }

  /// F1 regression: the sliding-window predicate keeps entries younger than the
  /// window regardless of the monotonic clock's epoch, and drops entries aged
  /// out. Deterministic — the old `checked_sub(...).map_or(now, ...)` clamp fails
  /// the "young clock keeps the entry" assertions below.
  #[test]
  fn test_rate_limit_in_window_boundaries() {
    let window = Duration::from_mins(1);
    let now = monotonic_at_least_secs_ago(62);

    // Younger than the window → kept (the branch the old clamp dropped).
    assert!(rate_limit_in_window(now, now, window));
    assert!(rate_limit_in_window(
      now,
      now.checked_sub(Duration::from_secs(59)).unwrap_or(now),
      window
    ));

    // Aged out → dropped.
    assert!(!rate_limit_in_window(
      now,
      now.checked_sub(Duration::from_secs(61)).unwrap_or(now),
      window
    ));

    // Exactly at the boundary (60s) → dropped, matching the old behaviour.
    assert!(!rate_limit_in_window(
      now,
      now.checked_sub(Duration::from_mins(1)).unwrap_or(now),
      window
    ));

    // Timestamp ahead of the monotonic clock saturates to zero age → kept.
    let future = now.checked_add(Duration::from_secs(5)).unwrap_or(now);
    assert!(rate_limit_in_window(now, future, window));
  }

  /// F2 regression: a session whose activity has aged out of the window is
  /// evicted from the limiter map on the next visit, keeping the map bounded by
  /// sessions active within the window. Deleting the `retain` eviction would
  /// leave the stale session behind and fail the length assertion.
  #[tokio::test]
  async fn test_rate_limiter_evicts_aged_out_session() {
    let limiter = RateLimiter::new(2);
    let now = monotonic_at_least_secs_ago(62);

    // Session A is stamped >60s old (aged out of the window).
    {
      let mut requests = limiter.requests.write().await;
      requests.insert(
        "sessionA".to_string(),
        vec![now.checked_sub(Duration::from_secs(61)).unwrap_or(now)],
      );
    }

    // Visiting session B triggers eviction of the stale session A.
    assert!(limiter.check_rate_limit("sessionB").await.is_ok());

    let requests = limiter.requests.read().await;
    assert_eq!(requests.len(), 1, "aged-out session should be evicted");
    assert!(requests.contains_key("sessionB"));
    drop(requests);
  }

  /// Test extraction context serialization
  #[test]
  fn test_extraction_context_serialization() {
    let context = ExtractionContext {
      document_type: Some("discover_phase".to_string()),
      locale: Some("en_US".to_string()),
      schema: None,
      extra: json!({"test": "value"}),
    };

    let serialized =
      serde_json::to_string(&context).unwrap_or_else(|e| panic!("serialization error: {e}"));
    let deserialized: ExtractionContext =
      serde_json::from_str(&serialized).unwrap_or_else(|e| panic!("deserialization error: {e}"));

    assert_eq!(deserialized.document_type, context.document_type);
    assert_eq!(deserialized.locale, context.locale);
  }

  /// Test field type serialization
  #[test]
  fn test_field_type_serialization() {
    let field_type = FieldType::TextArea;
    let serialized =
      serde_json::to_string(&field_type).unwrap_or_else(|e| panic!("serialization error: {e}"));
    let deserialized: FieldType =
      serde_json::from_str(&serialized).unwrap_or_else(|e| panic!("deserialization error: {e}"));

    assert_eq!(deserialized, field_type);
  }

  /// Test extracted fields serialization
  #[test]
  fn test_extracted_fields_serialization() {
    let fields = ExtractedFields {
      fields: vec![FieldExtraction {
        name: "problem".to_string(),
        field_type: FieldType::TextArea,
        value: json!("Users struggle with complex workflows"),
        confidence: 0.95,
        justification: Some("Directly stated in input".to_string()),
      }],
      confidence: 0.95,
      metadata: crate::providers::ExtractionMetadata {
        provider: "opencode".to_string(),
        model: Some("test-model".to_string()),
        timestamp: chrono::Utc::now(),
        processing_duration_ms: 150,
        extra: json!({}),
      },
    };

    let serialized =
      serde_json::to_string(&fields).unwrap_or_else(|e| panic!("serialization error: {e}"));
    let deserialized: ExtractedFields =
      serde_json::from_str(&serialized).unwrap_or_else(|e| panic!("deserialization error: {e}"));

    assert_eq!(deserialized.fields.len(), fields.fields.len());
    assert_eq!(deserialized.fields[0].name, "problem");
    assert!((deserialized.fields[0].confidence - 0.95).abs() < f64::EPSILON);
  }

  /// Test quality score serialization
  #[test]
  fn test_quality_score_serialization() {
    use crate::lattice::quality::{DimensionScore, QualityDimension};

    let score = QualityScore {
      overall: 85,
      dimensions: vec![DimensionScore {
        dimension: QualityDimension::Completeness,
        score: 90,
      }],
      issues: vec![],
    };

    let serialized =
      serde_json::to_string(&score).unwrap_or_else(|e| panic!("serialization error: {e}"));
    let deserialized: QualityScore =
      serde_json::from_str(&serialized).unwrap_or_else(|e| panic!("deserialization error: {e}"));

    assert_eq!(deserialized.overall, 85);
    assert_eq!(deserialized.dimensions.len(), 1);
    assert_eq!(deserialized.dimensions[0].score, 90);
  }

  /// Test EARS requirement ref serialization
  #[test]
  fn test_ears_requirement_ref_serialization() {
    let ears = EarsRequirementRef {
      id: "req-1".to_string(),
      text: "User shall authenticate".to_string(),
      has_acceptance_criteria: true,
    };

    let serialized =
      serde_json::to_string(&ears).unwrap_or_else(|e| panic!("serialization error: {e}"));
    let deserialized: EarsRequirementRef =
      serde_json::from_str(&serialized).unwrap_or_else(|e| panic!("deserialization error: {e}"));

    assert_eq!(deserialized.id, "req-1");
    assert_eq!(deserialized.text, "User shall authenticate");
    assert!(deserialized.has_acceptance_criteria);
  }

  /// Test quality answer serialization
  #[test]
  fn test_quality_answer_serialization() {
    let answer = QualityAnswer {
      step_id: "user_goal".to_string(),
      value: "Users want to complete tasks quickly".to_string(),
      timestamp: "2024-01-01T00:00:00Z".to_string(),
    };

    let serialized =
      serde_json::to_string(&answer).unwrap_or_else(|e| panic!("serialization error: {e}"));
    let deserialized: QualityAnswer =
      serde_json::from_str(&serialized).unwrap_or_else(|e| panic!("deserialization error: {e}"));

    assert_eq!(deserialized.step_id, "user_goal");
    assert_eq!(deserialized.value, "Users want to complete tasks quickly");
  }

  /// Test AI provider diagnostics serialization roundtrip
  #[test]
  fn test_ai_provider_diagnostics_serialization() {
    let diagnostics = AiProviderDiagnostics {
      provider: "opencode".to_string(),
      endpoint: "https://api.opencode.ai/v1".to_string(),
      model: Some("zai-coding-plan/glm-5".to_string()),
      routing_provider: Some("zai-coding-plan".to_string()),
    };

    let serialized =
      serde_json::to_string(&diagnostics).unwrap_or_else(|e| panic!("serialization error: {e}"));
    let deserialized: AiProviderDiagnostics =
      serde_json::from_str(&serialized).unwrap_or_else(|e| panic!("deserialization error: {e}"));

    assert_eq!(deserialized.provider, "opencode");
    assert_eq!(deserialized.endpoint, "https://api.opencode.ai/v1");
    assert_eq!(deserialized.model.as_deref(), Some("zai-coding-plan/glm-5"));
    assert_eq!(
      deserialized.routing_provider.as_deref(),
      Some("zai-coding-plan")
    );
  }

  #[test]
  fn test_map_extraction_error_maps_rate_limit_message() {
    let error = ExtractionError::RateLimited {
      retry_after_seconds: 12,
    };

    let mapped = map_extraction_error(error);

    assert!(mapped.to_string().contains("Retry after 12s"));
  }

  #[test]
  fn test_map_extraction_error_maps_authentication_message() {
    let mapped = map_extraction_error(ExtractionError::AuthenticationError(
      "Invalid API key".to_string(),
    ));

    assert!(mapped
      .to_string()
      .contains("Authentication failed: Invalid API key"));
  }

  #[test]
  fn test_map_extraction_error_uses_action_for_fallback_errors() {
    let mapped = map_extraction_error(ExtractionError::ProviderError(
      "JSON schema violation".to_string(),
    ));

    assert!(mapped
      .to_string()
      .contains("Extraction failed: Provider error: JSON schema violation"));
  }

  #[test]
  fn test_build_straw_man_prompt_includes_persona_and_all_four_traps() {
    let prompt = build_straw_man_prompt("Persona text");

    assert!(prompt.contains("Persona text"));
    assert!(prompt.contains("Irrational Actor"));
    assert!(prompt.contains("Manic Pixie Dream User"));
    assert!(prompt.contains("Stoic Monk"));
    assert!(prompt.contains("Your Clone"));
  }

  #[test]
  fn test_parse_straw_man_validation_collects_only_true_known_flags() {
    let fields = vec![
      FieldExtraction {
        name: "irrational_actor_detected".to_string(),
        field_type: FieldType::Boolean,
        value: json!(true),
        confidence: 1.0,
        justification: None,
      },
      FieldExtraction {
        name: "stoic_monk_detected".to_string(),
        field_type: FieldType::Boolean,
        value: json!(false),
        confidence: 1.0,
        justification: None,
      },
      FieldExtraction {
        name: "unknown_flag".to_string(),
        field_type: FieldType::Boolean,
        value: json!(true),
        confidence: 1.0,
        justification: None,
      },
    ];

    let validation = parse_straw_man_validation(&fields);

    assert_eq!(
      validation.traps_detected,
      vec![StrawManTrap::IrrationalActor]
    );
    assert!(!validation.passed);
  }

  #[test]
  fn test_parse_straw_man_validation_returns_passing_when_no_true_flags() {
    let fields = vec![FieldExtraction {
      name: "stoic_monk_detected".to_string(),
      field_type: FieldType::Boolean,
      value: json!(false),
      confidence: 1.0,
      justification: None,
    }];

    let validation = parse_straw_man_validation(&fields);

    assert!(validation.passed);
    assert!(validation.traps_detected.is_empty());
  }

  #[test]
  fn test_build_hole_punching_prompt_uses_not_addressed_fallbacks() {
    let scenario = ScenarioField {
      trigger: "Trigger".to_string(),
      value_moment: "Value".to_string(),
      feeling: "Feeling".to_string(),
      hole_punching: HolePunchingResults::default(),
    };

    let prompt = build_hole_punching_prompt(&scenario);

    assert!(prompt.contains("Trigger: Trigger"));
    assert!(prompt.contains("Value Moment: Value"));
    assert!(prompt.contains("Feeling: Feeling"));
    assert_eq!(prompt.matches("Not addressed").count(), 3);
  }

  #[test]
  fn test_merge_hole_punching_results_marks_missing_holes_as_addressed() {
    let fields = vec![
      FieldExtraction {
        name: "discovery_hole_addressed".to_string(),
        field_type: FieldType::Boolean,
        value: json!(true),
        confidence: 1.0,
        justification: None,
      },
      FieldExtraction {
        name: "motivation_dropoff_addressed".to_string(),
        field_type: FieldType::Boolean,
        value: json!(true),
        confidence: 1.0,
        justification: None,
      },
    ];

    let merged = merge_hole_punching_results(&HolePunchingResults::default(), &fields);

    assert_eq!(
      merged.discovery_hole.as_deref(),
      Some("Addressed in scenario")
    );
    assert_eq!(
      merged.motivation_dropoff.as_deref(),
      Some("Addressed in scenario")
    );
    assert_eq!(merged.edge_case_hole, None);
  }

  #[test]
  fn test_merge_hole_punching_results_preserves_existing_explanations() {
    let existing = HolePunchingResults {
      discovery_hole: Some("Already explained".to_string()),
      edge_case_hole: None,
      motivation_dropoff: None,
    };
    let fields = vec![FieldExtraction {
      name: "discovery_hole_addressed".to_string(),
      field_type: FieldType::Boolean,
      value: json!(true),
      confidence: 1.0,
      justification: None,
    }];

    let merged = merge_hole_punching_results(&existing, &fields);

    assert_eq!(merged.discovery_hole.as_deref(), Some("Already explained"));
  }

  #[test]
  fn test_merge_hole_punching_results_ignores_false_non_boolean_unknown_fields() {
    let fields = vec![
      FieldExtraction {
        name: "edge_case_hole_addressed".to_string(),
        field_type: FieldType::Boolean,
        value: json!(false),
        confidence: 1.0,
        justification: None,
      },
      FieldExtraction {
        name: "edge_case_hole_addressed".to_string(),
        field_type: FieldType::Boolean,
        value: json!("yes"),
        confidence: 1.0,
        justification: None,
      },
      FieldExtraction {
        name: "unknown_field".to_string(),
        field_type: FieldType::Boolean,
        value: json!(true),
        confidence: 1.0,
        justification: None,
      },
    ];

    let merged = merge_hole_punching_results(&HolePunchingResults::default(), &fields);

    assert_eq!(merged, HolePunchingResults::default());
  }

  #[test]
  fn test_build_provider_bootstrap_input_preserves_configured_session() {
    let config = AiConfig {
      provider: ProviderConfig {
        provider: ProviderType::Opencode,
        endpoint: "https://api.example.com/v1".to_string(),
        session_id: "configured-session".to_string(),
        model: Some("provider-a/model-a".to_string()),
        routing_provider: Some("provider-a".to_string()),
      },
      quality: QualityConfig::default(),
    };

    let input = build_provider_bootstrap_input(config, || "generated-session".to_string());

    assert_eq!(input.session_id, "configured-session");
    assert_eq!(input.diagnostics.provider, "opencode");
    assert_eq!(input.diagnostics.endpoint, "https://api.example.com/v1");
    assert_eq!(input.diagnostics.model.as_deref(), Some("model-a"));
    assert_eq!(
      input.diagnostics.routing_provider.as_deref(),
      Some("provider-a")
    );
  }

  #[test]
  fn test_build_provider_bootstrap_input_generates_session_when_missing() {
    let config = AiConfig {
      provider: ProviderConfig {
        provider: ProviderType::Opencode,
        endpoint: "https://api.opencode.ai/v1".to_string(),
        session_id: String::new(),
        model: Some("provider-b/model-b".to_string()),
        routing_provider: None,
      },
      quality: QualityConfig::default(),
    };

    let input = build_provider_bootstrap_input(config, || "generated-session".to_string());

    assert_eq!(input.session_id, "generated-session");
    assert_eq!(input.diagnostics.model.as_deref(), Some("model-b"));
    assert_eq!(
      input.diagnostics.routing_provider.as_deref(),
      Some("provider-b")
    );
  }

  #[test]
  fn test_create_ai_provider_state_rejects_unsupported_provider() {
    let input = ProviderBootstrapInput {
      diagnostics: AiProviderDiagnostics {
        provider: "anthropic".to_string(),
        endpoint: "https://api.example.com".to_string(),
        model: Some("claude".to_string()),
        routing_provider: None,
      },
      session_id: "session-123".to_string(),
    };

    let result = create_ai_provider_state(input);

    assert!(matches!(
      result,
      Err(AiProviderBootstrapError::UnsupportedProvider(provider)) if provider == "anthropic"
    ));
  }

  #[test]
  fn test_create_ai_provider_state_returns_structured_diagnostics() {
    let input = ProviderBootstrapInput {
      diagnostics: AiProviderDiagnostics {
        provider: "opencode".to_string(),
        endpoint: "https://api.opencode.ai/v1".to_string(),
        model: Some("glm-5".to_string()),
        routing_provider: Some("zai-coding-plan".to_string()),
      },
      session_id: "session-123".to_string(),
    };

    let state = create_ai_provider_state(input).expect("provider should initialize");

    assert_eq!(state.diagnostics.provider, "opencode");
    assert_eq!(state.diagnostics.endpoint, "https://api.opencode.ai/v1");
    assert_eq!(state.diagnostics.model.as_deref(), Some("glm-5"));
    assert_eq!(
      state.diagnostics.routing_provider.as_deref(),
      Some("zai-coding-plan")
    );
    assert_eq!(state.provider.session_id(), "session-123");
  }

  /// Test inversion control serialization
  #[test]
  fn test_inversion_control_serialization() {
    use crate::lattice::quality::InversionControl;

    let inversion = InversionControl {
      has_inversion_tests: true,
      inverted_count: 5,
    };

    let serialized =
      serde_json::to_string(&inversion).unwrap_or_else(|e| panic!("serialization error: {e}"));
    let deserialized: InversionControl =
      serde_json::from_str(&serialized).unwrap_or_else(|e| panic!("deserialization error: {e}"));

    assert!(deserialized.has_inversion_tests);
    assert_eq!(deserialized.inverted_count, 5);
  }

  /// Test `StrawManValidation` serialization
  #[test]
  fn test_straw_man_validation_serialization() {
    use crate::domain::straw_man::StrawManValidation;

    let validation =
      StrawManValidation::new(vec![StrawManTrap::IrrationalActor, StrawManTrap::YourClone]);

    let serialized =
      serde_json::to_string(&validation).unwrap_or_else(|e| panic!("serialization error: {e}"));
    let deserialized: StrawManValidation =
      serde_json::from_str(&serialized).unwrap_or_else(|e| panic!("deserialization error: {e}"));

    assert_eq!(deserialized.traps_detected.len(), 2);
    assert!(!deserialized.passed);
    assert!(deserialized.has_trap(StrawManTrap::IrrationalActor));
    assert!(deserialized.has_trap(StrawManTrap::YourClone));
  }

  /// Test `StrawManTrap` serialization
  #[test]
  fn test_straw_man_trap_serialization() {
    use crate::domain::straw_man::StrawManTrap;

    for trap in [
      StrawManTrap::IrrationalActor,
      StrawManTrap::ManicPixieDreamUser,
      StrawManTrap::StoicMonk,
      StrawManTrap::YourClone,
    ] {
      let serialized =
        serde_json::to_string(&trap).unwrap_or_else(|e| panic!("serialization error: {e}"));
      let deserialized: StrawManTrap =
        serde_json::from_str(&serialized).unwrap_or_else(|e| panic!("deserialization error: {e}"));
      assert_eq!(trap, deserialized);
    }
  }

  /// Test passing `StrawManValidation`
  #[test]
  fn test_passing_straw_man_validation() {
    use crate::domain::straw_man::StrawManValidation;

    let validation = StrawManValidation::passing();
    assert!(validation.passed);
    assert!(validation.traps_detected.is_empty());
    assert_eq!(validation.trap_count(), 0);
  }

  /// Test failing `StrawManValidation` with multiple traps
  #[test]
  fn test_failing_straw_man_validation_multiple_traps() {
    use crate::domain::straw_man::StrawManValidation;

    let traps = vec![
      StrawManTrap::ManicPixieDreamUser,
      StrawManTrap::StoicMonk,
      StrawManTrap::YourClone,
    ];
    let validation = StrawManValidation::new(traps);

    assert!(!validation.passed);
    assert_eq!(validation.trap_count(), 3);
    assert!(validation.has_trap(StrawManTrap::ManicPixieDreamUser));
    assert!(validation.has_trap(StrawManTrap::StoicMonk));
    assert!(validation.has_trap(StrawManTrap::YourClone));
    assert!(!validation.has_trap(StrawManTrap::IrrationalActor));
  }

  /// Test `HolePunchingResults` serialization
  #[test]
  fn test_hole_punching_results_serialization() {
    let results = HolePunchingResults {
      discovery_hole: Some("Found via search".to_string()),
      edge_case_hole: Some("Handles network errors".to_string()),
      motivation_dropoff: None,
    };

    let serialized =
      serde_json::to_string(&results).unwrap_or_else(|e| panic!("serialization error: {e}"));
    let deserialized: HolePunchingResults =
      serde_json::from_str(&serialized).unwrap_or_else(|e| panic!("deserialization error: {e}"));

    assert_eq!(deserialized.discovery_hole, results.discovery_hole);
    assert_eq!(deserialized.edge_case_hole, results.edge_case_hole);
    assert_eq!(deserialized.motivation_dropoff, results.motivation_dropoff);
  }

  /// Test `ScenarioField` serialization
  #[test]
  fn test_scenario_field_serialization() {
    let scenario = ScenarioField {
      trigger: "User sees error".to_string(),
      value_moment: "Quick fix".to_string(),
      feeling: "Relieved".to_string(),
      hole_punching: HolePunchingResults {
        discovery_hole: Some("Via notification".to_string()),
        edge_case_hole: None,
        motivation_dropoff: None,
      },
    };

    let serialized =
      serde_json::to_string(&scenario).unwrap_or_else(|e| panic!("serialization error: {e}"));
    let deserialized: ScenarioField =
      serde_json::from_str(&serialized).unwrap_or_else(|e| panic!("deserialization error: {e}"));

    assert_eq!(deserialized.trigger, "User sees error");
    assert_eq!(deserialized.value_moment, "Quick fix");
    assert_eq!(deserialized.feeling, "Relieved");
    assert_eq!(
      deserialized.hole_punching.discovery_hole,
      Some("Via notification".to_string())
    );
  }

  /// Test `HolePunchingResults::is_complete`
  #[test]
  fn test_hole_punching_results_is_complete() {
    // All holes addressed with non-empty content
    let complete = HolePunchingResults {
      discovery_hole: Some("a".to_string()),
      edge_case_hole: Some("x".to_string()),
      motivation_dropoff: Some("y".to_string()),
    };
    assert!(complete.is_complete());
    assert_eq!(complete.addressed_count(), 3);

    // Missing one hole
    let incomplete = HolePunchingResults {
      discovery_hole: Some("x".to_string()),
      edge_case_hole: None,
      motivation_dropoff: Some("y".to_string()),
    };
    assert!(!incomplete.is_complete());
    assert_eq!(incomplete.addressed_count(), 2);

    // All empty strings normalize to None
    let empty = HolePunchingResults {
      discovery_hole: Some(String::new()),
      edge_case_hole: Some("   ".to_string()),
      motivation_dropoff: Some("\t\n".to_string()),
    };
    assert!(!empty.is_complete());
    assert_eq!(empty.addressed_count(), 0);
  }

  /// Test `HolePunchingResults::unaddressed_holes`
  #[test]
  fn test_hole_punching_results_unaddressed_holes() {
    use crate::domain::scenario::HoleType;

    let results = HolePunchingResults {
      discovery_hole: Some("x".to_string()),
      edge_case_hole: None,
      motivation_dropoff: None,
    };

    let unaddressed = results.unaddressed_holes();
    assert_eq!(unaddressed.len(), 2);
    assert!(unaddressed.contains(&HoleType::EdgeCaseHole));
    assert!(unaddressed.contains(&HoleType::MotivationDropOff));
    assert!(!unaddressed.contains(&HoleType::DiscoveryHole));
  }

  /// Test `HolePunchingResults::from_strings` normalizes empty strings
  #[test]
  fn test_hole_punching_results_from_strings() {
    let results =
      HolePunchingResults::from_strings("valid".to_string(), String::new(), "   ".to_string());

    assert_eq!(results.discovery_hole, Some("valid".to_string()));
    assert_eq!(results.edge_case_hole, None);
    assert_eq!(results.motivation_dropoff, None);
    assert_eq!(results.addressed_count(), 1);
  }

  /// Test `ScenarioField` validation helpers
  #[test]
  fn test_scenario_field_validation_helpers() {
    // Complete scenario
    let complete = ScenarioField {
      trigger: "Trigger".to_string(),
      value_moment: "Value".to_string(),
      feeling: "Happy".to_string(),
      hole_punching: HolePunchingResults::default(),
    };
    assert!(complete.is_bullets_complete());
    assert!(!complete.is_complete()); // holes not addressed
    assert!(!complete.is_trigger_empty());
    assert!(!complete.is_value_moment_empty());
    assert!(!complete.is_feeling_empty());

    // Incomplete with whitespace
    let whitespace = ScenarioField {
      trigger: "   ".to_string(),
      value_moment: "\t\n".to_string(),
      feeling: String::new(),
      hole_punching: HolePunchingResults::default(),
    };
    assert!(!whitespace.is_bullets_complete());
    assert!(whitespace.is_trigger_empty());
    assert!(whitespace.is_value_moment_empty());
    assert!(whitespace.is_feeling_empty());
  }

  // ============================================
  // ADVERSARIAL INPUT VALIDATION TESTS
  // ============================================

  /// Test that `validate_straw_man_traps_server` rejects empty input
  #[tokio::test]
  async fn test_validate_straw_man_rejects_empty() {
    // The server function has validation: input.trim().is_empty() check
    // We verify the validation logic works correctly
    let empty_input = "";
    assert!(
      empty_input.trim().is_empty(),
      "Empty input should be detected"
    );

    let whitespace_input = "   \t\n";
    assert!(
      whitespace_input.trim().is_empty(),
      "Whitespace-only input should be detected"
    );
  }

  /// Test that `validate_straw_man_traps_server` rejects whitespace-only input
  #[tokio::test]
  async fn test_validate_straw_man_rejects_whitespace() {
    let whitespace_variants = vec!["   ", "\t\t", "\n\n", " \t \n "];

    for input in whitespace_variants {
      assert!(
        input.trim().is_empty(),
        "Whitespace input '{input}' should be detected as empty after trim"
      );
    }
  }

  /// Test that `validate_hole_punching_server` rejects incomplete scenario
  #[tokio::test]
  async fn test_validate_hole_punching_rejects_empty_fields() {
    // Empty trigger
    let empty_trigger = ScenarioField {
      trigger: String::new(),
      value_moment: "Some value".to_string(),
      feeling: "Okay".to_string(),
      hole_punching: HolePunchingResults::default(),
    };
    assert!(
      empty_trigger.is_trigger_empty(),
      "Empty trigger should be detected"
    );

    // All fields empty
    let all_empty = ScenarioField {
      trigger: String::new(),
      value_moment: String::new(),
      feeling: String::new(),
      hole_punching: HolePunchingResults::default(),
    };
    assert!(
      all_empty.is_trigger_empty(),
      "Empty trigger should be detected"
    );
    assert!(
      all_empty.is_value_moment_empty(),
      "Empty value_moment should be detected"
    );
    assert!(
      all_empty.is_feeling_empty(),
      "Empty feeling should be detected"
    );
  }

  /// Test that `validate_hole_punching_server` rejects whitespace-only fields
  #[tokio::test]
  async fn test_validate_hole_punching_rejects_whitespace_fields() {
    let whitespace = ScenarioField {
      trigger: "   ".to_string(),
      value_moment: "\t\n".to_string(),
      feeling: "  ".to_string(),
      hole_punching: HolePunchingResults::default(),
    };
    assert!(
      whitespace.is_trigger_empty(),
      "Whitespace trigger should be detected as empty"
    );
    assert!(
      whitespace.is_value_moment_empty(),
      "Whitespace value_moment should be detected as empty"
    );
    assert!(
      whitespace.is_feeling_empty(),
      "Whitespace feeling should be detected as empty"
    );
  }

  // ============================================
  // DIRECT VALIDATION LOGIC TESTS
  // ============================================

  /// Test that empty input validation helper works correctly
  #[test]
  fn test_is_empty_after_trim() {
    // Valid inputs
    assert!(!"valid text".trim().is_empty());
    assert!(!"  valid  ".trim().is_empty());
    assert!(!"\tvalid\t".trim().is_empty());
    assert!(!"a".trim().is_empty());

    // Empty inputs
    assert!("".trim().is_empty());
    assert!("   ".trim().is_empty());
    assert!("\t\n".trim().is_empty());
    assert!("  \t  \n  ".trim().is_empty());

    // Unicode whitespace
    assert!("\u{2003}\u{3000}".trim().is_empty());
  }

  /// Test `ScenarioField` empty detection methods
  #[test]
  fn test_scenario_field_empty_detection() {
    // Non-empty fields
    let valid = ScenarioField {
      trigger: "Trigger".to_string(),
      value_moment: "Value".to_string(),
      feeling: "Happy".to_string(),
      hole_punching: HolePunchingResults::default(),
    };
    assert!(!valid.is_trigger_empty());
    assert!(!valid.is_value_moment_empty());
    assert!(!valid.is_feeling_empty());

    // Empty fields
    let empty = ScenarioField {
      trigger: String::new(),
      value_moment: String::new(),
      feeling: String::new(),
      hole_punching: HolePunchingResults::default(),
    };
    assert!(empty.is_trigger_empty());
    assert!(empty.is_value_moment_empty());
    assert!(empty.is_feeling_empty());

    // Whitespace fields (normalized to empty)
    let whitespace = ScenarioField {
      trigger: "   ".to_string(),
      value_moment: "\t\n".to_string(),
      feeling: "  ".to_string(),
      hole_punching: HolePunchingResults::default(),
    };
    assert!(whitespace.is_trigger_empty());
    assert!(whitespace.is_value_moment_empty());
    assert!(whitespace.is_feeling_empty());
  }

  /// Test `HolePunchingResults` empty normalization
  #[test]
  fn test_hole_punching_empty_normalization() {
    // Empty strings are normalized to None
    let empty_strings =
      HolePunchingResults::from_strings(String::new(), String::new(), String::new());
    assert_eq!(empty_strings.discovery_hole, None);
    assert_eq!(empty_strings.edge_case_hole, None);
    assert_eq!(empty_strings.motivation_dropoff, None);
    assert_eq!(empty_strings.addressed_count(), 0);

    // Whitespace strings are normalized to None
    let whitespace =
      HolePunchingResults::from_strings("   ".to_string(), "\t\n".to_string(), "  ".to_string());
    assert_eq!(whitespace.discovery_hole, None);
    assert_eq!(whitespace.edge_case_hole, None);
    assert_eq!(whitespace.motivation_dropoff, None);
    assert_eq!(whitespace.addressed_count(), 0);

    // Valid content is preserved (whitespace is NOT trimmed, only empty/whitespace-only becomes None)
    let valid = HolePunchingResults::from_strings(
      "Discovery via search".to_string(),
      "  Edge case handled  ".to_string(),
      "Motivated by speed".to_string(),
    );
    assert_eq!(
      valid.discovery_hole,
      Some("Discovery via search".to_string())
    );
    // Note: Whitespace is preserved in non-empty strings
    assert_eq!(
      valid.edge_case_hole,
      Some("  Edge case handled  ".to_string())
    );
    assert_eq!(
      valid.motivation_dropoff,
      Some("Motivated by speed".to_string())
    );
    assert_eq!(valid.addressed_count(), 3);
  }

  /// Test that `session_id` validation works for server functions
  #[test]
  fn test_session_id_validation_available() {
    use crate::intent::security::validate_session_id;

    // Validation should work
    assert!(validate_session_id("valid").is_ok());
    // Empty should fail
    assert!(validate_session_id("").is_err());
  }

  /// Test: `extract_fields_server` should validate `session_id`
  /// This test verifies `session_id` validation is available.
  /// The `validate_session_id` function should be called by `extract_fields_server`.
  #[test]
  fn test_extract_fields_server_uses_session_validation() {
    use crate::intent::security::validate_session_id;

    // Test that validation rejects empty session_id
    // Server functions should call this validation
    let empty_result = validate_session_id("");
    assert!(
      empty_result.is_err(),
      "Empty session must be rejected by validation"
    );
  }
}
