pub mod bead;
mod repair;
// §10 runtime cutover pending: the loader is exercised by tests only until the
// 17-slot runtime sequence is mapped onto the CUE bank (see question_loader.rs).
#[cfg(test)]
pub mod question_loader;
use super::{
  interrupted_failure, json, open_store, session_event, storage_failure, CliFailure, CliOutput,
  EventEnvelope, FjallEventStore, FjallStoreError, Uuid, Value,
};
use bead::validate_requirement;
use clarity_web::domain::assessment::{self, round_score, Assessment};
use clarity_web::domain::error::ClarityError;
use clarity_web::domain::newtypes::SessionId;
use clarity_web::domain::paths::SafeExportPath;
use clarity_web::domain::pme_adapter::{self, PmeEvidence};
use clarity_web::domain::HolePunchingResults;
use clarity_web::input::read_stdin_line;
use clarity_web::kirk::progressive_discover::KirkContract16;
use clarity_web::providers::pme_input;
use clarity_web::reducer::{ArtifactValidation, ReducerDecision, ShellEffect};
use clarity_web::server::Phase;
use clarity_web::storage::canonical_sha256;
use clarity_web::storage::safe_paths::{export_path, project_root};
use clarity_web::storage::{session_projection, SessionLockGuard};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;
use tokio_util::sync::CancellationToken;

type Output = Result<CliOutput, CliFailure>;
const PLAINTEXT_STORAGE_WARNING: &str = "Raw transcripts and the event log are stored unencrypted in the local Fjall database. Protect the host with full-disk encryption; the database root is created owner-only (0700).";
// §11 Double Diamond phase tagging. MASTER_DOC §11 groups VORP, scenario and
// hole-punching evidence under Discover, but the question bank order places
// them after the Solution Description, so the phase sequence stays monotonic
// (Discover -> Define -> Deliver) with the bank-order deviation documented.
const QUESTIONS: [(&str, &str, Phase); 17] = [
  (
    "Original Prompt",
    "What exact Rust work scope are we planning?",
    Phase::Discover,
  ),
  (
    "Problem Statement",
    "What breaks today, and how can you reproduce it?",
    Phase::Discover,
  ),
  (
    "Antithesis Points",
    "Give three reasons this proposal could fail. For scoring, use category: reason | category: reason | category: reason. Categories: problem, adoption, business, technical, timing, competition, resources.",
    Phase::Discover,
  ),
  ("Target Persona", "Who needs this, and in what situation?", Phase::Discover),
  (
    "Straw Man Validation",
    "What real user limitations or workarounds challenge your assumptions?",
    Phase::Discover,
  ),
  (
    "Solution Description",
    "What is the smallest useful change, and how will you test it?",
    Phase::Define,
  ),
  (
    "VORP Justification",
    "What evidence makes it valuable, obvious, real and possible? For scoring, separate the four explanations with | in that order.",
    Phase::Define,
  ),
  ("Non-Persona", "Who and what use cases are out of scope?", Phase::Define),
  ("Scenario Trigger", "What action starts the scenario?", Phase::Define),
  (
    "Scenario Value Moment",
    "What observable result tells the user it worked?",
    Phase::Define,
  ),
  (
    "Scenario Feeling",
    "How should the user feel, and what feedback will help?",
    Phase::Define,
  ),
  ("Discovery Hole", "How will a new user find this behavior?", Phase::Define),
  (
    "Edge Case Hole",
    "What failure or privacy boundary matters most, and how should recovery work?",
    Phase::Define,
  ),
  (
    "Motivation Drop-off",
    "Where might the user give up, and how can they resume?",
    Phase::Define,
  ),
  (
    "EARS Requirements",
    "Write one testable requirement using 'The ... shall ...'.",
    Phase::Define,
  ),
  (
    "Event-driven requirement",
    "When a specific event happens, what shall the system do? Use 'When ..., the ... shall ...'.",
    Phase::Define,
  ),
  (
    "Unwanted behavior",
    "Which failure must be prevented? Use 'If ..., the ... shall not ...'.",
    Phase::Deliver,
  ),
];

fn failure(
  command: &'static str,
  id: &str,
  exit_code: u8,
  error_code: &'static str,
  message: &str,
) -> CliFailure {
  CliFailure {
    command,
    session_id: Some(id.into()),
    state: None,
    last_seq: 0,
    exit_code,
    error_code,
    message: message.into(),
    remediation: Some("Check sessions list and interview status before retrying.".into()),
    evidence_event_ids: Vec::new(),
    warnings: Vec::new(),
  }
}

/// §22A.6/§6A.2: safe-path violations fail closed with exit code 9.
fn unsafe_path_failure(command: &'static str, id: &str, error: &ClarityError) -> CliFailure {
  failure(command, id, 9, "UnsafePathRejected", &error.to_string())
}

/// §22A.6 boundary: every session load passes through the validated id.
fn validate_session_boundary(cmd: &'static str, id: &str) -> Result<(), CliFailure> {
  SessionId::new(id.to_string())
    .map_err(|error| {
      let mut failure = failure(
        cmd,
        id,
        2,
        "InvalidSessionId",
        &format!("Invalid session id {id:?}: {error}"),
      );
      failure.remediation = Some(
        "Use a session id printed by `clarity interview start` or `clarity sessions list`.".into(),
      );
      failure
    })
    .map(|_| ())
}

pub fn load(
  store: &FjallEventStore,
  cmd: &'static str,
  id: &str,
) -> Result<Vec<EventEnvelope>, CliFailure> {
  validate_session_boundary(cmd, id)?;
  let events = store
    .load_events(id)
    .map_err(|e| storage_failure(cmd, Some(id.into()), e.to_string()))?;
  // §8A.2: index 1 follows the start lock; legacy starts have index 0.
  let started_pos = events
    .iter()
    .take(2)
    .position(|event| event.event_type == "InterviewStarted")
    .filter(|&pos| {
      events[pos]
        .payload
        .get("profile")
        .and_then(Value::as_str)
        .is_some()
    })
    .ok_or_else(|| failure(cmd, id, 7, "InvalidHistory", "Missing session start"))?;
  validate_interview_suffix(cmd, id, &events, started_pos)?;
  Ok(events)
}

fn validate_interview_suffix(
  cmd: &'static str,
  id: &str,
  events: &[EventEnvelope],
  started_pos: usize,
) -> Result<(), CliFailure> {
  // Question position is tracked by counting committed answers, not by array
  // offset, so interleaved lock/artifact events do not shift the slot.
  let mut answers_so_far = 0usize;
  let mut pending_repair = None;
  for (index, event) in events.iter().enumerate() {
    let expected = u64::try_from(index).ok().and_then(|n| n.checked_add(1));
    if event.session_id != id || Some(event.seq) != expected {
      return Err(failure(cmd, id, 7, "InvalidHistory", "Invalid event order"));
    }
    if index <= started_pos {
      continue;
    }
    match event.event_type.as_str() {
      "RepairQuestionsRequested" => pending_repair = repair::RepairPrompt::read(event),
      "UserAnswerRecorded"
        if repair::is_answer(event)
          && answers_so_far == QUESTIONS.len()
          && has_answer(event)
          && pending_repair
            .as_ref()
            .is_some_and(|prompt| prompt.matches_answer(event)) =>
      {
        pending_repair = None;
      }
      "UserAnswerRecorded"
        if !repair::is_answer(event)
          && QUESTIONS.get(answers_so_far).is_some_and(|(label, _, _)| {
            event.payload.get("section").and_then(Value::as_str) == Some(*label)
          })
          && has_answer(event) =>
      {
        answers_so_far += 1;
      }
      "InterviewAborted" => {
        if events.get(index + 1..).is_some_and(|tail| {
          tail.iter().any(|e| {
            !matches!(
              e.event_type.as_str(),
              "SessionLockReleased"
                | "SessionLockAcquired"
                | "JsonlProjectionWritten"
                | "JsonlProjectionFailed"
                | "RawExportRequested"
                | "RawExportWritten"
                | "RawExportFailed"
                | "SanitizedExportWritten"
            )
          })
        }) {
          return Err(failure(
            cmd,
            id,
            7,
            "InvalidHistory",
            "Invalid event order after abort",
          ));
        }
        // `interview abort` may load its own aborted session to report the final
        // state; a second abort is rejected by the reducer's terminal check.
        if !matches!(
          cmd,
          "interview status" | "interview export" | "interview abort" | "interview resume"
        ) {
          return Err(failure(
            cmd,
            id,
            3,
            "CommandNotAllowedInState",
            "Session was aborted",
          ));
        }
      }
      artifact if is_loadable_artifact(artifact) => {}
      _ => {
        return Err(failure(
          cmd,
          id,
          7,
          "InvalidHistory",
          "Unsupported session event",
        ))
      }
    }
  }
  Ok(())
}

fn has_answer(event: &EventEnvelope) -> bool {
  event
    .payload
    .get("answer")
    .and_then(Value::as_str)
    .is_some_and(|answer| !answer.trim().is_empty())
}

/// §8A.2 loadable vocabulary: compile/export/lock artifacts and the reducer's
/// emitted events are all legal mid-interview history (they do not move the
/// session to a terminal state). Anything else is rejected as corrupt.
fn is_loadable_artifact(event_type: &str) -> bool {
  matches!(
    event_type,
    "KirkCompiled"
      | "CueSpecValidated"
      | "CueSpecCompiled"
      | "ArtifactCompileRequested"
      | "SpecCompleted"
      | "ReviewerPanelStarted"
      | "SessionLockAcquired"
      | "SessionLockReleased"
      | "SessionLockRefreshed"
      | "RawExportRequested"
      | "RawExportWritten"
      | "RawExportFailed"
      | "SanitizedExportWritten"
      | "JsonlProjectionWritten"
      | "JsonlProjectionFailed"
      // §8A.2 reducer-emitted vocabulary (spec compile / gates / beads / done).
      | "PhaseCompleted"
      | "NormalQuestioningFrozen"
      | "GatePassed"
      | "GateFailed"
      | "GateRecheckRequested"
      | "SkipAttempted"
      | "AiCallRequested"
      | "AiQuestionRecorded"
      | "AiCallFailed"
      | "AiExtractionSucceeded"
      | "AiReviewSucceeded"
      | "AiSummarySucceeded"
      | "AiJsonRepairSucceeded"
      | "AiJsonRepairFailed"
      | "AiEffectAmbiguous"
      | "ReviewerPassed"
      | "ReviewerFailed"
      | "BeadGenerationRequested"
      | "BdCreateRequested"
      | "EnhancedBeadsGenerated"
      | "EnhancedBeadsValidated"
      | "PrivacyConsentRecorded"
      | "BdEmitStarted"
      | "BdEmitCompleted"
      | "BdEmitPartial"
      | "BdEmitFailed"
      | "BdBeadCreated"
      | "BdBeadSkippedExisting"
      | "InterviewExhausted"
      | "RecoveredDegraded"
      // §12 PME evidence events (VORP scoring, antithesis failure categories,
      // human limitations, CDI discovery evidence, NFR tradeoffs).
      | "PmeVorpScored"
      | "PmeFailureCategoriesMapped"
      | "PmeHumanLimitationsModeled"
      | "PmeCdiEvidenceRecorded"
      | "PmeNfrTradeoffsRecorded"
      // §22A.4: the reducer-committed reviewer report is a loadable artifact so
      // load() does not reject a session whose review verdict was committed.
      | "ReviewerReportCommitted"
  )
}

pub fn next_seq(events: &[EventEnvelope]) -> Result<u64, CliFailure> {
  events
    .last()
    .and_then(|e| e.seq.checked_add(1))
    .ok_or_else(|| storage_failure("interview", None, "Invalid sequence".into()))
}

pub fn refresh_projection(
  store: &FjallEventStore,
  id: &str,
  guard: Option<&mut SessionLockGuard<'_>>,
) {
  if let Err(error) = session_projection::refresh(store, id, guard) {
    tracing::debug!(session = id, %error, "projection is not verified");
  }
}

fn shell_arg(value: &str) -> String {
  format!("'{}'", value.replace('\'', "'\\''"))
}

fn rebuild_command(id: &str) -> String {
  format!(
    "clarity interview resume {} --rebuild-projection",
    shell_arg(id)
  )
}

fn latest_summary(cmd: &'static str, id: &str) -> Output {
  let store = open_store(cmd, Some(id.into()))?;
  let events = load(&store, cmd, id)?;
  summary_with_live_lock(&store, cmd, id, &events)
}

/// Status and resume must report the stored lock, not infer authority from
/// historical audit events (normal guard cleanup does not append an event).
pub fn summary_with_live_lock(
  store: &super::FjallEventStore,
  cmd: &'static str,
  id: &str,
  events: &[EventEnvelope],
) -> Output {
  let mut out = summary(store, cmd, id, events)?;
  let now = chrono::Utc::now();
  let lock = store
    .read_session_lock(id)
    .map_err(|error| super::write_failure(cmd, id, &error))?;
  let live = lock.as_ref().filter(|lock| !lock.is_expired_at(now));
  let expires = live.map(|lock| &lock.expires_at);
  out.data["lock"] = json!({"held": live.is_some(), "expires_at": expires});
  out.data["lock_expires_at"] = json!(expires);
  Ok(out)
}

enum Question<'a> {
  Normal { index: usize, text: &'static str },
  Repair(repair::RepairPrompt<'a>),
}

impl Question<'_> {
  const fn index(&self) -> usize {
    match self {
      Self::Normal { index, .. } => *index,
      Self::Repair(prompt) => prompt.index,
    }
  }

  fn text(&self) -> &str {
    match self {
      Self::Normal { text, .. } => text,
      Self::Repair(prompt) => &prompt.text,
    }
  }
}

struct InterviewPrompt<'a> {
  state: clarity_web::reducer::SessionState,
  question: Option<Question<'a>>,
  head: Option<&'a EventEnvelope>,
}

impl<'a> InterviewPrompt<'a> {
  fn from_events(events: &'a [EventEnvelope]) -> Self {
    use clarity_web::reducer::SessionState;
    let state = reducer_current_state(events);
    let question = match state {
      SessionState::Interviewing => {
        let index = normal_answers(events).count();
        QUESTIONS
          .get(index)
          .map(|&(_, text, _)| Question::Normal { index, text })
      }
      SessionState::RepairQuestioning => repair::pending(events).map(Question::Repair),
      _ => None,
    };
    let head = match &question {
      Some(Question::Repair(repair)) => Some(repair.request),
      _ if state == SessionState::InterviewExhausted => events
        .iter()
        .rev()
        .find(|e| e.event_type == "InterviewExhausted"),
      _ => events
        .iter()
        .rev()
        .find(|e| is_interview_core(&e.event_type)),
    };
    Self {
      state,
      question,
      head,
    }
  }

  fn answer_question(
    &self,
    cmd: &'static str,
    id: &str,
    expected_seq: u64,
  ) -> Result<&Question<'a>, CliFailure> {
    if self.head.is_none_or(|event| event.seq != expected_seq) {
      let mut error = failure(
        cmd,
        id,
        3,
        "StaleQuestion",
        "Question changed. Resume the session to see the current prompt.",
      );
      error.state = Some(self.state.as_str());
      error.last_seq = self.head.map_or(0, |event| event.seq);
      return Err(error);
    }
    self.question.as_ref().ok_or_else(|| {
      failure(
        cmd,
        id,
        3,
        "CommandNotAllowedInState",
        "No question is pending. Check interview status for the next action.",
      )
    })
  }
}

