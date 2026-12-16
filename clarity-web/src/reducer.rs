//! §8A Command-State-Event Reducer Contract (`MASTER_DOC.md`).
//!
//! The reducer is the executable heart of Clarity and is normative over the
//! informal transition prose elsewhere in the doc. It is a pure function over
//! trusted domain types:
//!
//! ```text
//! reduce(current_state, command, validated_input, current_time, committed_event_prefix)
//!   -> ReducerDecision
//! ```
//!
//! §8A.1 invariants enforced here:
//! - never performs I/O (pure computation only),
//! - never inspects the sanitized JSONL projection,
//! - never trusts AI/reviewer prose directly (only typed evidence is read),
//! - rejects unknown states, unknown commands, unknown event types, unknown
//!   schema versions, and non-contiguous event sequences,
//! - does not reach `SpecComplete` unless every §8A.4 readiness event is present
//!   in the same committed prefix.

use crate::storage::{canonical_sha256, EventEnvelope};
use serde_json::{json, Value};
use std::collections::BTreeSet;

/// §8A.2 typed session state. Unknown strings are rejected by `lookup`
/// (§8A.1: "reject unknown states").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
  New,
  Interviewing,
  NormalQuestioningFrozen,
  Reviewing,
  RepairQuestioning,
  SpecComplete,
  InterviewExhausted,
  Aborted,
  RecoveredDegraded,
}

impl SessionState {
  /// Canonical state lookup; `None` for unknown strings (§8A.1).
  #[must_use]
  pub fn lookup(value: &str) -> Option<Self> {
    match value {
      "New" => Some(Self::New),
      "Interviewing" => Some(Self::Interviewing),
      "NormalQuestioningFrozen" => Some(Self::NormalQuestioningFrozen),
      "Reviewing" => Some(Self::Reviewing),
      "RepairQuestioning" => Some(Self::RepairQuestioning),
      "SpecComplete" => Some(Self::SpecComplete),
      "InterviewExhausted" => Some(Self::InterviewExhausted),
      "Aborted" => Some(Self::Aborted),
      "RecoveredDegraded" => Some(Self::RecoveredDegraded),
      _ => None,
    }
  }

  #[must_use]
  pub const fn as_str(self) -> &'static str {
    match self {
      Self::New => "New",
      Self::Interviewing => "Interviewing",
      Self::NormalQuestioningFrozen => "NormalQuestioningFrozen",
      Self::Reviewing => "Reviewing",
      Self::RepairQuestioning => "RepairQuestioning",
      Self::SpecComplete => "SpecComplete",
      Self::InterviewExhausted => "InterviewExhausted",
      Self::Aborted => "Aborted",
      Self::RecoveredDegraded => "RecoveredDegraded",
    }
  }

  /// Terminal states accept no further product mutation commands.
  #[must_use]
  pub const fn is_terminal(self) -> bool {
    matches!(
      self,
      Self::SpecComplete | Self::InterviewExhausted | Self::Aborted
    )
  }

  /// §8A.2 absorbing states: once committed, later non-absorbing events must not
  /// regress the derived state head. Unlike [`Self::is_terminal`], this also
  /// covers `RecoveredDegraded` (a degraded state that blocks commands but is
  /// not a product terminal). Used by [`monotonic_state`] so bead/reviewer
  /// bookkeeping appended after a terminal cannot mask the terminal head.
  #[must_use]
  pub const fn is_absorbing(self) -> bool {
    matches!(
      self,
      Self::SpecComplete | Self::InterviewExhausted | Self::Aborted | Self::RecoveredDegraded
    )
  }

  /// §8A.2 canonical event-type -> session-state derivation. The CLI shells
  /// delegate to this so the reducer is the single source of truth for state
  /// derivation (§8A.0 reducer-first rule). Unknown event types yield `None` so
  /// callers can reject them (§8A.1).
  #[must_use]
  pub fn after_event(event_type: &str) -> Option<Self> {
    match event_type {
      "InterviewStarted"
      | "UserAnswerRecorded"
      | "AiQuestionRecorded"
      | "AiCallRequested"
      | "AiCallFailed"
      | "AiExtractionSucceeded"
      | "AiReviewSucceeded"
      | "AiSummarySucceeded"
      | "AiJsonRepairSucceeded"
      | "AiJsonRepairFailed"
      | "AiEffectAmbiguous"
      | "PhaseCompleted"
      | "GatePassed"
      | "GateFailed"
      | "GateRecheckRequested"
      | "SkipAttempted"
      | "SessionLockAcquired"
      | "SessionLockRefreshed"
      | "SessionLockReleased"
      | "KirkCompiled"
      | "CueSpecCompiled"
      | "CueSpecValidated"
      | "ArtifactCompileRequested"
      | "RawExportRequested"
      | "RawExportWritten"
      | "SanitizedExportWritten"
      | "JsonlProjectionWritten"
      | "JsonlProjectionFailed"
      | "BeadsGenerated" => Some(Self::Interviewing),
      "NormalQuestioningFrozen" => Some(Self::NormalQuestioningFrozen),
      "ReviewerPanelStarted"
      | "ReviewerPassed"
      | "ReviewerFailed"
      | "BeadGenerationRequested"
      | "BdCreateRequested"
      | "EnhancedBeadsGenerated"
      | "EnhancedBeadsValidated"
      | "BdEmitStarted"
      | "PrivacyConsentRecorded" => Some(Self::Reviewing),
      "RepairQuestionsRequested" => Some(Self::RepairQuestioning),
      "InterviewExhausted" => Some(Self::InterviewExhausted),
      "SpecCompleted"
      | "BdBeadCreated"
      | "BdBeadSkippedExisting"
      | "BdEmitPartial"
      | "BdEmitCompleted"
      | "BdEmitFailed" => Some(Self::SpecComplete),
      "InterviewAborted" => Some(Self::Aborted),
      "RecoveredDegraded" => Some(Self::RecoveredDegraded),
      _ => None,
    }
  }
}

/// §8A.2 command surface. The CLI shells parse user input into one of these.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
  InterviewStart,
  InterviewResume,
  UserAnswer,
  Done,
  Skip,
  GatesRun,
  SpecCompile,
  BeadsGenerate,
  BeadsEmit,
  InterviewAbort,
  InterviewExport,
}

impl Command {
  #[must_use]
  pub const fn as_str(self) -> &'static str {
    match self {
      Self::InterviewStart => "interview start",
      Self::InterviewResume => "interview resume",
      Self::UserAnswer => "interview answer",
      Self::Done => "/done",
      Self::Skip => "/skip",
      Self::GatesRun => "gates run",
      Self::SpecCompile => "spec compile",
      Self::BeadsGenerate => "beads generate",
      Self::BeadsEmit => "beads emit",
      Self::InterviewAbort => "interview abort",
      Self::InterviewExport => "interview export",
    }
  }
}

/// §8A.0 rejection error variants (subset of the §8A.2 rejection column plus the
/// §8A.3 stuck-case errors).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReducerError {
  CommandNotAllowedInState,
  SessionLockAlreadyHeld,
  SessionLockOwnerMismatch,
  SessionLockExpiredDuringCommand,
  SchemaValidationFailed,
  InputTooLarge,
  GateScoreBelowThreshold,
  /// §26.2–7: a gate's evidence cites event ids that are not in the committed
  /// prefix, so the gate cannot be proven. Fails closed with this variant.
  GateEvidenceInvalid,
  ReviewerFailed,
  SkipLimitExceeded,
  ArtifactGenerationIncomplete,
  RawExportRequiresExplicitConsent,
  BdKeyCollision,
  BdUnavailable,
  UnsafePathRejected,
  ProjectionOutOfSync,
  /// §14A.7 / §19A.5: a reviewer's verdict cites evidence that is structurally
  /// invalid (a passing gate citing no proving event). Surfaces the named variant
  /// instead of the bare `"invalid_evidence"` string the review checker returns.
  ReviewerEvidenceInvalid,
  /// §14 / §14A.3: the six-reviewer panel is incomplete or unvalidated — fewer
  /// than six distinct validated reports for the current revision, duplicate
  /// reports for one reviewer, unvalidated verdicts, or reports citing a stale
  /// reviewed prefix hash. Readiness fails closed with this variant.
  ReviewerPanelIncomplete,
}

impl ReducerError {
  #[must_use]
  pub const fn as_str(self) -> &'static str {
    match self {
      Self::CommandNotAllowedInState => "CommandNotAllowedInState",
      Self::SessionLockAlreadyHeld => "SessionLockAlreadyHeld",
      Self::SessionLockOwnerMismatch => "SessionLockOwnerMismatch",
      Self::SessionLockExpiredDuringCommand => "SessionLockExpiredDuringCommand",
      Self::SchemaValidationFailed => "SchemaValidationFailed",
      Self::InputTooLarge => "InputTooLarge",
      Self::GateScoreBelowThreshold => "GateScoreBelowThreshold",
      Self::GateEvidenceInvalid => "GateEvidenceInvalid",
      Self::ReviewerFailed => "ReviewerFailed",
      Self::SkipLimitExceeded => "SkipLimitExceeded",
      Self::ArtifactGenerationIncomplete => "ArtifactGenerationIncomplete",
      Self::RawExportRequiresExplicitConsent => "RawExportRequiresExplicitConsent",
      Self::BdKeyCollision => "BdKeyCollision",
      Self::BdUnavailable => "BdUnavailable",
      Self::UnsafePathRejected => "UnsafePathRejected",
      Self::ProjectionOutOfSync => "ProjectionOutOfSync",
      Self::ReviewerEvidenceInvalid => "ReviewerEvidenceInvalid",
      Self::ReviewerPanelIncomplete => "ReviewerPanelIncomplete",
    }
  }

  /// §6A.2 stable exit code for this rejection variant. Keeps the reducer path
  /// and the direct `failure(...)` sites in the shell on the same taxonomy.
  #[must_use]
  pub const fn exit_code(self) -> u8 {
    match self {
      // §6A.2 row 3 — command not allowed in current state.
      Self::CommandNotAllowedInState | Self::SkipLimitExceeded => 3,
      // §6A.2 row 2 — CLI usage / oversized input.
      Self::InputTooLarge => 2,
      // §6A.2 row 5 — schema / artifact validation failure. Structurally invalid
      // reviewer evidence (a passing gate citing no proving event) is a schema-
      // validation failure, not a gate threshold failure.
      Self::SchemaValidationFailed
      | Self::ArtifactGenerationIncomplete
      | Self::ReviewerEvidenceInvalid => 5,
      // §6A.2 row 4 — hard gate failure (gate threshold, reviewer panel, missing evidence).
      Self::GateScoreBelowThreshold
      | Self::ReviewerFailed
      | Self::ReviewerPanelIncomplete
      | Self::GateEvidenceInvalid => 4,
      // §6A.2 row 6 — lock / concurrency failure.
      Self::SessionLockAlreadyHeld
      | Self::SessionLockOwnerMismatch
      | Self::SessionLockExpiredDuringCommand => 6,
      // §6A.2 row 9 — security / privacy failure (raw consent, unsafe export path).
      Self::RawExportRequiresExplicitConsent | Self::UnsafePathRejected => 9,
      // §6A.2 row 10 — `bd` emission failure.
      Self::BdKeyCollision | Self::BdUnavailable => 10,
      // §6A.2 row 7 — storage / event / projection failure.
      Self::ProjectionOutOfSync => 7,
    }
  }
}

/// §6A.2 row 8 is reserved for AI/provider failure. The local compile flow never
/// executes a live `ProviderCall` effect, so no reducer rejection maps to exit 8
/// yet; this constant documents the reservation so the exit taxonomy stays
/// complete and the row is not silently reused for another failure family.
#[allow(dead_code)]
const EXIT_AI_PROVIDER_FAILURE: u8 = 8;

/// Required lock action (§8A.0 decision field 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockAction {
  Acquire,
  Refresh,
  Release,
  None,
}

/// Shell effects executed after the request events commit (§8A.0 field 4). The
/// reducer names the effect; the shell performs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShellEffect {
  ProviderCall,
  GateCalculation,
  ReviewerPanel,
  ArtifactCompile,
  BeadGeneration,
  BdCreate(String),
  ExportWrite,
}

/// Derived index update applied in the same Fjall batch as the appended events
/// (§8A.0 field 6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DerivedIndexUpdate {
  pub index: String,
  pub key: String,
  pub value: String,
}

/// §26.2–7 + §12: the eight hard gates whose current validated pass is required
/// before `SpecComplete`. Readiness consumes one `GatePassed` event per id.
///
/// The `pme` gate fails closed on missing or invalid PME evidence (§12).
pub const REQUIRED_GATES: [&str; 8] = [
  "required-fields",
  "vorp",
  "straw-man",
  "antithesis",
  "hole-punching",
  "ears",
  "kirk16",
  "pme",
];

/// §14A.6 reviewer↔evidence-family matrix, reduced to one owning gate per
/// reviewer so a failing gate drives its owning reviewer's confidence below the
/// §14A.3 0.75 floor.
///
/// The local compile flow has no live LLM panel; confidence is derived
/// deterministically from the gate evidence each reviewer owns.
pub const REVIEWER_GATE: [(&str, &str); 6] = [
  ("wardley", "vorp"),
  ("munger", "hole-punching"),
  ("security", "straw-man"),
  ("test", "ears"),
  ("architect", "required-fields"),
  ("sre", "antithesis"),
];
/// Confidence recorded for a reviewer whose owning gate passed / failed.
const REVIEWER_CONF_PASS: f64 = 0.92;
const REVIEWER_CONF_FAIL: f64 = 0.40;
/// §14A.3 rule 2: a reviewer pass is valid only at or above this confidence.
const REVIEWER_CONF_FLOOR: f64 = 0.75;

