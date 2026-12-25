//! Compile one private, reviewable task from the interview's single EARS scenario.
use super::{
  canonical_sha256, complete_answers, failure, json, latest_summary, CliFailure, EventEnvelope,
  Output, Value,
};
use std::collections::BTreeMap;
use tokio_util::sync::CancellationToken;

mod process;

const CMD: &str = "beads generate";
const EMIT: &str = "beads emit";
const BD_CREATE: &str = "create";
const BD_KEY_PREFIX: &str = "Clarity-Bead-Key: ";
const RETRY_SAME_TRACKER: &str =
  "Retry in the same Beads database. Clarity checks the issue key before creating again.";
const SCHEMA: &[u8] = include_bytes!("../../../schemas/enhanced-bead.cue");
const TASK: &str = "scenario";
// The task describes the operator's project, not Clarity. An unscoped Moon target
// runs in any Moon workspace; phase 0 covers projects that use something else.
const TEST: &str = "moon run :test";
const CI: &str = "moon run :ci";
const PRIMARY_TEST: &str = "test_primary_scenario";
const EVENT_TEST: &str = "test_event_requirement";
const UNWANTED_TEST: &str = "test_unwanted_behavior_is_prevented";
const EDGE_TEST: &str = "test_recorded_edge_case";
const DISCOVERY_TEST: &str = "test_behavior_is_discoverable";
const DROP_OFF_TEST: &str = "test_recorded_drop_off_point";
const INVARIANT_TEST: &str = "test_invariant_holds";

struct Scenario<'a> {
  profile: &'a str,
  scope: &'a str,
  problem: &'a str,
  risks: &'a str,
  persona: &'a str,
  friction: &'a str,
  solution: &'a str,
  value: &'a str,
  out_of_scope: &'a str,
  trigger: &'a str,
  outcome: &'a str,
  feedback: &'a str,
  discovery: &'a str,
  edge: &'a str,
  drop_off: &'a str,
  invariant: &'a str,
  event: &'a str,
  unwanted: &'a str,
}

/// Compile all seventeen answer events into the single scenario.
///
/// A present-but-blank answer (empty or whitespace-only) reads as missing:
/// generation then fails with `ArtifactGenerationIncomplete` instead of
/// filing a bead titled `Scenario: ` with a blank scope line. Non-blank
/// answers keep their recorded text, without the `freeform:` scoring marker.
fn scenario(events: &[EventEnvelope]) -> Option<Scenario<'_>> {
  let answer = |seq: usize| {
    let a = events.get(seq)?.payload.get("answer")?.as_str()?;
    let text = a
      .trim_start()
      .strip_prefix("freeform:")
      .map_or(a, str::trim_start);
    (!text.trim().is_empty()).then_some(text)
  };
  let profile = events
    .first()
    .and_then(|event| event.payload.get("profile"))
    .and_then(Value::as_str)
    .unwrap_or_default();
  Some(Scenario {
    profile,
    scope: answer(1)?,
    problem: answer(2)?,
    risks: answer(3)?,
    persona: answer(4)?,
    friction: answer(5)?,
    solution: answer(6)?,
    value: answer(7)?,
    out_of_scope: answer(8)?,
    trigger: answer(9)?,
    outcome: answer(10)?,
    feedback: answer(11)?,
    discovery: answer(12)?,
    edge: answer(13)?,
    drop_off: answer(14)?,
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
    // Event and failure requirements need their condition. Without it the task
    // has an empty WHEN/IF clause, which the schema rejects after question 17.
    15 | 16 => {
      let (clause, actor) = subject.rsplit_once(',')?;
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
    }
    _ => return None,
  };
  let lower = response.to_ascii_lowercase();
  let behavior = match index {
    16 if lower.starts_with("not ") => response.get(4..)?.trim(),
    // Recording `shall X` as unwanted behavior would invert it to SHALL NOT X.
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
  parse_requirement(index, answer)
    .map(|_| ())
    .ok_or(match index {
      15 => "Start with the event: 'When <event>, the <actor> shall <observable behavior>'.",
      16 => "State the condition and what must not happen: 'If <condition>, the <actor> shall not <behavior>'.",
      _ => "Name an actor and observable behavior: 'The <actor> shall <behavior>'.",
    })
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
    let with_condition = |condition: &str| {
      format!("The setup and action of {PRIMARY_TEST}, changed so that this is true: {condition}")
    };
    json!({
      "happy_paths":[
        {"name":PRIMARY_TEST,"given":format!("The situation before the change: {}",s.problem),
          "when":s.trigger,"then":[s.outcome,format!("Feedback to the user: {}",s.feedback)],
          "real_input":null,"expected_output":s.outcome},
        {"name":EVENT_TEST,"given":with_condition(self.event.condition),
          "when":self.trigger(),"then":[s.event],"real_input":null,"expected_output":null},
        {"name":DISCOVERY_TEST,"given":"A user who does not know the new behavior exists.",
          "when":"The user follows the discovery path in `then`.","then":[s.discovery],
          "real_input":null,"expected_output":null}],
      "error_paths":[{"name":UNWANTED_TEST,"given":with_condition(self.unwanted.condition),
        "when":self.failure(),"then":[s.unwanted],"real_input":null,"expected_output":null}],
      "edge_cases":[
        {"name":EDGE_TEST,"scenario":s.edge,"input":"A fixture that puts the system in this scenario.",
          "expected":"Exactly the handling stated in the scenario."},
        {"name":DROP_OFF_TEST,"scenario":s.drop_off,"input":"A fixture large or slow enough to reach this point.",
          "expected":"The recovery stated in the scenario works."}],
      "contract_tests":[{"name":INVARIANT_TEST,"verifies":s.invariant,
        "test":"Check it for the primary scenario, then for the same action repeated and run twice at once."}]
    })
  }
}

/// Recorded risks as separate entries. Only the documented `category: reason`
/// format is split, so pipes in freeform prose stay intact.
fn recorded_risks<'a>(s: &Scenario<'a>) -> Vec<&'a str> {
  if clarity_web::domain::assessment::parse_risks(s.risks).is_some() {
    s.risks.split('|').map(str::trim).collect()
  } else {
    vec![s.risks]
  }
}

fn failure_modes(s: &Scenario<'_>) -> Vec<Value> {
  recorded_risks(s)
    .into_iter()
    .map(|risk| {
      json!({"symptom":risk,"likely_cause":"Risk recorded in the interview. Not confirmed in the code yet.",
        "where_to_look":[],
        "fix_pattern":"Choose a mitigation during research and test it."})
    })
    .collect()
}