fn normal_answers(events: &[EventEnvelope]) -> impl Iterator<Item = &EventEnvelope> {
  events
    .iter()
    .filter(|event| event.event_type == "UserAnswerRecorded" && !repair::is_answer(event))
}

// The summary derives the full §6A.4 status contract (state, assessment, gates,
// lock, projection, artifacts, PME evidence) from the committed log, so it is
// inherently long.
#[allow(clippy::too_many_lines)]
pub fn summary(
  store: &FjallEventStore,
  cmd: &'static str,
  id: &str,
  events: &[EventEnvelope],
) -> Output {
  let view = InterviewPrompt::from_events(events);
  let head = view
    .head
    .ok_or_else(|| failure(cmd, id, 7, "SessionNotFound", "Missing session"))?;
  let state = view.state.as_str();
  let question = view.question.as_ref().map(Question::text);
  let count = normal_answers(events).count();
  let repairs = clarity_web::reducer::repair_question_answer_count(events);
  // §12: surface committed PME evidence so consumers can verify the VORP and
  // antithesis failure-category events were emitted during compile. Computed
  // from the full log before compile artifacts are stripped.
  let pme_vorp_scored = events.iter().any(|e| e.event_type == "PmeVorpScored");
  let pme_failure_categories_mapped = events
    .iter()
    .any(|e| e.event_type == "PmeFailureCategoriesMapped");
  let effective = repair::effective_interview(events);
  let profile = effective.first().and_then(|e| e.payload.get("profile"));
  let answered: Vec<_> = QUESTIONS
    .iter()
    .take(count)
    .map(|(name, prompt, _)| json!({"title":name,"prompt":prompt}))
    .collect();
  let revision_of = effective.first().and_then(|e| e.payload.get("revision_of"));
  // §6A.4 start/resume/status data contract: derive the lock expiry, current lock
  // state, projection status, artifact inventory, and gate summary from the
  // committed log so the shared summary satisfies every command's matrix row.
  let assessment = Assessment::from_events(&effective);
  let evidence = pme_adapter::run(&pme_input(pme_extraction_context(id, &effective)));
  let gates = draft_gates(&effective, &assessment, &evidence);
  let lock_expires_at = events
    .iter()
    .rev()
    .find(|e| e.event_type == "SessionLockAcquired")
    .and_then(|e| e.payload.get("expires_at"))
    .cloned();
  let lock = json!({"held":false,"expires_at":null});
  let projection = session_projection::inspect(store, id, events);
  let mut projection_status = json!(&projection);
  let mut warnings = vec![PLAINTEXT_STORAGE_WARNING.into()];
  let projection_label = match projection.status {
    session_projection::Status::Written => "current",
    session_projection::Status::OutOfSync => "out of sync",
    session_projection::Status::Unknown => "unverified",
  };
  if projection.status != session_projection::Status::Written {
    let rebuild = rebuild_command(id);
    warnings.push(format!("Sanitized JSONL is {projection_label}; the Fjall event log remains authoritative. Rebuild with {rebuild}."));
    projection_status["rebuild_command"] = json!(rebuild);
  }
  let artifacts = artifact_inventory(events);
  let gate_summary = json!({
    "total":gates.len(),
    "passed":gates.iter().filter(|g| g.passed).count(),
    "failed":gates.iter().filter(|g| !g.passed).count(),
  });
  let action = match (state, question) {
    ("Aborted", _) => "Session aborted.".to_string(),
    ("InterviewExhausted", _) => {
      format!("Repair budget exhausted. Export the evidence or revise the session {id}.")
    }
    ("RepairQuestioning", None) => {
      format!("Run clarity spec compile {id} to recheck the repair evidence.")
    }
    (_, Some(q)) => format!(
      "{q}\nRun clarity interview answer {id} --expected-seq {} and enter one line.",
      head.seq
    ),
    _ => format!("Run clarity spec compile {id} to view your private draft."),
  };
  let human = format!(
    "{id}  {state}  {count}/{} answered\n{action}",
    QUESTIONS.len()
  );
  let mut out = CliOutput {
    command: cmd,
    session_id: Some(id.into()),
    state: Some(state),
    last_seq: head.seq,
    data: json!({
      "revision_of":revision_of,"answered_questions":answered,
      "assessment":&assessment,"gates":&gates,
      "gate_summary":gate_summary,"lock_expires_at":lock_expires_at,"lock":lock,
      "artifacts":artifacts,"projection_status":projection_status,
      "release_ready":false,"session_id":id,"profile":profile,"state":state,
      "question":question,"next_action":action,"last_seq":head.seq,
      "event_count":events.iter().filter(|event| is_interview_core(&event.event_type)).count(),"storage":"fjall",
      "question_counts":{"answered":count,"total":QUESTIONS.len()},
      "repair_question_counts":{"answered":repairs,"total":clarity_web::reducer::REVIEWER_REPAIR_CAP},
      "pme_evidence":{"vorp_scored":pme_vorp_scored,"failure_categories_mapped":pme_failure_categories_mapped,
        "valid":evidence.is_valid(),"invalid_sections":evidence.invalid_sections()}
    }),
    warnings,
    human,
  };
  if cmd == "interview status" {
    let _ = write!(out.human, "\nSanitized JSONL: {projection_label}");
    if !bead::pending_creates(events).is_empty() {
      out.warnings.push(format!(
        "Beads creation is unconfirmed. Retry 'clarity beads emit {id} --privacy-consent' in the same Beads database."
      ));
    }
    let pending = pending_raw_exports(events);
    if !pending.is_empty() {
      out.warnings.push("Raw export is unconfirmed. Inspect existing clarity-export-*.jsonl files in the session database directory before creating another private copy.".into());
    }
    out.data["pending_raw_exports"] = Value::Array(pending);
  }
  Ok(out)
}

fn read_answer(
  cmd: &'static str,
  id: &str,
  view: &InterviewPrompt<'_>,
  interrupt: &CancellationToken,
) -> Result<String, CliFailure> {
  let checkpoint = |mut error: CliFailure| {
    error.state = Some(view.state.as_str());
    error.last_seq = view.head.map_or(0, |event| event.seq);
    error
  };
  let rejected =
    |exit_code, code, message: &str| checkpoint(failure(cmd, id, exit_code, code, message));
  let text = tokio::runtime::Handle::current()
    .block_on(read_stdin_line(interrupt))
    .map_err(|error| rejected(error.exit_code(), error.code(), &error.to_string()))?
    .ok_or_else(|| checkpoint(interrupted_failure(cmd, Some(id.into()))))?;
  let trimmed = text.trim();
  if trimmed.is_empty() {
    return Err(rejected(2, "InvalidAnswer", "Enter one nonempty line"));
  }
  if trimmed.len() == text.len() {
    Ok(text)
  } else {
    Ok(trimmed.to_owned())
  }
}

fn validate_answer(
  cmd: &'static str,
  id: &str,
  index: usize,
  text: &str,
) -> Result<(), CliFailure> {
  assessment::validate(index, text).map_err(|msg| failure(cmd, id, 2, "InvalidAnswer", msg))?;
  if index >= 14 {
    validate_requirement(index, text).map_err(|msg| failure(cmd, id, 2, "InvalidAnswer", msg))?;
  }
  Ok(())
}

pub fn answer(id: &str, expected_seq: Option<u64>, interrupt: &CancellationToken) -> Output {
  const CMD: &str = "interview answer";
  let expected_seq = expected_seq.ok_or_else(|| {
    failure(
      CMD,
      id,
      2,
      "ExpectedSequenceRequired",
      "Pass --expected-seq with the last_seq of the prompt you answered.",
    )
  })?;
  let text = {
    let events = load(&open_store(CMD, Some(id.into()))?, CMD, id)?;
    let view = InterviewPrompt::from_events(&events);
    view.answer_question(CMD, id, expected_seq)?;
    read_answer(CMD, id, &view, interrupt)?
  };
  let store = open_store(CMD, Some(id.into()))?;
  let events = load(&store, CMD, id)?;
  let view = InterviewPrompt::from_events(&events);
  let prompt = view.answer_question(CMD, id, expected_seq)?;
  let answer_input = answer_input(id, prompt, text)?;
  let result_state = reducer_gate(
    &store,
    &events,
    &ReducerCall {
      cmd: CMD,
      id,
      command: clarity_web::reducer::Command::UserAnswer,
      input: answer_input,
      artifacts: None,
    },
  )?;
  // Reload so the summary reflects the reducer-committed log and hash chain.
  let events = load(&store, CMD, id)?;
  let mut out = summary_with_live_lock(&store, CMD, id, &events)?;
  out.state = Some(result_state.as_str());
  Ok(out)
}

fn answer_input(
  id: &str,
  prompt: &Question<'_>,
  text: String,
) -> Result<clarity_web::reducer::ValidatedInput, CliFailure> {
  const CMD: &str = "interview answer";
  let index = prompt.index();
  let (section, _, phase) = QUESTIONS.get(index).ok_or_else(|| {
    failure(
      CMD,
      id,
      7,
      "InvalidHistory",
      "The pending question is not in the question bank.",
    )
  })?;
  validate_answer(CMD, id, index, &text)?;
  let mut payload = json!({
    "kind": "answer",
    "question_id": question_slug(index),
    "question_kind": "normal",
    "normalized_answer_hash": canonical_sha256(text.to_lowercase().as_bytes()),
    "supported_gate_ids": supported_gates(index),
    "section": section,
    "phase": phase.as_str(),
    "answer": &text,
  });
  if let Question::Repair(repair) = prompt {
    payload["question_kind"] = repair::QUESTION_KIND.into();
    payload["source_event_id"] = repair.request.event_id.as_str().into();
  }
  Ok(clarity_web::reducer::ValidatedInput {
    session_id: id.to_string(),
    answer: Some(text),
    answer_payload: Some(payload),
    actor: Some("User".into()),
    questions_exhausted: matches!(prompt, Question::Normal { .. }) && index == QUESTIONS.len() - 1,
    ..clarity_web::reducer::ValidatedInput::default()
  })
}

pub fn resume(id: &str, rebuild: bool) -> Output {
  const CMD: &str = "interview resume";
  let store = open_store(CMD, Some(id.into()))?;
  let mut events = load(&store, CMD, id)?;
  let state = reducer_current_state(&events);
  if !rebuild || state != clarity_web::reducer::SessionState::Aborted {
    reducer_gate(
      &store,
      &events,
      &ReducerCall {
        cmd: CMD,
        id,
        command: clarity_web::reducer::Command::InterviewResume,
        input: clarity_web::reducer::ValidatedInput {
          session_id: id.to_string(),
          ..clarity_web::reducer::ValidatedInput::default()
        },
        artifacts: None,
      },
    )?;
    events = load(&store, CMD, id)?;
  }
  if rebuild
    && session_projection::inspect(&store, id, &events).status
      != session_projection::Status::Written
  {
    let mut guard = acquire_effect_lock(&store, CMD, id, &events)?;
    let result = session_projection::refresh(&store, id, Some(&mut guard));
    drop(guard);
    events = load(&store, CMD, id)?;
    if session_projection::inspect(&store, id, &events).status
      != session_projection::Status::Written
    {
      let reason = match result {
        Ok(()) => "could not verify the rebuilt file against the committed audit".into(),
        Err(error) => error.to_string(),
      };
      let mut error = bind_failure(
        failure(
          CMD,
          id,
          7,
          "ProjectionOutOfSync",
          &format!(
            "Sanitized JSONL remains out of sync: {reason}. The committed interview is unchanged."
          ),
        ),
        &events,
      );
      error.remediation = Some(format!(
        "Check the projection destination under CLARITY_FJALL_ROOT, then retry {}",
        rebuild_command(id)
      ));
      return Err(error);
    }
  }
  summary_with_live_lock(&store, CMD, id, &events)
}

fn acquire_effect_lock<'a>(
  store: &'a FjallEventStore,
  cmd: &'static str,
  id: &str,
  events: &[EventEnvelope],
) -> Result<SessionLockGuard<'a>, CliFailure> {
  let state = reducer_current_state(events).as_str();
  let acquire = session_event(id, next_seq(events)?, "SessionLockAcquired", cmd, state);
  store
    .append_acquiring_lock_sync_all(&[acquire], &[])
    .map_err(|error| super::write_failure(cmd, id, &error))
}

/// §8A.2 abort row: drive the abort through the reducer so terminal sessions are
/// rejected and the `InterviewAborted` + `SessionLockReleased` events are committed
/// from the canonical path.
pub fn abort(id: &str) -> Output {
  const CMD: &str = "interview abort";
  let store = open_store(CMD, Some(id.into()))?;
  let events = load(&store, CMD, id).map_err(|mut failure| {
    failure.exit_code = 7;
    failure.error_code = "InvalidHistory";
    failure.message = format!("Session {id:?} has no committed interview history");
    failure
  })?;
  let input = clarity_web::reducer::ValidatedInput {
    session_id: id.to_string(),
    ..clarity_web::reducer::ValidatedInput::default()
  };
  let result_state = reducer_gate(
    &store,
    &events,
    &ReducerCall {
      cmd: CMD,
      id,
      command: clarity_web::reducer::Command::InterviewAbort,
      input,
      artifacts: None,
    },
  )?;
  let events = load(&store, CMD, id)?;
  let mut out = summary_with_live_lock(&store, CMD, id, &events)?;
  out.state = Some(result_state.as_str());
  out.last_seq = events
    .iter()
    .rev()
    .find(|event| event.event_type == "SessionLockReleased")
    .map_or(0, |event| event.seq);
  // §6A.4 row 11: surface the abort timestamp from the committed log so the
  // abort envelope is self-describing without a second read.
  let aborted_at = events
    .iter()
    .rev()
    .find(|e| e.event_type == "InterviewAborted")
    .map(|e| e.created_at.clone());
  out.data = json!({
    "session_id": id,
    "state": result_state.as_str(),
    "last_seq": out.last_seq,
    "aborted_at": aborted_at,
    "projection_status": out.data["projection_status"],
  });
  Ok(out)
}