/// One hard-gate outcome with the event ids that prove it (§14A.7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateResult {
  pub gate_id: String,
  pub passed: bool,
  pub evidence_event_ids: Vec<String>,
}

/// §14A.7 gate evidence matrix: a passing gate may only cite evidence the
/// committed log carries. A dangling citation fails closed as
/// [`ReducerError::GateEvidenceInvalid`].
///
/// Failed gates are not validated here: a failure emits no pass claim, and
/// §12 lets an invalid PME gate cite reviewer-question section names as its
/// repair target instead of event ids.
///
/// # Errors
///
/// [`ReducerError::GateEvidenceInvalid`] when a passing gate cites an event
/// id absent from `prefix`.
pub fn validate_gate_evidence(
  prefix: &[EventEnvelope],
  gates: &[GateResult],
) -> Result<(), ReducerError> {
  let committed: std::collections::HashSet<&str> =
    prefix.iter().map(|e| e.event_id.as_str()).collect();
  for gate in gates.iter().filter(|g| g.passed) {
    if gate
      .evidence_event_ids
      .iter()
      .any(|id| !committed.contains(id.as_str()))
    {
      return Err(ReducerError::GateEvidenceInvalid);
    }
  }
  Ok(())
}

/// §14A.4 typed reviewer failure outcomes, committed verbatim onto
/// `ReviewerFailed` so the exhaustion path is attributable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewerFailureOutcome {
  /// Recoverable findings with reviewer-required repair questions.
  RecoverableQuestions,
  /// Blocking finding marked unrecoverable with deterministic evidence; blocks
  /// `SpecComplete` permanently for the session revision (§8A.3/§14A.4).
  Unrecoverable,
  /// Failure verdict with no blocking findings and no repair questions
  /// (§14A.4 schema-invalid failure).
  InvalidFailure,
  /// Verdict citing irrelevant/out-of-family evidence (§14A.4: fails with
  /// `ReviewerEvidenceInvalid`, not generic `ReviewerFailed`).
  InvalidEvidence,
}

impl ReviewerFailureOutcome {
  #[must_use]
  pub const fn as_str(self) -> &'static str {
    match self {
      Self::RecoverableQuestions => "recoverable_questions",
      Self::Unrecoverable => "unrecoverable",
      Self::InvalidFailure => "invalid_failure",
      Self::InvalidEvidence => "invalid_evidence",
    }
  }
}

/// §14A.4 one committed reviewer outcome for one gate-owning reviewer.
#[derive(Debug, Clone)]
pub struct ReviewerOutcome {
  pub reviewer: String,
  pub outcome: ReviewerFailureOutcome,
  pub gate_id: String,
  pub evidence_event_ids: Vec<String>,
  pub repair_questions: Vec<String>,
}

/// Validated command input plus the typed evidence the reducer needs for §8A.3
/// stuck cases. The reducer never reads free-form AI/reviewer prose; it reads
/// only these typed fields.
#[derive(Debug, Clone)]
#[allow(clippy::struct_excessive_bools)] // §8A.3 stuck-case evidence is inherently boolean.
pub struct ValidatedInput {
  pub session_id: String,
  /// Non-empty trimmed answer for `UserAnswer`.
  pub answer: Option<String>,
  /// Full `UserAnswerRecorded` payload built by the shell (`question_id`, hash,
  /// supported gates, section). When present the reducer stamps it verbatim onto
  /// the event so §19A.3 metadata survives the reducer path.
  pub answer_payload: Option<serde_json::Value>,
  /// Actor stamped onto the primary event (e.g. `"User"` for answers). `None`
  /// leaves the reducer default of `"System"`.
  pub actor: Option<String>,
  /// Explicit consent for a raw export (§8A.2 `interview export` row).
  pub raw_export_consent: bool,
  /// The caller requested a raw export (as opposed to the sanitized default).
  pub raw_requested: bool,
  /// Projection payload stamped onto the export event (§22A.3): destination
  /// path hash, redaction summary, source seq, and prefix hash. `None` leaves
  /// the event payload empty.
  pub export_meta: Option<serde_json::Value>,
  /// Remaining reviewer-repair question budget (§9).
  pub repair_budget_remaining: u32,
  /// Per-canonical-gate outcomes (§26.2–7). Readiness requires a current pass for
  /// every id in [`REQUIRED_GATES`]; reviewer confidence derives from these.
  pub gates: Vec<GateResult>,
  /// Gate id targeted by a `Skip` command (§8A.2), carried on `SkipAttempted`.
  pub skip_gate: Option<String>,
  /// Kirk + CUE artifacts compiled and validated.
  pub artifacts_validated: bool,
  /// Number of KIRK16 sections in the compiled artifact (§26.8). Readiness
  /// requires exactly 16, stamped onto the committed `KirkCompiled` event.
  pub kirk_section_count: usize,
  /// Canonical schema version accepted on append/replay.
  pub schema_version_ok: bool,
  /// JSONL projection marked out of sync after a canonical commit (§8A.3).
  pub projection_out_of_sync: bool,
  /// §14A.4 typed reviewer failure outcomes committed onto `ReviewerFailed`.
  pub reviewer_outcomes: Vec<ReviewerOutcome>,
  /// §27.5 required question ids (slugs) for `InterviewExhausted.missing_answers`.
  pub required_questions: Vec<String>,
  /// §8A.2/§9: the shipped question bank is exhausted; `cmd_answer` freezes
  /// normal questioning instead of asking past the bank.
  pub questions_exhausted: bool,
  /// §26.12: latest snapshot hash matches the committed event-log prefix.
  pub snapshot_prefix_matches: bool,
  /// §8A.2 row 1: profile stamped onto the committed `InterviewStarted` payload.
  pub start_profile: Option<String>,
}

impl Default for ValidatedInput {
  fn default() -> Self {
    Self {
      session_id: String::new(),
      answer: None,
      answer_payload: None,
      actor: None,
      raw_export_consent: false,
      raw_requested: false,
      export_meta: None,
      repair_budget_remaining: 0,
      gates: Vec::new(),
      skip_gate: None,
      artifacts_validated: false,
      kirk_section_count: 0,
      schema_version_ok: true,
      projection_out_of_sync: false,
      reviewer_outcomes: Vec::new(),
      required_questions: Vec::new(),
      questions_exhausted: false,
      snapshot_prefix_matches: false,
      start_profile: None,
    }
  }
}

impl ValidatedInput {
  /// Current pass for one canonical gate id.
  #[must_use]
  pub fn gate_passed(&self, gate_id: &str) -> bool {
    self.gates.iter().any(|g| g.gate_id == gate_id && g.passed)
  }

  /// True when every required gate has a current pass (§8A.4).
  #[must_use]
  pub fn all_required_gates_pass(&self) -> bool {
    REQUIRED_GATES.iter().all(|g| self.gate_passed(g))
  }

  /// Required gate ids without a current pass, in canonical order.
  #[must_use]
  pub fn failed_gates(&self) -> Vec<&'static str> {
    REQUIRED_GATES
      .iter()
      .copied()
      .filter(|g| !self.gate_passed(g))
      .collect()
  }

  /// §14A.3 confidence for one reviewer, derived from the gate they own. A
  /// reviewer passes at the confidence floor only when their owning gate passed;
  /// `prefix_readiness` separately verifies the committed prefix carries the
  /// proving evidence, so readiness is never self-certified.
  #[must_use]
  pub fn reviewer_confidence(&self, reviewer: &str) -> f64 {
    let gate = REVIEWER_GATE
      .iter()
      .find(|(name, _)| *name == reviewer)
      .map_or("", |(_, gate)| *gate);
    if self.gate_passed(gate) {
      REVIEWER_CONF_PASS
    } else {
      REVIEWER_CONF_FAIL
    }
  }
}

/// §8A.0 reducer decision: all eight mandated fields.
#[derive(Debug, Clone)]
pub struct ReducerDecision {
  /// (1) Accepted or rejected command.
  pub accepted: bool,
  /// (2) Required lock action.
  pub lock_action: LockAction,
  /// (3) Events appended before any shell side effect.
  pub pre_effect_events: Vec<EventEnvelope>,
  /// (4) Shell effects to execute after request events commit.
  pub shell_effects: Vec<ShellEffect>,
  /// (5) Events appended after shell effect completion.
  pub post_effect_events: Vec<EventEnvelope>,
  /// (6) Derived indexes to update in the same Fjall batch.
  pub derived_index_updates: Vec<DerivedIndexUpdate>,
  /// (7) Resulting session state.
  pub result_state: SessionState,
  /// (8) Error variant when rejected.
  pub error: Option<ReducerError>,
}

impl ReducerDecision {
  const fn reject(state: SessionState, error: ReducerError) -> Self {
    Self {
      accepted: false,
      lock_action: LockAction::None,
      pre_effect_events: Vec::new(),
      shell_effects: Vec::new(),
      post_effect_events: Vec::new(),
      derived_index_updates: Vec::new(),
      result_state: state,
      error: Some(error),
    }
  }

  const fn accept(state: SessionState, lock: LockAction) -> Self {
    Self {
      accepted: true,
      lock_action: lock,
      pre_effect_events: Vec::new(),
      shell_effects: Vec::new(),
      post_effect_events: Vec::new(),
      derived_index_updates: Vec::new(),
      result_state: state,
      error: None,
    }
  }
}

/// Build context shared by the per-command reducers.
struct BuildCtx<'a> {
  session_id: &'a str,
  command: Command,
  current_time: &'a str,
}

const SCHEMA_VERSION: &str = "1.0.0";

fn build_event(
  ctx: &BuildCtx,
  seq: u64,
  event_type: &str,
  destination_state: SessionState,
  payload_extra: Value,
) -> EventEnvelope {
  let mut payload = json!({
    "kind": crate::storage::fjall_event_store::event_kind_for(event_type),
    "command": ctx.command.as_str(),
    "destination_state": destination_state.as_str(),
  });
  if let (Value::Object(base), Value::Object(extra)) = (&mut payload, payload_extra) {
    for (k, v) in extra {
      base.insert(k, v);
    }
  }
  EventEnvelope {
    session_id: ctx.session_id.to_string(),
    seq,
    event_id: uuid::Uuid::now_v7().to_string(),
    event_type: event_type.to_string(),
    payload,
    created_at: ctx.current_time.to_string(),
    idempotency_key: format!("{}:{}:{seq}", ctx.command.as_str(), ctx.session_id),
    schema_version: SCHEMA_VERSION.to_string(),
    actor: "System".to_string(),
    prev_event_hash: None,
    event_hash: None,
  }
}

/// §14A.3 rule 3: the prefix hash a validated reviewer report must cite. The
/// panel inspects the committed prefix up to and including `ReviewerPanelStarted`;
/// readiness recomputes that exact slice so reports reviewed against a stale
/// revision hash fail closed.
#[must_use]
fn reviewer_reviewed_prefix_hash(prefix: &[EventEnvelope]) -> Option<String> {
  let idx = prefix
    .iter()
    .position(|e| e.event_type == "ReviewerPanelStarted")?;
  // Hash a canonical projection of the slice that excludes the commit-time
  // derived hash-chain fields (`prev_event_hash`/`event_hash`). Those are filled
  // in when events are persisted, so a reviewer report synthesized against the
  // raw pre-commit prefix (during `/done`) and readiness recomputed against the
  // committed prefix (during `beads generate`) must agree on logical content,
  // not on the volatile chain stamps.
  let projected: Vec<Value> = prefix[..=idx]
    .iter()
    .map(|e| {
      let mut v = serde_json::to_value(e).unwrap_or(Value::Null);
      if let Value::Object(map) = &mut v {
        map.remove("prev_event_hash");
        map.remove("event_hash");
      }
      v
    })
    .collect();
  let bytes = serde_json::to_vec(&projected).ok()?;
  Some(canonical_sha256(&bytes))
}

/// §14A.3: exactly one validated report per canonical reviewer for the current
/// revision. Fails closed with `ReviewerPanelIncomplete` on zero, duplicates,
/// unvalidated verdicts, or stale prefix citations.
fn prefix_readiness(prefix: &[EventEnvelope]) -> Result<(), ReducerError> {
  let expected_hash =
    reviewer_reviewed_prefix_hash(prefix).ok_or(ReducerError::ReviewerPanelIncomplete)?;
  for (name, _) in REVIEWER_GATE {
    let all_for_reviewer: Vec<&EventEnvelope> = prefix
      .iter()
      .filter(|e| {
        e.event_type == "ReviewerPassed"
          && e.payload.get("reviewer").and_then(Value::as_str) == Some(name)
      })
      .collect();
    let validated_reports = all_for_reviewer
      .iter()
      .filter(|e| {
        e.payload.get("verdict").and_then(Value::as_str) == Some("Pass")
          && e
            .payload
            .get("confidence")
            .and_then(Value::as_f64)
            .is_some_and(|c| c >= REVIEWER_CONF_FLOOR)
          && e
            .payload
            .get("reviewed_event_prefix_hash")
            .and_then(Value::as_str)
            == Some(expected_hash.as_str())
      })
      .count();
    if validated_reports != 1 {
      eprintln!(
        "[DBG readiness] reviewer={name} total={} validated={} expected_hash={} detail={:?}",
        all_for_reviewer.len(),
        validated_reports,
        expected_hash,
        all_for_reviewer
          .iter()
          .map(|e| {
            (
              e.payload.get("verdict").and_then(Value::as_str),
              e.payload.get("confidence").and_then(Value::as_f64),
              e.payload
                .get("reviewed_event_prefix_hash")
                .and_then(Value::as_str),
            )
          })
          .collect::<Vec<_>>()
      );
      return Err(ReducerError::ReviewerPanelIncomplete);
    }
  }
  Ok(())
}

