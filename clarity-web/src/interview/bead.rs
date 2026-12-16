//! Compile one private, reviewable task from the interview's single EARS scenario.
use super::{
  canonical_sha256, complete_answers, failure, json, persisted_projection_status, summary,
  without_compile_artifacts, CliFailure, EventEnvelope, Output, Value,
};
use std::path::Path;

const CMD: &'static str = "beads generate";
const SCHEMA: &[u8] = include_bytes!("../../../schemas/enhanced-bead.cue");
const TASK: &str = "scenario";
const TEST: &str = "moon run clarity-web:test";

struct Scenario<'a> {
  scope: &'a str,
  problem: &'a str,
  solution: &'a str,
  persona: &'a str,
  trigger: &'a str,
  outcome: &'a str,
  edge: &'a str,
  invariant: &'a str,
  event: &'a str,
  unwanted: &'a str,
}

/// Compile the ten answer events into the single scenario.
///
/// A present-but-blank answer (empty or whitespace-only) reads as missing:
/// generation then fails with `ArtifactGenerationIncomplete` instead of
/// filing a bead titled `Scenario: ` with a blank scope line. Non-blank
/// answers keep their exact recorded text.
fn scenario(events: &[EventEnvelope]) -> Option<Scenario<'_>> {
  let answer = |seq: usize| {
    let a = events.get(seq)?.payload.get("answer")?.as_str()?;
    (!a.trim().is_empty()).then_some(a)
  };
  Some(Scenario {
    scope: answer(1)?,
    problem: answer(2)?,
    persona: answer(4)?,
    solution: answer(6)?,
    trigger: answer(9)?,
    outcome: answer(10)?,
    edge: answer(13)?,
    invariant: answer(15)?,
    event: answer(16)?,
    unwanted: answer(17)?,
  })
}

// ASCII case folding preserves byte offsets in non-English requirement text.
fn split<'a>(text: &'a str, delimiter: &str) -> Option<(&'a str, &'a str)> {
  let index = text.to_ascii_lowercase().find(delimiter)?;
  Some((
    text.get(..index)?.trim(),
    text.get(index.checked_add(delimiter.len())?..)?.trim(),
  ))
}

struct Requirement<'a> {
  condition: &'a str,
  actor: &'a str,
  behavior: &'a str,
}

fn parse_requirement(index: usize, text: &str) -> Option<Requirement<'_>> {
  let split_pair = split(text, " shall ");
  let (subject, response) = split_pair?;
  let (condition, actor) = match index {
    14 if subject.to_ascii_lowercase().starts_with("the ") => ("", subject),
    // Plain "X shall Y" answers without a leading condition or comma actor are
    // still valid ubiquitous requirements: the subject itself is the actor.
    14 => ("", subject),
    15 | 16 => {
      if let Some((clause, actor)) = subject.rsplit_once(',') {
        let prefix = if index == 15 || clause.to_ascii_lowercase().starts_with("when ") {
          "when "
        } else {
          "if "
        };
        if !clause.to_ascii_lowercase().starts_with(prefix) {
          return None;
        }
        let body = clause.get(prefix.len()..)?.trim();
        if body.is_empty() {
          return None;
        }
        (body, actor.trim())
      } else {
        // No comma actor: treat the whole subject as the actor (must start
        // with "the ") and keep the condition empty.
        if !subject.to_ascii_lowercase().starts_with("the ") {
          return None;
        }
        ("", subject)
      }
    }
    _ => return None,
  };
  let lower = response.to_ascii_lowercase();
  let behavior = match index {
    16 if lower.starts_with("not ") => response.get(4..)?.trim(),
    14 if lower.starts_with("not ") => return None,
    _ => response,
  };
  if actor.is_empty()
    || actor.eq_ignore_ascii_case("the")
    || behavior.trim_matches([' ', '.']).is_empty()
  {
    return None;
  }
  Some(Requirement {
    condition,
    actor,
    behavior,
  })
}

pub(super) fn validate_requirement(index: usize, answer: &str) -> Result<(), &'static str> {
  parse_requirement(index, answer).map(|_| ()).ok_or(
    "Use the requirement pattern shown in the question with an actor and observable behavior.",
  )
}

struct Requirements<'a> {
  invariant: Requirement<'a>,
  event: Requirement<'a>,
  unwanted: Requirement<'a>,
}

impl<'a> Requirements<'a> {
  fn parse(s: &Scenario<'a>) -> Option<Self> {
    Some(Self {
      invariant: parse_requirement(14, s.invariant)?,
      event: parse_requirement(15, s.event)?,
      unwanted: parse_requirement(16, s.unwanted)?,
    })
  }

  fn trigger(&self) -> String {
    format!("WHEN {}", self.event.condition)
  }
  fn failure(&self) -> String {
    format!("IF {}", self.unwanted.condition)
  }

  fn ears(&self) -> Value {
    json!({
      "ubiquitous":[format!("THE SYSTEM SHALL {}", self.invariant.behavior)],
      "ubiquitous_actors":[self.invariant.actor],
      "event_driven":[{"trigger":self.trigger(),"actor":self.event.actor,"shall":format!("THE SYSTEM SHALL {}", self.event.behavior)}],
      "unwanted":[{"condition":self.failure(),"actor":self.unwanted.actor,
        "shall_not":format!("THE SYSTEM SHALL NOT {}",self.unwanted.behavior),
        "because":format!("The recorded failure condition is {}",self.unwanted.condition)}]
    })
  }

  fn tests(&self, s: &Scenario<'_>) -> Value {
    json!({
      "happy_paths":[{"name":"test_scenario_success","given":s.persona,"when":self.trigger(),
        "then":[s.event,s.invariant],"real_input":null,"expected_output":self.event.behavior}],
      "error_paths":[{"name":"test_scenario_failure","given":s.trigger,"when":self.failure(),
        "then":[s.unwanted],"real_input":null,"expected_output":null}]
    })
  }
}