/// Copy the answered prefix into a separate session. The source remains replayable.
pub fn revise(
  id: &str,
  question: usize,
  expected_seq: u64,
  interrupt: &CancellationToken,
) -> Output {
  const CMD: &str = "interview revise";
  // §6A.5: load the source session before reading stdin so stdin failures carry state.
  let store = open_store(CMD, Some(id.into()))?;
  // A revision starts with the effective answers in their original bank order,
  // not the old review state or consumed repair budget.
  let journal = load(&store, CMD, id)?;
  let view = InterviewPrompt::from_events(&journal);
  if view.head.is_none_or(|head| head.seq != expected_seq) {
    return Err(failure(
      CMD,
      id,
      3,
      "StaleQuestion",
      "The source session changed. Resume it before revising.",
    ));
  }
  let text = read_answer(CMD, id, &view, interrupt)?;
  let source = repair::effective_interview(&journal);
  let index = question
    .checked_sub(1)
    .filter(|_| question < source.len())
    .ok_or_else(|| {
      failure(
        CMD,
        id,
        2,
        "InvalidQuestion",
        "Choose an already answered question.",
      )
    })?;
  validate_answer(CMD, id, index, &text)?;
  let new_id = SessionId::new(format!("clarity-{}", Uuid::new_v4()))
    .map_err(|error| failure(CMD, id, 2, "InvalidSessionId", &error.to_string()))?
    .to_string();
  let events: Vec<_> = source
    .iter()
    .enumerate()
    .map(|(position, original)| {
      // The revised session is fresh: renumber contiguously from 1 so the
      // store's "first event must be seq 1" head check passes, independent of
      // the source session's lock/start offset.
      let mut event = session_event(
        &new_id,
        position as u64 + 1,
        &original.event_type,
        CMD,
        "Interviewing",
      );
      event.actor.clone_from(&original.actor);
      event.payload = if position == 0 {
        json!({
          "kind":"session", "command":CMD, "source_state":"New",
          "destination_state":"Interviewing", "profile":original.payload.get("profile"),
          "revision_of":id, "source_seq":expected_seq,
          // §18A.1: events.cue declares `changed_question?: string`, so stamp the
          // question slug rather than the raw 1-based index (a number fails the
          // Fjall envelope validator's string check).
          "changed_question":question_slug(index)
        })
      } else {
        // Carry the original payload forward so its `kind` and closed answer
        // fields survive; only the revised question's answer and hash change.
        let mut payload = original.payload.clone();
        if let Some(object) = payload.as_object_mut() {
          object.insert("source_event_id".into(), json!(original.event_id));
          object.insert("question_kind".into(), json!("normal"));
          object.insert("destination_state".into(), json!("Interviewing"));
          if position == question {
            let normalized = text.trim().to_lowercase();
            object.insert("answer".into(), json!(text.trim()));
            object.insert(
              "normalized_answer_hash".into(),
              json!(canonical_sha256(normalized.as_bytes())),
            );
          }
        }
        payload
      };
      event
    })
    .collect();
  // §21: the copied prefix acquires the new session's lock in the same batch as
  // its events. The guard borrows `store`, so it must drop before the handle.
  let mut guard = store
    .append_acquiring_lock_sync_all(&events, &[])
    .map_err(|e| super::write_failure(CMD, &new_id, &e))?;
  refresh_projection(&store, &new_id, Some(&mut guard));
  drop(guard);
  let committed = load(&store, CMD, &new_id)?;
  summary_with_live_lock(&store, CMD, &new_id, &committed)
}

/// List sessions one page at a time, ordered by recency, with an opaque cursor.
pub fn list(limit: usize, after: Option<&str>) -> Output {
  const CMD: &str = "sessions list";
  let store = open_store(CMD, None)?;
  let page = if after.is_some_and(|token| {
    token
      .split_once('/')
      .is_none_or(|(_, id)| id.parse::<SessionId>().is_err())
  }) {
    Err(FjallStoreError::InvalidPage)
  } else {
    store.session_page(limit, after)
  };
  let (heads, next) = page.map_err(|e| {
    if matches!(e, FjallStoreError::InvalidPage) {
      let mut err = failure(
        CMD,
        "",
        2,
        "InvalidPage",
        "Choose a limit from 1 to 1000 and a cursor returned by sessions list.",
      );
      err.session_id = None;
      err.remediation = None;
      err
    } else {
      storage_failure(CMD, None, e.to_string())
    }
  })?;
  // Bookkeeping can trail a repair request or terminal transition. Replay the
  // selected sessions just as status does; the cursor still uses actual heads.
  let mut rows = Vec::with_capacity(heads.len());
  let mut human = String::new();
  for head in heads {
    let state = match store.load_events(&head.session_id) {
      Ok(events) => reducer_current_state(&events).as_str(),
      Err(
        FjallStoreError::StorageCorruptionDetected { .. }
        | FjallStoreError::EventPayloadSchemaInvalid { .. }
        | FjallStoreError::Serialization { .. },
      ) => "Unknown",
      Err(error) => return Err(storage_failure(CMD, None, error.to_string())),
    };
    let _ = writeln!(human, "{}  {state}  {}", head.session_id, head.created_at);
    rows.push(json!({
      "session_id": head.session_id, "state": state,
      "last_seq": head.seq, "updated_at": head.created_at,
    }));
  }
  if let Some(cursor) = &next {
    let _ = write!(
      human,
      "More sessions: clarity sessions list --limit {limit} --after {}",
      shell_arg(cursor),
    );
  } else {
    human.truncate(human.trim_end().len());
  }
  Ok(CliOutput {
    command: CMD,
    session_id: None,
    state: None,
    last_seq: 0,
    data: json!({"sessions":rows,"next_cursor":next}),
    warnings: Vec::new(),
    human: if rows.is_empty() {
      "No sessions yet.".into()
    } else {
      human
    },
  })
}

const EXPORT: &str = "interview export";

pub fn export(id: &str, raw: bool, consent: bool) -> Output {
  use clarity_web::reducer::{Command, ValidatedInput};
  let store = open_store(EXPORT, Some(id.into()))?;
  let all = load(&store, EXPORT, id)?;
  let (_, decision) = accepted_decision(
    EXPORT,
    id,
    &all,
    Command::InterviewExport,
    &ValidatedInput {
      session_id: id.to_string(),
      raw_requested: raw,
      raw_export_consent: consent,
      ..ValidatedInput::default()
    },
  )?;
  let events: Vec<_> = all
    .iter()
    .filter(|event| {
      is_interview_core(&event.event_type)
        || matches!(
          event.event_type.as_str(),
          "RepairQuestionsRequested" | "InterviewExhausted"
        )
    })
    .collect();
  let root_dir =
    super::default_db_root().map_err(|e| storage_failure(EXPORT, Some(id.into()), e))?;
  let root = project_root(&root_dir).map_err(|e| unsafe_path_failure(EXPORT, id, &e))?;
  let path = export_path(
    &root,
    root
      .as_path()
      .join(format!("clarity-export-{}.jsonl", Uuid::new_v4())),
  )
  .map_err(|e| unsafe_path_failure(EXPORT, id, &e))?;
  let (redaction, meta) = export_metadata(id, &all, &events, &path, raw)?;
  let source_seq = meta["source_seq"].clone();
  publish_export(
    &store,
    decision,
    meta,
    || {
      let digest = all
        .last()
        .and_then(|event| event.event_hash.as_deref())
        .ok_or_else(|| std::io::Error::other("missing export source digest"))?;
      session_projection::write_export(&path, id, digest, events.iter().copied(), raw)
    },
    &path,
  )?;
  let committed = load(&store, EXPORT, id)?;
  let mut out = summary_with_live_lock(&store, EXPORT, id, &committed)?;
  out.data = json!({"export_path":path.as_str(),"source_seq":source_seq,"raw":raw,"redaction_summary":redaction});
  out.human = format!(
    "Saved {} events {} to {}",
    events.len(),
    if raw {
      "with raw payloads"
    } else {
      "without private payloads"
    },
    path.as_str()
  );
  Ok(out)
}

fn export_metadata(
  id: &str,
  all: &[EventEnvelope],
  events: &[&EventEnvelope],
  path: &SafeExportPath,
  raw: bool,
) -> Result<(Value, Value), CliFailure> {
  let head = all
    .last()
    .ok_or_else(|| failure(EXPORT, id, 7, "InvalidHistory", "Missing export source"))?;
  let mut by_class = BTreeMap::new();
  for event in events {
    tally_export_secrets(&event.payload, &mut by_class);
  }
  let detected: usize = by_class.values().sum();
  let redacted = if raw { 0 } else { detected };
  let mode = if raw { "raw" } else { "sanitized" };
  let policy = clarity_web::redaction::REDACTION_POLICY_VERSION;
  Ok((
    json!({
      "policy_version":policy,"payload_mode":mode,"secrets_detected":detected,
      "secrets_redacted":redacted,"by_class":by_class,
    }),
    json!({
      "kind":"projection","destination_path_hash":canonical_sha256(path.as_str().as_bytes()),
      "redaction_policy_version":policy,"source_seq":head.seq,"source_event_prefix_hash":head.event_hash,
      "mode":mode,"secrets_detected":detected,"secrets_redacted":redacted,
    }),
  ))
}

fn tally_export_secrets(value: &Value, tally: &mut BTreeMap<u8, usize>) {
  match value {
    Value::String(text) => {
      for finding in clarity_web::redaction::scan(text) {
        *tally.entry(finding.class.index()).or_default() += 1;
      }
    }
    Value::Array(items) => items
      .iter()
      .for_each(|item| tally_export_secrets(item, tally)),
    Value::Object(items) => items
      .values()
      .for_each(|item| tally_export_secrets(item, tally)),
    _ => {}
  }
}

fn pending_raw_exports(events: &[EventEnvelope]) -> Vec<Value> {
  let mut pending = BTreeMap::new();
  for event in events {
    let requested = match event.event_type.as_str() {
      "RawExportRequested" => true,
      "RawExportWritten" | "RawExportFailed" => false,
      _ => continue,
    };
    let (Some(destination), Some(source)) = (
      event.payload["destination_path_hash"].as_str(),
      event.payload["source_event_prefix_hash"].as_str(),
    ) else {
      continue;
    };
    let key = (destination, source);
    if requested {
      pending.insert(key, event);
    } else {
      pending.remove(&key);
    }
  }
  pending
    .into_values()
    .map(|request| {
      json!({
        "request_event_id": request.event_id,
        "destination_path_hash": request.payload["destination_path_hash"],
        "source_seq": request.payload["source_seq"],
      })
    })
    .collect()
}

struct ExportReceipt<'a> {
  request: &'a EventEnvelope,
  event: EventEnvelope,
  path: &'a SafeExportPath,
  state: &'static str,
}

impl ExportReceipt<'_> {
  fn failure(&self, code: &'static str, message: &str) -> CliFailure {
    let mut error = failure(EXPORT, &self.request.session_id, 7, code, message);
    error.state = Some(self.state);
    error.last_seq = self.request.seq;
    error.evidence_event_ids.push(self.request.event_id.clone());
    error
  }

  fn unconfirmed(&self, source: impl std::fmt::Display) -> CliFailure {
    let mut error = self.failure(
      "ExportOutcomeUnknown",
      &format!(
        "Export to {:?} may already exist, but completion was not confirmed: {source}",
        self.path.as_str()
      ),
    );
    error.remediation = Some("Inspect the destination and interview status before creating another export. Treat any existing raw file as private.".into());
    error
  }

  fn append(&mut self, lock: &mut SessionLockGuard<'_>) -> Result<(), FjallStoreError> {
    self.event.created_at = chrono::Utc::now().to_rfc3339();
    lock.append_refreshing(std::slice::from_ref(&self.event), &[])
  }

  fn write_failed(mut self, lock: &mut SessionLockGuard<'_>, error: &std::io::Error) -> CliFailure {
    let mut failure = self.failure(
      "ExportWriteFailed",
      &format!("No final file was published by this export: {error}"),
    );
    failure.remediation = Some("Check free space and permissions in the session database directory before retrying. A new raw export requires explicit consent.".into());
    if self.request.event_type == "RawExportRequested" {
      self.event.event_type = "RawExportFailed".into();
      if let Err(audit_error) = self.append(lock) {
        failure.remediation = Some(format!("Could not record the failed raw export: {audit_error}. Check interview status before retrying; a new raw export requires explicit consent."));
      }
    }
    failure
  }

  fn record(
    mut self,
    lock: &mut SessionLockGuard<'_>,
    outcome: Result<session_projection::FileReceipt, session_projection::PublishError>,
  ) -> Result<(), CliFailure> {
    use session_projection::PublishError;
    match outcome {
      Ok(file) => {
        self.event.payload["content_hash"] = json!(file.content_hash);
        self.event.payload["size_bytes"] = json!(file.size_bytes);
        self.append(lock).map_err(|error| self.unconfirmed(error))
      }
      Err(error @ PublishError::AfterPublish(_)) => Err(self.unconfirmed(error)),
      Err(PublishError::BeforePublish(error)) => Err(self.write_failed(lock, &error)),
    }
  }
}

fn publish_export(
  store: &FjallEventStore,
  mut decision: ReducerDecision,
  meta: Value,
  write: impl FnOnce() -> Result<session_projection::FileReceipt, session_projection::PublishError>,
  path: &SafeExportPath,
) -> Result<(), CliFailure> {
  let invalid_plan = || storage_failure(EXPORT, None, "Invalid export audit plan".into());
  let [request] = decision.pre_effect_events.as_mut_slice() else {
    return Err(invalid_plan());
  };
  let mut event = decision.post_effect_events.pop().ok_or_else(invalid_plan)?;
  if request.event_type == "RawExportRequested" {
    request.payload = meta.clone();
    request.payload["consent_granted"] = json!(true);
  }
  event.payload = meta;
  let id = &request.session_id;
  let mut lock = store
    .append_acquiring_lock_sync_all(std::slice::from_ref(request), &[])
    .map_err(|e| super::write_failure(EXPORT, id, &e))?;
  let receipt = ExportReceipt {
    request,
    event,
    path,
    state: decision.result_state.as_str(),
  };
  let result = receipt.record(&mut lock, write());
  refresh_projection(store, id, Some(&mut lock));
  result
}

fn complete_answers(cmd: &'static str, id: &str) -> Result<Vec<EventEnvelope>, CliFailure> {
  let store = open_store(cmd, Some(id.into()))?;
  let events = load(&store, cmd, id)?;
  require_complete_answers(cmd, id, &events)?;
  Ok(events)
}

fn require_complete_answers(
  cmd: &'static str,
  id: &str,
  events: &[EventEnvelope],
) -> Result<(), CliFailure> {
  let answered = normal_answers(events).count();
  if answered < QUESTIONS.len() {
    return Err(failure(
      cmd,
      id,
      4,
      "GateScoreBelowThreshold",
      "Missing answers. Use interview resume to see the next question.",
    ));
  }
  let stripped = repair::effective_interview(events);
  let scores = Assessment::from_events(&stripped);
  let evidence = pme_adapter::run(&pme_input(pme_extraction_context(id, &stripped)));
  // MASTER_DOC line 383: the draft gate set is interview-coverage,
  // hole-punching, and ears (antithesis/vorp only when assessed). The
  // straw-man persona trap is a review-stage gate, not a draft blocker: a
  // plan resume with unstructured friction answers must still complete.
  if draft_gates(&stripped, &scores, &evidence)
    .iter()
    .any(|gate| {
      !gate.passed
        && matches!(
          gate.gate_id,
          "interview-coverage" | "hole-punching" | "ears"
        )
    })
  {
    return Err(failure(
      cmd,
      id,
      4,
      "GateScoreBelowThreshold",
      "Draft checks failed. Inspect interview status for evidence.",
    ));
  }
  Ok(())
}

#[derive(serde::Serialize)]
struct DraftGate<'a> {
  gate_id: &'static str,
  passed: bool,
  evidence_event_ids: Vec<&'a str>,
}

/// Interview-core event types that define the session's answers. Every other
/// event — gates, reviewer panel, compile artifacts, beads, export and lock
/// lifecycle — is bookkeeping appended by derived commands (`gates run`,
/// `spec compile`, `beads generate`, `export`) and is excluded from derived
/// outputs so repeated runs stay idempotent and mutually consistent.
fn is_interview_core(event_type: &str) -> bool {
  matches!(
    event_type,
    "InterviewStarted" | "UserAnswerRecorded" | "InterviewAborted"
  )
}

fn interview_evidence_hash(events: &[EventEnvelope]) -> Result<String, CliFailure> {
  let evidence: Vec<_> = events
    .iter()
    .filter(|event| is_interview_core(&event.event_type))
    .collect();
  serde_json::to_vec(&evidence)
    .map(|bytes| canonical_sha256(&bytes))
    .map_err(|error| super::serialization_failure(error.to_string()))
}