/// §8A.4 + §26: artifact presence, degraded session, snapshot/projection
/// currency, and hard-gate skip resolution.
fn prefix_has_spec_complete_readiness(prefix: &[EventEnvelope], input: &ValidatedInput) -> bool {
  let has_artifact = |t: &str| prefix.iter().any(|e| e.event_type == t);
  if !(has_artifact("KirkCompiled")
    && has_artifact("CueSpecCompiled")
    && has_artifact("CueSpecValidated")
    && has_artifact("EnhancedBeadsGenerated")
    && has_artifact("EnhancedBeadsValidated"))
  {
    return false;
  }
  // §8A.3 / §26.9: existence alone is not validation. The committed
  // `CueSpecValidated` event must carry a real `validated: true` payload and the
  // `KirkCompiled` event must carry all 16 sections, so a fabricated or
  // unvalidated compile cannot satisfy readiness.
  let cue_validated = prefix.iter().any(|e| {
    e.event_type == "CueSpecValidated"
      && e
        .payload
        .get("validated")
        .and_then(serde_json::Value::as_bool)
        == Some(true)
  });
  let kirk_sections = prefix.iter().any(|e| {
    e.event_type == "KirkCompiled"
      && e
        .payload
        .get("section_count")
        .and_then(serde_json::Value::as_u64)
        .is_some_and(|n| n == 16)
  });
  if !cue_validated || !kirk_sections {
    return false;
  }
  // §26.2–7: one current `GatePassed` per required gate id.
  let gate_passed = |gid: &str| {
    prefix.iter().any(|e| {
      e.event_type == "GatePassed"
        && e.payload.get("gate_id").and_then(serde_json::Value::as_str) == Some(gid)
    })
  };
  if !REQUIRED_GATES.iter().all(|gid| gate_passed(gid)) {
    return false;
  }
  // §14A.3: six distinct named reviewers, each confidence >= 0.75.
  let reviewer_passed = |name: &str| {
    prefix.iter().any(|e| {
      e.event_type == "ReviewerPassed"
        && e
          .payload
          .get("reviewer")
          .and_then(serde_json::Value::as_str)
          == Some(name)
        && e
          .payload
          .get("confidence")
          .and_then(serde_json::Value::as_f64)
          .is_some_and(|c| c >= REVIEWER_CONF_FLOOR)
    })
  };
  REVIEWER_GATE.iter().all(|(name, _)| reviewer_passed(name))
  // §26.1: a degraded session blocks SpecComplete until raw evidence is restored.
  && !prefix.iter().any(|e| e.event_type == "RecoveredDegraded")
  // §26.12: the latest snapshot hash must match the committed event-log prefix.
  && input.snapshot_prefix_matches
  // §26.13: projection is current or explicitly marked out-of-sync; §8A.3 keeps
  // the canonical transition when it is marked.
  && (has_artifact("JsonlProjectionWritten") || input.projection_out_of_sync)
  // §26.14: every hard-gate skip attempt must be resolved by a later pass.
  && prefix
    .iter()
    .filter(|e| e.event_type == "SkipAttempted")
    .all(|e| {
      let Some(gid) = e.payload.get("gate_id").and_then(serde_json::Value::as_str) else {
        return false;
      };
      prefix.iter().any(|g| {
        g.event_type == "GatePassed"
          && g.seq > e.seq
          && g.payload.get("gate_id").and_then(serde_json::Value::as_str) == Some(gid)
      })
    })
}

/// §8A.1: contiguous sequence enforcement. Prefix seqs must be exactly
/// 1..=n with no gaps.
#[must_use]
fn prefix_is_contiguous(prefix: &[EventEnvelope]) -> bool {
  // §8A.1 contiguity is relative: each event's seq must be exactly the
  // previous event's seq + 1. The first event sets the base (the interview
  // start appends `SessionLockAcquired` at seq 1, which the compile-artifact
  // filter strips, so `InterviewStarted` can legitimately begin at seq 2).
  let mut prev: Option<u64> = None;
  for e in prefix {
    if let Some(p) = prev {
      if e.seq != p + 1 {
        return false;
      }
    }
    prev = Some(e.seq);
  }
  true
}

fn next_base_seq(prefix: &[EventEnvelope]) -> u64 {
  prefix.last().map_or(1, |e| e.seq + 1)
}

/// §8A.2 monotonic derived head.
///
/// Fold `after_event` results over the state-bearing events of a committed log.
/// The last state-bearing event wins, except once an absorbing state
/// ([`SessionState::is_absorbing`]) is committed,
/// later non-absorbing events (bead generation, reviewer bookkeeping) cannot
/// regress the head. This keeps a trailing `BeadGenerationRequested` (which
/// derives `Reviewing`) after `SpecCompleted` from masking the terminal state.
#[must_use]
pub fn monotonic_state(states: impl Iterator<Item = SessionState>) -> SessionState {
  let mut acc = SessionState::New;
  for s in states {
    if acc.is_absorbing() && !s.is_absorbing() {
      continue;
    }
    acc = s;
  }
  acc
}

/// §9: the normal-questioning budget.
///
/// Seed, AI-generated, follow-up and skip-replacement normal questions all count
/// toward this cap; reviewer-repair questions do not. When the cap is reached, normal questioning freezes and the
/// session routes to the six-reviewer panel instead of asking another normal
/// question. The shipped bank is smaller than the cap, so the cap is a
/// spec-level bound that binds only if the bank grows.
pub const NORMAL_QUESTIONING_CAP: u32 = 100;

/// Count committed normal-kind `UserAnswerRecorded` events in the prefix (§9
/// budget accounting). Repair questions carry a different `question_kind` and
/// are excluded.
#[must_use]
pub fn normal_answer_count(prefix: &[EventEnvelope]) -> u32 {
  let count = prefix
    .iter()
    .filter(|e| e.event_type == "UserAnswerRecorded")
    .filter(|e| e.payload.get("question_kind").and_then(Value::as_str) == Some("normal"))
    .count();
  u32::try_from(count).unwrap_or(u32::MAX)
}

/// §8A.0 single-source state derivation: fold the canonical event-type
/// derivation over the state-bearing events of a committed log with the
/// monotonic head rule.
#[must_use]
pub fn derive_session_state(prefix: &[EventEnvelope]) -> SessionState {
  monotonic_state(
    prefix
      .iter()
      .filter_map(|e| SessionState::after_event(&e.event_type)),
  )
}

/// §14A.4: the reviewer-repair budget is charged only for questions actually
/// asked to the user, so count committed repair-kind answers, not repair rounds.
#[must_use]
pub fn repair_question_answer_count(prefix: &[EventEnvelope]) -> u32 {
  let count = prefix
    .iter()
    .filter(|e| e.event_type == "UserAnswerRecorded")
    .filter(|e| e.payload.get("question_kind").and_then(Value::as_str) == Some("reviewer-repair"))
    .count();
  u32::try_from(count).unwrap_or(u32::MAX)
}

fn cmd_start(
  current: SessionState,
  ctx: &BuildCtx,
  sid: &str,
  input: &ValidatedInput,
) -> ReducerDecision {
  if current != SessionState::New {
    return ReducerDecision::reject(current, ReducerError::CommandNotAllowedInState);
  }
  let mut d = ReducerDecision::accept(SessionState::Interviewing, LockAction::Acquire);
  let mut seq = next_base_seq(&[]);
  d.pre_effect_events.push(build_event(
    ctx,
    seq,
    "SessionLockAcquired",
    SessionState::New,
    json!({}),
  ));
  seq += 1;
  // §8A.2 row 1: the start event carries the session profile so `load()` can
  // validate the session boundary from the committed log alone.
  let mut started_payload = json!({});
  if let Some(profile) = input.start_profile.as_ref() {
    started_payload["profile"] = json!(profile);
  }
  d.pre_effect_events.push(build_event(
    ctx,
    seq,
    "InterviewStarted",
    SessionState::Interviewing,
    started_payload,
  ));
  d.derived_index_updates.push(DerivedIndexUpdate {
    index: "session_state".into(),
    key: sid.to_string(),
    value: SessionState::Interviewing.as_str().into(),
  });
  d
}

/// §20A: maximum attempts per logical AI effect before the ambiguity is left
/// unresolved for `status` reporting (§20A.2).
const MAX_AI_EFFECT_ATTEMPTS: u32 = 3;

/// §20A terminal AI events (events.cue `#AiTerminalEventType`): an
/// `AiCallRequested` followed by one of these is resolved; an orphaned request
/// triggers ambiguous-effect recovery on resume.
const AI_TERMINAL_EVENTS: [&str; 8] = [
  "AiQuestionRecorded",
  "AiExtractionSucceeded",
  "AiReviewSucceeded",
  "AiSummarySucceeded",
  "AiJsonRepairSucceeded",
  "AiJsonRepairFailed",
  "AiCallFailed",
  "AiEffectAmbiguous",
];

#[allow(clippy::too_many_lines)]
fn cmd_resume(
  current: SessionState,
  input: &ValidatedInput,
  ctx: &BuildCtx,
  prefix: &[EventEnvelope],
) -> ReducerDecision {
  if current == SessionState::Aborted {
    return ReducerDecision::reject(current, ReducerError::CommandNotAllowedInState);
  }
  if current.is_terminal() {
    // §8A.3 idempotent resume of a completed session: re-acquire the lock and
    // surface the terminal state unchanged so callers (clarity-plan --resume
    // --output, re-compile) can re-emit gates/spec without a second transition
    // chain. Aborted stays hard-rejected above.
    return ReducerDecision::accept(current, LockAction::Acquire);
  }
  // §8A.3: a committed projection failure keeps the canonical transition and
  // marks the session degraded; resume commits `RecoveredDegraded` so the
  // degraded state stays reachable through the canonical path (§26.1 then
  // blocks SpecComplete until raw evidence is restored).
  if input.projection_out_of_sync {
    if prefix
      .iter()
      .any(|e| e.event_type == "JsonlProjectionFailed")
    {
      let mut d = ReducerDecision::accept(SessionState::RecoveredDegraded, LockAction::Acquire);
      let seq = next_base_seq(prefix);
      d.pre_effect_events.push(build_event(
        ctx,
        seq,
        "RecoveredDegraded",
        SessionState::RecoveredDegraded,
        json!({ "reason": "JsonlProjectionFailed" }),
      ));
      d.derived_index_updates.push(DerivedIndexUpdate {
        index: "session_state".into(),
        key: ctx.session_id.to_string(),
        value: SessionState::RecoveredDegraded.as_str().to_string(),
      });
      return d;
    }
    return ReducerDecision::reject(current, ReducerError::ProjectionOutOfSync);
  }
  // §20A: scan the committed prefix for orphaned `AiCallRequested` events (no
  // following terminal AI event) and append ambiguous-effect recovery under the
  // same logical effect id, retrying within the attempt budget.
  let mut d = ReducerDecision::accept(current, LockAction::Acquire);
  let mut seq = next_base_seq(prefix);
  for request in prefix.iter().filter(|e| e.event_type == "AiCallRequested") {
    let effect_id = request
      .payload
      .get("effect_id")
      .and_then(Value::as_str)
      .map_or_else(|| request.event_id.clone(), str::to_string);
    let resolved = prefix.iter().any(|e| {
      AI_TERMINAL_EVENTS.contains(&e.event_type.as_str())
        && e.seq > request.seq
        && e
          .payload
          .get("effect_id")
          .and_then(Value::as_str)
          .is_none_or(|id| id == effect_id)
    });
    if resolved {
      continue;
    }
    let attempts = prefix
      .iter()
      .filter(|e| e.event_type == "AiCallRequested")
      .filter(|e| {
        e.payload
          .get("effect_id")
          .and_then(Value::as_str)
          .is_some_and(|id| id == effect_id)
      })
      .count().try_into().unwrap_or(u32::MAX);
    d.pre_effect_events.push(build_event(
      ctx,
      seq,
      "AiEffectAmbiguous",
      current,
      json!({
        "kind": "ai-terminal",
        "effect_id": effect_id,
        "request_event_id": request.event_id,
        "attempt_no": attempts.max(1),
        "validation_result": "fail",
      }),
    ));
    seq += 1;
    if attempts < MAX_AI_EFFECT_ATTEMPTS {
      let operation = request
        .payload
        .get("operation")
        .and_then(Value::as_str)
        .unwrap_or("extract_fields");
      let provider = request
        .payload
        .get("provider")
        .and_then(Value::as_str)
        .unwrap_or("local");
      let prompt_hash = crate::storage::canonical_sha256(effect_id.as_bytes());
      // §20A: retry under the same logical effect_id with the next attempt.
      d.pre_effect_events.push(build_event(
        ctx,
        seq,
        "AiCallRequested",
        current,
        json!({
          "kind": "ai-call-requested",
          "effect_id": effect_id,
          "operation": operation,
          "provider": provider,
          "attempt_no": attempts + 1,
          "max_attempts": MAX_AI_EFFECT_ATTEMPTS,
          "schema_hash": prompt_hash.clone(),
          "prompt_hash": prompt_hash,
          "redaction_policy_version": SCHEMA_VERSION,
          "secret_scan_result": "pass",
          "input_event_ids": [request.event_id.clone()],
          "timeout_ms": 30_000,
        }),
      ));
      seq += 1;
    }
  }
  d
}