fn gate(name: &str, before: &str, check: &str, evidence: &str) -> Value {
  json!({"name":name,"must_pass_before":before,"checks":[check],"evidence_required":[evidence]})
}

fn phase(action: &str, done: &str) -> Value {
  json!({"parallelizable":false,"tasks":[{"task":action,"done_when":done}]})
}

fn workflow(s: &Scenario<'_>) -> Value {
  json!({
    "phase_0_research":phase(s.problem,"Reproduce the problem and identify the source and test files."),
    "phase_1_tests_first":phase("Write the success and failure tests.","Record the expected failure before implementation."),
    "phase_2_implementation":phase(s.solution,s.invariant),
    "phase_3_integration":phase(s.event,s.outcome),
    "phase_4_verification":phase("Run the full test suite and reproduce the edge case.",s.unwanted)
  })
}

fn checklist() -> Value {
  json!({
    "tests":["[ ] All acceptance tests written and passing","[ ] All error path tests written and passing",
      "[ ] E2E pipeline test passing with real data","[ ] No mocks or fake data in any test"],
    "code":["[ ] Implementation uses Result<T, Error> throughout","[ ] Zero unwrap() or expect() calls"],
    "ci":["[ ] moon run clarity-web:ci passes"]
  })
}

fn review(s: &Scenario<'_>) -> Value {
  json!({
    "clarification_status":"HAS_OPEN_QUESTIONS",
    "open_clarifications":[{"question":"[NEEDS CLARIFICATION: Which source files, permissions and test fixtures apply to this change?]",
      "context":s.scope,"options":["Confirm the proposed scope","Revise the task boundary"],
      "default_if_unresolved":"Hold implementation for review."}],
    "assumptions":[{"assumption":"Priority 2 and two hours are provisional. Authentication requirements await confirmation.",
      "validation_method":"Confirm ownership, access requirements and effort before scheduling.",
      "risk_if_wrong":"The estimate or access contract may be incorrect."}]
  })
}

fn payload(s: &Scenario<'_>, ids: &[&str]) -> Option<Value> {
  let req = Requirements::parse(s)?;
  let title: String = s.scope.chars().take(110).collect();
  Some(json!({
    "canonical_task_id":TASK,"title":format!("Scenario: {title}"),"type":"task","priority":2,"effort_estimate":"2hr",
    "labels":["private-draft","needs-review"],"master_doc_refs":["MASTER_DOC.md §15","MASTER_DOC.md §17A.3"],
    "bead_evidence":[{"kind":"source","description":"Scenario and requirements from committed interview answers.",
      "path":"kirk.json","evidence_event_ids":ids}],
    "verification_lanes":["unit","integration","manual-qa"],"moon_commands":[TEST,"moon run clarity-web:ci"],
    "security_privacy_notes":["Contains private interview text. Review before sharing."],
    "clarifications":review(s),"ears_requirements":req.ears(),
    "contracts":{"preconditions":{"auth_required":null,"required_inputs":[],"system_state":[s.trigger]},
      "postconditions":{"state_changes":[s.outcome],"return_guarantees":[{"field":"outcome","guarantee":s.event}]},
      "invariants":[s.invariant,s.unwanted]},
    "research_requirements":{"files_to_read":[{"path":"spec.json","what_to_extract":"Requirements and supporting events"}],
      "research_questions":[{"question":"Which existing behavior must remain unchanged?","answered":false},
        {"question":"What concrete inputs exercise each path, and what error or observable state proves the failure handling?","answered":false},
        {"question":format!("How should this additional edge case be tested? {}",s.edge),"answered":false}],
      "research_complete_when":["Reproduce the problem and confirm the change boundary with the owner."]},
    "inversions":{"integration_failures":[{"failure":req.failure(),"prevention":s.unwanted,"test_for_it":"test_scenario_failure"}]},
    "acceptance_tests":req.tests(s),
    "e2e_tests":{"pipeline_test":{"name":"test_full_scenario","description":s.scope,"setup":{},
      "execute":{"command":TEST,"timeout_ms":300_000},"verify":{"exit_code":0}},
      "e2e_scenarios":[{"name":"Primary scenario","description":s.problem,"steps":[{"action":req.trigger(),"verify":s.event},{"action":req.failure(),"verify":s.unwanted}]}]},
    "verification_checkpoints":{
      "gate_0_research":gate("Research","Tests",s.problem,"Reproduction notes"),
      "gate_1_tests":gate("Tests","Implementation",s.event,"Failing test output"),
      "gate_2_implementation":gate("Implementation","Integration",s.invariant,"Passing test output"),
      "gate_3_integration":gate("Integration","Completion",s.unwanted,"Full suite and scenario results")},
    "implementation_tasks":workflow(s),
    "failure_modes":{"failure_modes":[{"symptom":s.problem,"likely_cause":format!("Investigate this edge case: {}",s.edge),
      "where_to_look":[{"file":"kirk.json","what_to_check":"Compare scenario trigger and edge case."}],"fix_pattern":s.solution}]},
    "anti_hallucination":{"read_before_write":[{"file":"spec.json","key_sections_to_understand":["requirements","gate_results"]}],
      "apis_that_exist":[],"no_placeholder_values":["Verify source paths and interfaces before implementation."],
      "git_verification":{"before_claiming_done":"git diff --check"}},
    "context_survival":{"progress_file":{"path":"progress.md","format":"Markdown"},
      "recovery_instructions":"Read the draft and progress notes, then rerun the last failing scenario."},
    "completion_checklist":checklist(),
    "context":{"related_files":[{"path":"kirk.json","relevance":"Scenario, constraints and rationale"},{"path":"spec.json","relevance":"Acceptance requirements"}]},
    "ai_hints":{"do":[s.solution],"do_not":[format!("Avoid violating this requirement: {}",s.unwanted)],
      "constitution":["Preserve the recorded requirements and cite test evidence."]}
  }))
}