fn question_slug(index: usize) -> String {
  QUESTIONS
    .get(index)
    .map_or("", |(title, _, _)| *title)
    .chars()
    .map(|c| {
      if c.is_ascii_alphanumeric() {
        c.to_ascii_lowercase()
      } else {
        '-'
      }
    })
    .collect::<String>()
    .trim_matches('-')
    .to_string()
}

/// Gates a given question index feeds, matching `draft_gates` evidence ranges.
fn supported_gates(index: usize) -> Vec<String> {
  let mut gates = vec!["interview-coverage".to_string()];
  match index {
    2 => gates.push("antithesis".to_string()),
    4 => gates.push("straw-man".to_string()),
    6 => gates.push("vorp".to_string()),
    11..=13 => gates.push("hole-punching".to_string()),
    14..=16 => gates.push("ears".to_string()),
    _ => {}
  }
  if (1..=6).contains(&index) {
    gates.push("pme".to_string());
  }
  gates
}

fn draft_gates<'a>(
  events: &'a [EventEnvelope],
  scores: &'a Assessment,
  pme_evidence: &'a PmeEvidence,
) -> Vec<DraftGate<'a>> {
  let answers: Vec<_> = events
    .iter()
    .filter(|e| e.event_type == "UserAnswerRecorded")
    .collect();
  let answer = |i: usize| {
    answers
      .get(i)
      .and_then(|event| event.payload.get("answer"))
      .and_then(Value::as_str)
  };
  let evidence = |start, count| {
    answers
      .iter()
      .skip(start)
      .take(count)
      .map(|event| event.event_id.as_str())
      .collect::<Vec<_>>()
  };
  let holes = HolePunchingResults {
    discovery_hole: answer(11).map(str::to_owned),
    edge_case_hole: answer(12).map(str::to_owned),
    motivation_dropoff: answer(13).map(str::to_owned),
  };
  // `answers` is filtered to `UserAnswerRecorded` only, so `answer(i)` is the
  // answer to question `i` directly. Validate each requirement with its own
  // pattern (14 EARS "The ... shall", 15 event "When ..., ... shall", 16 unwanted
  // "If ..., ... shall not"), matching `validate_answer`'s index>=14 check.
  let ears = (14..=16).all(|i| answer(i).is_some_and(|s| validate_requirement(i, s).is_ok()));
  let mut gates = vec![
    DraftGate {
      gate_id: "interview-coverage",
      passed: answers.len() == QUESTIONS.len(),
      evidence_event_ids: evidence(0, QUESTIONS.len()),
    },
    DraftGate {
      gate_id: "hole-punching",
      passed: holes.is_complete(),
      evidence_event_ids: evidence(11, 3),
    },
    DraftGate {
      gate_id: "straw-man",
      passed: pme_evidence.straw_man.passed,
      evidence_event_ids: evidence(4, 1),
    },
    DraftGate {
      gate_id: "ears",
      passed: ears,
      evidence_event_ids: evidence(14, 3),
    },
    // §12 pme gate: fails closed on missing/invalid PME evidence. When valid,
    // cite the answers backing the VORP/antithesis/straw-man evidence; when
    // invalid, the section names are the reviewer-question evidence before
    // SpecComplete.
    DraftGate {
      gate_id: "pme",
      passed: pme_evidence.is_valid(),
      evidence_event_ids: if pme_evidence.invalid_sections().is_empty() {
        let mut cited = evidence(2, 1);
        cited.extend(evidence(6, 1));
        cited.extend(evidence(4, 1));
        cited
      } else {
        pme_evidence
          .invalid_sections()
          .into_iter()
          .map(|s| s as &'a str)
          .collect()
      },
    },
  ];
  if scores.risks.is_some() {
    gates.push(DraftGate {
      gate_id: "antithesis",
      passed: scores.risks_pass(),
      evidence_event_ids: evidence(2, 1),
    });
  }
  if scores.vorp.is_some() {
    gates.push(DraftGate {
      gate_id: "vorp",
      passed: scores.vorp_pass(),
      evidence_event_ids: evidence(6, 1),
    });
  }
  // §26.8: the KIRK16 gate is a real contract check — the full answer set,
  // non-empty content for every zipped section, and valid EARS patterns for
  // the three requirement sections. Shared by `spec compile` and `gates run`
  // so both sides of the readiness comparison carry the same gate.
  let kirk_content_ok = (0..14).all(|i| answer(i).is_some_and(|s| !s.trim().is_empty()));
  gates.push(DraftGate {
    gate_id: "kirk16",
    passed: answers.len() == QUESTIONS.len() && kirk_content_ok && ears,
    evidence_event_ids: evidence(0, QUESTIONS.len()),
  });
  gates
}

/// Outcome of one artifact-validation gate (§14A.7): pass/fail plus the committed
/// validation events that prove it.
#[derive(Debug, Clone, Default)]
struct ArtifactGate {
  passed: bool,
  evidence_event_ids: Vec<String>,
}

impl ArtifactGate {
  /// Pass when the committed log carries a `validated: true` event of this type —
  /// the same readiness shape §8A.3 checks.
  fn committed(all: &[EventEnvelope], event_type: &str) -> Self {
    let evidence_event_ids: Vec<String> = all
      .iter()
      .filter(|e| {
        e.event_type == event_type
          && e.payload.get("validated").and_then(Value::as_bool) == Some(true)
      })
      .map(|e| e.event_id.clone())
      .collect();
    Self {
      passed: !evidence_event_ids.is_empty(),
      evidence_event_ids,
    }
  }
}

/// Artifact-validation gate outcomes for the §15 `cue-spec` and `enhanced-bead`
/// gates. Interview answers cannot establish these, so callers supply them: from
/// the committed log, or from a `cue vet` they just ran.
#[derive(Debug, Clone, Default)]
struct ArtifactGates {
  /// `cue vet` of the compiled KIRK and CUE spec artifacts (§26.9).
  cue_spec: ArtifactGate,
  /// `cue vet` of the generated enhanced beads (§26.10).
  enhanced_bead: ArtifactGate,
}

impl ArtifactGates {
  fn from_committed(all: &[EventEnvelope]) -> Self {
    Self {
      cue_spec: ArtifactGate::committed(all, "CueSpecValidated"),
      enhanced_bead: ArtifactGate::committed(all, "EnhancedBeadsValidated"),
    }
  }
}

/// §6A.4 gates row: render the draft gate pass/fail table.
fn render_gate_table(gates: &[DraftGate]) -> String {
  use std::fmt::Write as _;
  let mut table = String::from("Gate                    Result\n");
  table.push_str("-------------------- ------\n");
  for g in gates {
    let _ = writeln!(
      table,
      "{:<20} {}",
      g.gate_id,
      if g.passed { "pass" } else { "fail" }
    );
  }
  table.trim_end().to_string()
}

fn canonical_gate_results(
  events: &[EventEnvelope],
  artifacts: &ArtifactGates,
) -> Vec<clarity_web::reducer::GateResult> {
  let scores = Assessment::from_events(events);
  let evidence = pme_adapter::run(&pme_input(pme_extraction_context("canonical", events)));
  let draft = draft_gates(events, &scores, &evidence);
  let mut results: Vec<clarity_web::reducer::GateResult> = clarity_web::reducer::REQUIRED_GATES
    .iter()
    .map(|gid| {
      // `required-fields` and `kirk16` are both satisfied by a complete answer
      // set (14 zipped sections + EARS + metadata = 16), so they resolve against
      // the interview-coverage draft gate.
      let draft_id = if *gid == "required-fields" || *gid == "kirk16" {
        "interview-coverage"
      } else {
        gid
      };
      let found = draft.iter().find(|g| g.gate_id == draft_id);
      clarity_web::reducer::GateResult {
        gate_id: (*gid).to_string(),
        passed: found.is_some_and(|g| g.passed),
        evidence_event_ids: found
          .map(|g| {
            g.evidence_event_ids
              .iter()
              .map(|s| (*s).to_string())
              .collect()
          })
          .unwrap_or_default(),
      }
    })
    .collect();
  results.push(artifact_gate_result("cue-spec", &artifacts.cue_spec));
  results.push(artifact_gate_result(
    "enhanced-bead",
    &artifacts.enhanced_bead,
  ));
  results
}

fn artifact_gate_result(gate_id: &str, gate: &ArtifactGate) -> clarity_web::reducer::GateResult {
  clarity_web::reducer::GateResult {
    gate_id: gate_id.to_string(),
    passed: gate.passed,
    evidence_event_ids: gate.evidence_event_ids.clone(),
  }
}

fn pme_extraction_context(
  id: &str,
  events: &[EventEnvelope],
) -> clarity_web::providers::ExtractionContext {
  let answers = interview_answers(events);
  let answer_ids: Vec<String> = events
    .iter()
    .filter(|e| e.event_type == "UserAnswerRecorded")
    .take(QUESTIONS.len())
    .map(|e| e.event_id.clone())
    .collect();
  let profile = events
    .first()
    .and_then(|e| e.payload.get("profile"))
    .and_then(Value::as_str)
    .unwrap_or("");
  let combined = answers.join("\n").to_lowercase();
  let mut extra = json!({"answers":answers,"answer_ids":answer_ids});
  extra["personas"] = pme_personas(&answers);
  extra["cdi_entries"] = pme_cdi_entries(id, &answers, &answer_ids);
  extra["nfr"] = pme_nfr(&combined, profile);
  extra["brutal_truth_weights"] = pme_truth_weights(&combined);
  clarity_web::providers::ExtractionContext {
    document_type: Some(profile.to_string()),
    locale: Some("en".into()),
    schema: None,
    extra,
  }
}

fn interview_answers(events: &[EventEnvelope]) -> Vec<String> {
  events
    .iter()
    .filter(|e| e.event_type == "UserAnswerRecorded")
    .take(QUESTIONS.len())
    .filter_map(|e| {
      e.payload
        .get("answer")
        .and_then(Value::as_str)
        .map(str::to_string)
    })
    .collect()
}

// Personas derived by keyword scan of the persona and straw-man answers;
// severity comes from the specificity heuristic on the straw-man answer.
fn pme_personas(answers: &[String]) -> Value {
  use clarity_web::server::calculate_specificity;
  let persona_text = answers
    .iter()
    .enumerate()
    .filter(|(i, _)| *i == 3 || *i == 4)
    .map(|(_, a)| a.to_lowercase())
    .collect::<Vec<_>>();
  let severity = answers
    .get(4)
    .map_or(0.5, |text| round_score(calculate_specificity(text)));
  let mut limitations = Vec::new();
  for kind in [
    "lazy",
    "distracted",
    "risk_averse",
    "impatient",
    "forgetful",
  ] {
    if persona_text.iter().any(|t| t.contains(kind)) {
      limitations.push(json!({"type": kind, "severity": severity}));
    }
    if limitations.len() == 3 {
      break;
    }
  }
  if limitations.is_empty() {
    return json!([]);
  }
  // One persona object carrying every modeled limitation so the adapter's
  // `parse_limitations` reads all three slots instead of only the first.
  json!([{ "limitations": limitations }])
}

// CDI entries: problem statement (idx 1) and workaround evidence (idx 4).
fn pme_cdi_entries(id: &str, answers: &[String], answer_ids: &[String]) -> Value {
  use clarity_web::server::calculate_specificity;
  let mut entries = Vec::new();
  for (index, signal_type) in [(1usize, "problem"), (4, "workaround")] {
    if let Some(text) = answers.get(index) {
      let specificity = calculate_specificity(text);
      let strength = if specificity >= 0.6 {
        "high"
      } else if specificity >= 0.3 {
        "mixed"
      } else {
        "low"
      };
      entries.push(json!({
        "id": format!("cdi-{id}-{index}"),
        "participant": format!("interview-{id}"),
        "signals": [{"content":text,"type":signal_type,"strength":strength}],
        "outcome": "completed",
        "source_answer_id": answer_ids.get(index).cloned(),
      }));
    }
  }
  json!(entries)
}

// NFR tradeoffs: keyword scan across all answers, persona derived from profile.
fn pme_nfr(combined: &str, profile: &str) -> Value {
  let persona_type = match profile {
    "rust-web-service" | "rust-async-service" => "enterprise",
    "rust-ui" => "consumer_app",
    "rust-cli" | "rust-library" | "rust-storage" | "rust-refactor" => "internal_tool",
    _ => "startup",
  };
  let nfr_scan: [(&str, &str, &[&str]); 5] = [
    (
      "availability",
      "high",
      &["uptime", "availability", "outage", "reliab", "99.", "slas"],
    ),
    (
      "security",
      "high",
      &[
        "security",
        "auth",
        "encryption",
        "audit",
        "compliance",
        "privacy",
        "secret",
      ],
    ),
    (
      "latency_consistency",
      "medium",
      &[
        "latency",
        "fast",
        "slow",
        "performance",
        "response time",
        "p99",
      ],
    ),
    (
      "scalability",
      "medium",
      &[
        "scal",
        "load",
        "throughput",
        "concurrent",
        "fleet",
        "10x",
        "growth",
      ],
    ),
    (
      "maintainability",
      "medium",
      &[
        "maintain",
        "tech debt",
        "refactor",
        "operat",
        "observab",
        "debug",
      ],
    ),
  ];
  let mut selected = Vec::new();
  let mut rejected = Vec::new();
  for (category, level, keywords) in nfr_scan {
    if let Some(kw) = keywords.iter().find(|kw| combined.contains(*kw)) {
      let position = u8::try_from(selected.len() + 1).map_or(5, |p| p);
      selected.push(json!({
        "category":category,"priority":level,"position":position,
        "rationale":format!("Answer evidence: keyword {kw:?} in answers")
      }));
    } else {
      rejected.push(json!({"category":category,"priority":level}));
    }
  }
  json!({
    "recorded": !selected.is_empty(),
    "persona": persona_type,
    "trade_offs": selected,
    "rejected_categories": rejected
  })
}

// Brutal truth weights: keyword scan across all answers. Keys match the
// adapter's `parse_brutal_truth_weights` snake_case vocabulary.
fn pme_truth_weights(combined: &str) -> Value {
  let truth_scan: [(&str, f64, &[&str]); 4] = [
    ("scale_is_hard", 0.6, &["scale", "fleet", "10x", "growth"]),
    (
      "user_value_back_loaded",
      0.5,
      &["back-loaded", "backloaded", "long term", "eventually"],
    ),
    (
      "differentiation_back_loaded",
      0.5,
      &["differentiat", "compet", "unique"],
    ),
    (
      "sustaining_value_is_hard",
      0.4,
      &["sustain", "maintenance", "maintain"],
    ),
  ];
  let mut weights = serde_json::Map::new();
  for (name, weight, keywords) in truth_scan {
    if keywords.iter().any(|kw| combined.contains(kw)) {
      weights.insert(name.to_string(), json!(weight));
    }
  }
  json!(weights)
}

/// Shared context for the five PME event emitters (§12 contract).
#[derive(Clone, Copy)]
struct PmeEventCtx<'a> {
  cmd: &'static str,
  id: &'a str,
  state: &'a str,
}