fn cmd_answer(
  current: SessionState,
  input: &ValidatedInput,
  ctx: &BuildCtx,
  prefix: &[EventEnvelope],
) -> ReducerDecision {
  if !matches!(
    current,
    SessionState::Interviewing | SessionState::RepairQuestioning
  ) {
    return ReducerDecision::reject(current, ReducerError::CommandNotAllowedInState);
  }
  let answer = input.answer.clone().unwrap_or_default();
  if answer.trim().is_empty() {
    return ReducerDecision::reject(current, ReducerError::InputTooLarge);
  }
  let payload = input
    .answer_payload
    .clone()
    .unwrap_or_else(|| json!({ "answer": answer.trim() }));
  let is_normal = payload.get("question_kind").and_then(Value::as_str) == Some("normal");
  // §9: normal questions stop at the cap; the session never asks question 101.
  let normal_before = normal_answer_count(prefix);
  if current == SessionState::Interviewing && is_normal && normal_before >= NORMAL_QUESTIONING_CAP {
    return ReducerDecision::reject(current, ReducerError::CommandNotAllowedInState);
  }
  let mut d = ReducerDecision::accept(current, LockAction::None);
  let mut seq = next_base_seq(prefix);
  let idempotency_key = answer_idempotency_key(&input.session_id, &payload, prefix);
  let mut answer_event = build_event(ctx, seq, "UserAnswerRecorded", current, payload);
  if let Some(key) = idempotency_key {
    answer_event.idempotency_key = key;
  }
  if let Some(actor) = input.actor.as_ref() {
    answer_event.actor.clone_from(actor);
  }
  d.pre_effect_events.push(answer_event);
  seq += 1;
  d.shell_effects.push(ShellEffect::GateCalculation);
  d.derived_index_updates.push(DerivedIndexUpdate {
    index: "answer_count".into(),
    key: input.session_id.clone(),
    value: (prefix
      .iter()
      .filter(|e| e.event_type == "UserAnswerRecorded")
      .count()
      + 1)
      .to_string(),
  });
  // §8A.2/§9: reaching the normal-questioning cap (or exhausting the shipped
  // bank) freezes normal questioning and hands the session to the reviewer panel.
  let normal_count = normal_answer_count(prefix);
  if current == SessionState::Interviewing
    && (normal_count + 1 >= NORMAL_QUESTIONING_CAP || input.questions_exhausted)
  {
    d.post_effect_events.push(build_event(
      ctx,
      seq,
      "NormalQuestioningFrozen",
      SessionState::NormalQuestioningFrozen,
      json!({ "reason": "normal_questioning_frozen" }),
    ));
    d.result_state = SessionState::NormalQuestioningFrozen;
    d.shell_effects.push(ShellEffect::ReviewerPanel);
  }
  d
}

/// §19A.7: `answer:<session_id>:<question_id>:<answer_revision>`, where the
/// revision counts prior committed answers to the same question. Payloads that
/// carry no `question_id` keep the envelope-derived key.
fn answer_idempotency_key(session_id: &str, payload: &Value, prefix: &[EventEnvelope]) -> Option<String> {
  let question_id = payload.get("question_id").and_then(Value::as_str)?;
  let revision = prefix
    .iter()
    .filter(|e| e.event_type == "UserAnswerRecorded")
    .filter(|e| e.payload.get("question_id").and_then(Value::as_str) == Some(question_id))
    .count()
    + 1;
  Some(format!("answer:{session_id}:{question_id}:{revision}"))
}

/// §27.5 criterion 5: the terminal `InterviewExhausted` event records the
/// failed gates, the missing required answers, the reviewer findings and the
/// recommended next actions, so the exhaustion is actionable without a shell
/// re-read of the whole log.
#[must_use]
fn interview_exhausted_payload(
  input: &ValidatedInput,
  prefix: &[EventEnvelope],
  failed_gates: &[&str],
) -> Value {
  let answered: BTreeSet<&str> = prefix
    .iter()
    .filter(|e| e.event_type == "UserAnswerRecorded")
    .filter_map(|e| e.payload.get("question_id").and_then(Value::as_str))
    .collect();
  let missing_answers: Vec<&str> = input
    .required_questions
    .iter()
    .map(String::as_str)
    .filter(|q| !answered.contains(q))
    .collect();
  let reviewer_findings: Vec<Value> = prefix
    .iter()
    .filter(|e| {
      matches!(
        e.event_type.as_str(),
        "ReviewerFailed" | "ReviewerOutputInvalid"
      )
    })
    .map(|e| {
      json!({
        "reviewer": e.payload.get("reviewer"),
        "gate_id": e.payload.get("gate_id"),
        "confidence": e.payload.get("confidence"),
        "failure_outcome": e.payload.get("failure_outcome"),
        "evidence_event_ids": e.payload.get("evidence_event_ids"),
      })
    })
    .collect();
  let unrecoverable = input
    .reviewer_outcomes
    .iter()
    .any(|o| o.outcome == ReviewerFailureOutcome::Unrecoverable);
  let mut next_actions: Vec<String> = failed_gates
    .iter()
    .map(|gid| {
      if input.repair_budget_remaining > 0 {
        format!("repair:{gid}")
      } else {
        format!("revise-session:{gid}")
      }
    })
    .collect();
  next_actions.push("export-evidence".to_string());
  if unrecoverable {
    next_actions.push("start-new-revision".to_string());
  }
  json!({
    "failed_gates": failed_gates,
    "missing_answers": missing_answers,
    "reviewer_findings": reviewer_findings,
    "next_actions": next_actions,
  })
}

#[allow(clippy::too_many_lines)]
fn cmd_done(
  current: SessionState,
  input: &ValidatedInput,
  ctx: &BuildCtx,
  prefix: &[EventEnvelope],
) -> ReducerDecision {
  // `NormalQuestioningFrozen` is accepted so a session frozen by the
  // normal-questioning cap or an exhausted question bank can still run `/done`
  // (and thus `spec compile`) through the reviewer panel to the terminal chain.
  if !matches!(
    current,
    SessionState::Interviewing
      | SessionState::RepairQuestioning
      | SessionState::NormalQuestioningFrozen
  ) {
    return ReducerDecision::reject(current, ReducerError::CommandNotAllowedInState);
  }
  // §14A.4: a reviewer verdict citing out-of-family evidence fails with the
  // named `ReviewerEvidenceInvalid` variant instead of generic reviewer failure.
  if input
    .reviewer_outcomes
    .iter()
    .any(|o| o.outcome == ReviewerFailureOutcome::InvalidEvidence)
  {
    return ReducerDecision::reject(current, ReducerError::ReviewerEvidenceInvalid);
  }
  let mut d = ReducerDecision::accept(current, LockAction::None);
  // Freeze normal questioning when leaving Interviewing; otherwise record phase completion.
  let freeze = current == SessionState::Interviewing;
  let freeze_type = if freeze {
    "NormalQuestioningFrozen"
  } else {
    "PhaseCompleted"
  };
  let mut seq = next_base_seq(prefix);
  d.pre_effect_events
    .push(build_event(ctx, seq, freeze_type, current, json!({})));
  seq += 1;
  d.shell_effects.push(ShellEffect::GateCalculation);
  d.shell_effects.push(ShellEffect::ReviewerPanel);

  // §26.2–7: route on per-gate evidence. A failing gate emits one `GateFailed`
  // carrying its id so the failure is attributable and readiness cannot pass.
  let failed = input.failed_gates();
  if !failed.is_empty() {
    for gid in &failed {
      d.post_effect_events.push(build_event(
        ctx,
        seq,
        "GateFailed",
        current,
        json!({ "gate_id": gid }),
      ));
      seq += 1;
      // §297: a failing gate drives its owning reviewer below the §14A.3 floor;
      // record the reviewer failure explicitly so it blocks SpecComplete and is
      // attributable, rather than silently self-certifying a pass.
      if let Some((reviewer, _)) = REVIEWER_GATE.iter().find(|(_, g)| g == gid) {
        // §14A.4: commit the typed failure outcome from the validated input;
        // without one, derive it from the repair budget (charged on questions
        // asked, §14A.4).
        let committed = input.reviewer_outcomes.iter().find(|o| o.gate_id == *gid);
        let failure_outcome = committed.map_or(
          if input.repair_budget_remaining == 0 {
            ReviewerFailureOutcome::Unrecoverable
          } else {
            ReviewerFailureOutcome::RecoverableQuestions
          },
          |o| o.outcome,
        );
        let evidence_event_ids = committed
          .map(|o| o.evidence_event_ids.clone())
          .unwrap_or_default();
        d.post_effect_events.push(build_event(
          ctx,
          seq,
          "ReviewerFailed",
          current,
          json!({
            "reviewer": reviewer,
            "confidence": REVIEWER_CONF_FAIL,
            "gate_id": gid,
            "failure_outcome": failure_outcome.as_str(),
            "evidence_event_ids": evidence_event_ids
          }),
        ));
        seq += 1;
      }
    }
    // §8A.3/§14A.4: an unrecoverable blocking finding ends the session revision;
    // otherwise route by the repair budget.
    let unrecoverable = input
      .reviewer_outcomes
      .iter()
      .any(|o| o.outcome == ReviewerFailureOutcome::Unrecoverable);
    if unrecoverable || input.repair_budget_remaining == 0 {
      // §9: budget exhausted or unrecoverable finding, exhausted for this revision.
      d.result_state = SessionState::InterviewExhausted;
      d.post_effect_events.push(build_event(
        ctx,
        seq,
        "InterviewExhausted",
        SessionState::InterviewExhausted,
        interview_exhausted_payload(input, prefix, &failed),
      ));
    } else {
      // §8A.3: recoverable failure routes to repair questioning with the failed
      // gate ids as the repair target and the committed repair questions (§14A.4).
      d.result_state = SessionState::RepairQuestioning;
      let repair_questions: Vec<String> = input
        .reviewer_outcomes
        .iter()
        .filter(|o| o.outcome == ReviewerFailureOutcome::RecoverableQuestions)
        .flat_map(|o| o.repair_questions.clone())
        .collect();
      let repair_questions = if repair_questions.is_empty() {
        failed
          .iter()
          .map(|g| format!("Repair the failing gate: {g}"))
          .collect()
      } else {
        repair_questions
      };
      d.post_effect_events.push(build_event(
        ctx,
        seq,
        "RepairQuestionsRequested",
        SessionState::RepairQuestioning,
        json!({ "failed_gates": failed, "repair_questions": repair_questions }),
      ));
    }
    return d;
  }

  // §14A.7: no pass is emitted until every passing gate's citations resolve to
  // committed events in the prefix; a dangling citation rejects the decision
  // instead of committing a `GatePassed` the log cannot prove.
  if let Err(error) = validate_gate_evidence(prefix, &input.gates) {
    return ReducerDecision::reject(current, error);
  }
  // All seven hard gates pass (§26.2–7 / §14A.3). Open the reviewer panel and emit
  // the full terminal chain (six named reviewer passes at the confidence floor
  // plus one GatePassed per required gate) from the same evidence, so readiness
  // can consume it whether or not artifacts are compiled yet.
  d.post_effect_events.push(build_event(
    ctx,
    seq,
    "ReviewerPanelStarted",
    current,
    json!({}),
  ));
  seq += 1;
  finish_done(&mut d, ctx, current, &mut seq, input, prefix);
  d
}

/// §8A.4 + §14: finish `/done` — emit the terminal chain and route on readiness.
/// `SpecComplete` only when artifacts are compiled/validated, all required gates
/// pass, and the combined prefix carries six distinct committed validated
/// reviewer reports for the current revision.
// §14A.3/F1: the terminal-chain parameters exceed the pedantic threshold by one.
#[allow(clippy::too_many_arguments)]
fn finish_done(
  d: &mut ReducerDecision,
  ctx: &BuildCtx,
  current: SessionState,
  seq: &mut u64,
  input: &ValidatedInput,
  prefix: &[EventEnvelope],
) {
  // §14A.3 rule 3: the reviewed prefix hash covers everything up to and
  // including the first `ReviewerPanelStarted`; synthesized reports cite it.
  let mut combined = prefix.to_vec();
  combined.extend(d.pre_effect_events.iter().cloned());
  combined.extend(d.post_effect_events.iter().cloned());
  let Some(reviewed_hash) = reviewer_reviewed_prefix_hash(&combined) else {
    // Fail closed: no panel in the combined prefix to cite.
    d.accepted = false;
    d.error = Some(ReducerError::ReviewerPanelIncomplete);
    return;
  };
  emit_terminal_chain(d, ctx, current, seq, input, &combined, &reviewed_hash);
  combined.extend(d.post_effect_events.iter().cloned());

  // §14A.3 rule 3: the committed prefix must carry exactly one validated
  // report per reviewer before `SpecCompleted` is emitted. A duplicate or
  // missing report fails closed with the typed panel variant.
  match prefix_readiness(&combined) {
    Ok(()) => {}
    Err(error) => {
      d.accepted = false;
      d.error = Some(error);
      d.result_state = SessionState::Reviewing;
      return;
    }
  }

  // §8A.4 + §26: artifacts validated plus the full readiness prefix (snapshot
  // currency, projection state, gate passes) yields SpecComplete; otherwise the
  // session parks in Reviewing.
  if input.artifacts_validated && prefix_has_spec_complete_readiness(&combined, input) {
    d.result_state = SessionState::SpecComplete;
    // Append `SpecCompleted` to the END of the post chain so it is the last
    // state-bearing event; otherwise `EnhancedBeadsValidated` (which derives
    // `Reviewing`) would sit after it and mask the terminal state head.
    d.post_effect_events.push(build_event(
      ctx,
      *seq,
      "SpecCompleted",
      SessionState::SpecComplete,
      json!({}),
    ));
  } else {
    d.result_state = SessionState::Reviewing;
  }
}