fn hash(value: &Value) -> Result<String, CliFailure> {
  serde_json::to_vec(value)
    .map(|bytes| canonical_sha256(&bytes))
    .map_err(|e| super::super::serialization_failure(e.to_string()))
}

/// The enhanced bead compiled from the interview answers, plus the identity
/// hashes `MASTER_DOC` §23 requires for bd emission. Shared by `beads generate`
/// and `beads emit` so both derive byte-identical content from the same prefix.
struct BeadBundle {
  bead: Value,
  name: String,
  schema_hash: String,
  content_hash: String,
  local_bead_id: String,
  findings: Vec<clarity_web::redaction::Finding>,
}

fn invalid_bead(id: &str) -> CliFailure {
  failure(
    CMD,
    id,
    5,
    "ArtifactGenerationIncomplete",
    "Cannot derive a task from the recorded requirements.",
  )
}

/// Compile and redact the enhanced bead deterministically from the answer prefix
/// (§22A.4). Fails closed with `RedactionPolicyViolation` if a raw secret
/// survives redaction.
fn build_bead_bundle(id: &str, events: &[EventEnvelope]) -> Result<BeadBundle, CliFailure> {
  let s = scenario(events).ok_or_else(|| invalid_bead(id))?;
  let ids: Vec<_> = events.iter().skip(1).map(|e| e.event_id.as_str()).collect();
  let mut bead = payload(&s, &ids).ok_or_else(|| invalid_bead(id))?;
  let findings = clarity_web::redaction::redact_value(&mut bead);
  let redacted_blob = serde_json::to_string(&bead).unwrap_or_default();
  if findings
    .iter()
    .any(|f| redacted_blob.contains(f.value.as_str()))
  {
    return Err(failure(
      CMD,
      id,
      5,
      "RedactionPolicyViolation",
      "A raw secret survived redaction in the emitted bead content.",
    ));
  }
  let schema_hash = canonical_sha256(SCHEMA);
  let digest = hash(&bead)?;
  // §23: local_bead_id = sha256(session_id || canonical_task_id || schema_hash ||
  // canonical_payload_hash).
  let local_bead_id = canonical_sha256(format!("{id}{TASK}{schema_hash}{digest}").as_bytes());
  let suffix = local_bead_id
    .strip_prefix("sha256:")
    .and_then(|s| s.get(..12))
    .ok_or_else(|| invalid_bead(id))?;
  let name = format!("{id}-{TASK}-{suffix}");
  bead
    .as_object_mut()
    .ok_or_else(|| invalid_bead(id))?
    .insert("id".into(), json!(name));
  let content_hash = hash(&json!({"bead": bead, "schema_hash": schema_hash}))?;
  Ok(BeadBundle {
    bead,
    name,
    schema_hash,
    content_hash,
    local_bead_id,
    findings,
  })
}

/// Run a `bd` subcommand and capture stdout, mapping any failure to the stable
/// `BdUnavailable` taxonomy error (§24). Emission is the only command surface
/// that touches `bd`; failure never rolls back prior successes (§23).
fn run_bd(args: &[&str]) -> Result<String, CliFailure> {
  let output = std::process::Command::new("bd").args(args).output();
  match output {
    Ok(out) if out.status.success() => Ok(String::from_utf8_lossy(&out.stdout).to_string()),
    Ok(out) => Err(failure(
      CMD,
      "",
      10,
      "BdUnavailable",
      &format!(
        "bd {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr).trim()
      ),
    )),
    Err(e) => Err(failure(
      CMD,
      "",
      10,
      "BdUnavailable",
      &format!("bd binary unavailable: {e}"),
    )),
  }
}

/// Append one bd-emission event envelope with the §19A.6 payload and a
/// seq-derived idempotency key (§19A.7).
fn bd_event(id: &str, seq: u64, event_type: &str, state: &str, payload: Value) -> EventEnvelope {
  let mut event = super::session_event(id, seq, event_type, CMD, state);
  event.payload = payload;
  // §19A.1 actor taxonomy (User|AiProvider|Reviewer|System|Bd): bd-emission events
  // originate from the bd side effect, so actor is "Bd" (not the non-member
  // "Clarity").
  event.actor = "Bd".into();
  event.idempotency_key = format!("bd:{}:{id}:{seq}", event_type.to_lowercase());
  event
}

/// Scan bd for issues carrying the Clarity-Bead-Key (§23 step 1). Returns the
/// matching issues as (`bd_id`, `content_hash`) pairs parsed from metadata.
fn scan_bd_by_key(id: &str, local_bead_id: &str) -> Result<Vec<(String, String)>, CliFailure> {
  let raw = run_bd(&["list", "--json", "--all", "--desc-contains", local_bead_id])?;
  let issues: Vec<Value> = serde_json::from_str(&raw).unwrap_or_default();
  let mut matches = Vec::new();
  for issue in issues {
    let description = issue
      .get("description")
      .and_then(Value::as_str)
      .unwrap_or("");
    if !description.contains(local_bead_id) {
      continue;
    }
    let bd_id = issue
      .get("id")
      .and_then(Value::as_str)
      .unwrap_or("")
      .to_string();
    let content_hash = issue
      .get("metadata")
      .and_then(|m| m.get("content_hash"))
      .and_then(Value::as_str)
      .unwrap_or("")
      .to_string();
    matches.push((bd_id, content_hash));
  }
  let _ = id;
  Ok(matches)
}

