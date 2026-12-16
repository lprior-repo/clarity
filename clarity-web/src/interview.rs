mod assessment;
pub mod bead;
use super::{
  json, open_store, session_event, state_after_event, storage_failure, CliFailure, CliOutput,
  EventEnvelope, FjallEventStore, Uuid, Value,
};
use assessment::Assessment;
use bead::validate_requirement;
use clarity_web::domain::HolePunchingResults;
use clarity_web::storage::canonical_sha256;
use std::io::{BufRead, Read, Write};

type Output = Result<CliOutput, CliFailure>;
const QUESTIONS: [(&str, &str); 17] = [
  (
    "Original Prompt",
    "What exact Rust work scope are we planning?",
  ),
  (
    "Problem Statement",
    "What breaks today, and how can you reproduce it?",
  ),
  (
    "Antithesis Points",
    "Give three reasons this proposal could fail. For scoring, use category: reason | category: reason | category: reason. Categories: problem, adoption, business, technical, timing, competition, resources.",
  ),
  ("Target Persona", "Who needs this, and in what situation?"),
  (
    "Straw Man Validation",
    "What real user limitations or workarounds challenge your assumptions?",
  ),
  (
    "Solution Description",
    "What is the smallest useful change, and how will you test it?",
  ),
  (
    "VORP Justification",
    "What evidence makes it valuable, obvious, real and possible? For scoring, separate the four explanations with | in that order.",
  ),
  ("Non-Persona", "Who and what use cases are out of scope?"),
  ("Scenario Trigger", "What action starts the scenario?"),
  (
    "Scenario Value Moment",
    "What observable result tells the user it worked?",
  ),
  (
    "Scenario Feeling",
    "How should the user feel, and what feedback will help?",
  ),
  ("Discovery Hole", "How will a new user find this behavior?"),
  (
    "Edge Case Hole",
    "What failure or privacy boundary matters most, and how should recovery work?",
  ),
  (
    "Motivation Drop-off",
    "Where might the user give up, and how can they resume?",
  ),
  (
    "EARS Requirements",
    "Write one testable requirement using 'The ... shall ...'.",
  ),
  (
    "Event-driven requirement",
    "When a specific event happens, what shall the system do? Use 'When ..., the ... shall ...'.",
  ),
  (
    "Unwanted behavior",
    "Which failure must be prevented? Use 'If ..., the ... shall not ...'.",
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
    remediation: Some("Check sessions list and interview status before retrying."),
  }
}