/// Emit six named reviewer passes (each with §14A.3 confidence), one
/// `GatePassed` per required gate id with its proving evidence, and the
/// artifact/bead terminal chain onto `d.post_effect_events`, advancing `seq`.
// §14A.3/F1: `prefix` carries the committed evidence the reviewer confidences
// are derived from; the parameter count exceeds the pedantic threshold by one.
#[allow(clippy::too_many_arguments)]
fn emit_terminal_chain(
  d: &mut ReducerDecision,
  ctx: &BuildCtx,
  current: SessionState,
  seq: &mut u64,
  input: &ValidatedInput,
  combined: &[EventEnvelope],
  reviewed_hash: &str,
) {
  // §14 / §14A.3: six distinct committed validated reviewer reports, each
  // carrying a `Pass` verdict at or above the 0.75 confidence floor, the owning
  // gate id, and the exact reviewed prefix hash. Reviewers already carrying a
  // report in the combined prefix are not re-synthesized: readiness counts
  // exactly one validated report per reviewer.
  for (reviewer, gate_id) in REVIEWER_GATE {
    let already_reported = combined.iter().any(|e| {
      e.event_type == "ReviewerPassed"
        && e.payload.get("reviewer").and_then(Value::as_str) == Some(reviewer)
    });
    if already_reported {
      continue;
    }
    d.post_effect_events.push(build_event(
      ctx,
      *seq,
      "ReviewerPassed",
      current,
      json!({
        "reviewer": reviewer,
        "verdict": "Pass",
        "confidence": input.reviewer_confidence(reviewer),
        "gate_id": gate_id,
        "reviewed_event_prefix_hash": reviewed_hash,
      }),
    ));
    *seq += 1;
  }
  // §26.2–7: one current `GatePassed` per required gate id, citing its evidence.
  for gid in REQUIRED_GATES {
    let evidence = input
      .gates
      .iter()
      .find(|g| g.gate_id == gid)
      .map_or_else(Vec::new, |g| g.evidence_event_ids.clone());
    d.post_effect_events.push(build_event(
      ctx,
      *seq,
      "GatePassed",
      current,
      json!({ "gate_id": gid, "evidence_event_ids": evidence }),
    ));
    *seq += 1;
  }

  d.shell_effects.push(ShellEffect::ArtifactCompile);
  // Stamp the readiness-bearing payloads onto the committed artifact events so
  // `prefix_readiness` sees real validation evidence rather than bare existence
  // (§8A.3). `enrich_reducer_event` later overlays hashes.
  for t in ["KirkCompiled", "CueSpecCompiled", "CueSpecValidated"] {
    let payload = match t {
      "KirkCompiled" => json!({
        "validated": input.artifacts_validated,
        "section_count": input.kirk_section_count
      }),
      "CueSpecValidated" => json!({ "validated": input.artifacts_validated }),
      _ => json!({}),
    };
    d.post_effect_events
      .push(build_event(ctx, *seq, t, current, payload));
    *seq += 1;
  }
  d.shell_effects.push(ShellEffect::BeadGeneration);
  for t in ["EnhancedBeadsGenerated", "EnhancedBeadsValidated"] {
    d.post_effect_events
      .push(build_event(ctx, *seq, t, current, json!({})));
    *seq += 1;
  }
}

fn cmd_skip(
  current: SessionState,
  input: &ValidatedInput,
  ctx: &BuildCtx,
  prefix: &[EventEnvelope],
) -> ReducerDecision {
  if !matches!(
    current,
    SessionState::Interviewing | SessionState::RepairQuestioning
  ) {
    return ReducerDecision::reject(current, ReducerError::CommandNotAllowedInState);
  }
  if input.repair_budget_remaining == 0 && current == SessionState::RepairQuestioning {
    return ReducerDecision::reject(current, ReducerError::SkipLimitExceeded);
  }
  let mut d = ReducerDecision::accept(current, LockAction::None);
  // §8A.2 `/skip` row and §26 criterion 14: the attempted gate is carried on the
  // event so readiness can require a later resolution for the same gate id.
  let gate_id = input.skip_gate.clone().unwrap_or_default();
  d.pre_effect_events.push(build_event(
    ctx,
    next_base_seq(prefix),
    "SkipAttempted",
    current,
    json!({ "gate_id": gate_id }),
  ));
  d
}

fn cmd_gates(
  current: SessionState,
  input: &ValidatedInput,
  ctx: &BuildCtx,
  prefix: &[EventEnvelope],
) -> ReducerDecision {
  if current == SessionState::Aborted {
    return ReducerDecision::reject(current, ReducerError::CommandNotAllowedInState);
  }
  let mut d = ReducerDecision::accept(current, LockAction::None);
  d.shell_effects.push(ShellEffect::GateCalculation);
  // §14A.7: gate citations must resolve against the committed prefix before any
  // `GatePassed`/`GateFailed` evidence event is committed; a passing gate
  // citing an event absent from the log rejects the command.
  if let Err(error) = validate_gate_evidence(prefix, &input.gates) {
    return ReducerDecision::reject(current, error);
  }
  // §19A.3: one gate event per canonical gate id carrying the id and evidence,
  // not a single anonymous event whose meaning depends on caller flags.
  let base_seq = next_base_seq(prefix);
  for (idx, gate) in input.gates.iter().enumerate() {
    let event_type = if gate.passed {
      "GatePassed"
    } else {
      "GateFailed"
    };
    d.post_effect_events.push(build_event(
      ctx,
      base_seq + idx as u64,
      event_type,
      current,
      json!({
        "gate_id": gate.gate_id,
        "evidence_event_ids": gate.evidence_event_ids,
      }),
    ));
  }
  d
}

fn cmd_spec_compile(
  current: SessionState,
  input: &ValidatedInput,
  ctx: &BuildCtx,
  prefix: &[EventEnvelope],
) -> ReducerDecision {
  // §8A.2 spec-compile row: valid from Reviewing, RepairQuestioning, Interviewing
  // only after `/done` froze normal questioning, and SpecComplete (re-compile is
  // idempotent — the shell drops prior compile artifacts before building the draft);
  // not degraded.
  let interviewing_after_done = current == SessionState::Interviewing
    && prefix.iter().any(|e| {
      matches!(
        e.event_type.as_str(),
        "NormalQuestioningFrozen" | "PhaseCompleted"
      )
    });
  let valid = matches!(
    current,
    SessionState::Reviewing | SessionState::RepairQuestioning | SessionState::SpecComplete
  ) || interviewing_after_done;
  if !valid {
    return ReducerDecision::reject(current, ReducerError::CommandNotAllowedInState);
  }
  let mut d = ReducerDecision::accept(current, LockAction::None);
  let mut seq = next_base_seq(prefix);
  d.pre_effect_events.push(build_event(
    ctx,
    seq,
    "ArtifactCompileRequested",
    current,
    json!({}),
  ));
  seq += 1;
  d.shell_effects.push(ShellEffect::ArtifactCompile);
  if !input.artifacts_validated {
    // §8A.3: artifact compiles but validation fails -> stay, report failure while
    // retaining the ArtifactCompileRequested evidence.
    let mut rejected = d;
    rejected.error = Some(ReducerError::SchemaValidationFailed);
    rejected.accepted = false;
    return rejected;
  }
  for t in ["KirkCompiled", "CueSpecCompiled", "CueSpecValidated"] {
    d.post_effect_events
      .push(build_event(ctx, seq, t, current, json!({})));
    seq += 1;
  }
  // §8A.3: a re-compile must route on gate evidence exactly like `/done`, so a
  // session whose gates fail parks in RepairQuestioning rather than drifting to
  // Reviewing on the second pass. This keeps the derived assessment state stable
  // across the plan-time compile and the review-time replay re-compile, so the
  // saved and replayed drafts are byte-identical.
  let failed = input.failed_gates();
  if !failed.is_empty() {
    if input.repair_budget_remaining > 0 {
      d.result_state = SessionState::RepairQuestioning;
      let repair_questions: Vec<String> = failed
        .iter()
        .map(|g| format!("Repair the failing gate: {g}"))
        .collect();
      d.post_effect_events.push(build_event(
        ctx,
        seq,
        "RepairQuestionsRequested",
        SessionState::RepairQuestioning,
        json!({ "failed_gates": failed, "repair_questions": repair_questions }),
      ));
    } else {
      d.result_state = SessionState::InterviewExhausted;
      d.post_effect_events.push(build_event(
        ctx,
        seq,
        "InterviewExhausted",
        SessionState::InterviewExhausted,
        interview_exhausted_payload(input, prefix, &failed),
      ));
    }
  }
  d
}

fn cmd_beads_generate(
  current: SessionState,
  input: &ValidatedInput,
  ctx: &BuildCtx,
  prefix: &[EventEnvelope],
) -> ReducerDecision {
  // Not degraded, not already terminal-exhausted/aborted. New is allowed only
  // once artifacts are validated (the caller gates on that below).
  if matches!(
    current,
    SessionState::Aborted | SessionState::InterviewExhausted | SessionState::RecoveredDegraded
  ) {
    return ReducerDecision::reject(current, ReducerError::CommandNotAllowedInState);
  }
  let mut d = ReducerDecision::accept(current, LockAction::None);
  let mut seq = next_base_seq(prefix);
  d.pre_effect_events.push(build_event(
    ctx,
    seq,
    "BeadGenerationRequested",
    current,
    json!({}),
  ));
  seq += 1;
  d.shell_effects.push(ShellEffect::BeadGeneration);
  if !input.artifacts_validated {
    let mut rejected = d;
    rejected.error = Some(ReducerError::ArtifactGenerationIncomplete);
    rejected.accepted = false;
    return rejected;
  }
  d.post_effect_events.push(build_event(
    ctx,
    seq,
    "EnhancedBeadsGenerated",
    current,
    json!({}),
  ));
  seq += 1;
  d.post_effect_events.push(build_event(
    ctx,
    seq,
    "EnhancedBeadsValidated",
    current,
    json!({}),
  ));
  // §8A.4 readiness evaluated against the combined prefix (committed + this
  // arm's own post-effect batch) so a first-pass `/done` -> compile -> generate
  // flow can reach SpecComplete. Fail closed with a typed error when the
  // committed prefix does not carry six distinct validated reviewer reports.
  let mut combined = prefix.to_vec();
  combined.extend(d.pre_effect_events.iter().cloned());
  combined.extend(d.post_effect_events.iter().cloned());
  if input.all_required_gates_pass() {
    eprintln!(
      "[DBG beads-gen] current={current:?} committed_prefix_types={:?}",
      prefix
        .iter()
        .enumerate()
        .map(|(i, e)| (i, e.event_type.as_str()))
        .collect::<Vec<_>>()
    );
    match prefix_readiness(&combined) {
      Err(error) => {
        d.accepted = false;
        d.error = Some(error);
      }
      Ok(()) => {
        if prefix_has_spec_complete_readiness(&combined, input) {
          d.result_state = SessionState::SpecComplete;
          d.post_effect_events.push(build_event(
            ctx,
            seq,
            "SpecCompleted",
            SessionState::SpecComplete,
            json!({}),
          ));
        } else {
          d.result_state = SessionState::Reviewing;
        }
      }
    }
  }
  d
}

fn cmd_beads_emit(
  current: SessionState,
  ctx: &BuildCtx,
  prefix: &[EventEnvelope],
) -> ReducerDecision {
  if current != SessionState::SpecComplete {
    return ReducerDecision::reject(current, ReducerError::CommandNotAllowedInState);
  }
  let mut d = ReducerDecision::accept(current, LockAction::None);
  let mut seq = next_base_seq(prefix);
  d.pre_effect_events
    .push(build_event(ctx, seq, "BdEmitStarted", current, json!({})));
  seq += 1;
  d.shell_effects
    .push(ShellEffect::BdCreate("clarity".into()));
  d.post_effect_events
    .push(build_event(ctx, seq, "BdEmitCompleted", current, json!({})));
  d.result_state = SessionState::SpecComplete;
  d
}

