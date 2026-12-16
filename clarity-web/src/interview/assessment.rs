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
      specificity: round_score(score(point, calculate_specificity)),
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
  Some(VorpScore::new(
    score(v, validate_v_dimension),
    score(o, validate_o_dimension),
    score(r, validate_r_dimension),
    score(p, validate_p_dimension),
  ))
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
    Self {
      risks: answer(3).and_then(risks),
      vorp: answer(7).and_then(vorp),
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
#[allow(clippy::float_cmp)]
mod tests {
  use super::*;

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
  fn borderline_risk_scores_do_not_spuriously_fail_the_gate() {
    // One ULP below 0.3: mathematically the threshold itself, but a raw
    // `>= 0.3` comparison rejects it.
    let below = f64::from_bits(0.3f64.to_bits() - 1);
    assert!(below < 0.3);
    // The classic 0.1 + 0.2 artifact, one ULP above 0.3.
    let above = 0.300_000_000_000_000_04;
    assert!(above > 0.3);

    let passes = |specificity: f64| {
      let mut result = Assessment::from_events(&[]);
      result.risks = Some([
        Risk {
          category: FailureCategory::NoAdoption,
          specificity,
        },
        Risk {
          category: FailureCategory::NoAdoption,
          specificity: 0.75,
        },
        Risk {
          category: FailureCategory::NoAdoption,
          specificity: 0.75,
        },
      ]);
      result.risks_pass()
    };
    // At the threshold or within floating-point artifact distance: pass.
    assert!(passes(0.3));
    assert!(passes(below));
    assert!(passes(above));
    // Genuinely below the threshold: still fail.
    assert!(!passes(0.29));
    assert!(!passes(0.299_999));
  }

  #[test]
  fn risk_parser_rounds_specificity_before_emission() {
    // Eleven words including a digit: the raw heuristic leaves the
    // 0.7000000000000001 artifact instead of 0.7.
    let text = "one two three four five six seven eight nine ten 42";
    let raw = calculate_specificity(text);
    assert!(raw > 0.7);
    assert_ne!(raw, 0.7);

    let parsed = risk(&format!("technical: {text}")).map_or(f64::NAN, |(r, _)| r.specificity);
    assert_eq!(parsed, 0.7);
    // The emitted JSON carries the clean value, not the artifact.
    assert_eq!(serde_json::to_string(&parsed).ok().as_deref(), Some("0.7"));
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