pub fn load(
  store: &FjallEventStore,
  cmd: &'static str,
  id: &str,
) -> Result<Vec<EventEnvelope>, CliFailure> {
  let events = store
    .load_events(id)
    .map_err(|e| storage_failure(cmd, Some(id.into()), e.to_string()))?;
  let first = events
    .first()
    .ok_or_else(|| failure(cmd, id, 7, "SessionNotFound", "Unknown session"))?;
  if first.event_type != "InterviewStarted"
    || first
      .payload
      .get("profile")
      .and_then(Value::as_str)
      .is_none()
  {
    return Err(failure(
      cmd,
      id,
      7,
      "InvalidHistory",
      "Missing session start",
    ));
  }
  for (index, event) in events.iter().enumerate() {
    let expected = u64::try_from(index).ok().and_then(|n| n.checked_add(1));
    if event.session_id != id || Some(event.seq) != expected {
      return Err(failure(cmd, id, 7, "InvalidHistory", "Invalid event order"));
    }
    if index == 0 {
      continue;
    }
    match event.event_type.as_str() {
      "UserAnswerRecorded"
        if index
          .checked_sub(1)
          .and_then(|n| QUESTIONS.get(n))
          .is_some_and(|(label, _)| {
            event.payload.get("section").and_then(Value::as_str) == Some(*label)
          })
          && event
            .payload
            .get("answer")
            .and_then(Value::as_str)
            .is_some_and(|answer| !answer.trim().is_empty()) => {}
      "InterviewAborted" if Some(events.len()) == index.checked_add(1) => {
        if !matches!(cmd, "interview status" | "interview export") {
          return Err(failure(
            cmd,
            id,
            3,
            "CommandNotAllowedInState",
            "Session was aborted",
          ));
        }
      }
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
  Ok(events)
}

pub fn next_seq(events: &[EventEnvelope]) -> Result<u64, CliFailure> {
  events
    .last()
    .and_then(|e| e.seq.checked_add(1))
    .ok_or_else(|| storage_failure("interview", None, "Invalid sequence".into()))
}

pub fn summary(cmd: &'static str, id: &str, events: &[EventEnvelope]) -> Output {
  let head = events
    .last()
    .ok_or_else(|| failure(cmd, id, 7, "SessionNotFound", "Missing session"))?;
  let state = state_after_event(&head.event_type);
  let count = events
    .iter()
    .filter(|e| e.event_type == "UserAnswerRecorded")
    .count();
  let profile = events.first().and_then(|e| e.payload.get("profile"));
  let question = QUESTIONS
    .get(count)
    .filter(|_| state == "Interviewing")
    .map(|(_, q)| *q);
  let answered: Vec<_> = QUESTIONS
    .iter()
    .take(count)
    .map(|(name, prompt)| json!({"title":name,"prompt":prompt}))
    .collect();
  let revision_of = events.first().and_then(|e| e.payload.get("revision_of"));
  let action = match (state, question) {
    ("Aborted", _) => "Session aborted.".to_string(),
    (_, Some(q)) => format!(
      "{q}\nRun clarity interview answer {id} --expected-seq {} and enter one line.",
      head.seq
    ),
    _ => format!("Run clarity spec compile {id} to view your private draft."),
  };
  Ok(CliOutput {
    command: cmd,
    session_id: Some(id.into()),
    state: Some(state),
    last_seq: head.seq,
    data: json!({
      "revision_of":revision_of,"answered_questions":answered,
      "assessment":Assessment::from_events(events),"gates":draft_gates(events),
      "release_ready":false,"session_id":id,"profile":profile,"state":state,
      "question":question,"next_action":action,"last_seq":head.seq,
      "event_count":events.len(),"storage":"fjall",
      "question_counts":{"answered":count,"total":QUESTIONS.len()}
    }),
    warnings: Vec::new(),
    human: format!(
      "{id}  {state}  {count}/{} answered\n{action}",
      QUESTIONS.len()
    ),
  })
}

fn read_answer(cmd: &'static str, id: &str) -> Result<String, CliFailure> {
  let mut text = String::new();
  std::io::stdin()
    .lock()
    .take(8193)
    .read_line(&mut text)
    .map_err(|e| failure(cmd, id, 2, "InvalidAnswer", &e.to_string()))?;
  if text.len() > 8192 || text.trim().is_empty() || text.trim().chars().any(char::is_control) {
    return Err(failure(
      cmd,
      id,
      2,
      "InvalidAnswer",
      "Enter one nonempty line of at most 8192 bytes including newline",
    ));
  }
  Ok(text.trim().to_owned())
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

pub fn answer(id: &str, expected_seq: Option<u64>) -> Output {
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
  let text = read_answer(CMD, id)?;
  let store = open_store(CMD, Some(id.into()))?;
  let mut events = load(&store, CMD, id)?;
  if events.last().is_none_or(|e| e.seq != expected_seq) {
    return Err(failure(
      CMD,
      id,
      3,
      "StaleQuestion",
      "Question changed. Resume the session to see the current prompt.",
    ));
  }
  let index = events.len().saturating_sub(1);
  let (section, _) = QUESTIONS.get(index).ok_or_else(|| {
    failure(
      CMD,
      id,
      3,
      "CommandNotAllowedInState",
      "All questions answered",
    )
  })?;
  validate_answer(CMD, id, index, &text)?;
  let mut event = session_event(
    id,
    next_seq(&events)?,
    "UserAnswerRecorded",
    CMD,
    "Interviewing",
  );
  event.actor = "User".into();
  event.payload = json!({"section":section,"answer":text.trim()});
  store
    .append_event_sync_all(&event)
    .map_err(|e| super::write_failure(CMD, id, &e))?;
  events.push(event);
  summary(CMD, id, &events)
}

/// Copy the answered prefix into a separate session. The source remains replayable.
pub fn revise(id: &str, question: usize, expected_seq: u64) -> Output {
  const CMD: &str = "interview revise";
  let text = read_answer(CMD, id)?;
  let store = open_store(CMD, Some(id.into()))?;
  let source = load(&store, CMD, id)?;
  if source.last().is_none_or(|head| head.seq != expected_seq) {
    return Err(failure(
      CMD,
      id,
      3,
      "StaleQuestion",
      "The source session changed. Resume it before revising.",
    ));
  }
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
  let new_id = format!("clarity-{}", Uuid::new_v4());
  let events: Vec<_> = source
    .iter()
    .enumerate()
    .map(|(position, original)| {
      let mut event = session_event(
        &new_id,
        original.seq,
        &original.event_type,
        CMD,
        "Interviewing",
      );
      event.actor.clone_from(&original.actor);
      event.payload = if position == 0 {
        json!({
          "kind":"session", "command":CMD, "source_state":"New",
          "destination_state":"Interviewing", "profile":original.payload.get("profile"),
          "revision_of":id, "source_seq":expected_seq, "changed_question":question
        })
      } else {
        let answer = if position == question {
          Some(text.as_str())
        } else {
          original.payload.get("answer").and_then(Value::as_str)
        };
        json!({
          "section":original.payload.get("section"), "answer":answer,
          "source_event_id":original.event_id
        })
      };
      event
    })
    .collect();
  store
    .append_batch_sync_all(&events)
    .map_err(|e| super::write_failure(CMD, &new_id, &e))?;
  summary(CMD, &new_id, &events)
}

pub fn list(limit: usize, after: Option<&str>) -> Output {
  const CMD: &str = "sessions list";
  let store = open_store(CMD, None)?;
  let page = if after.is_some_and(|token| {
    !token
      .split_once("/clarity-")
      .is_some_and(|(_, id)| Uuid::parse_str(id).is_ok_and(|uuid| uuid.to_string() == id))
  }) {
    Err(super::FjallStoreError::InvalidPage)
  } else {
    store.session_page(limit, after)
  };
  let (heads, next) = page.map_err(|e| {
    if matches!(e, super::FjallStoreError::InvalidPage) {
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
  let rows:Vec<_>=heads.iter().map(|e|json!({"session_id":e.session_id,"state":state_after_event(&e.event_type),"last_seq":e.seq,"updated_at":e.created_at})).collect();
  let mut human = heads
    .iter()
    .map(|e| {
      format!(
        "{}  {}  {}",
        e.session_id,
        state_after_event(&e.event_type),
        e.created_at
      )
    })
    .collect::<Vec<_>>()
    .join("\n");
  if let Some(cursor) = &next {
    human =
      format!("{human}\nMore sessions: clarity sessions list --limit {limit} --after {cursor}");
  }
  Ok(CliOutput {
    command: CMD,
    session_id: None,
    state: None,
    last_seq: 0,
    data: json!({"sessions":rows,"next_cursor":next}),
    warnings: Vec::new(),
    human: if heads.is_empty() {
      "No sessions yet.".into()
    } else {
      human
    },
  })
}

pub fn export(id: &str, raw: bool) -> Output {
  const CMD: &str = "interview export";
  if raw {
    return Err(failure(
      CMD,
      id,
      9,
      "RawExportRequiresExplicitConsent",
      "Raw export disabled without recorded consent",
    ));
  }
  let store = open_store(CMD, Some(id.into()))?;
  let events = load(&store, CMD, id)?;
  let mut out = summary(CMD, id, &events)?;
  let root = super::default_db_root().map_err(|e| storage_failure(CMD, Some(id.into()), e))?;
  let path = root.join(format!("clarity-export-{}.jsonl", Uuid::new_v4()));
  let write = || -> std::io::Result<()> {
    let mut file = std::fs::File::create_new(&path)?;
    events.iter().try_for_each(|e|writeln!(file,"{}",json!({"session_id":e.session_id,"seq":e.seq,"event_id":e.event_id,"event_type":e.event_type,"created_at":e.created_at})))?;
    file.sync_all()
  };
  write().map_err(|e| storage_failure(CMD, Some(id.into()), e.to_string()))?;
  out.data = json!({"export_path":path,"source_seq":out.last_seq,"raw":false,"redaction_summary":{"payloads_removed":events.len()}});
  out.human = format!(
    "Saved {} events without payloads to {}",
    events.len(),
    path.display()
  );
  Ok(out)
}

fn complete_answers(cmd: &'static str, id: &str) -> Result<Vec<EventEnvelope>, CliFailure> {
  let store = open_store(cmd, Some(id.into()))?;
  let events = load(&store, cmd, id)?;
  if events.len() <= QUESTIONS.len() {
    return Err(failure(
      cmd,
      id,
      4,
      "GateScoreBelowThreshold",
      "Missing answers. Use interview resume to see the next question.",
    ));
  }
  if draft_gates(&events).iter().any(|gate| {
    !gate.passed
      && matches!(
        gate.gate_id,
        "interview-coverage" | "hole-punching" | "ears"
      )
  }) {
    return Err(failure(
      cmd,
      id,
      4,
      "GateScoreBelowThreshold",
      "Draft checks failed. Inspect interview status for evidence.",
    ));
  }
  Ok(events)
}

#[derive(serde::Serialize)]
struct DraftGate<'a> {
  gate_id: &'static str,
  passed: bool,
  evidence_event_ids: Vec<&'a str>,
}

fn draft_gates(events: &[EventEnvelope]) -> Vec<DraftGate<'_>> {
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
      gate_id: "ears",
      passed: ears,
      evidence_event_ids: evidence(14, 3),
    },
  ];
  let scores = Assessment::from_events(events);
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
  gates
}

pub fn gates(id: &str, draft: bool) -> Output {
  const CMD: &str = "gates run";
  let events = complete_answers(CMD, id)?;
  let mut out = summary(CMD, id, &events)?;
  if !draft {
    let mut pending = failure(
      CMD,
      id,
      4,
      "GateScoreBelowThreshold",
      "Interview coverage is complete. Full scoring and independent review are still pending.",
    );
    pending.last_seq = out.last_seq;
    pending.state = out.state;
    pending.remediation = Some("Use gates run SESSION_ID --draft to inspect the draft checks.");
    return Err(pending);
  }
  out.data = json!({"assessment":Assessment::from_events(&events),"gates":draft_gates(&events),"release_ready":false});
  let scores = Assessment::from_events(&events);
  let label = |present, passed| match (present, passed) {
    (false, _) => "unassessed",
    (true, false) => "below threshold",
    (true, true) => "meets threshold",
  };
  out.human=format!("Draft coverage, scenario gaps and requirement patterns passed.\nText heuristics (review pending)\nRisks: {}\nValue and feasibility: {}",
   label(scores.risks.is_some(),scores.risks_pass()),label(scores.vorp.is_some(),scores.vorp_pass()));
  out
    .warnings
    .push("Further scoring and independent review pending.".into());
  Ok(out)
}

pub fn compile(id: &str) -> Output {
  const CMD: &str = "spec compile";
  let events = complete_answers(CMD, id)?;
  let mut out = summary(CMD, id, &events)?;
  let last = events
    .last()
    .ok_or_else(|| failure(CMD, id, 7, "SessionNotFound", "Missing answers"))?;
  let bytes =
    serde_json::to_vec(&events).map_err(|e| super::serialization_failure(e.to_string()))?;
  let hash = canonical_sha256(&bytes);
  let profile = events.first().and_then(|e| e.payload.get("profile"));
  let gates = draft_gates(&events);
  let mut sections: Vec<_> = QUESTIONS
    .iter()
    .take(14)
    .zip(events.iter().skip(1))
    .enumerate()
    .map(|(index, ((title, _), event))| {
      json!({
        "index":index,"title":title,"content":event.payload.get("answer"),
        "evidence_event_ids":[event.event_id]
      })
    })
    .collect();
  let answers = events.iter().skip(15);
  let requirements: Vec<_> = ["ubiquitous", "event-driven", "unwanted"]
    .into_iter()
    .zip(answers.clone())
    .map(|(kind, event)| {
      json!({
        "id":format!("req-{kind}"),"kind":kind,"text":event.payload.get("answer"),
        "evidence_event_ids":[event.event_id]
      })
    })
    .collect();
  let ids: Vec<_> = answers.clone().map(|e| &e.event_id).collect();
  let content = answers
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
      "event_log_hash":hash,"reviewer_panel_results":[],"gate_results":gates}
  }));
  let kirk = json!({
    "schema_version":"1.0.0","schema_hash":canonical_sha256(include_bytes!("../../schemas/kirk.cue")),
    "session_id":id,"profile":profile,"sections":sections
  });
  let spec = json!({
    "schema_version":"1.0.0","session_id":id,"profile":profile,
    "requirements":requirements,"gate_results":gates,
    "metadata":{"generated_at":last.created_at,"source_event_prefix_hash":hash}
  });
  out.data = json!({"draft":true,"kirk":kirk,"spec":spec});
  out
    .warnings
    .push("Private draft includes answers. Release gates and reviewer approval pending.".into());
  out.human = format!(
    "Private draft for {id} (review pending)\n{}",
    QUESTIONS
      .iter()
      .zip(events.iter().skip(1))
      .map(|((title, _), e)| format!(
        "\n{title}\n{}",
        e.payload
          .get("answer")
          .and_then(Value::as_str)
          .map_or("", |s| s)
      ))
      .collect::<Vec<_>>()
      .join("\n")
  );
  Ok(out)
}