pub fn generate(id: &str) -> Output {
  generate_at(&super::trusted_repo_root(), id)
}

/// Body of [`generate`] with the trust root injected so tests can stage a
/// regressed schema. The manifest check runs before any session lookup.
fn generate_at(repo_root: &Path, id: &str) -> Output {
  super::verify_schema_manifest_at(repo_root, CMD, id)?;
  let all = complete_answers(CMD, id)?;
  // Exclude compile/export artifacts so `bead_evidence` cites exactly the
  // interview answers (matching the interview-coverage gate) even when
  // `spec compile` ran first.
  let events = without_compile_artifacts(&all);
  let mut out = summary(CMD, id, &events, persisted_projection_status(CMD, id))?;
  // §23/§26.10: validate the enhanced bead against `schemas/enhanced-bead.cue`
  // with a real `cue vet` before any bead event is committed (the §8A.3 mirror
  // of `spec compile`). Fail closed with exit 5 on rejection so an unvalidated
  // bead never reaches readiness or bd.
  let bundle = build_bead_bundle(id, &events)?;
  let bead_validation = super::cue_vet(&bundle.bead, SCHEMA, "#DraftBead");
  if let Err(detail) = &bead_validation {
    return Err(failure(
      CMD,
      id,
      5,
      "SchemaValidationFailed",
      &format!("enhanced bead failed CUE validation: {detail}"),
    ));
  }
  // §26.10: derive readiness evidence from the real cue vet result.
  let artifacts_validated = bead_validation.is_ok();
  // §8A.0: gate `beads generate` through the pure reducer; it rejects only
  // terminal/degraded states.
  // Carry the canonical per-gate results into the reducer so §8A.4 readiness
  // can keep the terminal `SpecComplete` state when `beads generate` runs after
  // `spec compile`. Without this, the empty default gate set fails readiness and
  // the trailing `EnhancedBeadsValidated` event regresses the state head.
  let bead_gates =
    super::canonical_gate_results(&events, &super::ArtifactGates::from_committed(&all));
  // §26.12/§26.13: beads-generate runs readiness after `spec compile`, so it
  // must verify snapshot currency and projection state against the committed log
  // exactly like the compile path; otherwise the trailing terminal chain would
  // regress the head from `SpecComplete` to `Reviewing`.
  let bead_input = clarity_web::reducer::ValidatedInput {
    session_id: id.to_string(),
    artifacts_validated,
    gates: bead_gates,
    projection_out_of_sync: !all.iter().any(|e| e.event_type == "JsonlProjectionWritten"),
    snapshot_prefix_matches: super::snapshot_prefix_matches_for(CMD, id, &all),
    ..clarity_web::reducer::ValidatedInput::default()
  };
  super::reducer_gate(
    &all,
    &super::ReducerCall {
      cmd: CMD,
      id,
      command: clarity_web::reducer::Command::BeadsGenerate,
      input: bead_input,
      artifacts: None,
    },
  )?;
  // §8A.2 idempotency: repeated `beads generate` runs must report the same
  // terminal state. The reducer appends bead-generation artifacts which would
  // derive `Reviewing` on the second run; report the state derived from the
  // log with those artifacts removed instead.
  out.state = Some(emit_report_state(&all).as_str());
  let bead = bundle.bead;
  let redaction_by_class: std::collections::BTreeMap<u8, usize> =
    bundle
      .findings
      .iter()
      .fold(std::collections::BTreeMap::new(), |mut acc, f| {
        *acc.entry(f.class.index()).or_default() += 1;
        acc
      });
  let redact_str = |t: &str| clarity_web::redaction::redact(t).text;
  let s = scenario(&events).ok_or_else(|| invalid_bead(id))?;
  out.data = json!({"draft":true,"count":1,"schema_hash":bundle.schema_hash,"bead_artifact_ids":[bundle.name],
    "local_bead_id":bundle.local_bead_id,"content_hash":bundle.content_hash,"beads":[bead],
    "redaction":{"policy_version":clarity_web::redaction::REDACTION_POLICY_VERSION,
      "secrets_redacted":bundle.findings.len(),
      "by_class":redaction_by_class}});
  out.human = format!(
    "Private task draft {}\n{}\n\nProposed change\n{}\n\nAcceptance criteria\n- {}\n- {}\n- {}\n\nReview permissions, scope and estimates before implementation. Use --json for the full task.",
    bundle.name, redact_str(s.scope), redact_str(s.solution), redact_str(s.invariant), redact_str(s.event), redact_str(s.unwanted)
  );
  out.warnings.push(
    "Private draft. Use clarity-plan --output for CUE validation. No external issue created."
      .into(),
  );
  Ok(out)
}

/// `clarity beads emit <session_id> --privacy-consent` (§23): emit the locally
/// validated, redacted enhanced bead to `bd` only after explicit privacy
/// consent. Idempotent per §23: scan bd by `Clarity-Bead-Key`, skip a
/// content-matching existing issue, fail `BdKeyCollision` on a differing-content
/// match, and record `BdEmitPartial` when emission is incomplete so a retry
/// emits only the missing beads.
/// Per-bead emission tallies for the §518 output matrix.
struct EmitCounts {
  created: Vec<Value>,
  skipped: Vec<Value>,
  failed: Vec<Value>,
}

/// Run the §8A.2 reducer gate plus the §1846 privacy-consent check and return
/// the committed state name on success.
/// Derive the session state for bd emission from the log with the bead-
/// generation artifacts stripped: `beads generate` appends
/// `BeadGenerationRequested`/`EnhancedBeads*` which would otherwise derive
/// `Reviewing` and mask the terminal `SpecComplete` head set by compile.
fn emit_report_state(all: &[EventEnvelope]) -> clarity_web::reducer::SessionState {
  let report_events: Vec<EventEnvelope> = all
    .iter()
    .filter(|event| {
      !matches!(
        event.event_type.as_str(),
        "BeadGenerationRequested" | "EnhancedBeadsGenerated" | "EnhancedBeadsValidated"
      )
    })
    .cloned()
    .collect();
  super::reducer_current_state(&report_events)
}

