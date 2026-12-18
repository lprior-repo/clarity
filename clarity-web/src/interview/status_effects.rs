use super::{bead, json, CliOutput, EventEnvelope, Value};
use std::collections::BTreeMap;

pub(super) fn add_to_status(out: &mut CliOutput, id: &str, events: &[EventEnvelope]) {
  if !bead::pending_creates(events).is_empty() {
    out.warnings.push(format!(
      "Beads creation is unconfirmed. Retry 'clarity beads emit {id} --privacy-consent' in the same Beads database."
    ));
  }
  let raw_exports = pending_raw_exports(events);
  if !raw_exports.is_empty() {
    out.warnings.push("Raw export is unconfirmed. Inspect existing clarity-export-*.jsonl files in the session database directory before creating another private copy.".into());
  }
  let ai_effects = pending_ai_effects(events);
  if !ai_effects.is_empty() {
    out.warnings.push(
      "AI provider outcomes are unconfirmed. Use --json with interview status to see the pending request IDs.".into(),
    );
  }
  out.data["pending_raw_exports"] = Value::Array(raw_exports);
  out.data["pending_ai_effects"] = Value::Array(ai_effects);
}

fn pending_ai_effects(events: &[EventEnvelope]) -> Vec<Value> {
  let mut pending = BTreeMap::<_, (&EventEnvelope, Option<&str>)>::new();
  for event in events {
    let is_request = event.event_type == "AiCallRequested";
    let request_id = if is_request {
      event.event_id.as_str()
    } else if event.payload["kind"] == "ai-terminal" {
      let Some(id) = event.payload["request_event_id"].as_str() else {
        continue;
      };
      id
    } else {
      continue;
    };
    let effect_id = event.payload["effect_id"].as_str();
    let key = (effect_id, effect_id.is_none().then_some(request_id));
    if is_request {
      pending.insert(key, (event, None));
    } else if let Some((request, ambiguity_id)) = pending.get_mut(&key) {
      if request.event_id != request_id
        || request.payload["attempt_no"] != event.payload["attempt_no"]
      {
        continue;
      }
      if event.event_type == "AiEffectAmbiguous" {
        *ambiguity_id = Some(&event.event_id);
      } else {
        pending.remove(&key);
      }
    }
  }
  pending
    .into_values()
    .map(|(request, ambiguity_id)| {
      json!({
        "request_event_id": request.event_id,
        "effect_id": request.payload["effect_id"],
        "operation": request.payload["operation"],
        "attempt_no": request.payload["attempt_no"],
        "ambiguity_event_id": ambiguity_id,
      })
    })
    .collect()
}

pub(crate) fn pending_raw_exports(events: &[EventEnvelope]) -> Vec<Value> {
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