/// §25 item 8: extra verification worth considering for the selected profile.
fn profile_guidance(profile: &str) -> Option<&'static str> {
  Some(match profile {
    "rust-cli" => "Test the built binary: assert exit code, stdout and stderr separately.",
    "rust-library" => "Keep the public API compatible or call out the break. Consider proptest for input invariants.",
    "rust-web-service" => "Test through the HTTP boundary: status code, body and rejected input.",
    "rust-async-service" => "Cover cancellation, timeout and shutdown. Consider Loom for shared state.",
    "rust-storage" => "Cover crash, reopen and concurrent writers. Consider proptest or fuzzing for decoding.",
    "rust-ui" => "Test state transitions apart from rendering, then check the visible result by hand.",
    "rust-refactor" => "Pin current behavior with tests before moving code. Observable behavior must not change.",
    _ => return None,
  })
}

fn hints(s: &Scenario<'_>) -> Value {
  let mut actions = vec![s.solution.to_owned()];
  actions.extend(profile_guidance(s.profile).map(str::to_owned));
  json!({
    "do":actions,
    "do_not":[format!("Do not build anything out of scope: {}",s.out_of_scope),
      "Do not invent files, commands or APIs. Read the repository first."],
    "constitution":["The recorded requirements win over convenience. Report a conflict instead of reinterpreting them."]
  })
}

fn gate(name: &str, before: &str, checks: &[&str], evidence: &str) -> Value {
  json!({"name":name,"must_pass_before":before,"checks":checks,"evidence_required":[evidence]})
}

fn checkpoints() -> Value {
  json!({
    "gate_0_research":gate("Research","Tests",&["The problem is reproduced.","The source files, test files and project commands are written down."],"Reproduction output and file list"),
    "gate_1_tests":gate("Tests","Implementation",&["Every named acceptance test exists and fails because the behavior is missing."],"Failing test output"),
    "gate_2_implementation":gate("Implementation","Integration",&["Every named acceptance test passes.","Each recorded risk has a test or a written reason."],"Passing test output"),
    "gate_3_integration":gate("Integration","Completion",&["The full project check passes.","The primary scenario works when run by hand."],"Full check output and scenario transcript")
  })
}

fn phase(tasks: &[(&str, &str)]) -> Value {
  let tasks: Vec<_> = tasks
    .iter()
    .map(|(task, done)| json!({"task":task,"done_when":done}))
    .collect();
  json!({"parallelizable":false,"tasks":tasks})
}

fn workflow(s: &Scenario<'_>) -> Value {
  let tests_first = format!(
    "Write {PRIMARY_TEST}, {EVENT_TEST}, {DISCOVERY_TEST}, {UNWANTED_TEST}, {EDGE_TEST}, {DROP_OFF_TEST} and {INVARIANT_TEST}."
  );
  let by_hand = format!("Run the primary scenario by hand: {}", s.trigger);
  let full_check = format!("Run {CI}, or the project's own full check.");
  json!({
    "phase_0_research":phase(&[
      ("Reproduce the problem described in background.problem.","The current behavior is recorded in progress.md."),
      ("Find the source files, test files and commands this repository uses.","They are listed in progress.md. If there is no Moon workspace, the project's own commands replace moon_commands."),
      ("Answer research_requirements.research_questions from the code.","Each answer cites a file, or is raised with the owner.")]),
    "phase_1_tests_first":phase(&[
      (&tests_first,"Each test fails because the behavior is missing, not because of a setup error."),
      ("List every separate behavior, option and limit named in this task, including background.value and failure_modes. Add a test for each one the named tests miss.","No behavior named in this task is untested.")]),
    "phase_2_implementation":phase(&[(s.solution,"All tests from phase 1 pass.")]),
    "phase_3_integration":phase(&[(&by_hand,s.outcome)]),
    "phase_4_verification":phase(&[(&full_check,"It exits 0 and git diff shows only changes this task needs.")])
  })
}

fn checklist() -> Value {
  json!({
    "tests":["[ ] All acceptance tests written and passing","[ ] All error path tests written and passing",
      "[ ] E2E pipeline test passing with real data","[ ] No mocks or fake data in any test",
      "[ ] Seeded temporary fixtures count as real data. Mocked behavior does not."],
    "code":["[ ] Implementation uses Result<T, Error> throughout","[ ] Zero unwrap() or expect() calls","[ ] No panics or new unsafe code in production paths",
      "[ ] Code rules checked on the production code this task adds or changes"],
    "ci":["[ ] moon run :ci passes, or the project's own full check if it has no Moon workspace"]
  })
}

fn review(s: &Scenario<'_>) -> Value {
  json!({
    "clarification_status":"HAS_OPEN_QUESTIONS",
    "open_clarifications":[{"question":"[NEEDS CLARIFICATION: Which source files and test fixtures apply, and does the change need access or permissions?]",
      "context":s.scope,"options":["The repository answers this","The owner must decide"],
      "default_if_unresolved":"Find files and fixtures in the repository. Hold implementation only if permissions or scope stay unclear."}],
    "assumptions":[{"assumption":"Priority 2 and two hours are placeholders, not estimates from the interview. Authentication requirements await confirmation.",
      "validation_method":"Confirm ownership, access requirements and effort before scheduling.",
      "risk_if_wrong":"The estimate or access contract may be incorrect."},
      {"assumption":"The repository is a Moon workspace with test and ci tasks.",
      "validation_method":"Look for a .moon directory. If there is none, use the project's own commands wherever this task names Moon.",
      "risk_if_wrong":"The named commands will not run."}]
  })
}