fn emit_consent_gate(
  id: &str,
  all: &[EventEnvelope],
  consent: bool,
) -> Result<&'static str, CliFailure> {
  const EMIT: &str = "beads emit";
  let current = emit_report_state(all);
  let now = chrono::Utc::now().to_rfc3339();
  let decision = clarity_web::reducer::reduce(
    current,
    clarity_web::reducer::Command::BeadsEmit,
    &clarity_web::reducer::ValidatedInput {
      session_id: id.to_string(),
      ..clarity_web::reducer::ValidatedInput::default()
    },
    &now,
    all,
  );
  if !decision.accepted {
    let err = decision
      .error
      .unwrap_or(clarity_web::reducer::ReducerError::CommandNotAllowedInState);
    let mut failure = failure(
      EMIT,
      id,
      err.exit_code(),
      err.as_str(),
      &format!("beads emit rejected in state {}", current.as_str()),
    );
    failure.state = Some(current.as_str());
    return Err(failure);
  }
  if !consent {
    return Err(failure(
      EMIT,
      id,
      9,
      "RawExportRequiresExplicitConsent",
      "beads emit requires explicit bd privacy consent; pass --privacy-consent.",
    ));
  }
  Ok(current.as_str())
}

/// Shared emission context: the open store, session id, and running sequence.
struct EmitCtx<'a> {
  store: &'a super::super::FjallEventStore,
  id: &'a str,
  seq: u64,
}

impl EmitCtx<'_> {
  /// Append one bd-emission event and advance the sequence counter, returning
  /// the committed envelope so callers can cite its event id.
  fn append(
    &mut self,
    event_type: &str,
    state_str: &str,
    payload: Value,
  ) -> Result<EventEnvelope, CliFailure> {
    let event = bd_event(self.id, self.seq, event_type, state_str, payload);
    self
      .store
      .append_event_sync_all(&event)
      .map_err(|e| super::super::write_failure("beads emit", self.id, &e))?;
    self.seq += 1;
    Ok(event)
  }
}

/// §18A.1: fail-closed `bd_mappings` conflict gate. A durable mapping whose
/// content hash disagrees with the bundle being emitted blocks emission with
/// `LocalBeadMappingConflict`; a missing mapping passes (the create branch
/// writes one), and a matching hash passes.
fn check_bd_mapping_conflict(
  id: &str,
  bundle: &BeadBundle,
  mapping: Option<&clarity_web::storage::fjall_event_store::BdMapping>,
) -> Result<(), CliFailure> {
  if let Some(mapping) = mapping {
    if mapping.content_hash != bundle.content_hash.as_str() {
      return Err(failure(
        "beads emit",
        id,
        10,
        "LocalBeadMappingConflict",
        &format!(
          "durable bd_mapping for {} disagrees with the emitted bundle: mapping bd_id={} content_hash={}, attempted content_hash={}",
          mapping.local_bead_id,
          mapping.bd_id,
          mapping.content_hash,
          bundle.content_hash.as_str()
        ),
      ));
    }
  }
  Ok(())
}

/// §23 steps 5-7: no existing bd issue for the key, so request then create.
fn bd_create_branch(
  ctx: &mut EmitCtx<'_>,
  state_str: &str,
  bundle: &BeadBundle,
  consent_event_id: &str,
) -> Result<EmitCounts, CliFailure> {
  let requested = ctx.append(
    "BdCreateRequested",
    state_str,
    json!({
      "kind": "bd-create-requested",
      "local_bead_id": bundle.local_bead_id,
      "canonical_task_id": TASK,
      "content_hash": bundle.content_hash,
      "schema_hash": bundle.schema_hash,
      "privacy_consent_event_id": consent_event_id,
      "redaction_policy_version": clarity_web::redaction::REDACTION_POLICY_VERSION,
    }),
  )?;
  let title = bundle
    .bead
    .get("title")
    .and_then(Value::as_str)
    .unwrap_or("Clarity scenario");
  let description = format!(
    "Clarity-Bead-Key: {}\n\n{}",
    bundle.local_bead_id,
    serde_json::to_string_pretty(&bundle.bead).unwrap_or_default()
  );
  let metadata = format!(
    r#"{{"content_hash":"{}","local_bead_id":"{}"}}"#,
    bundle.content_hash, bundle.local_bead_id
  );
  let mut counts = EmitCounts {
    created: Vec::new(),
    skipped: Vec::new(),
    failed: Vec::new(),
  };
  match run_bd(&[
    "create",
    title,
    "--type",
    "task",
    "--priority",
    "2",
    "--description",
    &description,
    "--metadata",
    &metadata,
  ]) {
    Ok(raw) => {
      let parsed: Value = serde_json::from_str(&raw).unwrap_or_default();
      let bd_id = parsed
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
      ctx.append(
        "BdBeadCreated",
        state_str,
        json!({
          "kind": "bd-terminal",
          "bd_create_requested_event_id": requested.event_id,
          "bd_id": bd_id,
          "local_bead_id": bundle.local_bead_id,
          "content_hash": bundle.content_hash,
        }),
      )?;
      // §18A.1: persist the durable bd_mappings record keyed by local bead id;
      // the content hash comes from the BdCreateRequested payload that
      // authorized the creation. Best-effort: a keyspace failure must not
      // block the event log.
      let mapping_content_hash = requested
        .payload
        .get("content_hash")
        .and_then(Value::as_str)
        .unwrap_or(bundle.content_hash.as_str());
      let _ =
        ctx
          .store
          .write_bd_mapping(ctx.id, &bundle.local_bead_id, &bd_id, mapping_content_hash);
      counts
        .created
        .push(json!({"bd_id": bd_id, "local_bead_id": bundle.local_bead_id}));
    }
    Err(e) => {
      counts
        .failed
        .push(json!({"error": e.error_code, "local_bead_id": bundle.local_bead_id}));
    }
  }
  Ok(counts)
}