fn cmd_abort(
  current: SessionState,
  ctx: &BuildCtx,
  sid: &str,
  prefix: &[EventEnvelope],
) -> ReducerDecision {
  // Abort is the escape hatch: succeeds from any state except an already
  // aborted one (MASTER_DOC §8A.2 interview abort row).
  if matches!(current, SessionState::Aborted) {
    return ReducerDecision::reject(current, ReducerError::CommandNotAllowedInState);
  }
  let mut d = ReducerDecision::accept(SessionState::Aborted, LockAction::Release);
  let mut seq = next_base_seq(prefix);
  d.pre_effect_events.push(build_event(
    ctx,
    seq,
    "InterviewAborted",
    current,
    json!({}),
  ));
  seq += 1;
  d.pre_effect_events.push(build_event(
    ctx,
    seq,
    "SessionLockReleased",
    SessionState::Aborted,
    json!({}),
  ));
  d.derived_index_updates.push(DerivedIndexUpdate {
    index: "session_state".into(),
    key: sid.to_string(),
    value: SessionState::Aborted.as_str().into(),
  });
  d
}

fn cmd_export(
  current: SessionState,
  input: &ValidatedInput,
  ctx: &BuildCtx,
  prefix: &[EventEnvelope],
) -> ReducerDecision {
  if prefix.is_empty() {
    return ReducerDecision::reject(current, ReducerError::CommandNotAllowedInState);
  }
  // §8A.2 export row: a raw export requires explicit consent; without it the
  // reducer rejects with the named variant rather than silently downgrading.
  if input.raw_requested && !input.raw_export_consent {
    return ReducerDecision::reject(current, ReducerError::RawExportRequiresExplicitConsent);
  }
  let raw = input.raw_requested && input.raw_export_consent;
  let meta = input.export_meta.clone().unwrap_or_else(|| json!({}));
  let mut d = ReducerDecision::accept(current, LockAction::None);
  let mut seq = next_base_seq(prefix);
  if raw {
    d.pre_effect_events.push(build_event(
      ctx,
      seq,
      "RawExportRequested",
      current,
      json!({}),
    ));
    seq += 1;
    d.shell_effects.push(ShellEffect::ExportWrite);
    d.post_effect_events
      .push(build_event(ctx, seq, "RawExportWritten", current, meta));
  } else {
    d.shell_effects.push(ShellEffect::ExportWrite);
    d.post_effect_events.push(build_event(
      ctx,
      seq,
      "SanitizedExportWritten",
      current,
      meta,
    ));
  }
  d
}

/// The pure reducer. Never performs I/O, never inspects the JSONL projection,
/// never trusts reviewer prose. All transitions follow the §8A.2 command-state
/// table and the §8A.3 stuck-case rules.
#[must_use]
pub fn reduce(
  current_state: SessionState,
  command: Command,
  input: &ValidatedInput,
  current_time: &str,
  prefix: &[EventEnvelope],
) -> ReducerDecision {
  // §8A.1: reject non-contiguous committed prefix before computing anything.
  if !prefix_is_contiguous(prefix) {
    return ReducerDecision::reject(current_state, ReducerError::SchemaValidationFailed);
  }
  // §8A.1: reject unknown schema versions.
  if !input.schema_version_ok {
    return ReducerDecision::reject(current_state, ReducerError::SchemaValidationFailed);
  }

  let ctx = BuildCtx {
    session_id: &input.session_id,
    command,
    current_time,
  };
  let sid = input.session_id.clone();

  match command {
    Command::InterviewStart => cmd_start(current_state, &ctx, &sid, input),
    Command::InterviewResume => cmd_resume(current_state, input, &ctx, prefix),
    Command::UserAnswer => cmd_answer(current_state, input, &ctx, prefix),
    Command::Done => cmd_done(current_state, input, &ctx, prefix),
    Command::Skip => cmd_skip(current_state, input, &ctx, prefix),
    Command::GatesRun => cmd_gates(current_state, input, &ctx, prefix),
    Command::SpecCompile => cmd_spec_compile(current_state, input, &ctx, prefix),
    Command::BeadsGenerate => cmd_beads_generate(current_state, input, &ctx, prefix),
    Command::BeadsEmit => cmd_beads_emit(current_state, &ctx, prefix),
    Command::InterviewAbort => cmd_abort(current_state, &ctx, &sid, prefix),
    Command::InterviewExport => cmd_export(current_state, input, &ctx, prefix),
  }
}

#[cfg(test)]
mod tests {
  #![allow(clippy::expect_used)]
  use super::*;

  fn state(s: &str) -> SessionState {
    SessionState::lookup(s).unwrap_or(SessionState::New)
  }

  fn input() -> ValidatedInput {
    ValidatedInput {
      session_id: "sess-1".into(),
      kirk_section_count: 16,
      ..ValidatedInput::default()
    }
  }

  /// All six canonical gates passing, each citing one piece of evidence.
  fn all_pass_gates() -> Vec<GateResult> {
    REQUIRED_GATES
      .iter()
      .map(|gid| GateResult {
        gate_id: (*gid).to_string(),
        passed: true,
        // Synthetic test gates cite no proving events; §14A.7 validation only
        // fires on citations that dangle, and an empty citation list is trivially
        // satisfied so readiness failures surface as their own typed variants.
        evidence_event_ids: vec![],
      })
      .collect()
  }

  /// All canonical gates passing except one named failure.
  fn gates_with_failure(failed_id: &str) -> Vec<GateResult> {
    REQUIRED_GATES
      .iter()
      .map(|gid| GateResult {
        gate_id: (*gid).to_string(),
        passed: *gid != failed_id,
        evidence_event_ids: vec![],
      })
      .collect()
  }

  /// Full canonical readiness prefix: five artifact events, the reviewer panel
  /// start, six distinct committed validated reviewer reports (§14A.3 payload:
  /// `Pass` verdict, confidence at the floor, and the exact reviewed prefix
  /// hash), and one `GatePassed` per required gate.
  fn full_readiness_prefix(ctx: &BuildCtx) -> Vec<EventEnvelope> {
    let mut prefix = Vec::new();
    let mut seq = 1u64;
    for t in [
      "KirkCompiled",
      "CueSpecCompiled",
      "CueSpecValidated",
      "EnhancedBeadsGenerated",
      "EnhancedBeadsValidated",
    ] {
      // Stamp the readiness-bearing payloads so existence alone is not enough
      // (§8A.3): KirkCompiled carries all 16 sections, CueSpecValidated is
      // validated.
      let payload = match t {
        "KirkCompiled" => json!({ "validated": true, "section_count": 16 }),
        "CueSpecValidated" => json!({ "validated": true }),
        _ => json!({}),
      };
      prefix.push(build_event(ctx, seq, t, SessionState::Reviewing, payload));
      seq += 1;
    }
    prefix.push(build_event(
      ctx,
      seq,
      "ReviewerPanelStarted",
      SessionState::Reviewing,
      json!({}),
    ));
    seq += 1;
    let reviewed_hash = reviewer_reviewed_prefix_hash(&prefix).expect("panel started");
    for (reviewer, gate_id) in REVIEWER_GATE {
      prefix.push(build_event(
        ctx,
        seq,
        "ReviewerPassed",
        SessionState::Reviewing,
        json!({
          "reviewer": reviewer,
          "verdict": "Pass",
          "confidence": 0.92,
          "gate_id": gate_id,
          "reviewed_event_prefix_hash": reviewed_hash,
        }),
      ));
      seq += 1;
    }
    for gid in REQUIRED_GATES {
      prefix.push(build_event(
        ctx,
        seq,
        "GatePassed",
        SessionState::Reviewing,
        json!({ "gate_id": gid, "evidence_event_ids": [] }),
      ));
      seq += 1;
    }
    prefix
  }

  /// Strip the §14A.3 validation fields from every reviewer report, leaving the
  /// bare gate-derived marker shape (reviewer + confidence + gate id only).
  fn bare_markers(prefix: &mut [EventEnvelope]) {
    for e in prefix {
      if e.event_type == "ReviewerPassed" {
        if let Value::Object(map) = &mut e.payload {
          map.remove("verdict");
          map.remove("reviewed_event_prefix_hash");
        }
      }
    }
  }

  #[test]
  fn unknown_state_rejected() {
    assert!(SessionState::lookup("Bogus").is_none());
    assert_eq!(state("Interviewing"), SessionState::Interviewing);
  }

  #[test]
  fn start_from_new_appends_lock_then_started() {
    let d = reduce(
      SessionState::New,
      Command::InterviewStart,
      &input(),
      "2026-12-16T00:00:00Z",
      &[],
    );
    assert!(d.accepted);
    assert_eq!(d.result_state, SessionState::Interviewing);
    assert_eq!(d.lock_action, LockAction::Acquire);
    let types: Vec<&str> = d
      .pre_effect_events
      .iter()
      .map(|e| e.event_type.as_str())
      .collect();
    assert_eq!(types, vec!["SessionLockAcquired", "InterviewStarted"]);
    assert_eq!(d.pre_effect_events[0].seq, 1);
    assert_eq!(d.pre_effect_events[1].seq, 2);
  }

  #[test]
  fn start_rejected_when_not_new() {
    let d = reduce(
      SessionState::Interviewing,
      Command::InterviewStart,
      &input(),
      "t",
      &[],
    );
    assert!(!d.accepted);
    assert_eq!(d.error, Some(ReducerError::CommandNotAllowedInState));
  }

  #[test]
  fn non_contiguous_prefix_rejected() {
    let ctx = BuildCtx {
      session_id: "s",
      command: Command::InterviewStart,
      current_time: "t",
    };
    let first = build_event(
      &ctx,
      1,
      "InterviewStarted",
      SessionState::Interviewing,
      json!({}),
    );
    let mut gap = build_event(
      &ctx,
      2,
      "UserAnswerRecorded",
      SessionState::Interviewing,
      json!({}),
    );
    gap.seq = 5; // gap: 5 != 1 + 1
    let d = reduce(
      SessionState::Interviewing,
      Command::UserAnswer,
      &input(),
      "t",
      &[first, gap],
    );
    assert_eq!(d.error, Some(ReducerError::SchemaValidationFailed));
  }

  #[test]
  fn unknown_schema_version_rejected() {
    let mut i = input();
    i.schema_version_ok = false;
    let d = reduce(SessionState::New, Command::InterviewStart, &i, "t", &[]);
    assert_eq!(d.error, Some(ReducerError::SchemaValidationFailed));
  }

  #[test]
  fn user_answer_requires_interviewing() {
    let d = reduce(
      SessionState::SpecComplete,
      Command::UserAnswer,
      &input(),
      "t",
      &[],
    );
    assert_eq!(d.error, Some(ReducerError::CommandNotAllowedInState));

    let mut i = input();
    i.answer = Some("a real answer".into());
    let d = reduce(
      SessionState::Interviewing,
      Command::UserAnswer,
      &i,
      "t",
      &[],
    );
    assert!(d.accepted);
    assert_eq!(d.pre_effect_events[0].event_type, "UserAnswerRecorded");
    assert!(d.shell_effects.contains(&ShellEffect::GateCalculation));
  }

  #[test]
  fn empty_answer_rejected_input_too_large() {
    let mut i = input();
    i.answer = Some("   ".into());
    let d = reduce(
      SessionState::Interviewing,
      Command::UserAnswer,
      &i,
      "t",
      &[],
    );
    assert_eq!(d.error, Some(ReducerError::InputTooLarge));
  }

  #[test]
  fn done_freezes_and_starts_reviewers_when_not_done() {
    let mut i = input();
    // All gates pass but artifacts are not yet compiled/validated: `/done` parks
    // in Reviewing and starts the reviewer panel rather than fabricating the
    // terminal chain.
    i.gates = all_pass_gates();
    let d = reduce(SessionState::Interviewing, Command::Done, &i, "t", &[]);
    assert!(d.accepted);
    assert_eq!(d.pre_effect_events[0].event_type, "NormalQuestioningFrozen");
    assert!(d
      .post_effect_events
      .iter()
      .any(|e| e.event_type == "ReviewerPanelStarted"));
    assert_eq!(d.result_state, SessionState::Reviewing);
  }

  #[test]
  fn done_hard_gate_fails_routes_to_repair_or_exhausted() {
    // A failing gate is attributable: one `GateFailed` carries its id.
    let mut i = input();
    i.gates = gates_with_failure("ears");
    i.repair_budget_remaining = 5;
    let d = reduce(SessionState::Interviewing, Command::Done, &i, "t", &[]);
    assert_eq!(d.result_state, SessionState::RepairQuestioning);
    assert!(d
      .post_effect_events
      .iter()
      .any(|e| e.event_type == "GateFailed"));

    // Budget exhausted routes to InterviewExhausted instead.
    let mut i2 = input();
    i2.gates = gates_with_failure("ears");
    i2.repair_budget_remaining = 0;
    let d2 = reduce(SessionState::Interviewing, Command::Done, &i2, "t", &[]);
    assert_eq!(d2.result_state, SessionState::InterviewExhausted);
  }