fn pme_evidence_events(
  ctx: PmeEventCtx<'_>,
  evidence: &PmeEvidence,
  answers: &[&EventEnvelope],
) -> Vec<EventEnvelope> {
  let answer_id = |index: usize| -> Vec<String> {
    answers
      .get(index)
      .map(|e| vec![e.event_id.clone()])
      .unwrap_or_default()
  };
  let invalid = evidence.invalid_sections();
  let mut events = Vec::new();
  // 1. VORP scored: score + brutal truth weights + the answer backing VORP (idx 6).
  if let Some(vorp) = &evidence.vorp_score {
    events.push(pme_vorp_event(
      ctx,
      vorp,
      &evidence.brutal_truth_weights,
      &answer_id(6),
    ));
  }
  // 2. Failure categories mapped: the three antithesis points with categories.
  events.push(pme_antithesis_event(
    ctx,
    evidence,
    invalid.contains(&"antithesis"),
    &answer_id(2),
  ));
  // 3. Human limitations modeled + straw-man traps.
  events.push(pme_limitations_event(
    ctx,
    evidence,
    &invalid,
    &answer_id(4),
  ));
  // 4. CDI evidence recorded.
  events.push(pme_cdi_event(ctx, evidence));
  // 5. NFR tradeoffs recorded.
  events.push(pme_nfr_event(ctx, evidence, &answer_id(4)));
  events
}

fn pme_vorp_event(
  ctx: PmeEventCtx<'_>,
  vorp: &clarity_web::domain::assessment::VorpScore,
  brutal_truth_weights: &[(clarity_web::pme::define::brutal_truths::BrutalTruth, f64)],
  input_event_ids: &[String],
) -> EventEnvelope {
  let (weakest_name, weakest_score) = vorp.weakest_dimension();
  let weights: serde_json::Map<String, Value> = brutal_truth_weights
    .iter()
    .map(|(truth, weight)| (brutal_truth_key(*truth).to_string(), json!(weight)))
    .collect();
  let mut ev = session_event(ctx.id, 0, "PmeVorpScored", ctx.cmd, ctx.state);
  ev.payload = json!({
    "kind":"gate","gate_id":"vorp","passed":vorp.passes(),"threshold":0.75,"score":vorp.score,
    "evaluator_version":"pme-adapter-v1","input_event_ids":input_event_ids,
    "failure_reasons":vorp.recommendations(),
    "dimensions":{
      "value":vorp.value_score,"obvious":vorp.obvious_score,
      "real":vorp.real_score,"possible":vorp.possible_score
    },
    "weakest_dimension":{"dimension":weakest_name,"score":weakest_score},
    "brutal_truth_weights":weights,
    "replacement_comparison":vorp.replacement_comparison,
    "justification":vorp.justification
  });
  ev
}

const fn brutal_truth_key(
  truth: clarity_web::pme::define::brutal_truths::BrutalTruth,
) -> &'static str {
  use clarity_web::pme::define::brutal_truths::BrutalTruth;
  match truth {
    BrutalTruth::ScaleIsHard => "scale_is_hard",
    BrutalTruth::UserValueBackLoaded => "user_value_back_loaded",
    BrutalTruth::DifferentiationBackLoaded => "differentiation_back_loaded",
    BrutalTruth::SustainingValueHard => "sustaining_value_is_hard",
  }
}

fn pme_antithesis_event(
  ctx: PmeEventCtx<'_>,
  evidence: &PmeEvidence,
  antithesis_invalid: bool,
  input_event_ids: &[String],
) -> EventEnvelope {
  let antithesis_points: Vec<Value> = evidence
    .antithesis
    .iter()
    .map(|point| {
      json!({
        "statement":point.statement,
        "failure_categories":point.failure_categories,
        "specificity":point.specificity
      })
    })
    .collect();
  // Fixed-size array: always exactly three points (§12 contract).
  let mean_specificity = evidence
    .antithesis
    .iter()
    .map(|p| round_score(p.specificity))
    .sum::<f64>()
    / 3.0;
  let antithesis_pass = !antithesis_invalid
    && evidence
      .antithesis
      .iter()
      .all(|p| round_score(p.specificity) >= 0.30)
    && mean_specificity >= 0.60;
  let mut ev = session_event(ctx.id, 0, "PmeFailureCategoriesMapped", ctx.cmd, ctx.state);
  ev.payload = json!({
    "kind":"gate","gate_id":"antithesis","passed":antithesis_pass,"threshold":0.60,
    "evaluator_version":"pme-adapter-v1","input_event_ids":input_event_ids,
    "failure_reasons":evidence.antithesis.iter()
      .filter(|p| !p.is_valid())
      .map(|p| format!("Antithesis point missing failure categories: {}", p.statement))
      .collect::<Vec<_>>(),
    "antithesis_points":antithesis_points,"mean_specificity":mean_specificity
  });
  ev
}

fn pme_limitations_event(
  ctx: PmeEventCtx<'_>,
  evidence: &PmeEvidence,
  invalid: &[&str],
  input_event_ids: &[String],
) -> EventEnvelope {
  let limitations_pass = !invalid.contains(&"limitations") && !invalid.contains(&"straw_man");
  let mut ev = session_event(ctx.id, 0, "PmeHumanLimitationsModeled", ctx.cmd, ctx.state);
  ev.payload = json!({
    "kind":"gate","gate_id":"limitations","passed":limitations_pass,
    "evaluator_version":"pme-adapter-v1","input_event_ids":input_event_ids,
    "limitations":evidence.limitations.iter().zip(evidence.limitation_severities).map(|(l,severity)| json!({
      "type":format!("{l:?}").to_lowercase(),"severity":severity
    })).collect::<Vec<_>>(),
    "straw_man_traps":evidence.straw_man.traps_detected.iter().map(|t| t.label()).collect::<Vec<_>>(),
    "straw_man_passed":evidence.straw_man.passed
  });
  ev
}

fn pme_cdi_event(ctx: PmeEventCtx<'_>, evidence: &PmeEvidence) -> EventEnvelope {
  let mut ev = session_event(ctx.id, 0, "PmeCdiEvidenceRecorded", ctx.cmd, ctx.state);
  ev.payload = json!({
    "kind":"gate","gate_id":"cdi","passed":evidence.cdi.recorded,
    "evaluator_version":"pme-adapter-v1",
    "input_event_ids":evidence.cdi.source_answer_ids,
    "recorded":evidence.cdi.recorded,
    "avg_score":evidence.cdi.output.as_ref().map_or(0.0, |o| o.signal_analysis.avg_score),
    "entry_count":evidence.cdi.output.as_ref().map_or(0, |o| o.entries.len())
  });
  ev
}

fn pme_nfr_event(
  ctx: PmeEventCtx<'_>,
  evidence: &PmeEvidence,
  input_event_ids: &[String],
) -> EventEnvelope {
  let mut ev = session_event(ctx.id, 0, "PmeNfrTradeoffsRecorded", ctx.cmd, ctx.state);
  ev.payload = json!({
    "kind":"gate","gate_id":"nfr","passed":evidence.nfr.recorded,
    "evaluator_version":"pme-adapter-v1","input_event_ids":input_event_ids,
    "persona":evidence.nfr.persona.map_or(Value::Null, |p| json!(format!("{p:?}"))),
    "selected":evidence.nfr.selected.iter().map(|c| json!({
      "category":format!("{:?}",c.category),
      "priority":format!("{:?}",c.priority),
      "position":c.position
    })).collect::<Vec<_>>(),
    "rejected_categories":evidence.nfr.rejected_categories,
    "summary":evidence.nfr.summary().map(|s| json!({
      "persona":format!("{:?}",s.persona),
      "critical_nfrs":s.critical_nfrs.iter().map(|c| format!("{c:?}")).collect::<Vec<_>>(),
      "high_nfrs":s.high_nfrs.iter().map(|c| format!("{c:?}")).collect::<Vec<_>>(),
      "decision_count":s.decision_count,"gate_count":s.gate_count
    }))
  });
  ev
}

fn phase_order_violation(events: &[EventEnvelope]) -> Option<String> {
  let mut last_rank = 0;
  for (index, event) in events
    .iter()
    .filter(|e| e.event_type == "UserAnswerRecorded")
    .enumerate()
  {
    let expected = QUESTIONS.get(index)?;
    let phase = event.payload.get("phase").and_then(Value::as_str)?;
    if phase != expected.2.as_str() {
      return Some(format!(
        "answer {index} phase {phase:?} does not match question phase {:?}",
        expected.2.as_str()
      ));
    }
    let rank = expected.2.rank();
    if rank < last_rank {
      return Some("Double Diamond phases must not move backwards".into());
    }
    last_rank = rank;
  }
  None
}

fn compile_lattice_report(events: &[EventEnvelope]) -> Value {
  let answers: Vec<String> = events
    .iter()
    .filter(|e| e.event_type == "UserAnswerRecorded")
    .take(QUESTIONS.len())
    .filter_map(|e| {
      e.payload
        .get("answer")
        .and_then(Value::as_str)
        .map(str::to_string)
    })
    .collect();
  let join_idx = |indices: &[usize]| -> String {
    indices
      .iter()
      .filter_map(|i| answers.get(*i))
      .cloned()
      .collect::<Vec<_>>()
      .join("\n")
  };
  let ears_text = join_idx(&[14, 15, 16]);
  let ears = clarity_web::lattice::ears::parse_requirements(&ears_text);
  let problem = answers.first().cloned().unwrap_or_default();
  let solution = answers.get(5).cloned().unwrap_or_default();
  let inversion = clarity_web::lattice::inversion::invert(&problem, &solution);
  let effects = clarity_web::lattice::effects::trace_effects(&solution);
  let premortem_inputs: Vec<&str> = vec![
    answers.get(12).map_or("", String::as_str),
    answers.get(13).map_or("", String::as_str),
  ];
  let premortem = clarity_web::lattice::premortem::generate_premortem(&solution, &premortem_inputs);
  json!({
    "ears":{"requirements":ears.requirements.len(),"errors":ears.errors},
    "inversion":match inversion {
      Ok(output) => json!({"challenges":output.challenges.len(),"quality_score":output.quality_score,"critical_count":output.critical_count}),
      Err(err) => json!({"error":err.to_string()}),
    },
    "effects":{"effects":effects.effects.len(),"warnings":effects.warnings},
    "premortem":{"scenarios":premortem.scenarios.len(),"high_risk":premortem.high_risk_scenarios.len()},
    "kirk16":{"sections":KirkContract16::SECTION_TITLES.len(),"titles":KirkContract16::SECTION_TITLES}
  })
}
pub fn gates(id: &str, draft: bool) -> Output {
  const CMD: &str = "gates run";
  let store = open_store(CMD, Some(id.into()))?;
  let all = load(&store, CMD, id)?;
  require_complete_answers(CMD, id, &all)?;
  let events = repair::effective_interview(&all);
  // §8A.0: gate `gates run` through the pure reducer (rejected only from a
  // terminal/degraded state); the reducer owns state derivation.
  let gates_input = clarity_web::reducer::ValidatedInput {
    session_id: id.to_string(),
    gates: canonical_gate_results(&events, &ArtifactGates::from_committed(&all)),
    ..clarity_web::reducer::ValidatedInput::default()
  };
  let gates_state = reducer_gate(
    &store,
    &all,
    &ReducerCall {
      cmd: CMD,
      id,
      command: clarity_web::reducer::Command::GatesRun,
      input: gates_input,
      artifacts: None,
    },
  )?;
  let scores = Assessment::from_events(&events);
  let evidence = pme_adapter::run(&pme_input(pme_extraction_context(id, &events)));
  let gates = draft_gates(&events, &scores, &evidence);
  let committed = load(&store, CMD, id)?;
  if !draft {
    let out = summary_with_live_lock(&store, CMD, id, &committed)?;
    let mut pending = failure(
      CMD,
      id,
      4,
      "GateScoreBelowThreshold",
      "Interview coverage is complete. Full scoring and independent review are still pending.",
    );
    pending.last_seq = out.last_seq;
    pending.state = Some(gates_state.as_str());
    pending.remediation = Some(format!(
      "Run clarity gates run {id} --draft to inspect the draft gate checks."
    ));
    pending.evidence_event_ids = gates
      .iter()
      .flat_map(|g| g.evidence_event_ids.iter().copied())
      .map(str::to_string)
      .collect();
    pending.warnings = out.warnings;
    return Err(pending);
  }
  let head = InterviewPrompt::from_events(&committed)
    .head
    .ok_or_else(|| failure(CMD, id, 7, "SessionNotFound", "Missing session"))?;
  Ok(draft_gate_report(
    CMD,
    head,
    gates_state.as_str(),
    &scores,
    &gates,
  ))
}

fn draft_gate_report(
  cmd: &'static str,
  head: &EventEnvelope,
  state: &'static str,
  assessment: &Assessment,
  gates: &[DraftGate<'_>],
) -> CliOutput {
  let failed: Vec<_> = gates
    .iter()
    .filter(|g| !g.passed)
    .map(|g| g.gate_id)
    .collect();
  CliOutput {
    command: cmd,
    session_id: Some(head.session_id.clone()),
    state: Some(state),
    last_seq: head.seq,
    data: json!({
      "assessment": assessment,
      "gates": gates,
      "failed_gates": failed,
      "release_ready": false,
    }),
    warnings: vec![
      PLAINTEXT_STORAGE_WARNING.into(),
      "Further scoring and independent review pending.".into(),
    ],
    human: render_gate_table(gates),
  }
}

/// Derive the current session state from the committed prefix via the reducer's
/// canonical event-type derivation (§8A.0 reducer-first).
pub fn reducer_current_state(events: &[EventEnvelope]) -> clarity_web::reducer::SessionState {
  clarity_web::reducer::derive_session_state(events)
}

fn readiness_evidence(
  store: &FjallEventStore,
  id: &str,
  all: &[EventEnvelope],
) -> (bool, clarity_web::reducer::ProjectionReadiness) {
  use clarity_web::reducer::ProjectionReadiness;
  let projection =
    if session_projection::inspect(store, id, all).status == session_projection::Status::Written {
      ProjectionReadiness::Current
    } else {
      ProjectionReadiness::OutOfSync
    };
  let snapshot = all.last().is_some_and(|head| {
    head.event_hash.as_deref().is_some_and(|hash| {
      store
        .read_snapshot(id, head.seq, hash)
        .is_ok_and(|s| s.is_some())
        || store
          .write_snapshot(id, head.seq, hash, json!({ "event_count": all.len() }))
          .is_ok()
    })
  });
  (snapshot, projection)
}

/// Bundled arguments for one reducer gate invocation: the command routing and
/// validated input, plus the compile artifacts (when present) used to enrich
/// the reducer's decision events.
struct ReducerCall<'a> {
  cmd: &'static str,
  id: &'a str,
  command: clarity_web::reducer::Command,
  input: clarity_web::reducer::ValidatedInput,
  artifacts: Option<CompiledArtifacts<'a>>,
}

fn compile_reducer_gate(
  cmd: &'static str,
  id: &str,
  all: &[EventEnvelope],
  effective: &[EventEnvelope],
  artifacts: &CompiledArtifacts<'_>,
) -> Result<clarity_web::reducer::SessionState, CliFailure> {
  use clarity_web::reducer::{Command, SessionState, ValidatedInput};
  let command = match reducer_current_state(all) {
    SessionState::Interviewing
    | SessionState::NormalQuestioningFrozen
    | SessionState::RepairQuestioning => Command::Done,
    _ => Command::SpecCompile,
  };
  let call = ReducerCall {
    cmd,
    id,
    command,
    input: ValidatedInput {
      session_id: id.into(),
      kirk_section_count: artifacts.kirk_sections,
      gates: canonical_gate_results(effective, &ArtifactGates::from_committed(all)),
      repair_budget_remaining: clarity_web::reducer::REVIEWER_REPAIR_CAP
        .saturating_sub(clarity_web::reducer::repair_question_answer_count(all)),
      required_questions: (0..QUESTIONS.len()).map(question_slug).collect(),
      ..ValidatedInput::default()
    },
    artifacts: Some(*artifacts),
  };
  let (state, ()) = run_artifact_command(all, call, |effects| {
    if effects.contains(&ShellEffect::ArtifactCompile) {
      artifacts.validate(cmd, id)?;
    }
    let bead = if effects.contains(&ShellEffect::BeadGeneration) {
      let bundle = bead::validated_bundle(cmd, id, effective)?;
      Some(bundle.receipt(artifacts.hash)?)
    } else {
      None
    };
    Ok(((), bead))
  })?;
  Ok(state)
}

