//! Advisory text heuristics. Scores do not establish that a claim is true.
use super::EventEnvelope;
use clarity_web::domain::assessment::{round_score, FailureCategory, VorpScore};
use clarity_web::server::{
  calculate_specificity, validate_o_dimension, validate_p_dimension, validate_r_dimension,
  validate_v_dimension,
};
use serde::Serialize;

#[derive(Serialize)]
pub struct Risk {
  category: FailureCategory,
  specificity: f64,
}

#[derive(Serialize)]
pub struct Assessment {
  pub risks: Option<[Risk; 3]>,
  pub vorp: Option<VorpScore>,
  method: &'static str,
}

fn words(text: &str) -> impl Iterator<Item = String> + '_ {
  text
    .split(|c: char| !c.is_alphanumeric())
    .filter(|word| !word.is_empty())
    .map(str::to_lowercase)
}

// Word-count and keyword boosts cannot turn repeated filler into evidence.
fn score(text: &str, heuristic: fn(&str) -> f64) -> f64 {
  let distinct = words(text).collect::<std::collections::BTreeSet<_>>();
  if distinct.len() < 4 {
    0.0
  } else {
    heuristic(text)
  }
}

fn risk(part: &str) -> Option<(Risk, String)> {
  let (label, point) = part.split_once(':')?;
  let category = match label.trim().to_ascii_lowercase().as_str() {
    "problem" => FailureCategory::ProblemDoesntExist,
    "adoption" => FailureCategory::NoAdoption,
    "business" => FailureCategory::BusinessModelFailure,
    "technical" => FailureCategory::TechnicalInfeasibility,
    "timing" => FailureCategory::WrongTiming,
    "competition" => FailureCategory::CompetitiveThreat,
    "resources" => FailureCategory::ResourceConstraints,
    _ => return None,
  };
  if point.trim().is_empty() {
    return None;
  }
  let normalized = words(point).collect::<Vec<_>>().join(" ");
  Some((
    Risk {
      category,
      specificity: score(point, calculate_specificity),
    },
    normalized,
  ))
}

fn risks(text: &str) -> Option<[Risk; 3]> {
  let mut parts = text.split('|');
  let (first, a) = risk(parts.next()?)?;
  let (second, b) = risk(parts.next()?)?;
  let (third, c) = risk(parts.next()?)?;
  (parts.next().is_none() && a != b && b != c && a != c).then_some([first, second, third])
}

fn vorp(text: &str) -> Option<VorpScore> {
  if text.trim_start().starts_with("freeform:") {
    return None;
  }
  let mut parts = text.split('|').map(str::trim);
  let (v, o, r, p) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
  if parts.next().is_some() || [v, o, r, p].contains(&"") {
    return None;
  }
  Some(
    VorpScore::new(
      score(v, validate_v_dimension),
      score(o, validate_o_dimension),
      score(r, validate_r_dimension),
      score(p, validate_p_dimension),
    )
    .with_justification(text.trim().to_string()),
  )
}

pub fn validate(index: usize, text: &str) -> Result<(), &'static str> {
  // A single shell pipeline or a boolean OR can occur in freeform prose.
  let pipes = text.matches('|').count();
  if text.trim_start().starts_with("freeform:")
    || pipes == 0
    || (pipes == 2 && text.contains("||"))
    || (pipes == 1 && (index != 2 || text.split('|').next().and_then(risk).is_none()))
  {
    return Ok(());
  }
  match index {
    2 if risks(text).is_none() => {
      Err("Provide three distinct categorized risks separated by |. Example prefix: technical: ")
    }
    6 if vorp(text).is_none() => {
      Err("Separate four nonempty descriptions with | in Value, Obvious, Real, Possible order.")
    }
    _ => Ok(()),
  }
}

impl Assessment {
  pub fn from_events(events: &[EventEnvelope]) -> Self {
    let answer = |n: usize| {
      events
        .get(n)
        .filter(|e| e.event_type == "UserAnswerRecorded")
        .and_then(|e| e.payload.get("answer"))
        .and_then(serde_json::Value::as_str)
    };
    // Event index 5 holds the Straw Man Validation answer; the workarounds users
    // already rely on are the de facto replacement this solution competes with.
    let replacement = answer(5)
      .map(|workaround| format!("Current workarounds users rely on instead: {workaround}"));
    Self {
      risks: answer(3).and_then(risks),
      vorp: answer(7).and_then(vorp).map(|score| match replacement {
        Some(comparison) => score.with_replacement(comparison),
        None => score,
      }),
      method: "Text heuristics only. Null indicates missing or unstructured evidence.",
    }
  }
  pub fn risks_pass(&self) -> bool {
    self.risks.as_ref().is_some_and(|points| {
      points.iter().all(|r| round_score(r.specificity) >= 0.30)
        && round_score(points.iter().map(|r| r.specificity).sum::<f64>() / 3.0) >= 0.60
    })
  }
  pub fn vorp_pass(&self) -> bool {
    self.vorp.as_ref().is_some_and(VorpScore::passes)
  }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
  use super::*;

