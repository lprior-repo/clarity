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

use crate::storage::fjall_event_store::event_kind_for;
use crate::storage::EventEnvelope;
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
  ReviewerFailed,
  SkipLimitExceeded,
  ArtifactGenerationIncomplete,
  RawExportRequiresExplicitConsent,
  BdKeyCollision,
  BdUnavailable,
  UnsafePathRejected,
  ProjectionOutOfSync,
  /// §14A.7 / §19A.5: a reviewer's verdict cites evidence that is structurally
  /// invalid (a passing gate cites no proving event). Surfaces the named variant
  /// instead of the bare `"invalid_evidence"` string the review checker returns.
  ReviewerEvidenceInvalid,
  /// §14A.7: a hard-gate pass cites evidence that cannot prove it (empty
  /// citation, or evidence outside the gate's allowed family). A hard failure
  /// that confidence, prose quality, or reviewer authority cannot override.
  GateEvidenceInvalid,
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
      Self::ReviewerFailed => "ReviewerFailed",
      Self::SkipLimitExceeded => "SkipLimitExceeded",
      Self::ArtifactGenerationIncomplete => "ArtifactGenerationIncomplete",
      Self::RawExportRequiresExplicitConsent => "RawExportRequiresExplicitConsent",
      Self::BdKeyCollision => "BdKeyCollision",
      Self::BdUnavailable => "BdUnavailable",
      Self::UnsafePathRejected => "UnsafePathRejected",
      Self::ProjectionOutOfSync => "ProjectionOutOfSync",
      Self::ReviewerEvidenceInvalid => "ReviewerEvidenceInvalid",
      Self::GateEvidenceInvalid => "GateEvidenceInvalid",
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
      | Self::ReviewerEvidenceInvalid
      | Self::GateEvidenceInvalid => 5,
      // §6A.2 row 4 — hard gate failure (gate threshold, reviewer panel, missing evidence).
      Self::GateScoreBelowThreshold | Self::ReviewerFailed => 4,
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
/// §14A.4 reviewer-repair budget, separate from the normal question bank.
pub const REVIEWER_REPAIR_CAP: u32 = 30;

/// One hard-gate outcome with the event ids that prove it (§14A.7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateResult {
  pub gate_id: String,
  pub passed: bool,
  pub evidence_event_ids: Vec<String>,
}

/// §14A.4 typed reviewer failure outcomes.
///
/// The review checker classifies each report into one of these; the reducer
/// commits the classification verbatim onto `ReviewerFailed` so the exhaustion
/// path is attributable.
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
  /// `prefix_has_spec_complete_readiness` separately verifies the committed
  /// prefix carries the proving evidence, so readiness is never self-certified.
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
    "kind": event_kind_for(event_type),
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