fn run_artifact_command<T>(
  full: &[EventEnvelope],
  mut call: ReducerCall<'_>,
  evaluate: impl FnOnce(&[ShellEffect]) -> Result<(T, Option<Value>), CliFailure>,
) -> Result<(clarity_web::reducer::SessionState, T), CliFailure> {
  let (_, plan) = accepted_decision(call.cmd, call.id, full, call.command, &call.input)?;
  if plan.shell_effects.is_empty()
    && plan.pre_effect_events.is_empty()
    && plan.post_effect_events.is_empty()
  {
    return evaluate(&[]).map(|(value, _)| (plan.result_state, value));
  }
  let store = open_store(call.cmd, Some(call.id.into()))?;
  let mut guard = if plan.pre_effect_events.is_empty() {
    acquire_effect_lock(&store, call.cmd, call.id, full)?
  } else {
    store
      .append_acquiring_lock_sync_all(&plan.pre_effect_events, &[])
      .map_err(|error| reducer_commit_error(&call, full, &error))?
  };
  let committed = load(&store, call.cmd, call.id)?;
  let result = (|| {
    let (value, bead_receipt) =
      evaluate(&plan.shell_effects).map_err(|error| bind_failure(error, &committed))?;
    let (snapshot, projection) = readiness_evidence(&store, call.id, &committed);
    call.input.snapshot_prefix_matches = snapshot;
    call.input.projection = projection;
    call.input.artifact_validation = ArtifactValidation::Passed;
    let accepted = accepted_decision(call.cmd, call.id, &committed, call.command, &call.input)?;
    commit_decision(
      &committed,
      &call,
      accepted,
      bead_receipt.as_ref(),
      DecisionWriter::Locked(&mut guard),
    )
    .map(|state| (state, value))
  })();
  refresh_projection(&store, call.id, Some(&mut guard));
  result
}

fn bind_failure(mut failure: CliFailure, full: &[EventEnvelope]) -> CliFailure {
  let view = InterviewPrompt::from_events(full);
  failure.state = Some(view.state.as_str());
  failure.last_seq = view.head.map_or(0, |event| event.seq);
  failure
}

fn reducer_commit_error(
  call: &ReducerCall<'_>,
  full: &[EventEnvelope],
  error: &FjallStoreError,
) -> CliFailure {
  let failure = super::write_failure(call.cmd, call.id, error);
  if failure.exit_code == 6 {
    bind_failure(failure, full)
  } else {
    failure
  }
}

fn accepted_decision(
  cmd: &'static str,
  id: &str,
  full: &[EventEnvelope],
  command: clarity_web::reducer::Command,
  input: &clarity_web::reducer::ValidatedInput,
) -> Result<
  (
    clarity_web::reducer::SessionState,
    clarity_web::reducer::ReducerDecision,
  ),
  CliFailure,
> {
  let current = reducer_current_state(full);
  let now = chrono::Utc::now().to_rfc3339();
  let decision = clarity_web::reducer::reduce(current, command, input, &now, full);
  if decision.accepted {
    return Ok((current, decision));
  }
  let err = decision
    .error
    .unwrap_or(clarity_web::reducer::ReducerError::CommandNotAllowedInState);
  let (exit_code, code) = if current == clarity_web::reducer::SessionState::RecoveredDegraded {
    (11, "RecoveredDegraded")
  } else {
    (err.exit_code(), err.as_str())
  };
  let mut error = failure(
    cmd,
    id,
    exit_code,
    code,
    &format!(
      "{} rejected in state {}",
      command.as_str(),
      current.as_str()
    ),
  );
  error.state = Some(current.as_str());
  error.last_seq = InterviewPrompt::from_events(full)
    .head
    .map_or(0, |event| event.seq);
  error.evidence_event_ids = full
    .iter()
    .rev()
    .take(3)
    .map(|e| e.event_id.clone())
    .collect();
  Err(error)
}

fn reducer_gate(
  store: &FjallEventStore,
  full: &[EventEnvelope],
  call: &ReducerCall<'_>,
) -> Result<clarity_web::reducer::SessionState, CliFailure> {
  let accepted = accepted_decision(call.cmd, call.id, full, call.command, &call.input)?;
  commit_decision(full, call, accepted, None, DecisionWriter::Store(store))
}

enum DecisionWriter<'guard, 'store> {
  Store(&'store FjallEventStore),
  Locked(&'guard mut SessionLockGuard<'store>),
}

fn commit_decision(
  full: &[EventEnvelope],
  call: &ReducerCall<'_>,
  (current, decision): (clarity_web::reducer::SessionState, ReducerDecision),
  bead_receipt: Option<&Value>,
  writer: DecisionWriter<'_, '_>,
) -> Result<clarity_web::reducer::SessionState, CliFailure> {
  let seq_base = next_seq(full)?;
  let mut seq = seq_base;
  let mut gate_events: Vec<EventEnvelope> = Vec::new();
  for ev in decision
    .pre_effect_events
    .into_iter()
    .chain(decision.post_effect_events)
  {
    let mut enriched = enrich_reducer_event(call.id, ev, call.artifacts.as_ref());
    if let Some(artifacts) = call.artifacts {
      repair::bind_prompt(&mut enriched, artifacts.pme);
    }
    if let Some(receipt) = bead_receipt.filter(|_| {
      matches!(
        enriched.event_type.as_str(),
        "EnhancedBeadsGenerated" | "EnhancedBeadsValidated"
      )
    }) {
      enriched.payload = receipt.clone();
    }
    enriched.seq = seq;
    // Re-derive the idempotency key from the committed seq so it always matches
    // the position the event actually lands at. `build_event` can capture a stale
    // `seq` (e.g. `SpecCompleted` built before the counter advances), which would
    // otherwise collide with the previous event's key.
    enriched.idempotency_key = format!("{}:{}:{seq}", call.command.as_str(), call.id);
    gate_events.push(enriched);
    seq += 1;
  }
  // §8A.0 field 6 / §18A.2: the decision events and their derived-index updates
  // commit in ONE batch with the session lock so the derived head cannot drift
  // from the committed log. Derived updates only apply when there are gate events.
  let derived: Vec<clarity_web::storage::fjall_event_store::DerivedIndexEntry> =
    if gate_events.is_empty() {
      Vec::new()
    } else {
      decision
        .derived_index_updates
        .iter()
        .map(
          |u| clarity_web::storage::fjall_event_store::DerivedIndexEntry {
            index: u.index.clone(),
            key: u.key.clone(),
            value: u.value.clone(),
          },
        )
        .collect()
    };
  // §12: emit PME evidence for the answers actually reviewed. Repeated compile
  // calls without new evidence do not append another PME block.
  let is_compile = matches!(
    call.command,
    clarity_web::reducer::Command::SpecCompile | clarity_web::reducer::Command::Done
  );
  // §8A.2 idempotency: dedupe PME evidence so a repeated compile does not
  // re-append. `PmeVorpScored` is conditional on a scored VORP, so key off the
  // unconditional `PmeCdiEvidenceRecorded` marker instead.
  let pme_already_emitted = full
    .iter()
    .rev()
    .take_while(|e| e.event_type != "UserAnswerRecorded")
    .any(|e| e.event_type == "PmeCdiEvidenceRecorded" || e.event_type == "PmeVorpScored");
  if let Some(art) = call
    .artifacts
    .filter(|_| is_compile && !pme_already_emitted && !gate_events.is_empty())
  {
    let effective = repair::effective_interview(full);
    let answer_events: Vec<&EventEnvelope> = effective
      .iter()
      .filter(|e| e.event_type == "UserAnswerRecorded")
      .collect();
    for mut ev in pme_evidence_events(
      PmeEventCtx {
        cmd: call.cmd,
        id: call.id,
        state: current.as_str(),
      },
      art.pme,
      &answer_events,
    ) {
      ev.seq = seq;
      ev.idempotency_key = format!("pme:{}:{seq}", call.id);
      gate_events.push(ev);
      seq += 1;
    }
  }
  // Exhaustion is the terminal record even when the compile also emits PME
  // evidence. Keep it last so the delivered receipt identifies that record.
  order_terminal_events(&mut gate_events, call, seq_base);
  if !gate_events.is_empty() {
    append_decision(writer, call, &gate_events, &derived, decision.lock_action).map_err(
      |error| {
        if error.exit_code == 6 {
          bind_failure(error, full)
        } else {
          error
        }
      },
    )?;
  }
  // §6A.2 exit 12: a terminal InterviewExhausted state is a hard failure, not a
  // success. The decision events are already committed, so the state is preserved
  // at the last committed event per §6A.5.
  if is_compile && decision.result_state == clarity_web::reducer::SessionState::InterviewExhausted {
    return Err(interview_exhausted(call.cmd, call.id, &gate_events));
  }
  Ok(decision.result_state)
}

fn append_decision(
  writer: DecisionWriter<'_, '_>,
  call: &ReducerCall<'_>,
  events: &[EventEnvelope],
  derived: &[clarity_web::storage::fjall_event_store::DerivedIndexEntry],
  lock_action: clarity_web::reducer::LockAction,
) -> Result<(), CliFailure> {
  let on_error = |error| super::write_failure(call.cmd, call.id, &error);
  let store = match writer {
    DecisionWriter::Store(store) => store,
    DecisionWriter::Locked(guard) => {
      return guard.append_refreshing(events, derived).map_err(on_error)
    }
  };
  let mut guard = if lock_action == clarity_web::reducer::LockAction::Release {
    store
      .append_abort_sync_all(events, derived)
      .map_err(on_error)?;
    None
  } else {
    Some(
      store
        .append_acquiring_lock_sync_all(events, derived)
        .map_err(on_error)?,
    )
  };
  refresh_projection(store, call.id, guard.as_mut());
  Ok(())
}

fn interview_exhausted(cmd: &'static str, id: &str, events: &[EventEnvelope]) -> CliFailure {
  let mut error = failure(cmd, id, 12, "InterviewExhausted", "Interview exhausted: some required gates still fail and this revision cannot ask more repair questions.");
  error.state = Some("InterviewExhausted");
  error.remediation = Some(format!("Export the evidence with clarity interview export {id}, or use interview revise to start a new revision."));
  if let Some(event) = events
    .iter()
    .rev()
    .find(|event| event.event_type == "InterviewExhausted")
  {
    error.last_seq = event.seq;
    error.evidence_event_ids.push(event.event_id.clone());
  }
  error
}

fn order_terminal_events(events: &mut [EventEnvelope], call: &ReducerCall<'_>, start: u64) {
  let Some(suffix_start) = events.iter().position(|event| {
    matches!(
      event.event_type.as_str(),
      "InterviewExhausted" | "SpecCompleted"
    )
  }) else {
    return;
  };
  if let Some(suffix) = events.get_mut(suffix_start..) {
    suffix.rotate_left(1);
  }
  for (seq, event) in (start..).zip(events) {
    event.seq = seq;
    event.idempotency_key = format!("{}:{}:{seq}", call.command.as_str(), call.id);
  }
}

/// Enrich a reducer-emitted event with the artifact hashes the compile step
/// computes, so committed artifact events carry schema/payload/prefix hashes.
fn enrich_reducer_event(
  id: &str,
  mut ev: EventEnvelope,
  artifacts: Option<&CompiledArtifacts<'_>>,
) -> EventEnvelope {
  let Some(art) = artifacts else { return ev };
  let payload = match ev.event_type.as_str() {
    "ReviewerPanelStarted" => json!({
      "kind": "reviewer",
      "panel_size": 6,
      "reviewer_set": clarity_web::reducer::REVIEWER_GATE
        .iter()
        .map(|(name, gate)| json!({"reviewer": name, "owning_gate": gate}))
        .collect::<Vec<_>>(),
      "reviewed_event_prefix_hash": art.hash,
      "rubric_schema_hashes": [canonical_sha256(include_bytes!("../../schemas/reviewer-report.cue"))],
      "artifact_ids_reviewed": [format!("{id}-kirk"), format!("{id}-cue-spec")],
      "gate_results": art.gates.iter().map(|g| json!({"gate": g.gate_id, "passed": g.passed})).collect::<Vec<_>>()
    }),
    "KirkCompiled" => {
      let bytes = serde_json::to_vec(art.kirk).unwrap_or_default();
      json!({
        "kind": "artifact", "artifact_kind": "kirk16",
        "artifact_id": format!("{id}-kirk"),
        "schema_hash": canonical_sha256(include_bytes!("../../schemas/kirk.cue")),
        "payload_hash": canonical_sha256(&bytes),
        "source_event_prefix_hash": art.hash,
        "validated": true,
        "section_count": art.kirk_sections
      })
    }
    "CueSpecCompiled" => {
      let bytes = serde_json::to_vec(art.spec).unwrap_or_default();
      json!({
        "kind": "artifact", "artifact_kind": "cue-spec",
        "artifact_id": format!("{id}-cue-spec"),
        "schema_hash": canonical_sha256(include_bytes!("../../schemas/clarity-spec.cue")),
        "payload_hash": canonical_sha256(&bytes),
        "source_event_prefix_hash": art.hash, "validated": true
      })
    }
    "CueSpecValidated" => {
      let bytes = serde_json::to_vec(art.spec).unwrap_or_default();
      json!({
        "kind": "artifact", "artifact_kind": "cue-spec",
        "artifact_id": format!("{id}-cue-spec-validated"),
        "schema_hash": canonical_sha256(include_bytes!("../../schemas/clarity-spec.cue")),
        "payload_hash": canonical_sha256(&bytes),
        "source_event_prefix_hash": art.hash, "validated": true
      })
    }
    _ => return ev,
  };
  ev.payload = payload;
  ev
}

/// Build the 16 KIRK16 sections (14 zipped questions + EARS + metadata) and
/// enforce the canonical section-title contract (§26.8).
#[allow(clippy::too_many_arguments)]
fn build_kirk_sections(
  cmd: &'static str,
  id: &str,
  events: &[EventEnvelope],
  last: &EventEnvelope,
  hash: &str,
  gates: &[DraftGate],
) -> Result<Vec<Value>, CliFailure> {
  let mut sections: Vec<Value> = QUESTIONS
    .iter()
    .take(14)
    .zip(events.iter().skip(1))
    .enumerate()
    .map(|(index, ((title, _, _), event))| {
      json!({
        "index":index,"title":title,"content":event.payload.get("answer"),
        "evidence_event_ids":[event.event_id]
      })
    })
    .collect();
  let answers: Vec<_> = events.iter().skip(15).collect();
  let ids: Vec<String> = answers.iter().map(|e| e.event_id.clone()).collect();
  let content = answers
    .iter()
    .filter_map(|e| e.payload.get("answer").and_then(Value::as_str))
    .collect::<Vec<_>>()
    .join("\n");
  sections.push(
    json!({"index":14,"title":"EARS Requirements","content":content,"evidence_event_ids":ids}),
  );
  sections.push(json!({
    "index":15,"title":"Compilation Metadata","content":"Draft pending review",
    "evidence_event_ids":[last.event_id],
    "metadata":{"generated_at":last.created_at,"event_log_last_seq":last.seq,
      "event_log_hash":hash,"ai_provider":"clarity-local","model":"kirk-compile-v1",
      "reviewer_panel_results":[],"gate_results":gates}
  }));
  // §26.8 KIRK16 contract: section titles must match the canonical contract
  // and every content section must carry evidence.
  for (index, section) in sections.iter().enumerate() {
    let title = section.get("title").and_then(Value::as_str).unwrap_or("");
    if title != KirkContract16::SECTION_TITLES[index] {
      return Err(failure(
        cmd,
        id,
        5,
        "SchemaValidationFailed",
        &format!(
          "KIRK16 section {index} title {title:?} violates the canonical contract {:?}",
          KirkContract16::SECTION_TITLES[index]
        ),
      ));
    }
    if index < 15 {
      let content = section.get("content").and_then(Value::as_str).unwrap_or("");
      if content.trim().is_empty() {
        return Err(failure(
          cmd,
          id,
          5,
          "SchemaValidationFailed",
          &format!("KIRK16 section {index} ({title}) has empty content"),
        ));
      }
    }
  }
  Ok(sections)
}
pub fn compile(id: &str) -> Output {
  const CMD: &str = "spec compile";
  let all = complete_answers(CMD, id)?;
  if reducer_current_state(&all) == clarity_web::reducer::SessionState::InterviewExhausted {
    return Err(interview_exhausted(CMD, id, &all));
  }
  verify_schema_manifest(CMD, id)?;
  let events = repair::effective_interview(&all);
  // §11 Double Diamond ordering: effective answers must carry the question
  // bank's phase and never move backwards through the phases.
  if let Some(violation) = phase_order_violation(&events) {
    return Err(failure(CMD, id, 7, "InvalidHistory", violation.as_str()));
  }
  let last = all
    .iter()
    .rev()
    .find(|event| is_interview_core(&event.event_type))
    .ok_or_else(|| failure(CMD, id, 7, "SessionNotFound", "Missing answers"))?;
  let hash = interview_evidence_hash(&all)?;
  let profile = events.first().and_then(|e| e.payload.get("profile"));
  let scores = Assessment::from_events(&events);
  let evidence = pme_adapter::run(&pme_input(pme_extraction_context(id, &events)));
  let gates = draft_gates(&events, &scores, &evidence);
  let sections = build_kirk_sections(CMD, id, &events, last, hash.as_str(), &gates)?;
  let requirements = compile_requirements(&events);
  // §26.8: the KIRK16 gate passes only when all 16 sections are present. The
  // section list is always built as 14 zipped questions + EARS + metadata, so it
  // is complete exactly when the interview has the full answer set.
  let kirk_section_count = sections.len();
  // §6A.4 `spec compile` data contract: expose the artifact ids and schema hashes
  // (not just the raw artifacts). Hoist the schema hashes so the kirk/spec bodies
  // and the data envelope agree byte-for-byte.
  let kirk_schema_hash = canonical_sha256(include_bytes!("../../schemas/kirk.cue"));
  let cue_schema_hash = canonical_sha256(include_bytes!("../../schemas/clarity-spec.cue"));
  let kirk_artifact_id = format!("{id}-kirk");
  let cue_artifact_id = format!("{id}-cue-spec");
  let kirk = json!({
    "schema_version":"1.0.0","schema_hash":kirk_schema_hash,
    "session_id":id,"profile":profile,"sections":sections
  });
  let spec = json!({
    "schema_version":"1.0.0","session_id":id,"profile":profile,
    "requirements":requirements,"gate_results":gates,
    "metadata":{"generated_at":last.created_at,"source_event_prefix_hash":hash,
      "ai_provider":"clarity-local","model":"kirk-compile-v1"}
  });
  let artifacts = CompiledArtifacts {
    kirk: &kirk,
    spec: &spec,
    hash: &hash,
    gates: &gates,
    kirk_sections: kirk_section_count,
    pme: &evidence,
  };
  // §8A.0: run the pure reducer to gate the command, derive the resulting state,
  // and append the reducer's decision events (enriched with artifact hashes) so
  // the committed log reflects the reducer's transitions.
  let state = compile_reducer_gate(CMD, id, &all, &events, &artifacts)?;
  let store = open_store(CMD, Some(id.into()))?;
  let committed = load(&store, CMD, id)?;
  let mut out = summary_with_live_lock(&store, CMD, id, &committed)?;
  out.state = Some(state.as_str());
  out.data = json!({
    "draft":true,
    "projection_status":out.data.get("projection_status"),
    "question":out.data.get("question"),
    "question_counts":out.data.get("question_counts"),
    "repair_question_counts":out.data.get("repair_question_counts"),
    "next_action":out.data.get("next_action"),
    "kirk_artifact_id":kirk_artifact_id,
    "cue_artifact_id":cue_artifact_id,
    "schema_hashes":{"kirk":kirk_schema_hash,"cue":cue_schema_hash},
    "kirk":kirk,
    "spec":spec,
    "pme":{"valid":evidence.is_valid(),"invalid_sections":evidence.invalid_sections(),
      "vorp_score":evidence.vorp_score.as_ref().map(|vorp| vorp.score)},
    "lattices":compile_lattice_report(&events)
  });
  out
    .warnings
    .push("Private draft includes answers. Release gates and reviewer approval pending.".into());
  let draft = draft_human(id, &events);
  if state == clarity_web::reducer::SessionState::RepairQuestioning {
    out.human.insert_str(0, &format!("{draft}\n\n"));
  } else {
    out.human = draft;
  }
  Ok(out)
}

/// Artifact inventory for the start/resume/status data contract (§6A.4): the
/// compile/export artifact events with their ids, types, and sequence numbers.
fn artifact_inventory(events: &[EventEnvelope]) -> Vec<Value> {
  events
    .iter()
    .filter(|e| {
      matches!(
        e.event_type.as_str(),
        "KirkCompiled" | "CueSpecCompiled" | "EnhancedBeadsValidated" | "CompileExported"
      )
    })
    .map(|e| {
      json!({
        "artifact_id":e.payload.get("artifact_id"),
        "event_type":e.event_type,
        "seq":e.seq
      })
    })
    .collect()
}

/// The three EARS requirements derived from the later interview answers (§26.8).
fn compile_requirements(events: &[EventEnvelope]) -> Vec<Value> {
  ["ubiquitous", "event-driven", "unwanted"]
    .into_iter()
    .zip(events.iter().skip(15))
    .map(|(kind, event)| {
      json!({
        "id":format!("req-{kind}"),"kind":kind,"text":event.payload.get("answer"),
        "evidence_event_ids":[event.event_id]
      })
    })
    .collect()
}

/// Human-readable private-draft body for `spec compile` (§6A.4).
fn draft_human(id: &str, events: &[EventEnvelope]) -> String {
  format!(
    "Private draft for {id} (review pending)\n{}",
    QUESTIONS
      .iter()
      .zip(events.iter().skip(1))
      .map(|((title, _, _), e)| format!(
        "\n{title}\n{}",
        e.payload
          .get("answer")
          .and_then(Value::as_str)
          .map_or("", |s| s)
      ))
      .collect::<Vec<_>>()
      .join("\n")
  )
}

/// The compiled draft artifacts persisted alongside the session log.
#[derive(Clone, Copy)]
struct CompiledArtifacts<'a> {
  kirk: &'a Value,
  spec: &'a Value,
  hash: &'a str,
  gates: &'a [DraftGate<'a>],
  /// Number of KIRK16 sections committed (must be 16 for readiness).
  kirk_sections: usize,
  pme: &'a PmeEvidence,
}