/// §23 steps 2-4: an existing bd issue matches the key. Skip on an exact
/// content match, fail `BdKeyCollision` on differing content, and fail
/// `BdExistingIssueAmbiguous` when multiple issues share the key.
fn bd_existing_branch(
  ctx: &mut EmitCtx<'_>,
  state_str: &str,
  bundle: &BeadBundle,
  matches: &[(String, String)],
) -> Result<EmitCounts, CliFailure> {
  if matches.len() > 1 {
    return Err(failure(
      "beads emit",
      ctx.id,
      10,
      "BdExistingIssueAmbiguous",
      &format!(
        "bd has {} issues carrying Clarity-Bead-Key {}",
        matches.len(),
        bundle.local_bead_id
      ),
    ));
  }
  let (bd_id, content_hash) = &matches[0];
  if content_hash != &bundle.content_hash {
    return Err(failure(
      "beads emit",
      ctx.id,
      10,
      "BdKeyCollision",
      &format!(
        "bd issue {bd_id} carries Clarity-Bead-Key {} with different content",
        bundle.local_bead_id
      ),
    ));
  }
  ctx.append(
    "BdBeadSkippedExisting",
    state_str,
    json!({
      "kind": "bd-terminal",
      "bd_id": bd_id,
      "local_bead_id": bundle.local_bead_id,
      "content_hash": content_hash,
      "scan_evidence": "bd list --desc-contains key; metadata content_hash match",
    }),
  )?;
  // §18A.1: persist the durable bd_mappings record for the already-existing
  // content-matching bead. Best-effort: a keyspace failure must not block the
  // event log.
  let _ = ctx
    .store
    .write_bd_mapping(ctx.id, &bundle.local_bead_id, bd_id, content_hash);
  Ok(EmitCounts {
    created: Vec::new(),
    skipped: vec![json!({"bd_id": bd_id, "local_bead_id": bundle.local_bead_id})],
    failed: Vec::new(),
  })
}

/// Build the §8A.2 terminal event and the §518 output payload.
fn emit_terminal(ctx: &mut EmitCtx<'_>, state_str: &str, counts: &EmitCounts) -> Value {
  let partial = !counts.failed.is_empty();
  let terminal_type = if partial {
    "BdEmitPartial"
  } else {
    "BdEmitCompleted"
  };
  let terminal_payload = if partial {
    json!({
      "kind": "bd-terminal",
      "created": counts.created.len(),
      "skipped": counts.skipped.len(),
      "failed": counts.failed.len(),
      "pending_local_bead_ids": counts.failed.iter().filter_map(|f| f.get("local_bead_id").and_then(Value::as_str)).collect::<Vec<_>>(),
    })
  } else {
    json!({
      "kind": "bd-terminal",
      "created": counts.created.len(),
      "skipped": counts.skipped.len(),
      "failed": 0,
    })
  };
  let _ = ctx.append(terminal_type, state_str, terminal_payload);
  json!({
    "draft": false,
    "created": counts.created.len(),
    "skipped": counts.skipped.len(),
    "failed": counts.failed.len(),
    "mappings": counts.created,
    "skipped_mappings": counts.skipped,
    "failed_mappings": counts.failed,
    "partial": partial,
  })
}

/// `clarity beads emit <session_id> --privacy-consent` (§23): emit the locally
/// validated, redacted enhanced bead to `bd` only after explicit privacy
/// consent. Idempotent per §23: scan bd by `Clarity-Bead-Key`, skip a
/// content-matching existing issue, fail `BdKeyCollision` on a differing-content
/// match, and record `BdEmitPartial` when emission is incomplete so a retry
/// emits only the missing beads.
pub fn emit(id: &str, consent: bool) -> Output {
  emit_at(&super::trusted_repo_root(), id, consent)
}