/// §8A.4: `SpecComplete` is reachable only when the same committed prefix
/// carries per-gate evidence for every required gate (§26.2–7) and six distinct
/// named reviewer passes each at or above the §14A.3 confidence floor.
#[must_use]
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
  // §8A.3 / §26.9 / §26.10: existence alone is not validation. The committed
  // `CueSpecValidated` and `EnhancedBeadsValidated` events must carry a real
  // `validated: true` payload and the `KirkCompiled` event must carry all 16
  // sections, so a fabricated or unvalidated compile/bead chain cannot satisfy
  // readiness.
  let has_validated_payload = |event_type: &str| {
    prefix.iter().any(|e| {
      e.event_type == event_type
        && e
          .payload
          .get("validated")
          .and_then(serde_json::Value::as_bool)
          == Some(true)
    })
  };
  let cue_validated = has_validated_payload("CueSpecValidated");
  let beads_validated = has_validated_payload("EnhancedBeadsValidated");
  let kirk_sections = prefix.iter().any(|e| {
    e.event_type == "KirkCompiled"
      && e
        .payload
        .get("section_count")
        .and_then(serde_json::Value::as_u64)
        .is_some_and(|n| n == 16)
  });
  if !cue_validated || !beads_validated || !kirk_sections {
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

/// §8A.2: the committed suffix after the most recent `UserAnswerRecorded`, or
/// the whole prefix when no answer is committed yet.
fn suffix_after_last_answer(prefix: &[EventEnvelope]) -> &[EventEnvelope] {
  prefix
    .iter()
    .rposition(|e| e.event_type == "UserAnswerRecorded")
    .map_or(prefix, |last| &prefix[last + 1..])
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

/// §8A.0: administrative event types that carry no session-state transition.
///
/// [`derive_session_state`] replays state transitions, so only events owning a
/// transition move the derived head. These administrative bookkeeping events —
/// committed answers, locks, gate runs, PME/compile/artifact events, exports,
/// projection writes, AI-call bookkeeping and phase markers — must not regress
/// a session out of `RepairQuestioning` (or any later state) back to
/// `Interviewing`. New bookkeeping event types belong in this list; the
/// reviewer-panel markers and `InterviewStarted` remain the sole sources of
/// `Reviewing` and `Interviewing`.
const ADMINISTRATIVE_DERIVATION_EVENTS: &[&str] = &[
  "UserAnswerRecorded",
  "SkipAttempted",
  "PhaseCompleted",
  "SessionLockAcquired",
  "SessionLockRefreshed",
  "SessionLockReleased",
  "GatePassed",
  "GateFailed",
  "GateRecheckRequested",
  "AiCallRequested",
  "AiCallFailed",
  "AiQuestionRecorded",
  "AiExtractionSucceeded",
  "AiReviewSucceeded",
  "AiSummarySucceeded",
  "AiJsonRepairSucceeded",
  "AiJsonRepairFailed",
  "AiEffectAmbiguous",
  "KirkCompiled",
  "CueSpecCompiled",
  "CueSpecValidated",
  "ArtifactCompileRequested",
  "RawExportRequested",
  "RawExportWritten",
  "SanitizedExportWritten",
  "JsonlProjectionWritten",
  "JsonlProjectionFailed",
  "BeadsGenerated",
  "BeadGenerationRequested",
  "EnhancedBeadsGenerated",
  "EnhancedBeadsValidated",
];

/// §8A.0: whether an event type drives the derived state head. Administrative
/// bookkeeping events do not; every other type falls through to the canonical
/// [`SessionState::after_event`] vocabulary, and unknown types yield `None`
/// there so they never move the head either.
#[must_use]
fn is_state_transition_event(event_type: &str) -> bool {
  !ADMINISTRATIVE_DERIVATION_EVENTS.contains(&event_type)
}

/// §8A.0 single-source state derivation.
///
/// Replay the committed log: fold the canonical event-type derivation over the
/// state-bearing events with the monotonic head rule ([`monotonic_state`]).
/// Administrative events (answers, locks, gates, compile/artifact/export
/// bookkeeping, AI-call bookkeeping, phase markers) never move the head, so a
/// valid `RepairQuestioning` prefix plus a committed answer stays
/// `RepairQuestioning` and reviewer-panel markers remain the source of
/// `Reviewing`. Shells use this instead of bespoke counters so every view
/// agrees on the session state.
#[must_use]
pub fn derive_session_state(prefix: &[EventEnvelope]) -> SessionState {
  monotonic_state(
    prefix
      .iter()
      .filter(|e| is_state_transition_event(&e.event_type))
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

fn cmd_resume(
  current: SessionState,
  input: &ValidatedInput,
  ctx: &BuildCtx,
  prefix: &[EventEnvelope],
) -> ReducerDecision {
  // Resume is rejected only from the absorbing Aborted state. SpecComplete is
  // resumable: the pause-plan flow resumes a compiled session to run
  // compile/beads/emit (§8A.2).
  if current == SessionState::Aborted {
    return ReducerDecision::reject(current, ReducerError::CommandNotAllowedInState);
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
  append_orphaned_ai_effect_recovery(&mut d, ctx, current, prefix, &mut seq);
  d
}

/// §20A: for every committed `AiCallRequested` with no following terminal AI
/// event, append an `AiEffectAmbiguous` recovery event and, while the attempt
/// budget allows, a retry `AiCallRequested` under the same logical effect id.
fn append_orphaned_ai_effect_recovery(
  d: &mut ReducerDecision,
  ctx: &BuildCtx,
  current: SessionState,
  prefix: &[EventEnvelope],
  seq: &mut u64,
) {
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
    let attempts = u32::try_from(
      prefix
        .iter()
        .filter(|e| e.event_type == "AiCallRequested")
        .filter(|e| {
          e.payload
            .get("effect_id")
            .and_then(Value::as_str)
            .is_some_and(|id| id == effect_id)
        })
        .count(),
    )
    .unwrap_or(u32::MAX);
    d.pre_effect_events.push(build_event(
      ctx,
      *seq,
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
    *seq += 1;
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
        *seq,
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
      *seq += 1;
    }
  }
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
  // §9/§14A.4: the reviewer-repair budget caps repair answers. Count committed
  // repair-kind answers on the full prefix; once the budget is spent, answering
  // is no longer allowed in `RepairQuestioning`.
  if current == SessionState::RepairQuestioning
    && repair_question_answer_count(prefix) >= REVIEWER_REPAIR_CAP
  {
    return ReducerDecision::reject(current, ReducerError::CommandNotAllowedInState);
  }
  let answer = input.answer.clone().unwrap_or_default();
  if answer.trim().is_empty() {
    return ReducerDecision::reject(current, ReducerError::InputTooLarge);
  }
  let mut d = ReducerDecision::accept(current, LockAction::None);
  let payload = input
    .answer_payload
    .clone()
    .unwrap_or_else(|| json!({ "answer": answer.trim() }));
  let mut seq = next_base_seq(prefix);
  let mut answer_event = build_event(ctx, seq, "UserAnswerRecorded", current, payload);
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
  // bank) freezes normal questioning; the reviewer panel takes over on `/done`.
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
  }
  d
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

/// §8A.2 idempotency: true when a reviewer-repair answer is committed after
/// the latest `RepairQuestionsRequested` in the prefix. `/done` from
/// `RepairQuestioning` re-routes only on fresh repair evidence; without it the
/// decision is a no-op so repeated compiles stay byte-stable.
#[must_use]
fn has_repair_answer_after_latest_request(prefix: &[EventEnvelope]) -> bool {
  let Some(request_idx) = prefix
    .iter()
    .rposition(|e| e.event_type == "RepairQuestionsRequested")
  else {
    return false;
  };
  prefix[request_idx + 1..].iter().any(|e| {
    e.event_type == "UserAnswerRecorded"
      && e.payload.get("question_kind").and_then(Value::as_str) == Some("reviewer-repair")
  })
}

fn cmd_done(
  current: SessionState,
  input: &ValidatedInput,
  ctx: &BuildCtx,
  prefix: &[EventEnvelope],
) -> ReducerDecision {
  if !matches!(
    current,
    SessionState::Interviewing
      | SessionState::RepairQuestioning
      | SessionState::NormalQuestioningFrozen
  ) {
    return ReducerDecision::reject(current, ReducerError::CommandNotAllowedInState);
  }
  // §8A.2 idempotency: from `RepairQuestioning`, `/done` re-routes only when a
  // repair answer follows the latest `RepairQuestionsRequested`. Without fresh
  // repair evidence it is a no-op, so a repeated compile cannot duplicate the
  // repair chain or fabricate a terminal chain.
  if current == SessionState::RepairQuestioning && !has_repair_answer_after_latest_request(prefix) {
    return ReducerDecision::accept(current, LockAction::None);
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
    route_failed_gates(&mut d, ctx, current, input, prefix, &failed, &mut seq);
    return d;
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
  emit_terminal_chain(&mut d, ctx, current, &mut seq, input, prefix);

  // §8A.4: SpecComplete only when artifacts are compiled/validated AND the
  // combined prefix carries full readiness (gates + reviewers + artifacts + beads).
  let mut combined = prefix.to_vec();
  combined.extend(d.pre_effect_events.iter().cloned());
  combined.extend(d.post_effect_events.iter().cloned());
  if input.artifacts_validated && prefix_has_spec_complete_readiness(&combined, input) {
    d.result_state = SessionState::SpecComplete;
    // Append `SpecCompleted` to the END of the post chain so it is the last
    // state-bearing event; otherwise `EnhancedBeadsValidated` (which derives
    // `Reviewing`) would sit after it and mask the terminal state head.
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
  d
}

/// §26.2–7 / §14A.4: route a failed-gate completion. Emit one `GateFailed` per
/// failing gate, record its owning reviewer's typed failure outcome, then end
/// the revision (exhausted) or route to repair questioning by repair budget.
// The failed-gate routing needs the decision, build context, state, validated
// input, committed prefix, failing ids, and the mutable seq; the param count
// exceeds the pedantic threshold by two.
#[allow(clippy::too_many_arguments)]
fn route_failed_gates(
  d: &mut ReducerDecision,
  ctx: &BuildCtx,
  current: SessionState,
  input: &ValidatedInput,
  prefix: &[EventEnvelope],
  failed: &[&str],
  seq: &mut u64,
) {
  for gid in failed {
    d.post_effect_events.push(build_event(
      ctx,
      *seq,
      "GateFailed",
      current,
      json!({ "gate_id": gid }),
    ));
    *seq += 1;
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
        *seq,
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
      *seq += 1;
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
      *seq,
      "InterviewExhausted",
      SessionState::InterviewExhausted,
      interview_exhausted_payload(input, prefix, failed),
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
      *seq,
      "RepairQuestionsRequested",
      SessionState::RepairQuestioning,
      json!({ "failed_gates": failed, "repair_questions": repair_questions }),
    ));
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
  _prefix: &[EventEnvelope],
) {
  // §14A.3: six distinct named reviewers, confidence derived from the gate each
  // owns; readiness only accepts passes at or above the 0.75 floor.
  for (reviewer, gate_id) in REVIEWER_GATE {
    d.post_effect_events.push(build_event(
      ctx,
      *seq,
      "ReviewerPassed",
      current,
      json!({
        "reviewer": reviewer,
        "confidence": input.reviewer_confidence(reviewer),
        "gate_id": gate_id,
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
  // `prefix_has_spec_complete_readiness` sees real validation evidence rather than
  // bare existence (§8A.3). `enrich_reducer_event` later overlays hashes.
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
    // §26.10: readiness consumes a real `validated: true` payload for the bead
    // chain, mirroring the `CueSpecValidated` stamp (§8A.3).
    let payload = match t {
      "EnhancedBeadsValidated" => json!({ "validated": input.artifacts_validated }),
      _ => json!({}),
    };
    d.post_effect_events
      .push(build_event(ctx, *seq, t, current, payload));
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

/// §14A.7: the event families capable of proving each hard gate. A `GatePassed`
/// citing evidence outside its gate's family, or no evidence at all, is a
/// `GateEvidenceInvalid` hard failure.
fn gate_evidence_families(gid: &str) -> &'static [&'static str] {
  // `UserAnswerRecorded` is the universal interview evidence: §26.8 proves
  // required-fields/kirk16 against the full answer set, and §12 proves pme
  // against the answers backing VORP/antithesis/straw-man. Gate-specific event
  // types are accepted alongside so a citation from a dedicated proving event
  // (e.g. `KirkCompiled`, `PmeVorpScored`) is also valid.
  match gid {
    "required-fields" | "antithesis" | "ears" => &["UserAnswerRecorded"],
    "vorp" => &["UserAnswerRecorded", "PmeVorpScored"],
    "straw-man" => &["UserAnswerRecorded", "ArtifactCompileRequested"],
    "hole-punching" => &["UserAnswerRecorded", "PmeFailureCategoriesMapped"],
    "kirk16" => &["UserAnswerRecorded", "KirkCompiled"],
    "pme" => &[
      "UserAnswerRecorded",
      "PmeVorpScored",
      "PmeFailureCategoriesMapped",
      "PmeHumanLimitationsModeled",
      "PmeCdiEvidenceRecorded",
      "PmeNfrTradeoffsRecorded",
    ],
    "cue-spec" => &["CueSpecValidated"],
    "enhanced-bead" => &["EnhancedBeadsValidated"],
    _ => &[],
  }
}

/// §14A.7: validate one gate's evidence citation. A passing gate must cite
/// non-empty evidence, and every cited id that resolves to a committed event
/// must belong to the gate's evidence family. Returns `Some(GateEvidenceInvalid)`
/// on violation, `None` when the citation is acceptable.
fn gate_evidence_invalid(
  gid: &str,
  evidence_event_ids: &[String],
  prefix: &[EventEnvelope],
) -> Option<ReducerError> {
  if evidence_event_ids.is_empty() {
    return Some(ReducerError::GateEvidenceInvalid);
  }
  let families = gate_evidence_families(gid);
  if families.is_empty() {
    return None;
  }
  for id in evidence_event_ids {
    if let Some(ev) = prefix.iter().find(|e| &e.event_id == id) {
      if !families.contains(&ev.event_type.as_str()) {
        return Some(ReducerError::GateEvidenceInvalid);
      }
    }
  }
  None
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
  // §14A.7: a passing gate must cite proving evidence from its own family.
  for gate in input.gates.iter().filter(|g| g.passed) {
    if let Some(err) = gate_evidence_invalid(&gate.gate_id, &gate.evidence_event_ids, prefix) {
      return ReducerDecision::reject(current, err);
    }
  }
  // §8A.2 idempotency: a repeated `gates run` over an unchanged answer log must
  // not re-append the gate block. Locate the most recent answer, then check
  // whether the committed suffix immediately after it already carries this
  // exact gate sequence (same ids, same outcomes in order). When it does, the
  // decision is accepted with no new events so review replays stay stable even
  // though compile artifacts sit behind the gate block.
  let gate_count = input.gates.len();
  if gate_count > 0 {
    let suffix = suffix_after_last_answer(prefix);
    // Scan the suffix for any consecutive run of gate events that matches the
    // requested gate sequence. A prior `gates run` may sit behind a
    // NormalQuestioningFrozen marker or compile artifacts, so the matching run
    // need not start at the suffix head.
    let block_matches = suffix.windows(gate_count).any(|window| {
      window.iter().zip(input.gates.iter()).all(|(event, gate)| {
        let expected = if gate.passed {
          "GatePassed"
        } else {
          "GateFailed"
        };
        event.event_type == expected
          && event
            .payload
            .get("gate_id")
            .and_then(Value::as_str)
            .is_some_and(|id| id == gate.gate_id)
      })
    });
    if block_matches {
      return ReducerDecision::accept(current, LockAction::None);
    }
  }
  let mut d = ReducerDecision::accept(current, LockAction::None);
  d.shell_effects.push(ShellEffect::GateCalculation);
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
  // §8A.2 idempotency: a re-compile with no intervening answer must not
  // re-append the artifact block or its readiness/repair/PME events. Scan the
  // suffix after the most recent answer for the compile marker
  // `ArtifactCompileRequested`; a prior compile may sit behind gate events, so
  // the marker need not be at the suffix head. When present with no answer
  // after it, the compile is a no-op so review replays stay byte-stable.
  let compile_suffix = suffix_after_last_answer(prefix);
  let compile_already = compile_suffix
    .iter()
    .any(|e| e.event_type == "ArtifactCompileRequested");
  if compile_already {
    return ReducerDecision::accept(current, LockAction::None);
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
  // §8A.2 idempotency: a repeated `beads generate` over an unchanged answer log
  // must not re-append the bead block. When the suffix after the most recent
  // answer already carries a bead generation marker, the command is a no-op so
  // review replays stay byte-stable.
  let bead_suffix = suffix_after_last_answer(prefix);
  if bead_suffix
    .iter()
    .any(|e| e.event_type == "BeadGenerationRequested")
  {
    return ReducerDecision::accept(current, LockAction::None);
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
    // §26.10: stamp the real validation result so readiness cannot be satisfied
    // by event existence alone (mirrors the `CueSpecValidated` payload).
    json!({ "validated": input.artifacts_validated }),
  ));
  // §8A.4 readiness evaluated against the combined prefix (committed + this
  // arm's own post-effect batch) so a first-pass `/done` -> compile -> generate
  // flow can reach SpecComplete.
  let mut combined = prefix.to_vec();
  combined.extend(d.pre_effect_events.iter().cloned());
  combined.extend(d.post_effect_events.iter().cloned());
  if input.all_required_gates_pass() && prefix_has_spec_complete_readiness(&combined, input) {
    d.result_state = SessionState::SpecComplete;
    d.post_effect_events.push(build_event(
      ctx,
      seq,
      "SpecCompleted",
      SessionState::SpecComplete,
      json!({}),
    ));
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
        evidence_event_ids: vec!["ev-1".to_string()],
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

  /// Full canonical readiness prefix: five artifact events, six named reviewer
  /// passes at confidence >= 0.75, and one `GatePassed` per required gate.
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
      // (§8A.3 / §26.10): KirkCompiled carries all 16 sections, CueSpecValidated
      // and EnhancedBeadsValidated are validated.
      let payload = match t {
        "KirkCompiled" => json!({ "validated": true, "section_count": 16 }),
        "CueSpecValidated" | "EnhancedBeadsValidated" => json!({ "validated": true }),
        _ => json!({}),
      };
      prefix.push(build_event(ctx, seq, t, SessionState::Reviewing, payload));
      seq += 1;
    }
    for (reviewer, gate_id) in REVIEWER_GATE {
      prefix.push(build_event(
        ctx,
        seq,
        "ReviewerPassed",
        SessionState::Reviewing,
        json!({ "reviewer": reviewer, "confidence": 0.92, "gate_id": gate_id }),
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

  /// §26.10 mirrors §8A.3 for beads: readiness must see a real
  /// `validated: true` payload on `EnhancedBeadsValidated`, not bare event
  /// existence.
  #[test]
  fn beads_readiness_requires_validated_payload() {
    let ctx = BuildCtx {
      session_id: "s",
      command: Command::Done,
      current_time: "t",
    };
    let mut ready = input();
    // §26.12/§26.13: snapshot verified against the prefix and projection marked.
    ready.snapshot_prefix_matches = true;
    ready.projection_out_of_sync = true;
    // The stamped readiness prefix passes.
    assert!(prefix_has_spec_complete_readiness(
      &full_readiness_prefix(&ctx),
      &ready
    ));

    // Existence alone is not validation: bare, false, and non-bool payloads
    // must all fail readiness, exactly like the `CueSpecValidated` branch.
    for payload in [
      json!({}),
      json!({ "validated": false }),
      json!({ "validated": "yes" }),
    ] {
      let mut prefix = full_readiness_prefix(&ctx);
      for e in &mut prefix {
        if e.event_type == "EnhancedBeadsValidated" {
          e.payload = payload.clone();
        }
      }
      assert!(
        !prefix_has_spec_complete_readiness(&prefix, &ready),
        "EnhancedBeadsValidated with payload {payload} must not satisfy readiness"
      );
    }

    // §26.10: the terminal chain stamps the real result, so a failed validation
    // yields `validated: false` and cannot satisfy readiness.
    let mut bad = input();
    bad.gates = all_pass_gates();
    bad.artifacts_validated = false;
    let d = reduce(SessionState::Interviewing, Command::Done, &bad, "t", &[]);
    assert_eq!(
      d.post_effect_events
        .iter()
        .find(|e| e.event_type == "EnhancedBeadsValidated")
        .and_then(|e| e.payload.get("validated"))
        .and_then(Value::as_bool),
      Some(false)
    );
    assert_eq!(d.result_state, SessionState::Reviewing);
  }

  /// §26.10: the reducer's beads-generate arm stamps the real validation result
  /// onto `EnhancedBeadsValidated` so readiness can consume it.
  #[test]
  fn beads_generate_stamps_validated_payload() {
    let mut i = input();
    i.gates = all_pass_gates();
    i.artifacts_validated = true;
    let d = reduce(
      SessionState::Interviewing,
      Command::BeadsGenerate,
      &i,
      "t",
      &[],
    );
    assert!(d.accepted);
    assert_eq!(
      d.post_effect_events
        .iter()
        .find(|e| e.event_type == "EnhancedBeadsValidated")
        .and_then(|e| e.payload.get("validated"))
        .and_then(Value::as_bool),
      Some(true)
    );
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
      exhausted.payload["missing_answers"],
      json!(["ears-requirements"])
    );
    assert_eq!(
      exhausted.payload["next_actions"],
      json!([
        "revise-session:ears",
        "export-evidence",
        "start-new-revision"
      ])
    );
    assert_eq!(
      exhausted.payload["reviewer_findings"]
        .as_array()
        .map(Vec::len),
      Some(1)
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
        .map(Vec::len),
      Some(1)
    );
    assert!(exhausted.payload["next_actions"]
      .as_array()
      .is_some_and(|actions| actions.contains(&json!("revise-session:ears"))));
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
    for (seq, q) in (1..).zip(0..17) {
      prefix.push(build_event(
        &ctx,
        seq,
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
    for (seq, q) in (1..).zip(0..NORMAL_QUESTIONING_CAP) {
      prefix.push(build_event(
        &ctx,
        seq,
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

  /// §9/§14A.4: the reviewer-repair budget caps repair answers at
  /// [`REVIEWER_REPAIR_CAP`]: the 29th and 30th answers commit, the 31st is
  /// rejected, and normal-kind answers never consume the repair budget.
  #[test]
  fn repair_answer_cap_rejects_only_past_the_budget() {
    let ctx = BuildCtx {
      session_id: "s",
      command: Command::UserAnswer,
      current_time: "t",
    };
    let repair_answer = |seq: u64, n: usize| {
      build_event(
        &ctx,
        seq,
        "UserAnswerRecorded",
        SessionState::RepairQuestioning,
        json!({ "question_kind": "reviewer-repair", "question_id": format!("r{n}") }),
      )
    };
    let mut prefix = vec![build_event(
      &ctx,
      1,
      "InterviewStarted",
      SessionState::Interviewing,
      json!({}),
    )];
    for n in 0..28 {
      prefix.push(repair_answer(n as u64 + 2, n));
    }
    let mut i = input();
    i.answer = Some("repair answer".into());
    // 29th answer: 28 committed < 30 -> accepted.
    let d = reduce(
      SessionState::RepairQuestioning,
      Command::UserAnswer,
      &i,
      "t",
      &prefix,
    );
    assert!(d.accepted, "29th repair answer must commit");
    // 30th answer: 29 committed -> accepted.
    prefix.push(repair_answer(prefix.len() as u64 + 1, 28));
    let d = reduce(
      SessionState::RepairQuestioning,
      Command::UserAnswer,
      &i,
      "t",
      &prefix,
    );
    assert!(d.accepted, "30th repair answer must commit");
    // 31st answer: 30 committed -> rejected (§9 budget spent).
    prefix.push(repair_answer(prefix.len() as u64 + 1, 29));
    let d = reduce(
      SessionState::RepairQuestioning,
      Command::UserAnswer,
      &i,
      "t",
      &prefix,
    );
    assert!(!d.accepted);
    assert_eq!(d.error, Some(ReducerError::CommandNotAllowedInState));
    assert!(d.pre_effect_events.is_empty());

    // Normal-kind answers never consume the repair budget: with 30 normal
    // answers committed, a repair answer is still accepted.
    let mut normal = vec![build_event(
      &ctx,
      1,
      "InterviewStarted",
      SessionState::Interviewing,
      json!({}),
    )];
    for q in 0..u64::from(REVIEWER_REPAIR_CAP) {
      normal.push(build_event(
        &ctx,
        q + 2,
        "UserAnswerRecorded",
        SessionState::Interviewing,
        json!({ "question_kind": "normal", "question_id": format!("q{q}") }),
      ));
    }
    let d = reduce(
      SessionState::RepairQuestioning,
      Command::UserAnswer,
      &i,
      "t",
      &normal,
    );
    assert!(
      d.accepted,
      "repair answering must not be blocked by the normal budget"
    );
    assert_eq!(repair_question_answer_count(&normal), 0);
  }

  /// §8A.2 idempotency: `/done` from `RepairQuestioning` is a no-op until a
  /// repair answer follows the latest `RepairQuestionsRequested`; a fresh
  /// answer routes the existing gate completion or exhaustion and keeps the
  /// `RepairQuestionsRequested` wire shape the CLI enriches.
  #[test]
  fn done_from_repair_questioning_noops_until_repair_answer() {
    let ctx = BuildCtx {
      session_id: "s",
      command: Command::Done,
      current_time: "t",
    };
    let event =
      |seq, label, payload| build_event(&ctx, seq, label, SessionState::RepairQuestioning, payload);
    let request = |seq| {
      event(
        seq,
        "RepairQuestionsRequested",
        json!({
          "failed_gates": ["ears"], "repair_questions": ["Repair the failing gate: ears"]
        }),
      )
    };
    let mut input = input();
    input.gates = gates_with_failure("ears");
    input.repair_budget_remaining = 5;
    let done = |input: &ValidatedInput, prefix: &[EventEnvelope]| {
      reduce(
        SessionState::RepairQuestioning,
        Command::Done,
        input,
        "t",
        prefix,
      )
    };
    let mut prefix = started_prefix(&ctx);
    prefix.push(request(2));

    let answer = event(
      3,
      "UserAnswerRecorded",
      json!({ "question_kind": "reviewer-repair" }),
    );
    let mut superseded = prefix.clone();
    superseded.extend([answer.clone(), request(4)]);
    for pending in [&prefix, &superseded] {
      let d = done(&input, pending);
      assert!(d.accepted);
      assert_eq!(d.result_state, SessionState::RepairQuestioning);
      assert!(d.pre_effect_events.is_empty() && d.post_effect_events.is_empty());
      assert!(d.shell_effects.is_empty());
    }

    prefix.push(answer);
    let d = done(&input, &prefix);
    assert_eq!(d.result_state, SessionState::RepairQuestioning);
    let repair = d
      .post_effect_events
      .iter()
      .find(|e| e.event_type == "RepairQuestionsRequested");
    assert_eq!(
      repair.map(|e| &e.payload["failed_gates"]),
      Some(&json!(["ears"]))
    );
    assert_eq!(
      repair.map(|e| &e.payload["repair_questions"]),
      Some(&json!(["Repair the failing gate: ears"]))
    );

    input.repair_budget_remaining = 0;
    let d = done(&input, &prefix);
    assert_eq!(d.result_state, SessionState::InterviewExhausted);
    assert!(d
      .post_effect_events
      .iter()
      .any(|e| e.event_type == "InterviewExhausted"));

    input.gates = all_pass_gates();
    let d = done(&input, &prefix);
    assert_eq!(d.result_state, SessionState::Reviewing);
    assert!(d
      .post_effect_events
      .iter()
      .any(|e| e.event_type == "ReviewerPanelStarted"));
  }

  /// Administrative events leave repair active; reviewer verdicts advance it.
  #[test]
  fn derive_session_state_replays_transitions_without_regression() {
    let ctx = BuildCtx {
      session_id: "s",
      command: Command::Done,
      current_time: "t",
    };
    let mut repairing = started_prefix(&ctx);
    repairing.push(build_event(
      &ctx,
      2,
      "RepairQuestionsRequested",
      SessionState::RepairQuestioning,
      json!({}),
    ));
    // Administrative bookkeeping never regresses the head to Interviewing.
    for t in [
      "UserAnswerRecorded",
      "SkipAttempted",
      "PhaseCompleted",
      "SessionLockAcquired",
      "SessionLockRefreshed",
      "SessionLockReleased",
      "GatePassed",
      "GateFailed",
      "GateRecheckRequested",
      "AiCallRequested",
      "AiCallFailed",
      "AiQuestionRecorded",
      "AiExtractionSucceeded",
      "AiReviewSucceeded",
      "AiSummarySucceeded",
      "AiJsonRepairSucceeded",
      "AiJsonRepairFailed",
      "AiEffectAmbiguous",
      "KirkCompiled",
      "CueSpecCompiled",
      "CueSpecValidated",
      "ArtifactCompileRequested",
      "RawExportRequested",
      "RawExportWritten",
      "SanitizedExportWritten",
      "JsonlProjectionWritten",
      "JsonlProjectionFailed",
      "BeadsGenerated",
      "BeadGenerationRequested",
      "EnhancedBeadsGenerated",
      "EnhancedBeadsValidated",
    ] {
      let mut prefix = repairing.clone();
      prefix.push(build_event(
        &ctx,
        prefix.len() as u64 + 1,
        t,
        SessionState::Interviewing,
        json!({}),
      ));
      assert_eq!(
        derive_session_state(&prefix),
        SessionState::RepairQuestioning,
        "{t} must not regress the derived head"
      );
    }

    // Reviewer-panel markers signal Reviewing from RepairQuestioning.
    for t in [
      "ReviewerPanelStarted",
      "ReviewerPassed",
      "ReviewerFailed",
      "BdCreateRequested",
      "BdEmitStarted",
      "PrivacyConsentRecorded",
    ] {
      let mut prefix = repairing.clone();
      prefix.push(build_event(
        &ctx,
        prefix.len() as u64 + 1,
        t,
        SessionState::Reviewing,
        json!({}),
      ));
      assert_eq!(
        derive_session_state(&prefix),
        SessionState::Reviewing,
        "{t} must signal Reviewing"
      );
    }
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
