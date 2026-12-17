//! Replay the requested repair question and project the latest answer for each
//! interview slot without modifying the committed transcript.
use super::{question_slug, EventEnvelope, PmeEvidence, Value, QUESTIONS};
use std::borrow::Cow;

const REQUESTED: &str = "RepairQuestionsRequested";
pub(super) const QUESTION_KIND: &str = "reviewer-repair";

pub(super) fn is_answer(event: &EventEnvelope) -> bool {
  event.event_type == "UserAnswerRecorded" && field(event, "question_kind") == Some(QUESTION_KIND)
}

fn field<'a>(event: &'a EventEnvelope, name: &str) -> Option<&'a str> {
  event.payload.get(name)?.as_str()
}

#[derive(Clone, Copy)]
enum RepairTarget {
  Antithesis,
  Workarounds,
  Value,
  Tradeoffs,
}

impl RepairTarget {
  const fn index(self) -> usize {
    match self {
      Self::Antithesis => 2,
      Self::Workarounds => 4,
      Self::Value => 6,
      Self::Tradeoffs => 5,
    }
  }

  fn for_gates(request: &EventEnvelope, invalid_pme: &[&str]) -> Option<Self> {
    let gates = request.payload.get("failed_gates")?.as_array()?;
    let failed = |gate| gates.iter().any(|v| v.as_str() == Some(gate));
    let pme_missing = |section| failed("pme") && invalid_pme.contains(&section);
    if failed("vorp") || pme_missing("vorp") {
      Some(Self::Value)
    } else if failed("antithesis") || pme_missing("antithesis") {
      Some(Self::Antithesis)
    } else if failed("straw-man") || pme_missing("straw_man") || pme_missing("limitations") {
      Some(Self::Workarounds)
    } else if failed("pme") {
      Some(if invalid_pme.contains(&"nfr") {
        Self::Tradeoffs
      } else {
        Self::Workarounds
      })
    } else {
      None
    }
  }

  fn prompt(self) -> Option<String> {
    if matches!(self, Self::Tradeoffs) {
      return Some("Repair Solution Description: What is the smallest change that addresses the reliability, security, latency, or scaling tradeoff? Describe how you will test it.".into());
    }
    if matches!(self, Self::Workarounds) {
      return Some("Repair Straw Man Validation: Compare the current workaround with your proposal. What would make adoption hard for three kinds of users? Describe specific limitations and their consequences.".into());
    }
    let (section, question, _) = QUESTIONS.get(self.index())?;
    Some(format!("Repair {section}: {question}"))
  }
}

/// Record the exact prompt and slot that resume and answer will replay. The
/// other failing gates are still recorded; the next review selects a fresh
/// target from the updated evidence rather than spending slots on stale prompts.
pub(super) fn bind_prompt(request: &mut EventEnvelope, evidence: &PmeEvidence) {
  if request.event_type != REQUESTED {
    return;
  }
  if let Some(target) = RepairTarget::for_gates(request, &evidence.invalid_sections()) {
    if let (Some(prompt), Some(payload)) = (target.prompt(), request.payload.as_object_mut()) {
      payload.insert(
        "repair_question_id".into(),
        question_slug(target.index()).into(),
      );
      payload.insert("repair_questions".into(), Value::Array(vec![prompt.into()]));
    }
  }
}

pub(super) struct RepairPrompt<'a> {
  pub(super) request: &'a EventEnvelope,
  pub(super) index: usize,
  pub(super) text: Cow<'a, str>,
}

impl<'a> RepairPrompt<'a> {
  pub(super) fn read(request: &'a EventEnvelope) -> Option<Self> {
    if request.event_type != REQUESTED {
      return None;
    }
    if let Some(id) = field(request, "repair_question_id") {
      let index = (0..QUESTIONS.len()).find(|index| question_slug(*index) == id)?;
      let text = request
        .payload
        .get("repair_questions")?
        .as_array()?
        .first()?
        .as_str()?;
      return Some(Self {
        request,
        index,
        text: Cow::Borrowed(text),
      });
    }
    // Historical local requests named the failed gate but had no slot binding.
    // Reuse the same deterministic target mapping so they remain answerable.
    let target = RepairTarget::for_gates(request, &[])?;
    Some(Self {
      request,
      index: target.index(),
      text: Cow::Owned(target.prompt()?),
    })
  }

  pub(super) fn matches_answer(&self, event: &EventEnvelope) -> bool {
    let Some((label, _, phase)) = QUESTIONS.get(self.index) else {
      return false;
    };
    field(event, "source_event_id") == Some(self.request.event_id.as_str())
      && field(event, "question_id").is_some_and(|id| id == question_slug(self.index))
      && field(event, "section") == Some(*label)
      && field(event, "phase") == Some(phase.as_str())
  }
}

pub(super) fn pending(events: &[EventEnvelope]) -> Option<RepairPrompt<'_>> {
  let last = events
    .iter()
    .rev()
    .find(|event| event.event_type == REQUESTED || is_answer(event))?;
  RepairPrompt::read(last)
}

/// Keep one evidence event per normal question in bank order. The original
/// events, including the superseded answers, remain in the canonical journal.
pub(super) fn effective_interview(events: &[EventEnvelope]) -> Vec<EventEnvelope> {
  let mut slots = [None; QUESTIONS.len()];
  let mut open_slot: usize = 0;
  for event in events
    .iter()
    .filter(|event| event.event_type == "UserAnswerRecorded")
  {
    let index = if is_answer(event) {
      field(event, "question_id")
        .and_then(|id| (0..QUESTIONS.len()).find(|i| question_slug(*i) == id))
    } else {
      let index = open_slot;
      open_slot = open_slot.saturating_add(1);
      Some(index)
    };
    if let Some(slot) = index.and_then(|i| slots.get_mut(i)) {
      *slot = Some(event);
    }
  }
  events
    .iter()
    .filter(|event| event.event_type == "InterviewStarted")
    .take(1)
    .chain(slots.into_iter().flatten())
    .chain(
      events
        .iter()
        .filter(|event| event.event_type == "InterviewAborted"),
    )
    .cloned()
    .collect()
}