fn payload(s: &Scenario<'_>, ids: &[&str]) -> Option<Value> {
  let req = Requirements::parse(s)?;
  let title: String = s.scope.chars().take(110).collect();
  Some(json!({
    "canonical_task_id":TASK,"title":format!("Scenario: {title}"),"type":"task","priority":2,"effort_estimate":"2hr",
    "labels":["private-draft","needs-review"],"master_doc_refs":["Clarity MASTER_DOC.md §25 (task format only, not a file in this project)"],
    "bead_evidence":[{"kind":"source","description":"Scenario and requirements from committed interview answers.",
      "path":"kirk.json","evidence_event_ids":ids}],
    "background":{"profile":s.profile,"problem":s.problem,"user":s.persona,"observed_friction":s.friction,"value":s.value},
    "verification_lanes":["unit","integration","manual-qa"],"moon_commands":[TEST,CI],
    "security_privacy_notes":["Contains private interview text. Review before sharing."],
    "clarifications":review(s),"ears_requirements":req.ears(),
    "contracts":{"preconditions":{"auth_required":null,"required_inputs":[],
        "system_state":[format!("Before the change: {}",s.problem)]},
      "postconditions":{"state_changes":[s.outcome],"return_guarantees":[{"field":req.event.actor,"guarantee":s.event}]},
      "invariants":[s.invariant,s.unwanted]},
    "research_requirements":{"files_to_read":[
        {"path":"AGENTS.md","what_to_extract":"Project rules and commands. Also check CLAUDE.md and README.md if present."},
        {"path":"Cargo.toml","what_to_extract":"Workspace layout, existing dependencies and lint settings"}],
      "research_questions":[{"question":"Which existing behavior must remain unchanged?","answered":false},
        {"question":"What concrete inputs exercise each test, and what error or observable state proves the failure handling?","answered":false},
        {"question":format!("Is the handling of this edge case complete? {}",s.edge),"answered":false},
        {"question":"What should happen in cases the answers do not cover: a missing target, any other state, partial success, repeated and concurrent runs?","answered":false}],
      "research_complete_when":["The problem is reproduced and every research question is answered or raised with the owner."]},
    "inversions":{"integration_failures":[{"failure":req.failure(),"prevention":s.unwanted,"test_for_it":UNWANTED_TEST}]},
    "acceptance_tests":req.tests(s),
    "e2e_tests":{"pipeline_test":{"name":"test_full_scenario","description":format!("{} -> {}",s.trigger,s.outcome),"setup":{},
      "execute":{"command":TEST,"timeout_ms":300_000},"verify":{"exit_code":0}},
      "e2e_scenarios":[{"name":"Primary scenario","description":s.scope,"steps":[{"action":s.trigger,"verify":s.outcome}]}]},
    "verification_checkpoints":checkpoints(),
    "implementation_tasks":workflow(s),
    "failure_modes":{"failure_modes":failure_modes(s)},
    "anti_hallucination":{"read_before_write":[{"file":"Cargo.toml","key_sections_to_understand":["workspace","dependencies","lints"]}],
      "apis_that_exist":[],"no_placeholder_values":["Confirm every source path and interface in the repository before using it."],
      "git_verification":{"before_claiming_done":"git status --short && git diff --stat && git diff --check"}},
    "context_survival":{"progress_file":{"path":"progress.md","format":"Markdown"},
      "recovery_instructions":"Read this task and progress.md, run the tests named in acceptance_tests, then continue at the first phase whose done_when is not met."},
    "completion_checklist":checklist(),
    "context":{"related_files":[{"path":"kirk.json","relevance":"Full interview answers, saved beside this task when it came from clarity-plan --output"},
      {"path":"spec.json","relevance":"Requirement IDs and gate results, saved in the same place"}]},
    "ai_hints":hints(s)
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
pub(super) struct BeadBundle {
  bead: Value,
  name: String,
  schema_hash: String,
  content_hash: String,
  local_bead_id: String,
  findings: Vec<clarity_web::redaction::Finding>,
}

impl BeadBundle {
  pub(super) fn receipt(&self, source_hash: &str) -> Result<Value, CliFailure> {
    Ok(json!({
      "kind": "artifact",
      "artifact_kind": "enhanced-beads",
      "artifact_id": self.name,
      "schema_hash": self.schema_hash,
      "payload_hash": hash(&self.bead)?,
      "source_event_prefix_hash": source_hash,
      "validated": true,
    }))
  }

  fn validate(&self, cmd: &'static str, id: &str) -> Result<(), CliFailure> {
    super::cue_vet(&self.bead, SCHEMA, "#ClarityEnhancedBead")
      .map_err(|error| error.into_failure(cmd, id, "enhanced bead"))
  }
}

pub(super) fn validated_bundle(
  cmd: &'static str,
  id: &str,
  events: &[EventEnvelope],
) -> Result<BeadBundle, CliFailure> {
  let bundle = build_bead_bundle(cmd, id, events)?;
  bundle.validate(cmd, id)?;
  Ok(bundle)
}

fn invalid_bead(cmd: &'static str, id: &str) -> CliFailure {
  failure(
    cmd,
    id,
    5,
    "ArtifactGenerationIncomplete",
    "Cannot derive a task from the recorded requirements.",
  )
}

/// Compile and redact the enhanced bead deterministically from the answer prefix
/// (§22A.4). Fails closed with `RedactionPolicyViolation` if a raw secret
/// survives redaction.
fn build_bead_bundle(
  cmd: &'static str,
  id: &str,
  events: &[EventEnvelope],
) -> Result<BeadBundle, CliFailure> {
  let s = scenario(events).ok_or_else(|| invalid_bead(cmd, id))?;
  let ids: Vec<_> = events.iter().skip(1).map(|e| e.event_id.as_str()).collect();
  let mut bead = payload(&s, &ids).ok_or_else(|| invalid_bead(cmd, id))?;
  let findings = clarity_web::redaction::redact_value(&mut bead);
  let redacted_blob = serde_json::to_string(&bead).unwrap_or_default();
  if findings
    .iter()
    .any(|f| redacted_blob.contains(f.value.as_str()))
  {
    return Err(failure(
      cmd,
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
    .ok_or_else(|| invalid_bead(cmd, id))?;
  let name = format!("{id}-{TASK}-{suffix}");
  bead
    .as_object_mut()
    .ok_or_else(|| invalid_bead(cmd, id))?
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

#[derive(serde::Deserialize)]
struct BdIssue {
  id: String,
  description: String,
  metadata: Option<BdMetadata>,
}

#[derive(serde::Deserialize)]
struct BdMetadata {
  content_hash: Option<String>,
}

#[derive(serde::Serialize)]
struct BdScanEvidence {
  bd_command_args_hash: String,
  response_hash: String,
  matching_issue_count: usize,
}

impl BdIssue {
  fn has_key(&self, key: &str) -> bool {
    self
      .description
      .lines()
      .any(|line| line.strip_prefix(BD_KEY_PREFIX) == Some(key))
  }

  fn has_id(&self) -> bool {
    !self.id.is_empty() && !self.id.chars().any(|c| c.is_control() || c.is_whitespace())
  }

  fn matches_bead(&self, bundle: &BeadBundle) -> bool {
    let recorded_hash = self
      .metadata
      .as_ref()
      .and_then(|metadata| metadata.content_hash.as_deref());
    if recorded_hash != Some(bundle.content_hash.as_str()) {
      return false;
    }
    let Some((issue_key, body)) = self
      .description
      .strip_prefix(BD_KEY_PREFIX)
      .and_then(|description| description.split_once('\n'))
    else {
      return false;
    };
    let key = bundle.local_bead_id.as_str();
    (issue_key == key || issue_key.strip_suffix('\r') == Some(key))
      && serde_json::from_str::<Value>(body).is_ok_and(|bead| bead == bundle.bead)
  }
}

fn bd_unavailable(id: &str, operation: &str, reason: &str) -> CliFailure {
  failure(
    EMIT,
    id,
    10,
    "BdUnavailable",
    &format!("bd {operation}: {reason}"),
  )
}

fn parse_bd<T: serde::de::DeserializeOwned>(
  id: &str,
  operation: &str,
  stdout: &[u8],
) -> Result<T, CliFailure> {
  serde_json::from_slice(stdout).map_err(|_| bd_unavailable(id, operation, "invalid JSON response"))
}

fn run_bd(ctx: &EmitCtx<'_>, operation: &str, args: &[&str]) -> Result<Vec<u8>, CliFailure> {
  let (status, stdout) = tokio::runtime::Handle::current().block_on(process::run(
    ctx.id,
    operation,
    args,
    ctx.interrupt,
  ))?;
  if !status.success() {
    return Err(bd_unavailable(
      ctx.id,
      operation,
      &format!("process failed ({status})"),
    ));
  }
  Ok(stdout)
}

fn bd_event(id: &str, seq: u64, event_type: &str, state: &str, payload: Value) -> EventEnvelope {
  let mut event = super::session_event(id, seq, event_type, EMIT, state);
  event.idempotency_key = payload["idempotency_key"].as_str().map_or_else(
    || format!("bd:{}:{id}:{seq}", event_type.to_lowercase()),
    str::to_owned,
  );
  event.payload = payload;
  // §19A.1 actor taxonomy (User|AiProvider|Reviewer|System|Bd): bd-emission events
  // originate from the bd side effect, so actor is "Bd" (not the non-member
  // "Clarity").
  event.actor = "Bd".into();
  event
}

fn scan_bd_by_key(
  ctx: &EmitCtx<'_>,
  local_bead_id: &str,
) -> Result<Option<(BdIssue, BdScanEvidence)>, CliFailure> {
  let args = ["--all", "--limit", "0", "--desc-contains", local_bead_id];
  let stdout = run_bd(ctx, "list", &args)?;
  let mut matches: Vec<BdIssue> = parse_bd(ctx.id, "list", &stdout)?;
  matches.retain(|issue| issue.has_key(local_bead_id));
  if matches.iter().any(|issue| !issue.has_id()) {
    return Err(bd_unavailable(
      ctx.id,
      "list",
      "matching issue has no valid ID",
    ));
  }
  process::checkpoint(ctx.id, ctx.interrupt)?;
  let matching_issue_count = matches.len();
  if matching_issue_count > 1 {
    return Err(failure(
      EMIT,
      ctx.id,
      10,
      "BdExistingIssueAmbiguous",
      &format!("bd has {matching_issue_count} issues carrying Clarity-Bead-Key {local_bead_id}"),
    ));
  }
  let Some(issue) = matches.pop() else {
    return Ok(None);
  };
  Ok(Some((
    issue,
    BdScanEvidence {
      bd_command_args_hash: process::args_hash("list", &args)?,
      response_hash: canonical_sha256(&stdout),
      matching_issue_count,
    },
  )))
}

pub fn generate(id: &str) -> Output {
  generate_at(&super::trusted_schema_root(), id)
}

/// Body of [`generate`] with the trust root injected so tests can stage a
/// regressed schema. The manifest check runs before any session lookup.
fn generate_at(root: &super::SchemaRoot, id: &str) -> Output {
  super::verify_schema_manifest_at(root, CMD, id)?;
  let all = complete_answers(CMD, id)?;
  let events = super::repair::effective_interview(&all);
  let (state, bundle) = super::run_artifact_command(
    &all,
    super::ReducerCall {
      cmd: CMD,
      id,
      command: clarity_web::reducer::Command::BeadsGenerate,
      input: clarity_web::reducer::ValidatedInput {
        session_id: id.into(),
        gates: super::canonical_gate_results(&events, &super::ArtifactGates::from_committed(&all)),
        ..clarity_web::reducer::ValidatedInput::default()
      },
      artifacts: None,
    },
    |effects| {
      let bundle = build_bead_bundle(CMD, id, &events)?;
      let receipt = if effects.contains(&super::ShellEffect::BeadGeneration) {
        bundle.validate(CMD, id)?;
        Some(bundle.receipt(&super::interview_evidence_hash(&all)?)?)
      } else {
        None
      };
      Ok((bundle, receipt))
    },
  )?;
  let mut out = latest_summary(CMD, id)?;
  out.state = Some(state.as_str());
  let bead = bundle.bead;
  let redaction_by_class: BTreeMap<u8, usize> =
    bundle.findings.iter().fold(BTreeMap::new(), |mut acc, f| {
      *acc.entry(f.class.index()).or_default() += 1;
      acc
    });
  let redact_str = |t: &str| clarity_web::redaction::redact(t).text;
  let s = scenario(&events).ok_or_else(|| invalid_bead(CMD, id))?;
  out.data = json!({"draft":true,"count":1,"schema_hash":bundle.schema_hash,"bead_artifact_ids":[bundle.name],
    "local_bead_id":bundle.local_bead_id,"content_hash":bundle.content_hash,"beads":[bead],
    "redaction":{"policy_version":clarity_web::redaction::REDACTION_POLICY_VERSION,
      "secrets_redacted":bundle.findings.len(),
      "by_class":redaction_by_class}});
  out.human = format!(
    "Private task draft {}\n{}\n\nProposed change\n{}\n\nAcceptance criteria\n- {}\n- {}\n- {}\n\nReview permissions, scope and estimates before implementation. Use --json for the full task.",
    bundle.name, redact_str(s.scope), redact_str(s.solution), redact_str(s.invariant), redact_str(s.event), redact_str(s.unwanted)
  );
  out
    .warnings
    .push("Private draft. Use clarity-plan --output to save it. No external issue created.".into());
  Ok(out)
}

enum EmitOutcome {
  Created(String),
  Skipped(String),
  Unconfirmed(String),
}

pub(super) fn pending_creates(events: &[EventEnvelope]) -> BTreeMap<(&str, &str), &EventEnvelope> {
  let mut pending = BTreeMap::new();
  for event in events {
    let requested = match event.event_type.as_str() {
      "BdCreateRequested" => true,
      "BdBeadCreated" | "BdBeadSkippedExisting" => false,
      _ => continue,
    };
    if let (Some(local_id), Some(content_hash)) = (
      event.payload["local_bead_id"].as_str(),
      event.payload["content_hash"].as_str(),
    ) {
      let key = (local_id, content_hash);
      if requested {
        pending.insert(key, event);
      } else {
        pending.remove(&key);
      }
    }
  }
  pending
}

enum BdReceipt<'a> {
  Created(&'a str),
  Recovered(&'a str, BdScanEvidence),
  Existing(&'a str, BdScanEvidence),
}

/// Run the reducer and privacy-consent gate against the committed state.
fn emit_consent_gate(
  id: &str,
  all: &[EventEnvelope],
  consent: bool,
) -> Result<&'static str, CliFailure> {
  let current = super::reducer_current_state(all);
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

/// Shared emission context: the held session lock, session id, and running sequence.
struct EmitCtx<'a> {
  guard: clarity_web::storage::fjall_event_store::SessionLockGuard<'a>,
  id: &'a str,
  seq: u64,
  interrupt: &'a CancellationToken,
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
      .guard
      .append_refreshing(std::slice::from_ref(&event), &[])
      .map_err(|e| super::super::write_failure("beads emit", self.id, &e))?;
    self.seq += 1;
    Ok(event)
  }

  fn request_create(
    &mut self,
    state: &str,
    bundle: &BeadBundle,
    consent_event_id: &str,
    bd_command_args_hash: String,
  ) -> Result<EventEnvelope, CliFailure> {
    let mut payload = json!({
      "kind": "bd-create-requested",
      "local_bead_id": bundle.local_bead_id,
      "canonical_task_id": TASK,
      "content_hash": bundle.content_hash,
      "schema_hash": bundle.schema_hash,
      "privacy_consent_event_id": consent_event_id,
      "redaction_policy_version": clarity_web::redaction::REDACTION_POLICY_VERSION,
    });
    payload["bd_command_args_hash"] = bd_command_args_hash.into();
    payload["idempotency_key"] = format!(
      "bd-create:{}:{}:{}",
      self.id, bundle.local_bead_id, bundle.content_hash
    )
    .into();
    self.append("BdCreateRequested", state, payload)
  }

  fn record_issue(
    &mut self,
    state: &str,
    bundle: &BeadBundle,
    bd_id: &str,
    receipt: BdReceipt<'_>,
  ) -> Result<(), CliFailure> {
    let (event_type, request_id, result, evidence) = match receipt {
      BdReceipt::Created(id) => ("BdBeadCreated", id, "created", None),
      BdReceipt::Recovered(id, evidence) => ("BdBeadCreated", id, "created", Some(evidence)),
      BdReceipt::Existing(id, evidence) => ("BdBeadSkippedExisting", id, "skipped", Some(evidence)),
    };
    let mut payload = json!({
      "kind": "bd-terminal",
      "request_event_id": request_id,
      "bd_id": bd_id,
      "local_bead_id": bundle.local_bead_id,
      "content_hash": bundle.content_hash,
      "result": result,
    });
    if let Some(evidence) = evidence {
      payload["scan_evidence"] = json!(evidence);
    }
    self.append(event_type, state, payload)?;
    Ok(())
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

/// One session files one issue. A different version of Clarity can derive a
/// different ID from the same answers, which the key scan cannot match, so an
/// earlier request or mapping under another ID must block a second create.
fn check_earlier_emission(
  id: &str,
  bundle: &BeadBundle,
  events: &[EventEnvelope],
) -> Result<(), CliFailure> {
  let latest = |confirmed: bool| {
    events.iter().rev().find_map(|event| {
      let wanted = match event.event_type.as_str() {
        "BdBeadCreated" | "BdBeadSkippedExisting" => confirmed,
        "BdCreateRequested" => !confirmed,
        _ => false,
      };
      let local_id = event.payload["local_bead_id"].as_str()?;
      (wanted && !local_id.is_empty() && local_id != bundle.local_bead_id)
        .then_some((event, local_id))
    })
  };
  // An issue known to exist matters more than a newer request that may have failed.
  let (event, message, remediation) = if let Some((event, local_id)) = latest(true) {
    let issue = event.payload["bd_id"]
      .as_str()
      .map_or(local_id, |bd_id| bd_id);
    (
      event,
      format!("This session already has Beads issue {issue}, filed by a different version of Clarity. Sending it again would create a second issue."),
      format!("Keep using {issue}. To replace it, run clarity interview revise, then gates run --draft and spec compile on the new session, and emit that. It files a separate issue, so close {issue}."),
    )
  } else if let Some((event, local_id)) = latest(false) {
    (
      event,
      "A different version of Clarity asked Beads to create an issue for this session, and the result was never confirmed. Sending it again could create a second issue.".to_string(),
      format!("Run bd list --all --limit 0 --desc-contains {local_id} in the same Beads database. If it finds an issue, use that one. If it finds none, retry with the Clarity version that made the request, or run clarity interview revise to start a new session."),
    )
  } else {
    return Ok(());
  };
  let mut error = failure(EMIT, id, 10, "LocalBeadMappingConflict", &message);
  error.evidence_event_ids.push(event.event_id.clone());
  error.remediation = Some(remediation);
  Err(error)
}

fn check_pending_create_args(
  id: &str,
  request: &EventEnvelope,
  args: &[&str],
) -> Result<(), CliFailure> {
  let Some(recorded) = request.payload["bd_command_args_hash"].as_str() else {
    return Ok(());
  };
  if recorded == process::args_hash(BD_CREATE, args)? {
    return Ok(());
  }
  let mut error = failure(
    EMIT,
    id,
    7,
    "IdempotencyKeyCollision",
    "The current Beads create arguments differ from the committed request.",
  );
  error.evidence_event_ids.push(request.event_id.clone());
  error.remediation = Some(
    "Retry with the Clarity version that recorded the request, in the original Beads database."
      .into(),
  );
  Err(error)
}

fn bd_create_branch(
  ctx: &mut EmitCtx<'_>,
  state: &str,
  bundle: &BeadBundle,
  consent_event_id: &str,
  pending: Option<&EventEnvelope>,
) -> Result<EmitOutcome, CliFailure> {
  let title = bundle
    .bead
    .get("title")
    .and_then(Value::as_str)
    .ok_or_else(|| invalid_bead(EMIT, ctx.id))?;
  let body = serde_json::to_string_pretty(&bundle.bead)
    .map_err(|error| crate::serialization_failure(error.to_string()))?;
  let description = format!("{BD_KEY_PREFIX}{}\n\n{body}", bundle.local_bead_id);
  let metadata = format!(
    r#"{{"content_hash":"{}","local_bead_id":"{}"}}"#,
    bundle.content_hash, bundle.local_bead_id
  );
  let args = [
    title,
    "--type",
    "task",
    "--priority",
    "2",
    "--description",
    &description,
    "--metadata",
    &metadata,
  ];
  let committed;
  let request = if let Some(pending) = pending {
    check_pending_create_args(ctx.id, pending, &args)?;
    pending
  } else {
    committed = ctx.request_create(
      state,
      bundle,
      consent_event_id,
      process::args_hash(BD_CREATE, &args)?,
    )?;
    &committed
  };
  let created = run_bd(ctx, BD_CREATE, &args)
    .and_then(|stdout| parse_bd(ctx.id, BD_CREATE, &stdout))
    .and_then(|issue| confirm_bd_create(ctx.id, bundle, issue));
  record_create_attempt(ctx, state, bundle, &request.event_id, created)
}

fn record_create_attempt(
  ctx: &mut EmitCtx<'_>,
  state: &str,
  bundle: &BeadBundle,
  request_id: &str,
  created: Result<String, CliFailure>,
) -> Result<EmitOutcome, CliFailure> {
  match created {
    Ok(bd_id) => {
      ctx.record_issue(state, bundle, &bd_id, BdReceipt::Created(request_id))?;
      Ok(EmitOutcome::Created(bd_id))
    }
    Err(error) if error.exit_code == 130 => Err(error),
    Err(error) => Ok(EmitOutcome::Unconfirmed(error.message)),
  }
}

fn confirm_bd_create(id: &str, bundle: &BeadBundle, issue: BdIssue) -> Result<String, CliFailure> {
  if issue.has_id() && issue.matches_bead(bundle) {
    Ok(issue.id)
  } else {
    Err(bd_unavailable(
      id,
      "create",
      "response does not identify the requested issue",
    ))
  }
}

fn bd_existing_branch(
  ctx: &mut EmitCtx<'_>,
  state_str: &str,
  bundle: &BeadBundle,
  issue: BdIssue,
  receipt: BdReceipt<'_>,
) -> Result<EmitOutcome, CliFailure> {
  if !issue.matches_bead(bundle) {
    return Err(failure(
      EMIT,
      ctx.id,
      10,
      "BdKeyCollision",
      &format!(
        "bd issue {} carries Clarity-Bead-Key {} with different content",
        issue.id, bundle.local_bead_id
      ),
    ));
  }
  ctx.record_issue(state_str, bundle, &issue.id, receipt)?;
  Ok(EmitOutcome::Skipped(issue.id))
}

fn record_emit_outcome(
  ctx: &mut EmitCtx<'_>,
  state: &str,
  started: &EventEnvelope,
  bundle: &BeadBundle,
  outcome: &EmitOutcome,
) -> Result<(), CliFailure> {
  let bead_ids = std::slice::from_ref(&bundle.local_bead_id);
  let none: &[String] = &[];
  let (event_type, succeeded, skipped, failed) = match outcome {
    EmitOutcome::Created(_) => ("BdEmitCompleted", bead_ids, none, none),
    EmitOutcome::Skipped(_) => ("BdEmitCompleted", none, bead_ids, none),
    EmitOutcome::Unconfirmed(_) => ("BdEmitPartial", none, none, bead_ids),
  };
  ctx.append(
    event_type,
    state,
    json!({
      "kind": "bd-terminal",
      "request_event_id": started.event_id,
      "created": succeeded.len(),
      "skipped": skipped.len(),
      "failed": failed.len(),
      "succeeded_local_bead_ids": succeeded,
      "skipped_local_bead_ids": skipped,
      "failed_local_bead_ids": failed,
      "pending_local_bead_ids": failed,
    }),
  )?;
  Ok(())
}

fn reconcile_bd_issue(
  ctx: &mut EmitCtx<'_>,
  state: &str,
  bundle: &BeadBundle,
  [consent, started]: &[EventEnvelope; 2],
  history: &[EventEnvelope],
) -> Result<EmitOutcome, CliFailure> {
  let matching_issue = scan_bd_by_key(ctx, &bundle.local_bead_id)?;
  let key = (bundle.local_bead_id.as_str(), bundle.content_hash.as_str());
  let pending = pending_creates(history).get(&key).copied();
  match matching_issue {
    None => bd_create_branch(ctx, state, bundle, &consent.event_id, pending),
    Some((issue, evidence)) => {
      let receipt = match pending {
        Some(request) => BdReceipt::Recovered(&request.event_id, evidence),
        None => BdReceipt::Existing(&started.event_id, evidence),
      };
      bd_existing_branch(ctx, state, bundle, issue, receipt)
    }
  }
}

fn finish_bd_emission(
  ctx: &mut EmitCtx<'_>,
  state: &str,
  bundle: &BeadBundle,
  pair: &[EventEnvelope; 2],
  history: &[EventEnvelope],
) -> Result<EmitOutcome, CliFailure> {
  match reconcile_bd_issue(ctx, state, bundle, pair, history) {
    Ok(outcome) => {
      record_emit_outcome(ctx, state, &pair[1], bundle, &outcome)?;
      Ok(outcome)
    }
    Err(error) if error.exit_code == 10 => {
      ctx.append(
        "BdEmitFailed",
        state,
        json!({
          "kind": "bd-terminal",
          "request_event_id": pair[1].event_id,
          "local_bead_id": bundle.local_bead_id,
          "result": "failed",
        }),
      )?;
      Err(error)
    }
    Err(error) => Err(error),
  }
}

fn interrupted_checkpoint(
  mut failure: CliFailure,
  state: &'static str,
  events: &[EventEnvelope],
) -> CliFailure {
  failure.state = Some(state);
  failure.last_seq = events.last().map_or(0, |event| event.seq);
  failure
}

pub fn emit(id: &str, consent: bool, interrupt: &CancellationToken) -> Output {
  emit_at(&super::trusted_schema_root(), id, consent, interrupt)
}

/// Body of [`emit`] with the trust root injected so tests can stage a regressed
/// schema. The manifest check runs before consent, session lookup, or any bd call.
fn emit_at(
  root: &super::SchemaRoot,
  id: &str,
  consent: bool,
  interrupt: &CancellationToken,
) -> Output {
  super::verify_schema_manifest_at(root, EMIT, id)?;
  let all = complete_answers(EMIT, id)?;
  let events = super::repair::effective_interview(&all);
  let state_str = emit_consent_gate(id, &all, consent)?;
  let bundle = validated_bundle(EMIT, id, &events)?;
  check_earlier_emission(id, &bundle, &all)
    .map_err(|error| interrupted_checkpoint(error, state_str, &all))?;
  process::checkpoint(id, interrupt)
    .map_err(|error| interrupted_checkpoint(error, state_str, &all))?;
  let store = super::open_store(EMIT, Some(id.to_string()))?;
  // §18A.1: bd_mappings conflict blocking. A corrupt durable mapping record
  // blocks the emit fail-closed; a mapping whose content hash disagrees with
  // the bundle being emitted also blocks, so the keyspace cache and the event
  // log never diverge silently.
  let existing_mapping = store
    .read_bd_mapping(id, &bundle.local_bead_id)
    .map_err(|e| super::super::write_failure(EMIT, id, &e))?;
  check_bd_mapping_conflict(id, &bundle, existing_mapping.as_ref())?;
  let seq0 = super::next_seq(&all)?;
  // §1856: PrivacyConsentRecorded precedes BdEmitStarted; both commit with the lock acquire.
  let pair = [
    bd_event(
      id,
      seq0,
      "PrivacyConsentRecorded",
      state_str,
      json!({"kind": "projection", "consent_kind": "bd_privacy", "granted": true}),
    ),
    bd_event(
      id,
      seq0 + 1,
      "BdEmitStarted",
      state_str,
      json!({"kind": "session", "local_bead_id": bundle.local_bead_id}),
    ),
  ];
  let lock_guard = store
    .append_acquiring_lock_sync_all(&pair, &[])
    .map_err(|e| super::super::write_failure(EMIT, id, &e))?;
  let mut ctx = EmitCtx {
    guard: lock_guard,
    id,
    seq: seq0 + 2,
    interrupt,
  };
  let result = finish_bd_emission(&mut ctx, state_str, &bundle, &pair, &all);
  super::refresh_projection(&store, id, Some(&mut ctx.guard));
  drop(ctx);
  let outcome = result.map_err(|error| match store.load_events(id) {
    Ok(committed) if error.exit_code == 130 => interrupted_checkpoint(error, state_str, &committed),
    Ok(committed) => super::bind_failure(error, &committed),
    Err(_) => error,
  })?;
  emit_output(&store, id, state_str, &bundle, outcome)
}

fn emit_output(
  store: &clarity_web::storage::FjallEventStore,
  id: &str,
  state: &'static str,
  bundle: &BeadBundle,
  outcome: EmitOutcome,
) -> Output {
  let committed = super::load(store, EMIT, id)?;
  let (bd_id, created) = match outcome {
    EmitOutcome::Created(bd_id) => (bd_id, true),
    EmitOutcome::Skipped(bd_id) => (bd_id, false),
    EmitOutcome::Unconfirmed(detail) => {
      let mut error = failure(
        EMIT,
        id,
        10,
        "BdEmissionPartialFailure",
        &format!("Issue creation was not confirmed: {detail}."),
      );
      error.remediation = Some(RETRY_SAME_TRACKER.into());
      return Err(super::bind_failure(error, &committed));
    }
  };
  let mapping = json!({"bd_id": bd_id, "local_bead_id": bundle.local_bead_id});
  let (mappings, skipped_mappings) = if created {
    (Some(mapping), None)
  } else {
    (None, Some(mapping))
  };
  let mut out = super::summary_with_live_lock(store, EMIT, id, &committed)?;
  out.state = Some(state);
  out.data = json!({
    "draft": false,
    "created": mappings.as_slice().len(),
    "skipped": skipped_mappings.as_slice().len(),
    "failed": 0,
    "mappings": mappings.as_slice(),
    "skipped_mappings": skipped_mappings.as_slice(),
    "failed_mappings": [],
    "partial": false,
    "local_bead_id": bundle.local_bead_id,
    "content_hash": bundle.content_hash,
    "number_of_beads_to_emit": 1,
    "redaction_policy_version": clarity_web::redaction::REDACTION_POLICY_VERSION,
    "raw_excerpt_included": false,
    "destination_bd_context": {"command": "bd create", "database": "bd-default"},
  });
  out.human = if created {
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
    let root = super::super::SchemaRoot::Checkout(dir.path().into());
    let err = generate_at(&root, "no-such-session")
      .err()
      .expect("regressed enhanced-bead schema must fail closed");
    assert_eq!(err.error_code, "SchemaTrustManifestMismatch");
  }

  #[test]
  fn beads_emit_fails_closed_on_regressed_schema_before_consent_or_bd() {
    let dir = regressed_enhanced_bead_repo();
    let root = super::super::SchemaRoot::Checkout(dir.path().into());
    let err = emit_at(&root, "no-such-session", true, &CancellationToken::new())
      .err()
      .expect("regressed enhanced-bead schema must fail closed");
    assert_eq!(err.error_code, "SchemaTrustManifestMismatch");
  }
  #[test]
  fn bd_inventory_rejects_malformed_rows_instead_of_allowing_creation() {
    for input in [
      b"unexpected stdout".as_slice(),
      b"{}",
      b"[{\"id\":\"missing-description\"}]",
      b"[null]",
    ] {
      let error = parse_bd::<Vec<BdIssue>>("sid", "list", input)
        .err()
        .unwrap();
      assert_eq!(
        (error.command, error.exit_code, error.error_code),
        (EMIT, 10, "BdUnavailable")
      );
      assert_eq!(error.session_id.as_deref(), Some("sid"));
    }
    assert!(parse_bd::<Vec<BdIssue>>("sid", "list", b"[]")
      .unwrap()
      .is_empty());
  }

  #[test]
  fn create_requires_id_exact_key_and_matching_bead() {
    let bundle = BeadBundle {
      bead: json!({"title": "Scenario: Original"}),
      name: "scenario".into(),
      schema_hash: canonical_sha256(b"schema"),
      content_hash: canonical_sha256(b"bead"),
      local_bead_id: canonical_sha256(b"key"),
      findings: Vec::new(),
    };
    let key = format!("Clarity-Bead-Key: {}", bundle.local_bead_id);
    let response = |id: &str, description: &str, hash: &str| {
      let body = json!({"id": id, "description": description, "metadata": {"content_hash": hash}});
      let issue = parse_bd("sid", "create", &serde_json::to_vec(&body).unwrap()).unwrap();
      confirm_bd_create("sid", &bundle, issue)
    };
    let matching = format!("{key}\r\n\r\n{{\"title\": \"Scenario: Original\"}}");
    let expected_hash = bundle.content_hash.as_str();
    assert_eq!(
      response("smoke-abc", &matching, expected_hash).unwrap(),
      "smoke-abc"
    );
    let wrong_key = format!("{key}a\n\n{}", bundle.bead);
    let edited = format!("{key}\n\n{{\"title\": \"Scenario: Edited\"}}");
    let invalid = format!("{key}\n\nnot JSON");
    for (id, description, hash) in [
      ("", matching.as_str(), expected_hash),
      ("wrong id", matching.as_str(), expected_hash),
      ("smoke-abc", wrong_key.as_str(), expected_hash),
      ("smoke-abc", edited.as_str(), expected_hash),
      ("smoke-abc", invalid.as_str(), expected_hash),
      ("smoke-abc", key.as_str(), expected_hash),
      ("smoke-abc", matching.as_str(), "wrong-content"),
    ] {
      let error = response(id, description, hash).unwrap_err();
      assert_eq!(error.error_code, "BdUnavailable");
    }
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

  #[test]
  fn an_emission_under_another_id_blocks_a_second_issue() {
    let events = envelopes(&VALID_ANSWERS);
    let bundle = build_bead_bundle(CMD, "session-a", &events).expect("bundle must build");
    for event_type in [
      "BdCreateRequested",
      "BdBeadCreated",
      "BdBeadSkippedExisting",
    ] {
      let mut event = envelope(18, json!({"local_bead_id": "clarity-older-version"}));
      event.event_type = event_type.into();
      let error = check_earlier_emission("session-a", &bundle, std::slice::from_ref(&event))
        .expect_err("a second issue must be refused");
      assert_eq!(error.error_code, "LocalBeadMappingConflict");
      assert_eq!(error.exit_code, 10);
      assert_eq!(error.evidence_event_ids, vec![event.event_id.clone()]);
      assert_eq!(
        error.message.contains("never confirmed"),
        event_type == "BdCreateRequested"
      );
      event.payload["local_bead_id"] = json!(bundle.local_bead_id);
      assert!(check_earlier_emission("session-a", &bundle, &[event]).is_ok());
    }
    assert!(check_earlier_emission("session-a", &bundle, &events).is_ok());
  }

  fn emission(seq: u64, event_type: &str, payload: Value) -> EventEnvelope {
    let mut event = envelope(seq, payload);
    event.event_type = event_type.into();
    event
  }

  #[test]
  fn an_unconfirmed_emission_gives_a_search_that_reads_descriptions() {
    let events = envelopes(&VALID_ANSWERS);
    let bundle = build_bead_bundle(CMD, "session-a", &events).expect("bundle must build");
    let pending = emission(
      18,
      "BdCreateRequested",
      json!({"local_bead_id": "sha256:old"}),
    );
    let error = check_earlier_emission("session-a", &bundle, &[pending])
      .expect_err("a second issue must be refused");
    // bd search reads only titles and issue IDs, and the key is in neither.
    assert!(error
      .remediation
      .is_some_and(|text| text.contains("bd list --all --limit 0 --desc-contains sha256:old")));
  }

  #[test]
  fn a_confirmed_issue_is_named_even_behind_a_newer_unconfirmed_request() {
    let events = envelopes(&VALID_ANSWERS);
    let bundle = build_bead_bundle(CMD, "session-a", &events).expect("bundle must build");
    let history = [
      emission(
        18,
        "BdBeadCreated",
        json!({"local_bead_id": "sha256:first", "bd_id": "proj-7"}),
      ),
      emission(
        19,
        "BdCreateRequested",
        json!({"local_bead_id": "sha256:second"}),
      ),
    ];
    let error = check_earlier_emission("session-a", &bundle, &history)
      .expect_err("a second issue must be refused");
    assert!(error.message.contains("proj-7"), "{}", error.message);
    assert_eq!(error.evidence_event_ids, vec!["event-18".to_string()]);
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

  /// Every answer must reach the task, and none of Clarity's own project
  /// commands may leak into a task for another repository.
  #[test]
  fn payload_carries_every_answer_and_no_clarity_commands() {
    let events = envelopes(&VALID_ANSWERS);
    let s = scenario(&events).expect("complete answers must compile");
    let bead = payload(&s, &["event-15"]).expect("payload must build");
    let text = bead.to_string();
    for answer in VALID_ANSWERS {
      for part in answer.split(" | ") {
        assert!(text.contains(part), "task drops {part:?}");
      }
    }
    assert!(!text.contains("clarity-web"), "task names Clarity's crate");
    let primary = &bead["acceptance_tests"]["happy_paths"][0];
    assert_eq!(primary["when"], VALID_ANSWERS[8]);
    assert_eq!(primary["then"][0], VALID_ANSWERS[9]);
    let risks = bead["failure_modes"]["failure_modes"].as_array();
    assert_eq!(risks.map(Vec::len), Some(3));
  }

  #[test]
  fn freeform_marker_and_prose_pipes_stay_out_of_the_task_structure() {
    let mut answers = VALID_ANSWERS;
    answers[2] = "freeform: a | b | c may race";
    let events = envelopes(&answers);
    let s = scenario(&events).expect("freeform answers must compile");
    assert_eq!(recorded_risks(&s), vec!["a | b | c may race"]);
  }

  #[test]
  fn every_profile_has_guidance() {
    for profile in [
      "rust-cli",
      "rust-library",
      "rust-web-service",
      "rust-async-service",
      "rust-storage",
      "rust-ui",
      "rust-refactor",
    ] {
      assert!(profile_guidance(profile).is_some(), "{profile}");
    }
    assert!(profile_guidance("").is_none());
  }

  #[test]
  fn requirements_that_would_break_or_invert_the_task_are_rejected() {
    // No condition: compile would emit an empty WHEN/IF clause.
    assert!(validate_requirement(15, "The CLI shall exit with code 4.").is_err());
    assert!(validate_requirement(16, "The CLI shall not modify a running job.").is_err());
    // Missing "not": the task would record the opposite of the answer.
    assert!(
      validate_requirement(16, "If the job is running, the CLI shall exit with code 3.").is_err()
    );
    assert!(validate_requirement(15, "When a job fails, the CLI shall exit with code 4.").is_ok());
    assert!(validate_requirement(16, "If a job is running, the CLI shall not modify it.").is_ok());
  }

  #[test]
  fn generated_bead_passes_canonical_cue_validation() {
    let events = envelopes(&VALID_ANSWERS);
    let bundle = build_bead_bundle(CMD, "clarity-550e8400-e29b-41d4-a716-446655440000", &events)
      .expect("bundle must build");
    assert!(bundle
      .validate(CMD, "clarity-550e8400-e29b-41d4-a716-446655440000")
      .is_ok());
  }

  /// §23 fail-closed: a bead whose id violates the schema pattern must be
  /// rejected by the real `cue vet`, which is the rejection path `generate`
  /// surfaces as exit 5 `SchemaValidationFailed`.
  #[test]
  fn malformed_bead_is_rejected_by_cue_validation() {
    let events = envelopes(&VALID_ANSWERS);
    let mut bundle = build_bead_bundle(CMD, "session-a", &events).expect("bundle must build");
    // Replace the schema-valid id with one that breaks the id pattern.
    bundle
      .bead
      .as_object_mut()
      .expect("bead must be a JSON object")
      .insert("id".into(), json!("NotAValidClarityId"));
    let error = bundle
      .validate(CMD, "session-a")
      .expect_err("a malformed bead id must fail CUE validation");
    assert_eq!(error.error_code, "SchemaValidationFailed");
  }
}
