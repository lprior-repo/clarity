//! Compile one private, reviewable task from the interview's single EARS scenario.
use super::{
  canonical_sha256, complete_answers, failure, json, summary, without_compile_artifacts,
  CliFailure, EventEnvelope, Output, Value,
};

const CMD: &str = "beads generate";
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
  let (subject, response) = split(text, " shall ")?;
  let (condition, actor) = match index {
    14 if subject.to_ascii_lowercase().starts_with("the ") => ("", subject),
    15 | 16 => {
      let prefix = if index == 15 { "when " } else { "if " };
      let (clause, actor) = subject.rsplit_once(',')?;
      if !clause.to_ascii_lowercase().starts_with(prefix) {
        return None;
      }
      let body = clause.get(prefix.len()..)?.trim();
      if body.is_empty() {
        return None;
      }
      (body, actor.trim())
    }
    _ => return None,
  };
  let lower = response.to_ascii_lowercase();
  let behavior = match index {
    16 if lower.starts_with("not ") => response.get(4..)?.trim(),
    16 => return None,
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

pub fn generate(id: &str) -> Output {
  let all = complete_answers(CMD, id)?;
  // Exclude compile/export artifacts so `bead_evidence` cites exactly the
  // interview answers (matching the interview-coverage gate) even when
  // `spec compile` ran first.
  let events = without_compile_artifacts(&all);
  let mut out = summary(CMD, id, &events)?;
  // §8A.0: gate `beads generate` through the pure reducer. Bead generation is
  // itself the artifact-producing step, so artifacts are treated as validated;
  // the reducer rejects only terminal/degraded states.
  // Carry the canonical per-gate results into the reducer so §8A.4 readiness
  // can keep the terminal `SpecComplete` state when `beads generate` runs after
  // `spec compile`. Without this, the empty default gate set fails readiness and
  // the trailing `EnhancedBeadsValidated` event regresses the state head.
  let bead_gates = super::canonical_gate_results(&events);
  let bead_input = clarity_web::reducer::ValidatedInput {
    session_id: id.to_string(),
    artifacts_validated: true,
    gates: bead_gates,
    ..clarity_web::reducer::ValidatedInput::default()
  };
  let bead_state = super::reducer_gate(
    &all,
    &super::ReducerCall {
      cmd: CMD,
      id,
      command: clarity_web::reducer::Command::BeadsGenerate,
      input: bead_input,
      artifacts: None,
    },
  )?;
  out.state = Some(bead_state.as_str());
  let invalid = || {
    failure(
      CMD,
      id,
      5,
      "ArtifactGenerationIncomplete",
      "Cannot derive a task from the recorded requirements.",
    )
  };
  let s = scenario(&events).ok_or_else(invalid)?;
  let ids: Vec<_> = events.iter().skip(1).map(|e| e.event_id.as_str()).collect();
  let mut bead = payload(&s, &ids).ok_or_else(invalid)?;
  // §22A.4: full enhanced bead content is redacted before emission. If a raw
  // secret survives in the emitted bead, emission fails with
  // RedactionPolicyViolation.
  let redaction_findings = clarity_web::redaction::redact_value(&mut bead);
  let redacted_blob = serde_json::to_string(&bead).unwrap_or_default();
  if redaction_findings.iter().any(|f| redacted_blob.contains(f.value.as_str())) {
    return Err(failure(
      CMD,
      id,
      5,
      "RedactionPolicyViolation",
      "A raw secret survived redaction in the emitted bead content.",
    ));
  }
  let redaction_by_class: std::collections::BTreeMap<u8, usize> =
    redaction_findings
      .iter()
      .fold(std::collections::BTreeMap::new(), |mut acc, f| {
        *acc.entry(f.class.index()).or_default() += 1;
        acc
      });
  let schema = canonical_sha256(SCHEMA);
  let digest = hash(&bead)?;
  let key = canonical_sha256(format!("{id}{TASK}{schema}{digest}").as_bytes());
  let suffix = key
    .strip_prefix("sha256:")
    .and_then(|s| s.get(..12))
    .ok_or_else(invalid)?;
  let name = format!("{id}-{TASK}-{suffix}");
  bead
    .as_object_mut()
    .ok_or_else(invalid)?
    .insert("id".into(), json!(name));
  let content_hash = hash(&json!({"bead":bead,"schema_hash":schema}))?;
  let redact_str = |t: &str| clarity_web::redaction::redact(t).text;
  out.data = json!({"draft":true,"count":1,"schema_hash":schema,"bead_artifact_ids":[name],
    "local_bead_id":key,"content_hash":content_hash,"beads":[bead],
    "redaction":{"policy_version":clarity_web::redaction::REDACTION_POLICY_VERSION,
      "secrets_redacted":redaction_findings.len(),
      "by_class":redaction_by_class.into_iter().collect::<std::collections::BTreeMap<_,_>>()}});
  out.human = format!(
    "Private task draft {name}\n{}\n\nProposed change\n{}\n\nAcceptance criteria\n- {}\n- {}\n- {}\n\nReview permissions, scope and estimates before implementation. Use --json for the full task.",
    redact_str(s.scope), redact_str(s.solution), redact_str(s.invariant), redact_str(s.event), redact_str(s.unwanted)
  );
  out.warnings.push(
    "Private draft. Use clarity-plan --output for CUE validation. No external issue created."
      .into(),
  );
  Ok(out)
}

#[cfg(test)]
mod tests {
  use super::*;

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
}