impl CompiledArtifacts<'_> {
  fn validate(self, cmd: &'static str, id: &str) -> Result<(), CliFailure> {
    cue_vet(
      self.kirk,
      include_bytes!("../../schemas/kirk.cue"),
      "#KirkContract16",
    )
    .and_then(|()| {
      cue_vet(
        self.spec,
        include_bytes!("../../schemas/clarity-spec.cue"),
        "#ClaritySpec",
      )
    })
    .map_err(|error| error.into_failure(cmd, id, "compiled artifact"))
  }
}

enum CueVetError {
  Staging(String),
  Unavailable(String),
  Rejected(String),
}

impl CueVetError {
  fn into_failure(self, cmd: &'static str, id: &str, artifact: &str) -> CliFailure {
    match self {
      Self::Staging(detail) => failure(
        cmd,
        id,
        5,
        "ArtifactGenerationIncomplete",
        &format!("Could not stage {artifact} for CUE validation: {detail}"),
      ),
      Self::Unavailable(detail) => {
        let mut error = failure(
          cmd,
          id,
          7,
          "CueUnavailable",
          &format!("Cannot run CUE validation: {detail}"),
        );
        error.remediation =
          Some("Install CUE on PATH or use the offline kit, then retry this session.".into());
        error
      }
      Self::Rejected(detail) => failure(
        cmd,
        id,
        5,
        "SchemaValidationFailed",
        &format!("{artifact} failed CUE validation: {detail}"),
      ),
    }
  }
}

fn cue_vet(artifact: &Value, schema_bytes: &[u8], definition: &str) -> Result<(), CueVetError> {
  let dir = tempfile::tempdir().map_err(|e| CueVetError::Staging(format!("tempdir: {e}")))?;
  let art_path = dir.path().join("artifact.json");
  let schema_path = dir.path().join("schema.cue");
  std::fs::write(
    &art_path,
    serde_json::to_vec_pretty(artifact).map_err(|e| CueVetError::Staging(e.to_string()))?,
  )
  .map_err(|e| CueVetError::Staging(format!("write artifact: {e}")))?;
  std::fs::write(&schema_path, schema_bytes)
    .map_err(|e| CueVetError::Staging(format!("write schema: {e}")))?;
  let out = std::process::Command::new("cue")
    .arg("vet")
    .arg(&schema_path)
    .arg(&art_path)
    .args(["-d", definition, "-c"])
    .output()
    .map_err(|e| CueVetError::Unavailable(e.to_string()))?;
  match out.status.code() {
    Some(0) => Ok(()),
    Some(_) => {
      let detail = String::from_utf8_lossy(&out.stderr);
      let detail = detail.trim();
      Err(CueVetError::Rejected(if detail.is_empty() {
        "cue vet rejected the artifact".to_owned()
      } else {
        detail.to_owned()
      }))
    }
    None => Err(CueVetError::Unavailable(format!(
      "cue vet ended with {}",
      out.status
    ))),
  }
}

enum SchemaRoot {
  Checkout(PathBuf),
  Installed(PathBuf),
}