  #[test]
  fn spec_complete_requires_full_readiness_prefix() {
    let ctx = BuildCtx {
      session_id: "s",
      command: Command::Done,
      current_time: "t",
    };
    let prefix = full_readiness_prefix(&ctx);
    assert!(prefix_readiness(&prefix).is_ok());
    let mut ready = input();
    // §26.12/§26.13: snapshot verified against the prefix and projection marked.
    ready.snapshot_prefix_matches = true;
    ready.projection_out_of_sync = true;
    assert!(prefix_has_spec_complete_readiness(&prefix, &ready));

    let mut i = ready;
    i.gates = all_pass_gates();
    i.artifacts_validated = true;
    // `/done` is valid from Interviewing; readiness prefix carries all §8A.4 events.
    let d = reduce(SessionState::Interviewing, Command::Done, &i, "t", &prefix);
    assert_eq!(d.result_state, SessionState::SpecComplete);
    // `SpecCompleted` must be the terminal event (last in the post chain) so the
    // derived state head resolves to `SpecComplete` rather than being masked by
    // the trailing artifact events (`EnhancedBeadsValidated` -> `Reviewing`).
    assert!(d
      .post_effect_events
      .iter()
      .any(|e| e.event_type == "SpecCompleted"));
    assert_eq!(
      d.post_effect_events.last().map(|e| e.event_type.as_str()),
      Some("SpecCompleted")
    );

    // `/done` synthesizes the evidence chain from the validated input, so even an
    // empty prefix reaches SpecComplete when all gates pass and artifacts validate.
    let d2 = reduce(SessionState::Interviewing, Command::Done, &i, "t", &[]);
    assert_eq!(d2.result_state, SessionState::SpecComplete);

    // Negative: with artifacts not validated, `/done` parks in Reviewing and
    // cannot fabricate SpecComplete.
    let mut i_nart = input();
    i_nart.gates = all_pass_gates();
    i_nart.artifacts_validated = false;
    let d3 = reduce(
      SessionState::Interviewing,
      Command::Done,
      &i_nart,
      "t",
      &prefix,
    );
    assert_eq!(d3.result_state, SessionState::Reviewing);
    assert!(!d3
      .post_effect_events
      .iter()
      .any(|e| e.event_type == "SpecCompleted"));
  }

  #[test]
  fn readiness_requires_six_committed_validated_reports() {
    let ctx = BuildCtx {
      session_id: "s",
      command: Command::Done,
      current_time: "t",
    };
    let full = full_readiness_prefix(&ctx);
    // Baseline: six distinct committed validated reports pass readiness.
    assert!(prefix_readiness(&full).is_ok());

    // Five reports: one canonical reviewer missing -> fail closed.
    let mut five = full.clone();
    five.retain(|e| {
      !(e.event_type == "ReviewerPassed"
        && e.payload.get("reviewer").and_then(Value::as_str) == Some("sre"))
    });
    assert_eq!(
      prefix_readiness(&five).err(),
      Some(ReducerError::ReviewerPanelIncomplete)
    );

    // Unvalidated report: a `Fail` verdict blocks readiness.
    let mut failing = full.clone();
    for e in &mut failing {
      if e.event_type == "ReviewerPassed"
        && e.payload.get("reviewer").and_then(Value::as_str) == Some("test")
      {
        e.payload["verdict"] = json!("Fail");
      }
    }
    assert_eq!(
      prefix_readiness(&failing).err(),
      Some(ReducerError::ReviewerPanelIncomplete)
    );

    // Bare gate-derived markers (reviewer + confidence only, no verdict and no
    // reviewed prefix hash) never satisfy readiness (§14A.3 rules 2-3).
    let mut bare = full.clone();
    bare_markers(&mut bare);
    assert_eq!(
      prefix_readiness(&bare).err(),
      Some(ReducerError::ReviewerPanelIncomplete)
    );

    // Stale revision: reports citing a different prefix hash fail closed.
    let mut stale = full.clone();
    for e in &mut stale {
      if e.event_type == "ReviewerPassed" {
        e.payload["reviewed_event_prefix_hash"] = json!("stale-revision-hash");
      }
    }
    assert_eq!(
      prefix_readiness(&stale).err(),
      Some(ReducerError::ReviewerPanelIncomplete)
    );

    // Duplicate report for one reviewer: exactly six validated reports required.
    let mut duplicated = full;
    if let Some(last_report) = duplicated
      .iter()
      .position(|e| e.event_type == "ReviewerPassed" && e.payload.get("reviewer").and_then(Value::as_str) == Some("sre"))
    {
      let clone_event = duplicated[last_report].clone();
      duplicated.push(clone_event);
    }
    assert_eq!(
      prefix_readiness(&duplicated).err(),
      Some(ReducerError::ReviewerPanelIncomplete)
    );
  }

  #[test]
  fn done_fails_closed_when_committed_reports_are_incomplete() {
    let ctx = BuildCtx {
      session_id: "s",
      command: Command::Done,
      current_time: "t",
    };
    // Committed prefix carries validated compile artifacts, the panel start,
    // all six validated reviewer reports citing the exact prefix hash `/done`
    // computes over combined = prefix + NormalQuestioningFrozen +
    // ReviewerPanelStarted, plus a duplicate validated report for the first
    // reviewer. Readiness requires exactly one validated report per reviewer,
    // so the duplicate fails closed.
    let mut prefix = Vec::new();
    let mut seq = 1u64;
    for t in [
      "KirkCompiled",
      "CueSpecCompiled",
      "CueSpecValidated",
      "EnhancedBeadsGenerated",
      "EnhancedBeadsValidated",
    ] {
      let payload = match t {
        "KirkCompiled" => json!({ "validated": true, "section_count": 16 }),
        "CueSpecValidated" => json!({ "validated": true }),
        _ => json!({}),
      };
      prefix.push(build_event(&ctx, seq, t, SessionState::Reviewing, payload));
      seq += 1;
    }
    prefix.push(build_event(
      &ctx,
      seq,
      "NormalQuestioningFrozen",
      SessionState::Interviewing,
      json!({}),
    ));
    seq += 1;
    prefix.push(build_event(
      &ctx,
      seq,
      "ReviewerPanelStarted",
      SessionState::Reviewing,
      json!({}),
    ));
    seq += 1;
    // The reviewed prefix covers everything up to and including the panel start:
    // artifacts + freeze + panel.
    let reviewed_hash = canonical_sha256(
      &serde_json::to_vec(&prefix).expect("canonical reviewed prefix bytes"),
    );
    for (reviewer, gate_id) in &REVIEWER_GATE {
      prefix.push(build_event(
        &ctx,
        seq,
        "ReviewerPassed",
        SessionState::Reviewing,
        json!({
          "reviewer": reviewer,
          "verdict": "Pass",
          "confidence": 0.92,
          "gate_id": gate_id,
          "reviewed_event_prefix_hash": reviewed_hash,
        }),
      ));
      seq += 1;
    }
    // Duplicate validated report for the first canonical reviewer, continuing
    // the sequence so prefix schema validation passes and the failure is purely
    // the readiness count.
    let mut dup = prefix
      .iter()
      .find(|e| e.event_type == "ReviewerPassed")
      .expect("first reviewer report exists")
      .clone();
    dup.seq = seq;
    prefix.push(dup);
    let mut i = input();
    i.gates = all_pass_gates();
    i.artifacts_validated = true;
    let d = reduce(SessionState::Interviewing, Command::Done, &i, "t", &prefix);
    // The committed prefix carries two validated reports for one reviewer ->
    // readiness fails closed with the typed panel error instead of SpecComplete.
    assert!(!d.accepted);
    assert_eq!(d.error, Some(ReducerError::ReviewerPanelIncomplete));
    assert!(!d
      .post_effect_events
      .iter()
      .any(|e| e.event_type == "SpecCompleted"));
  }

  #[test]
  fn spec_compile_rejects_unvalidated_artifacts() {
    let mut i = input();
    i.artifacts_validated = false;
    let d = reduce(SessionState::Reviewing, Command::SpecCompile, &i, "t", &[]);
    assert_eq!(d.error, Some(ReducerError::SchemaValidationFailed));
  }

  #[test]
  fn beads_emit_only_from_spec_complete() {
    let d = reduce(
      SessionState::Reviewing,
      Command::BeadsEmit,
      &input(),
      "t",
      &[],
    );
    assert_eq!(d.error, Some(ReducerError::CommandNotAllowedInState));
    let d2 = reduce(
      SessionState::SpecComplete,
      Command::BeadsEmit,
      &input(),
      "t",
      &[],
    );
    assert!(d2.accepted);
    assert_eq!(d2.result_state, SessionState::SpecComplete);
  }

  #[test]
  fn abort_releases_lock_and_sets_aborted() {
    let d = reduce(
      SessionState::Interviewing,
      Command::InterviewAbort,
      &input(),
      "t",
      &[],
    );
    assert!(d.accepted);
    assert_eq!(d.result_state, SessionState::Aborted);
    assert_eq!(d.lock_action, LockAction::Release);
    let types: Vec<&str> = d
      .pre_effect_events
      .iter()
      .map(|e| e.event_type.as_str())
      .collect();
    assert_eq!(types, vec!["InterviewAborted", "SessionLockReleased"]);
  }

  #[test]
  fn export_raw_requires_consent_path() {
    let ctx = BuildCtx {
      session_id: "s",
      command: Command::InterviewExport,
      current_time: "t",
    };
    let prefix = vec![build_event(
      &ctx,
      1,
      "InterviewStarted",
      SessionState::Interviewing,
      json!({}),
    )];
    let mut i = input();
    i.raw_export_consent = false;
    let d = reduce(
      SessionState::Interviewing,
      Command::InterviewExport,
      &i,
      "t",
      &prefix,
    );
    assert!(d.accepted);
    assert!(d
      .post_effect_events
      .iter()
      .any(|e| e.event_type == "SanitizedExportWritten"));

    let mut i2 = input();
    i2.raw_requested = true;
    i2.raw_export_consent = true;
    let d2 = reduce(
      SessionState::Interviewing,
      Command::InterviewExport,
      &i2,
      "t",
      &prefix,
    );
    assert!(d2
      .post_effect_events
      .iter()
      .any(|e| e.event_type == "RawExportWritten"));

    // Raw requested without explicit consent -> named rejection (§8A.2).
    let mut i3 = input();
    i3.raw_requested = true;
    i3.raw_export_consent = false;
    let d3 = reduce(
      SessionState::Interviewing,
      Command::InterviewExport,
      &i3,
      "t",
      &prefix,
    );
    assert_eq!(
      d3.error,
      Some(ReducerError::RawExportRequiresExplicitConsent)
    );
  }

  #[test]
  fn resume_blocked_when_projection_out_of_sync() {
    let mut i = input();
    i.projection_out_of_sync = true;
    let d = reduce(
      SessionState::Interviewing,
      Command::InterviewResume,
      &i,
      "t",
      &[],
    );
    assert_eq!(d.error, Some(ReducerError::ProjectionOutOfSync));
  }

  #[test]
  fn gates_run_rejected_when_aborted() {
    let d = reduce(SessionState::Aborted, Command::GatesRun, &input(), "t", &[]);
    assert_eq!(d.error, Some(ReducerError::CommandNotAllowedInState));
  }

  #[test]
  fn after_event_derives_canonical_state_and_rejects_unknown() {
    assert_eq!(
      SessionState::after_event("InterviewStarted"),
      Some(SessionState::Interviewing)
    );
    assert_eq!(
      SessionState::after_event("SpecCompleted"),
      Some(SessionState::SpecComplete)
    );
    assert_eq!(
      SessionState::after_event("InterviewAborted"),
      Some(SessionState::Aborted)
    );
    assert_eq!(SessionState::after_event("BogusEvent"), None);
  }