  #[test]
  fn borderline_risk_scores_do_not_spuriously_fail_the_gate() {
    // One ULP below the intended 0.30 floor: binary arithmetic (0.1 + 0.2)
    // lands on 0.29999999999999993 instead of 0.30. Unrounded it fails the
    // `>= 0.30` gate; after round_score it is exactly 0.30 and passes.
    let ulp_below_floor = 0.299_999_999_999_999_93_f64;
    assert!(ulp_below_floor < 0.30, "raw ULP value sits below the gate");
    // Rounding maps the ULP-below value onto the 0.30 floor exactly.
    assert!((round_score(ulp_below_floor) - 0.30).abs() < 1e-9);

    let passes = |scores: [f64; 3]| {
      let mut result = Assessment::from_events(&[]);
      result.risks = Some(scores.map(|specificity| Risk {
        category: FailureCategory::NoAdoption,
        specificity,
      }));
      result.risks_pass()
    };
    assert!(passes([ulp_below_floor, 1.0, 1.0]));
    // A genuinely-below value still fails after rounding.
    assert!(!passes([0.29, 1.0, 1.0]));
  }

  #[test]
  fn risk_thresholds_require_both_minimum_and_mean() {
    let passes = |scores: [f64; 3]| {
      let mut result = Assessment::from_events(&[]);
      result.risks = Some(scores.map(|specificity| Risk {
        category: FailureCategory::NoAdoption,
        specificity,
      }));
      result.risks_pass()
    };
    assert!(passes([0.30, 0.75, 0.75]));
    assert!(!passes([0.29, 1.0, 1.0]));
    assert!(!passes([0.30, 0.75, 0.74]));
  }

  #[test]
  fn vorp_thresholds_require_both_minimum_and_mean() {
    let passes = |scores: [f64; 4]| {
      let mut result = Assessment::from_events(&[]);
      let [v, o, r, p] = scores;
      result.vorp = Some(VorpScore::new(v, o, r, p));
      result.vorp_pass()
    };
    assert!(passes([0.7, 0.8, 0.75, 0.75]));
    assert!(!passes([0.69, 1.0, 1.0, 1.0]));
    assert!(!passes([0.7, 0.7, 0.7, 0.7]));
  }

  #[test]
  fn risk_points_must_be_distinct_even_across_categories() {
    let point = "Two operators lose their work because only one session can be saved at a time";
    let duplicate = format!(
      "technical: {point} | adoption: {}. | timing: {point}",
      point.to_uppercase()
    );
    assert!(validate(2, &duplicate).is_err());
    assert!(risks(&duplicate).is_none());
  }

  #[test]
  fn repetition_alone_cannot_pass() {
    let filler = "save 42 ".repeat(12);
    let explanation = format!("{filler} | clear {filler} | research {filler} | team {filler}");
    let mut result = Assessment::from_events(&[]);
    result.vorp = vorp(&explanation);
    result.risks = risks(&format!(
      "technical: {filler} | timing: slow {filler} | adoption: costly {filler}"
    ));
    assert!(!result.vorp_pass());
    assert!(!result.risks_pass());
  }

  #[test]
  fn status_vorp_carries_justification_and_replacement_evidence() {
    let answer_event = |seq: u64, text: &str| EventEnvelope {
      session_id: "session".to_string(),
      seq,
      event_id: format!("event-{seq}"),
      event_type: "UserAnswerRecorded".to_string(),
      payload: serde_json::json!({"answer": text}),
      created_at: String::new(),
      idempotency_key: String::new(),
      schema_version: "1.0.0".to_string(),
      actor: "test".to_string(),
      prev_event_hash: None,
      event_hash: None,
    };
    let mut events = vec![EventEnvelope {
      session_id: "session".to_string(),
      seq: 0,
      event_id: "event-start".to_string(),
      event_type: "InterviewStarted".to_string(),
      payload: serde_json::json!({"profile": "test"}),
      created_at: String::new(),
      idempotency_key: String::new(),
      schema_version: "1.0.0".to_string(),
      actor: "test".to_string(),
      prev_event_hash: None,
      event_hash: None,
    }];
    for seq in 1..=7u64 {
      events.push(answer_event(seq, &format!("answer for question {seq}")));
    }
    // Question index 4 (Straw Man) is event index 5; question index 6 (VORP) is event index 7.
    events[5].payload["answer"] = serde_json::json!("Operators export JSON by hand today");
    events[7].payload["answer"] = serde_json::json!(
      "Saves 2 hours daily | visible immediately | reproduced with 2 terminals | buildable with existing checks"
    );

    let assessment = Assessment::from_events(&events);
    let vorp = assessment
      .vorp
      .expect("structured VORP answer must produce a score");
    assert_eq!(
      vorp.justification,
      "Saves 2 hours daily | visible immediately | reproduced with 2 terminals | buildable with existing checks"
    );
    assert_eq!(
      vorp.replacement_comparison,
      "Current workarounds users rely on instead: Operators export JSON by hand today"
    );
  }

  #[test]
  fn freeform_pipes_do_not_require_scoring_syntax() {
    for index in [2, 6] {
      assert!(validate(index, "Example: clarity | jq").is_ok());
      let pipeline = "freeform: clarity | jq | sort | uniq";
      assert!(validate(index, pipeline).is_ok());
      assert!(vorp(pipeline).is_none());
      assert!(validate(index, "We use clarity | jq to filter results").is_ok());
      assert!(validate(index, "The condition a || b can surprise operators").is_ok());
    }
    assert!(validate(6, "a | b | c").is_err());
    assert!(validate(6, "a|b|c|d").is_ok());
    assert!(validate(2, "technical: stale reads | adoption: missing UX").is_err());
  }
}