fn trusted_schema_root() -> SchemaRoot {
  std::env::var_os("CLARITY_KIT_ROOT").map_or_else(
    || SchemaRoot::Checkout(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")),
    |root| SchemaRoot::Installed(root.into()),
  )
}

fn verify_schema_manifest(cmd: &'static str, id: &str) -> Result<(), CliFailure> {
  verify_schema_manifest_at(&trusted_schema_root(), cmd, id)
}

/// §17A.6/§17A.8: verify every manifest entry under `repo_root`. Each schema
/// must hash to its recorded SHA-256 and declare every `required_definitions`
/// name; a missing or undeclared definition fails closed.
fn verify_schema_manifest_at(
  root: &SchemaRoot,
  cmd: &'static str,
  id: &str,
) -> Result<(), CliFailure> {
  let repo_root = match root {
    SchemaRoot::Checkout(path) | SchemaRoot::Installed(path) => path,
  };
  let manifest_path = repo_root.join("schemas/manifest.json");
  let text = std::fs::read_to_string(&manifest_path)
    .map_err(|e| failure(cmd, id, 7, "SchemaTrustManifestUnreadable", &e.to_string()))?;
  if matches!(root, SchemaRoot::Installed(_)) && text != include_str!("../../schemas/manifest.json")
  {
    return Err(failure(
      cmd,
      id,
      5,
      "SchemaTrustManifestMismatch",
      "Installed schema manifest does not match this Clarity build",
    ));
  }
  let manifest: Value = serde_json::from_str(&text)
    .map_err(|e| failure(cmd, id, 7, "SchemaTrustManifestInvalid", &e.to_string()))?;
  let entries = manifest
    .get("schemas")
    .and_then(Value::as_array)
    .ok_or_else(|| {
      failure(
        cmd,
        id,
        7,
        "SchemaTrustManifestInvalid",
        "schemas array absent",
      )
    })?;
  for entry in entries {
    let rel = entry
      .get("path")
      .and_then(Value::as_str)
      .filter(|p| !p.is_empty());
    let expected = entry
      .get("sha256")
      .and_then(Value::as_str)
      .filter(|h| !h.is_empty());
    let (Some(rel), Some(expected)) = (rel, expected) else {
      return Err(failure(
        cmd,
        id,
        7,
        "SchemaTrustManifestInvalid",
        "schema entry lacks path or sha256",
      ));
    };
    let bytes = std::fs::read(repo_root.join(rel))
      .map_err(|_| failure(cmd, id, 5, "SchemaTrustFileMissing", rel))?;
    let actual = canonical_sha256(&bytes);
    let actual_hex = actual.strip_prefix("sha256:").unwrap_or(&actual);
    if actual_hex != expected {
      return Err(failure(cmd, id, 5, "SchemaTrustManifestMismatch", rel));
    }
    let definitions = entry
      .get("required_definitions")
      .and_then(Value::as_array)
      .ok_or_else(|| {
        failure(
          cmd,
          id,
          5,
          "SchemaTrustManifestMismatch",
          &format!("{rel}: required_definitions absent from manifest"),
        )
      })?;
    for definition in definitions {
      let name = definition.as_str().unwrap_or("");
      if !schema_declares(&bytes, name) {
        return Err(failure(
          cmd,
          id,
          5,
          "SchemaTrustManifestMismatch",
          &format!("{rel}: missing required definition {name}"),
        ));
      }
    }
  }
  Ok(())
}

/// §17A.6: a definition counts as declared only by a column-0 line `#Name:` in
/// the CUE schema. Non-UTF-8 bytes and empty names declare nothing, and a
/// longer definition sharing the prefix (`#Question` vs `#QuestionBank:`) does
/// not satisfy the requirement.
fn schema_declares(bytes: &[u8], name: &str) -> bool {
  let Ok(text) = std::str::from_utf8(bytes) else {
    return false;
  };
  !name.is_empty()
    && text.lines().any(|line| {
      line
        .strip_prefix(name)
        .is_some_and(|rest| rest.trim_start().starts_with(':'))
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
  use super::*;
  use std::path::Path;

  // §17A.6/§17A.8 manifest tests run against a staged repo root so a regressed
  // schema can be exercised without touching the real `schemas/` directory.
  fn staged_repo(cue: &str, manifest: &Value) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join("schemas")).expect("schemas dir");
    std::fs::write(dir.path().join("schemas/staged.cue"), cue).expect("write cue");
    std::fs::write(
      dir.path().join("schemas/manifest.json"),
      manifest.to_string(),
    )
    .expect("write manifest");
    dir
  }

  fn staged_manifest(cue: &str, required: Option<Value>) -> Value {
    let digest = canonical_sha256(cue.as_bytes());
    let mut entry = serde_json::json!({
      "path": "schemas/staged.cue",
      "sha256": digest.strip_prefix("sha256:").unwrap_or(&digest),
    });
    if let Some(required) = required {
      entry["required_definitions"] = required;
    }
    serde_json::json!({"schemas": [entry]})
  }

  #[test]
  fn schema_manifest_accepts_required_definitions_the_file_declares() {
    let cue = "#Alpha: {}\n#Beta: {}\n";
    let manifest = staged_manifest(cue, Some(serde_json::json!(["#Alpha", "#Beta"])));
    let dir = staged_repo(cue, &manifest);
    assert!(verify_staged_manifest(dir.path()).is_ok());
  }

  #[test]
  fn schema_manifest_rejects_absent_required_definition() {
    let cue = "#Alpha: {}\n";
    let manifest = staged_manifest(cue, Some(serde_json::json!(["#Alpha", "#Gone"])));
    let dir = staged_repo(cue, &manifest);
    let err =
      verify_staged_manifest(dir.path()).expect_err("absent required definition must fail closed");
    assert_eq!(err.error_code, "SchemaTrustManifestMismatch");
    assert_eq!(err.exit_code, 5);
    assert!(err.message.contains("#Gone"));
  }

  #[test]
  fn schema_manifest_rejects_definition_only_declared_as_a_longer_name() {
    let cue = "#QuestionBank: {}\n";
    let manifest = staged_manifest(cue, Some(serde_json::json!(["#Question"])));
    let dir = staged_repo(cue, &manifest);
    let err = verify_staged_manifest(dir.path())
      .expect_err("prefix-only definition must not satisfy the requirement");
    assert_eq!(err.error_code, "SchemaTrustManifestMismatch");
  }

  #[test]
  fn schema_manifest_without_required_definitions_fails_closed() {
    let cue = "#Alpha: {}\n";
    let manifest = staged_manifest(cue, None);
    let dir = staged_repo(cue, &manifest);
    let err = verify_staged_manifest(dir.path())
      .expect_err("missing required_definitions must fail closed");
    assert_eq!(err.error_code, "SchemaTrustManifestMismatch");
  }

  #[test]
  fn schema_manifest_without_schemas_array_fails_closed() {
    let dir = staged_repo("", &serde_json::json!({}));
    let err =
      verify_staged_manifest(dir.path()).expect_err("manifest without schemas must fail closed");
    assert_eq!(err.error_code, "SchemaTrustManifestInvalid");
  }

  #[test]
  fn schema_manifest_entry_without_hash_fails_closed() {
    let manifest = serde_json::json!({"schemas": [{
      "path": "schemas/staged.cue",
      "sha256": "",
      "required_definitions": ["#Alpha"],
    }]});
    let dir = staged_repo("#Alpha: {}\n", &manifest);
    let err =
      verify_staged_manifest(dir.path()).expect_err("entry without a hash must fail closed");
    assert_eq!(err.error_code, "SchemaTrustManifestInvalid");
  }

  #[test]
  fn repository_manifest_declares_every_required_definition() {
    assert!(
      verify_staged_manifest(Path::new(env!("CARGO_MANIFEST_DIR")).join("..").as_path()).is_ok(),
      "repository schemas must declare every definition schemas/manifest.json requires"
    );
  }

  fn verify_staged_manifest(path: &Path) -> Result<(), CliFailure> {
    verify_schema_manifest_at(&SchemaRoot::Checkout(path.into()), "beads generate", "sid")
  }

  #[test]
  fn failed_export_publication_closes_raw_request_without_claiming_success(
  ) -> Result<(), Box<dyn std::error::Error>> {
    use clarity_web::reducer::{Command, ValidatedInput};
    let dir = tempfile::tempdir()?;
    let store = FjallEventStore::open(dir.path())?;
    let id = "clarity-raw-export-failure";
    let mut start = session_event(id, 1, "InterviewStarted", "interview start", "Interviewing");
    start.payload["profile"] = json!("rust-cli");
    drop(store.append_acquiring_lock_sync_all(&[start], &[])?);
    let all = store.load_events(id)?;
    let source_hash = all[0]
      .event_hash
      .as_deref()
      .ok_or("missing sealed source hash")?;
    let root = project_root(dir.path())?;
    let target = export_path(&root, root.as_path().join("clarity-export-blocked.jsonl"))?;
    let meta = export_metadata(id, &all, &[&all[0]], &target, true)
      .unwrap()
      .1;
    let (_, decision) = accepted_decision(
      EXPORT,
      id,
      &all,
      Command::InterviewExport,
      &ValidatedInput {
        session_id: id.into(),
        raw_requested: true,
        raw_export_consent: true,
        ..ValidatedInput::default()
      },
    )
    .unwrap();
    let error = publish_export(
      &store,
      decision,
      meta,
      || {
        let log = store.load_events(id).unwrap();
        let request = log.last().expect("committed request before I/O");
        assert_eq!(request.event_type, "RawExportRequested");
        assert_eq!(request.payload["consent_granted"], true);
        std::fs::create_dir(target.as_path())?;
        session_projection::write_export(&target, id, source_hash, &all, true)
      },
      &target,
    )
    .unwrap_err();
    assert_eq!(error.exit_code, 7);
    assert_eq!(error.error_code, "ExportWriteFailed");
    assert_eq!(error.state, Some("Interviewing"));
    let log = store.load_events(id)?;
    assert!(log.iter().all(|e| e.event_type != "RawExportWritten"));
    let request = log
      .iter()
      .find(|e| e.event_type == "RawExportRequested")
      .ok_or("missing request")?;
    let failed = log
      .iter()
      .find(|e| e.event_type == "RawExportFailed")
      .ok_or("missing failure receipt")?;
    assert_eq!(
      failed.payload["destination_path_hash"],
      request.payload["destination_path_hash"]
    );
    assert!(failed.payload.get("content_hash").is_none());
    assert!(pending_raw_exports(&log).is_empty());
    assert!(
      target.as_path().is_dir(),
      "unrelated destination is not clobbered"
    );
    assert_eq!(store.read_session_lock(id)?, None);
    Ok(())
  }

  #[test]
  fn recovered_degraded_block_exits_11_not_3() {
    // §6A.2 row 11: a session whose committed log ends in a RecoveredDegraded
    // event is degraded; a command the reducer blocks in that state exits 11
    // (recovery/degraded block), not the generic state-rejection 3.
    let events = vec![session_event(
      "sid",
      1,
      "RecoveredDegraded",
      "spec compile",
      "RecoveredDegraded",
    )];
    let call = ReducerCall {
      cmd: "spec compile",
      id: "sid",
      command: clarity_web::reducer::Command::SpecCompile,
      input: clarity_web::reducer::ValidatedInput::default(),
      artifacts: None,
    };
    let err = accepted_decision(call.cmd, call.id, &events, call.command, &call.input).unwrap_err();
    assert_eq!(err.exit_code, 11);
    assert_eq!(err.error_code, "RecoveredDegraded");
    assert_eq!(err.state, Some("RecoveredDegraded"));
  }

  // §12 PME gate contract tests. The dogfood shell defaults the pme gate to
  // passed:false when no evidence evaluator exists; these pin the gate to the
  // compiled PmeEvidence so it fails closed on missing evidence and passes on
  // a complete §12 answer set.

  const PME_RISKS: &str = "technical: Two terminals could save 2 conflicting answers because the database lock expires before commit. | adoption: Developers might ignore warnings because the CLI only shows them after the session ends. | resources: Replaying 10000 answers on every write could exceed the memory budget for small machines.";
  const PME_PERSONA_FRICTION: &str =
    "Developers get distracted by multiple terminals and forget which session holds the lock.";
  const PME_WORKAROUND_FRICTION: &str = "Lazy teams copy answers manually because the CLI latency is unacceptable under load and developers get impatient waiting for the lock; Private example for planning.";
  const PME_VORP: &str = "Prevent 2 simultaneous submissions from saving answers under the wrong question. | The developer immediately sees a clear message identifying the stale question. | A local interview using 2 concurrent terminals reproduced the issue reliably. | The team can build this using the existing database sequence checks.";

  fn pme_answer_event(seq: u64, answer: &str, profile: Option<&str>) -> EventEnvelope {
    let mut payload = json!({ "answer": answer });
    if let Some(profile) = profile {
      payload["profile"] = json!(profile);
    }
    EventEnvelope {
      session_id: "sid".to_string(),
      seq,
      event_id: format!("pme-ev-{seq}"),
      event_type: "UserAnswerRecorded".to_string(),
      payload,
      created_at: "2026-01-01T00:00:00Z".to_string(),
      idempotency_key: format!("pme-key-{seq}"),
      schema_version: "1".to_string(),
      actor: "User".to_string(),
      prev_event_hash: None,
      event_hash: None,
    }
  }

  /// Complete 17-answer stream matching the §12 evidence slots: idx2 antithesis
  /// risks, idx3/idx4 friction (personas + replacement), idx6 VORP, idx13-15
  /// EARS requirements.
  fn complete_pme_answers() -> Vec<EventEnvelope> {
    let mut answers = vec!["Example answer".to_string(); 17];
    answers[0] = "A CLI project".to_string();
    answers[2] = PME_RISKS.to_string();
    answers[3] = PME_PERSONA_FRICTION.to_string();
    answers[4] = PME_WORKAROUND_FRICTION.to_string();
    answers[6] = PME_VORP.to_string();
    answers[13] = "The CLI shall save the plan.".to_string();
    answers[14] = "When resumed, the CLI shall display the next question.".to_string();
    answers[15] = "If saving fails, the CLI shall not report success.".to_string();
    answers
      .iter()
      .enumerate()
      .map(|(i, a)| pme_answer_event(i as u64, a, if i == 0 { Some("rust-cli") } else { None }))
      .collect()
  }

  fn gate_by_id(
    results: &[clarity_web::reducer::GateResult],
    gate_id: &str,
  ) -> clarity_web::reducer::GateResult {
    results
      .iter()
      .find(|g| g.gate_id == gate_id)
      .cloned()
      .expect("gate present in canonical gate results")
  }

  #[test]
  fn pme_gate_passes_on_complete_evidence() {
    let results = canonical_gate_results(&complete_pme_answers(), &ArtifactGates::default());
    let pme = gate_by_id(&results, "pme");
    assert!(
      pme.passed,
      "pme gate must pass on a complete §12 answer set; evidence invalid sections not surfaced here"
    );
    assert!(
      !pme.evidence_event_ids.is_empty(),
      "passing pme gate cites its evidence events"
    );
  }

  #[test]
  fn pme_gate_fails_closed_on_missing_evidence() {
    // All answers are short freeform: no structured VORP, no antithesis points,
    // no friction limitations -> StoicMonk trap -> evidence invalid -> gate fails.
    let answers: Vec<EventEnvelope> = (0..17)
      .map(|i| {
        pme_answer_event(
          i,
          "Example answer",
          if i == 0 { Some("rust-cli") } else { None },
        )
      })
      .collect();
    let results = canonical_gate_results(&answers, &ArtifactGates::default());
    assert!(
      !gate_by_id(&results, "pme").passed,
      "pme gate must fail closed when PME evidence is invalid"
    );
  }

  #[test]
  fn gates_draft_renders_pass_fail_table() {
    let answers = complete_pme_answers();
    let scores = Assessment::from_events(&answers);
    let evidence = pme_adapter::run(&pme_input(pme_extraction_context("sid", &answers)));
    let gates = draft_gates(&answers, &scores, &evidence);
    assert!(!gates.is_empty(), "draft gates must be non-empty");
    let table = render_gate_table(&gates);
    assert!(table.starts_with("Gate "), "table must have a Gate header");
    assert!(table.contains("Result"), "table must have a Result column");
    for g in &gates {
      let result = if g.passed { "pass" } else { "fail" };
      assert!(
        table.contains(&format!("{:<20} {}", g.gate_id, result)),
        "gate {} must render a {result} row",
        g.gate_id
      );
    }
  }

  #[test]
  fn artifact_gates_surface_alongside_required_gates() {
    let results = canonical_gate_results(&complete_pme_answers(), &ArtifactGates::default());
    for gid in clarity_web::reducer::REQUIRED_GATES {
      assert!(
        results.iter().any(|g| g.gate_id == gid),
        "required gate {gid} must stay in canonical results"
      );
    }
    // Nothing validated: both artifact gates surface and fail closed.
    assert!(!gate_by_id(&results, "cue-spec").passed);
    assert!(!gate_by_id(&results, "enhanced-bead").passed);

    let validated = ArtifactGates {
      cue_spec: ArtifactGate {
        passed: true,
        evidence_event_ids: vec!["cue-validated-ev".to_string()],
      },
      ..ArtifactGates::default()
    };
    let results = canonical_gate_results(&complete_pme_answers(), &validated);
    let cue = gate_by_id(&results, "cue-spec");
    assert!(cue.passed, "cue-spec passes when its validation passed");
    assert_eq!(cue.evidence_event_ids, vec!["cue-validated-ev".to_string()]);
  }

  fn validation_event(seq: u64, event_type: &str, validated: bool) -> EventEnvelope {
    EventEnvelope {
      session_id: "sid".to_string(),
      seq,
      event_id: format!("validation-ev-{seq}"),
      event_type: event_type.to_string(),
      payload: json!({ "validated": validated }),
      created_at: "2026-01-01T00:00:00Z".to_string(),
      idempotency_key: format!("validation-key-{seq}"),
      schema_version: "1".to_string(),
      actor: "System".to_string(),
      prev_event_hash: None,
      event_hash: None,
    }
  }

  #[test]
  fn enhanced_bead_gate_passes_only_on_validated_event() {
    let unvalidated = validation_event(1, "EnhancedBeadsValidated", false);
    let validated = validation_event(2, "EnhancedBeadsValidated", true);

    let results = canonical_gate_results(
      &complete_pme_answers(),
      &ArtifactGates::from_committed(std::slice::from_ref(&unvalidated)),
    );
    assert!(!gate_by_id(&results, "enhanced-bead").passed);

    let results = canonical_gate_results(
      &complete_pme_answers(),
      &ArtifactGates::from_committed(std::slice::from_ref(&validated)),
    );
    let gate = gate_by_id(&results, "enhanced-bead");
    assert!(gate.passed, "enhanced-bead passes on a validated event");
    assert_eq!(gate.evidence_event_ids, vec![validated.event_id]);
  }

  #[test]
  fn compile_emits_all_five_pme_events() {
    // The compile path runs the §12 adapter and emits every PME evidence event.
    let answers = complete_pme_answers();
    let evidence = pme_adapter::run(&pme_input(pme_extraction_context("sid", &answers)));
    assert!(
      evidence.is_valid(),
      "test fixture must produce valid evidence: {:?}",
      evidence.invalid_sections()
    );
    let ctx = PmeEventCtx {
      cmd: "spec compile",
      id: "sid",
      state: "SpecComplete",
    };
    let refs: Vec<&EventEnvelope> = answers.iter().collect();
    let events = pme_evidence_events(ctx, &evidence, &refs);
    let types: Vec<&str> = events.iter().map(|e| e.event_type.as_str()).collect();
    for expected in [
      "PmeVorpScored",
      "PmeFailureCategoriesMapped",
      "PmeHumanLimitationsModeled",
      "PmeCdiEvidenceRecorded",
      "PmeNfrTradeoffsRecorded",
    ] {
      assert!(
        types.contains(&expected),
        "compile path must emit {expected}; got {types:?}"
      );
    }
  }
}