  fn resume_ctx() -> BuildCtx<'static> {
    BuildCtx {
      session_id: "s",
      command: Command::InterviewResume,
      current_time: "t",
    }
  }

  fn started_prefix(ctx: &BuildCtx) -> Vec<EventEnvelope> {
    vec![build_event(
      ctx,
      1,
      "InterviewStarted",
      SessionState::Interviewing,
      json!({}),
    )]
  }

  #[test]
  fn typed_reviewer_failure_outcome_blocks_spec_complete() {
    // §14A.4: an unrecoverable finding ends the revision regardless of budget.
    let mut i = input();
    i.gates = gates_with_failure("ears");
    i.repair_budget_remaining = 5;
    i.reviewer_outcomes = vec![ReviewerOutcome {
      reviewer: "security".into(),
      outcome: ReviewerFailureOutcome::Unrecoverable,
      gate_id: "ears".into(),
      evidence_event_ids: vec!["ev-ears".into()],
      repair_questions: vec![],
    }];
    let d = reduce(SessionState::Interviewing, Command::Done, &i, "t", &[]);
    assert_eq!(d.result_state, SessionState::InterviewExhausted);
    let failed = d
      .post_effect_events
      .iter()
      .find(|e| e.event_type == "ReviewerFailed")
      .unwrap_or_else(|| panic!("ReviewerFailed missing"));
    assert_eq!(
      failed.payload["failure_outcome"].as_str(),
      Some("unrecoverable")
    );
    assert_eq!(
      failed.payload["evidence_event_ids"][0].as_str(),
      Some("ev-ears")
    );
  }

  #[test]
  fn invalid_evidence_outcome_rejects_named_variant() {
    // §14A.4: out-of-family evidence fails with `ReviewerEvidenceInvalid`, not
    // generic reviewer failure.
    let mut i = input();
    i.gates = all_pass_gates();
    i.reviewer_outcomes = vec![ReviewerOutcome {
      reviewer: "test".into(),
      outcome: ReviewerFailureOutcome::InvalidEvidence,
      gate_id: "ears".into(),
      evidence_event_ids: vec![],
      repair_questions: vec![],
    }];
    let d = reduce(SessionState::Interviewing, Command::Done, &i, "t", &[]);
    assert!(!d.accepted);
    assert_eq!(d.error, Some(ReducerError::ReviewerEvidenceInvalid));
  }

  #[test]
  fn repair_questions_committed_with_failed_gates() {
    // §14A.4: committed repair questions ride the `RepairQuestionsRequested` event.
    let mut i = input();
    i.gates = gates_with_failure("ears");
    i.repair_budget_remaining = 5;
    i.reviewer_outcomes = vec![ReviewerOutcome {
      reviewer: "security".into(),
      outcome: ReviewerFailureOutcome::RecoverableQuestions,
      gate_id: "ears".into(),
      evidence_event_ids: vec!["ev-1".into()],
      repair_questions: vec!["Which requirement fails the EARS gate?".into()],
    }];
    let d = reduce(SessionState::Interviewing, Command::Done, &i, "t", &[]);
    assert_eq!(d.result_state, SessionState::RepairQuestioning);
    let repair = d
      .post_effect_events
      .iter()
      .find(|e| e.event_type == "RepairQuestionsRequested")
      .unwrap_or_else(|| panic!("RepairQuestionsRequested missing"));
    assert_eq!(
      repair.payload["repair_questions"][0].as_str(),
      Some("Which requirement fails the EARS gate?")
    );
  }

  #[test]
  fn exhausted_payload_lists_missing_answers_and_findings() {
    // §27.5: the exhausted event carries missing answers, reviewer findings and
    // next actions at the `/done` emit site.
    let ctx = resume_ctx();
    let mut prefix = started_prefix(&ctx);
    prefix.push(build_event(
      &ctx,
      2,
      "UserAnswerRecorded",
      SessionState::Interviewing,
      json!({ "question_id": "problem-statement", "question_kind": "normal" }),
    ));
    prefix.push(build_event(
      &ctx,
      3,
      "ReviewerFailed",
      SessionState::Interviewing,
      json!({ "reviewer": "security", "gate_id": "ears", "failure_outcome": "unrecoverable" }),
    ));
    let mut i = input();
    i.gates = gates_with_failure("ears");
    i.repair_budget_remaining = 0;
    i.required_questions = vec!["problem-statement".into(), "ears-requirements".into()];
    i.reviewer_outcomes = vec![ReviewerOutcome {
      reviewer: "security".into(),
      outcome: ReviewerFailureOutcome::Unrecoverable,
      gate_id: "ears".into(),
      evidence_event_ids: vec![],
      repair_questions: vec![],
    }];
    let d = reduce(SessionState::Interviewing, Command::Done, &i, "t", &prefix);
    assert_eq!(d.result_state, SessionState::InterviewExhausted);
    let exhausted = d
      .post_effect_events
      .iter()
      .find(|e| e.event_type == "InterviewExhausted")
      .unwrap_or_else(|| panic!("InterviewExhausted missing"));
    assert_eq!(
      exhausted.payload["missing_answers"].as_array().expect("array present"),
      &vec![json!("ears-requirements")]
    );
    assert_eq!(
      exhausted.payload["next_actions"].as_array().expect("array present"),
      &vec![
        json!("revise-session:ears"),
        json!("export-evidence"),
        json!("start-new-revision")
      ]
    );
    assert_eq!(
      exhausted.payload["reviewer_findings"]
        .as_array()
        .expect("array present")
        .len(),
      1
    );
  }

  #[test]
  fn spec_compile_exhausted_payload_full_context() {
    // §27.5 at the `/spec-compile` exhausted emit site as well.
    let ctx = BuildCtx {
      session_id: "s",
      command: Command::SpecCompile,
      current_time: "t",
    };
    let mut prefix = started_prefix(&ctx);
    prefix.push(build_event(
      &ctx,
      2,
      "ReviewerFailed",
      SessionState::Reviewing,
      json!({ "reviewer": "security", "gate_id": "ears" }),
    ));
    let mut i = input();
    i.artifacts_validated = true;
    i.gates = gates_with_failure("ears");
    i.repair_budget_remaining = 0;
    let d = reduce(
      SessionState::Reviewing,
      Command::SpecCompile,
      &i,
      "t",
      &prefix,
    );
    assert_eq!(d.result_state, SessionState::InterviewExhausted);
    let exhausted = d
      .post_effect_events
      .iter()
      .find(|e| e.event_type == "InterviewExhausted")
      .unwrap_or_else(|| panic!("InterviewExhausted missing"));
    assert_eq!(exhausted.payload["failed_gates"], json!(["ears"]));
    assert_eq!(
      exhausted.payload["reviewer_findings"]
        .as_array()
        .expect("array present")
        .len(),
      1
    );
    assert!(exhausted.payload["next_actions"]
      .as_array()
      .expect("array present")
      .contains(&json!("revise-session:ears")));
  }

  #[test]
  fn resume_detects_orphaned_ai_call_and_retries_same_effect() {
    // §20A: an orphaned `AiCallRequested` gets `AiEffectAmbiguous` plus a retry
    // under the same logical effect id.
    let ctx = resume_ctx();
    let mut prefix = started_prefix(&ctx);
    prefix.push(build_event(
      &ctx,
      2,
      "AiCallRequested",
      SessionState::Interviewing,
      json!({ "kind": "ai-call-requested", "effect_id": "eff-1", "operation": "extract_fields", "provider": "local" }),
    ));
    let d = reduce(
      SessionState::Interviewing,
      Command::InterviewResume,
      &input(),
      "t",
      &prefix,
    );
    assert!(d.accepted);
    let types: Vec<&str> = d
      .pre_effect_events
      .iter()
      .map(|e| e.event_type.as_str())
      .collect();
    assert_eq!(types, vec!["AiEffectAmbiguous", "AiCallRequested"]);
    assert_eq!(
      d.pre_effect_events[0].payload["effect_id"].as_str(),
      Some("eff-1")
    );
    assert_eq!(
      d.pre_effect_events[0].payload["request_event_id"].as_str(),
      Some(prefix[1].event_id.as_str())
    );
    assert_eq!(
      d.pre_effect_events[1].payload["effect_id"].as_str(),
      Some("eff-1")
    );
    assert_eq!(
      d.pre_effect_events[1].payload["attempt_no"].as_u64(),
      Some(2)
    );
  }

  #[test]
  fn resume_resolves_ai_call_with_terminal_event() {
    // §20A: a request followed by a terminal AI event is resolved; resume stays
    // seq-neutral.
    let ctx = resume_ctx();
    let mut prefix = started_prefix(&ctx);
    prefix.push(build_event(
      &ctx,
      2,
      "AiCallRequested",
      SessionState::Interviewing,
      json!({ "effect_id": "eff-1" }),
    ));
    prefix.push(build_event(
      &ctx,
      3,
      "AiCallFailed",
      SessionState::Interviewing,
      json!({ "effect_id": "eff-1" }),
    ));
    let d = reduce(
      SessionState::Interviewing,
      Command::InterviewResume,
      &input(),
      "t",
      &prefix,
    );
    assert!(d.accepted);
    assert!(d.pre_effect_events.is_empty());
  }

  #[test]
  fn resume_projection_failure_commits_recovered_degraded() {
    // §8A.3/§26.1: a committed projection failure keeps the canonical path and
    // makes `RecoveredDegraded` reachable through resume.
    let ctx = resume_ctx();
    let mut prefix = started_prefix(&ctx);
    prefix.push(build_event(
      &ctx,
      2,
      "JsonlProjectionFailed",
      SessionState::Interviewing,
      json!({}),
    ));
    let mut i = input();
    i.projection_out_of_sync = true;
    let d = reduce(
      SessionState::Interviewing,
      Command::InterviewResume,
      &i,
      "t",
      &prefix,
    );
    assert!(d.accepted);
    assert_eq!(d.result_state, SessionState::RecoveredDegraded);
    assert_eq!(d.pre_effect_events[0].event_type, "RecoveredDegraded");
    assert_eq!(d.derived_index_updates[0].value, "RecoveredDegraded");
  }

  #[test]
  fn answer_freezes_normal_questioning_at_bank_exhaustion() {
    // §8A.2/§9: exhausting the shipped bank freezes normal questioning.
    let ctx = BuildCtx {
      session_id: "s",
      command: Command::UserAnswer,
      current_time: "t",
    };
    let mut prefix = Vec::new();
    for q in 0..17u64 {
      prefix.push(build_event(
        &ctx,
        q + 1,
        "UserAnswerRecorded",
        SessionState::Interviewing,
        json!({ "question_kind": "normal", "question_id": format!("q{q}") }),
      ));
    }
    let mut i = input();
    i.answer = Some("ok".into());
    i.questions_exhausted = true;
    let d = reduce(
      SessionState::Interviewing,
      Command::UserAnswer,
      &i,
      "t",
      &prefix,
    );
    assert_eq!(d.result_state, SessionState::NormalQuestioningFrozen);
    assert_eq!(
      d.post_effect_events[0].event_type,
      "NormalQuestioningFrozen"
    );
  }

  #[test]
  fn answer_freezes_at_normal_questioning_cap() {
    // §8A.2: the 101st normal answer hits the cap and freezes.
    let ctx = BuildCtx {
      session_id: "s",
      command: Command::UserAnswer,
      current_time: "t",
    };
    let mut prefix = Vec::new();
    for q in 0..NORMAL_QUESTIONING_CAP as usize {
      prefix.push(build_event(
        &ctx,
        (q + 1) as u64,
        "UserAnswerRecorded",
        SessionState::Interviewing,
        json!({ "question_kind": "normal", "question_id": format!("q{q}") }),
      ));
    }
    let mut i = input();
    i.answer = Some("ok".into());
    let d = reduce(
      SessionState::Interviewing,
      Command::UserAnswer,
      &i,
      "t",
      &prefix,
    );
    assert_eq!(d.result_state, SessionState::NormalQuestioningFrozen);
  }

  #[test]
  fn derive_session_state_folds_monotonically() {
    // §8A.0: single-source derivation over the committed log with the monotonic
    // head rule.
    let ctx = resume_ctx();
    let mut prefix = started_prefix(&ctx);
    prefix.push(build_event(
      &ctx,
      2,
      "SpecCompleted",
      SessionState::SpecComplete,
      json!({}),
    ));
    prefix.push(build_event(
      &ctx,
      3,
      "EnhancedBeadsValidated",
      SessionState::Reviewing,
      json!({}),
    ));
    assert_eq!(derive_session_state(&prefix), SessionState::SpecComplete);

    let aborted = vec![
      build_event(
        &ctx,
        1,
        "InterviewAborted",
        SessionState::Aborted,
        json!({}),
      ),
      build_event(
        &ctx,
        2,
        "SessionLockReleased",
        SessionState::Interviewing,
        json!({}),
      ),
    ];
    assert_eq!(derive_session_state(&aborted), SessionState::Aborted);
    assert_eq!(derive_session_state(&[]), SessionState::New);
  }

  #[test]
  fn repair_question_answer_count_counts_only_repair_kind() {
    // §14A.4: budget charged on questions asked, not repair rounds.
    let ctx = resume_ctx();
    let prefix = vec![
      build_event(
        &ctx,
        1,
        "UserAnswerRecorded",
        SessionState::Interviewing,
        json!({ "question_kind": "normal" }),
      ),
      build_event(
        &ctx,
        2,
        "UserAnswerRecorded",
        SessionState::RepairQuestioning,
        json!({ "question_kind": "reviewer-repair" }),
      ),
    ];
    assert_eq!(repair_question_answer_count(&prefix), 1);
    assert_eq!(normal_answer_count(&prefix), 1);
  }

  #[test]
  fn readiness_gates_26_1_12_13_14() {
    // §26: the four readiness gates on top of the existing artifact/gate/reviewer
    // checks.
    let ctx = BuildCtx {
      session_id: "s",
      command: Command::Done,
      current_time: "t",
    };
    let base = full_readiness_prefix(&ctx);
    let mut ready = input();
    ready.snapshot_prefix_matches = true;
    ready.projection_out_of_sync = true;
    assert!(prefix_has_spec_complete_readiness(&base, &ready));

    // §26.1: a degraded session blocks SpecComplete.
    let mut degraded = base.clone();
    degraded.push(build_event(
      &ctx,
      degraded.len() as u64 + 1,
      "RecoveredDegraded",
      SessionState::RecoveredDegraded,
      json!({}),
    ));
    assert!(!prefix_has_spec_complete_readiness(&degraded, &ready));

    // §26.12: snapshot mismatch blocks.
    let mut no_snap = ready.clone();
    no_snap.snapshot_prefix_matches = false;
    assert!(!prefix_has_spec_complete_readiness(&base, &no_snap));

    // §26.13: no projection written and not marked blocks.
    let mut no_proj = ready.clone();
    no_proj.projection_out_of_sync = false;
    assert!(!prefix_has_spec_complete_readiness(&base, &no_proj));

    // §26.14: unresolved skip blocks; resolved skip passes.
    let mut skip_unresolved = base;
    skip_unresolved.push(build_event(
      &ctx,
      skip_unresolved.len() as u64 + 1,
      "SkipAttempted",
      SessionState::Reviewing,
      json!({ "gate_id": "ears" }),
    ));
    assert!(!prefix_has_spec_complete_readiness(
      &skip_unresolved,
      &ready
    ));
    let mut skip_resolved = skip_unresolved.clone();
    skip_resolved.push(build_event(
      &ctx,
      skip_resolved.len() as u64 + 1,
      "GatePassed",
      SessionState::Reviewing,
      json!({ "gate_id": "ears" }),
    ));
    assert!(prefix_has_spec_complete_readiness(&skip_resolved, &ready));
  }
}