/// Body of [`emit`] with the trust root injected so tests can stage a regressed
/// schema. The manifest check runs before consent, session lookup, or any bd call.
fn emit_at(repo_root: &Path, id: &str, consent: bool) -> Output {
  const EMIT: &str = "beads emit";
  super::verify_schema_manifest_at(repo_root, EMIT, id)?;
  let all = complete_answers(EMIT, id)?;
  let events = without_compile_artifacts(&all);
  let mut out = summary(EMIT, id, &events, persisted_projection_status(EMIT, id))?;
  let state_str = emit_consent_gate(id, &all, consent)?;
  let bundle = build_bead_bundle(id, &events)?;
  // §23: emit only locally validated beads. Run the same §8A.3 CUE validation
  // and fail closed with exit 5 before any bd side effect.
  if let Err(detail) = super::cue_vet(&bundle.bead, SCHEMA, "#DraftBead") {
    return Err(failure(
      EMIT,
      id,
      5,
      "SchemaValidationFailed",
      &format!("enhanced bead failed CUE validation: {detail}"),
    ));
  }
  let store = super::open_store(EMIT, Some(id.to_string()))?;
  // §18A.1: bd_mappings conflict blocking. A corrupt durable mapping record
  // blocks the emit fail-closed; a mapping whose content hash disagrees with
  // the bundle being emitted also blocks, so the keyspace cache and the event
  // log never diverge silently.
  let existing_mapping = store
    .read_bd_mapping(id, &bundle.local_bead_id)
    .map_err(|e| super::super::write_failure(EMIT, id, &e))?;
  check_bd_mapping_conflict(id, &bundle, existing_mapping.as_ref())?;
  store
    .acquire_session_lock(id, std::process::id())
    .map_err(|e| super::super::write_failure(EMIT, id, &e))?;
  let mut ctx = EmitCtx {
    store: &store,
    id,
    seq: super::next_seq(&all)?,
  };
  // §1856: PrivacyConsentRecorded precedes BdEmitStarted.
  let consent_event = ctx.append(
    "PrivacyConsentRecorded",
    state_str,
    json!({"kind": "projection", "consent_kind": "bd_privacy", "granted": true}),
  )?;
  ctx.append(
    "BdEmitStarted",
    state_str,
    json!({"kind": "session", "local_bead_id": bundle.local_bead_id}),
  )?;
  // §23 steps 1-4: scan by key, then create, skip, or fail.
  let matches = scan_bd_by_key(id, &bundle.local_bead_id)?;
  let counts = if matches.is_empty() {
    bd_create_branch(&mut ctx, state_str, &bundle, &consent_event.event_id)?
  } else {
    bd_existing_branch(&mut ctx, state_str, &bundle, &matches)?
  };
  let mut data = emit_terminal(&mut ctx, state_str, &counts);
  let _ = store.release_session_lock_force(id);
  if let Some(m) = data.as_object_mut() {
    m.insert("local_bead_id".into(), json!(bundle.local_bead_id));
    m.insert("content_hash".into(), json!(bundle.content_hash));
    // §22A.4: the emit envelope declares how many beads go out, under which
    // redaction policy, whether raw excerpts are included, and where they land.
    m.insert("number_of_beads_to_emit".into(), json!(1));
    m.insert(
      "redaction_policy_version".into(),
      json!(clarity_web::redaction::REDACTION_POLICY_VERSION),
    );
    m.insert("raw_excerpt_included".into(), json!(false));
    m.insert(
      "destination_bd_context".into(),
      json!({"command": "bd create", "database": "bd-default"}),
    );
  }
  if !counts.failed.is_empty() {
    return Err(failure(
      EMIT,
      id,
      10,
      "BdEmissionPartialFailure",
      &format!(
        "Partial bd emission: {} created, {} skipped, {} failed. Retry to emit only the missing beads.",
        counts.created.len(),
        counts.skipped.len(),
        counts.failed.len()
      ),
    ));
  }
  out.state = Some(state_str);
  out.data = data;
  out.human = if counts.skipped.is_empty() {
    format!(
      "Created bd issue for local_bead_id {}",
      bundle.local_bead_id
    )
  } else {
    format!(
      "bd issue already present (content match); skipped create. local_bead_id {}",
      bundle.local_bead_id
    )
  };
  Ok(out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
  use super::*;

  /// Stages a repo whose on-disk `enhanced-bead.cue` lacks `#BeadEvidence`, which
  /// the manifest requires: the schema-regressed state §17A.8 must fail closed on.
  fn regressed_enhanced_bead_repo() -> tempfile::TempDir {
    let cue = "#ClarityEnhancedBead: {}\n";
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join("schemas")).expect("schemas dir");
    std::fs::write(dir.path().join("schemas/enhanced-bead.cue"), cue).expect("write cue");
    let digest = canonical_sha256(cue.as_bytes());
    let manifest = json!({"schemas": [{
      "path": "schemas/enhanced-bead.cue",
      "sha256": digest.strip_prefix("sha256:").unwrap_or(&digest),
      "required_definitions": ["#ClarityEnhancedBead", "#BeadEvidence"],
    }]});
    std::fs::write(
      dir.path().join("schemas/manifest.json"),
      manifest.to_string(),
    )
    .expect("write manifest");
    dir
  }

  #[test]
  fn beads_generate_fails_closed_on_regressed_schema_before_session_lookup() {
    let dir = regressed_enhanced_bead_repo();
    let err = generate_at(dir.path(), "no-such-session")
      .err()
      .expect("regressed enhanced-bead schema must fail closed");
    assert_eq!(err.error_code, "SchemaTrustManifestMismatch");
  }

  #[test]
  fn beads_emit_fails_closed_on_regressed_schema_before_consent_or_bd() {
    let dir = regressed_enhanced_bead_repo();
    let err = emit_at(dir.path(), "no-such-session", true)
      .err()
      .expect("regressed enhanced-bead schema must fail closed");
    assert_eq!(err.error_code, "SchemaTrustManifestMismatch");
  }
  #[test]
  fn bd_mapping_conflict_blocks_emission_on_hash_mismatch() {
    // §18A.1: a durable bd_mapping whose content hash disagrees with the
    // emitted bundle blocks with LocalBeadMappingConflict (exit 10); a
    // matching hash and a missing mapping pass so emission proceeds.
    use clarity_web::storage::fjall_event_store::BdMapping;
    let bundle = BeadBundle {
      bead: json!({"title": "scenario task"}),
      name: "scenario".to_string(),
      schema_hash: canonical_sha256(b"schema-bytes"),
      content_hash: canonical_sha256(b"bundle-bytes"),
      local_bead_id: "local-1".to_string(),
      findings: Vec::new(),
    };
    let conflicting = BdMapping {
      local_bead_id: "local-1".to_string(),
      bd_id: "bd-1".to_string(),
      content_hash: canonical_sha256(b"different-bytes"),
      schema_version: "1.0.0".to_string(),
      updated_at: "2026-12-16T00:00:00Z".to_string(),
    };
    let err = check_bd_mapping_conflict("sid", &bundle, Some(&conflicting))
      .err()
      .unwrap();
    assert_eq!(err.error_code, "LocalBeadMappingConflict");
    assert_eq!(err.exit_code, 10);

    let matching = BdMapping {
      content_hash: bundle.content_hash.clone(),
      ..conflicting
    };
    assert!(check_bd_mapping_conflict("sid", &bundle, Some(&matching)).is_ok());
    assert!(check_bd_mapping_conflict("sid", &bundle, None).is_ok());
  }

  fn envelope(seq: u64, payload: Value) -> EventEnvelope {
    EventEnvelope {
      session_id: "session-a".to_string(),
      seq,
      event_id: format!("event-{seq}"),
      event_type: if seq == 0 {
        "InterviewStarted".to_string()
      } else {
        "UserAnswerRecorded".to_string()
      },
      payload,
      created_at: "2026-12-15T00:00:00Z".to_string(),
      idempotency_key: format!("idempotency-{seq}"),
      schema_version: "1".to_string(),
      actor: "interview".to_string(),
      prev_event_hash: None,
      event_hash: None,
    }
  }

  fn envelopes(answers: &[&str]) -> Vec<EventEnvelope> {
    let mut events = Vec::with_capacity(answers.len() + 1);
    events.push(envelope(0, json!({"profile": "rust-cli"})));
    events.extend(
      (1_u64..)
        .zip(answers)
        .map(|(seq, answer)| envelope(seq, json!({"answer": *answer}))),
    );
    events
  }

  // Vec positions 1..=17 hold q1..q17; scenario() reads positions
  // 1,2,4,6,9,10,13,15,16,17, and 15..=17 must parse as EARS.
  const VALID_ANSWERS: [&str; 17] = [
    "Ship the clarity interview CLI",
    "Operators cannot reproduce a failed run",
    "technical: stale reads | adoption: missing UX | business: cost",
    "A solo operator on a private workstation",
    "Shared machines change the toolchain mid-interview",
    "Add the interview command and test it end to end",
    "The command ships with passing tests and a real session",
    "Batch schedulers and hosted CI are out of scope",
    "The operator runs beads generate",
    "A private task draft appears in the output",
    "The operator sees exactly what will be filed",
    "Documentation and the sessions list point to the command",
    "The session is interrupted before the answers are recorded",
    "The operator loses motivation when a step fails",
    "The system shall record every answer",
    "When the operator answers, the system shall record the answer",
    "If the session restarts, the system shall not lose prior answers",
  ];

  #[test]
  fn blank_q1_scope_is_treated_as_missing() {
    for blank in ["", "   ", "\t \n"] {
      let mut answers = VALID_ANSWERS;
      answers[1] = blank;
      assert!(
        scenario(&envelopes(&answers)).is_none(),
        "blank q1 answer {blank:?} must fail scenario compilation"
      );
    }
  }

  #[test]
  fn blank_answers_at_any_read_position_are_treated_as_missing() {
    let mut answers = VALID_ANSWERS;
    answers[9] = "   ";
    assert!(scenario(&envelopes(&answers)).is_none());
    let mut answers = VALID_ANSWERS;
    answers[16] = "  ";
    assert!(scenario(&envelopes(&answers)).is_none());
  }

  #[test]
  fn complete_answers_compile_a_scenario_and_payload() {
    let events = envelopes(&VALID_ANSWERS);
    let compiled = scenario(&events);
    assert!(compiled.is_some(), "complete answers must compile");
    let Some(s) = compiled else { return };
    assert_eq!(s.scope, VALID_ANSWERS[0]);
    assert_eq!(s.problem, VALID_ANSWERS[1]);
    assert_eq!(s.persona, VALID_ANSWERS[3]);
    assert_eq!(s.solution, VALID_ANSWERS[5]);
    assert_eq!(s.trigger, VALID_ANSWERS[8]);
    assert_eq!(s.outcome, VALID_ANSWERS[9]);
    assert_eq!(s.edge, VALID_ANSWERS[12]);
    assert_eq!(s.invariant, VALID_ANSWERS[14]);
    assert_eq!(s.event, VALID_ANSWERS[15]);
    assert_eq!(s.unwanted, VALID_ANSWERS[16]);
    assert!(Requirements::parse(&s).is_some(), "EARS answers must parse");
    assert!(payload(&s, &["event-15"]).is_some(), "payload must build");
  }

  /// §23/§26.10: the enhanced bead produced from valid answers must pass the
  /// real `cue vet` against `#DraftBead`, which is what `generate` now relies on
  /// to derive `artifacts_validated` instead of hardcoding it.
  #[test]
  fn generated_bead_passes_draft_bead_cue_validation() {
    // Production session ids are `clarity-{uuid}` (interview start), which is
    // the shape `#DraftBead`'s id pattern requires.
    let events = envelopes(&VALID_ANSWERS);
    let bundle = build_bead_bundle("clarity-550e8400-e29b-41d4-a716-446655440000", &events)
      .expect("bundle must build");
    super::super::cue_vet(&bundle.bead, SCHEMA, "#DraftBead")
      .expect("generated bead must validate against schemas/enhanced-bead.cue");
  }

  /// §23 fail-closed: a bead whose id violates the schema pattern must be
  /// rejected by the real `cue vet`, which is the rejection path `generate`
  /// surfaces as exit 5 `SchemaValidationFailed`.
  #[test]
  fn malformed_bead_is_rejected_by_cue_validation() {
    let events = envelopes(&VALID_ANSWERS);
    let mut bundle = build_bead_bundle("session-a", &events).expect("bundle must build");
    // Replace the schema-valid id with one that breaks the id pattern.
    bundle
      .bead
      .as_object_mut()
      .expect("bead must be a JSON object")
      .insert("id".into(), json!("NotAValidClarityId"));
    super::super::cue_vet(&bundle.bead, SCHEMA, "#DraftBead")
      .expect_err("a malformed bead id must fail CUE validation");
  }
}
