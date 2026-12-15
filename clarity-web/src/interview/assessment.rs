//! Advisory text heuristics. Scores do not establish that a claim is true.
use super::EventEnvelope;
use clarity_web::domain::assessment::{FailureCategory, VorpScore};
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

fn risk(part: &str) -> Option<Risk> {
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
  Some(Risk {
    category,
    specificity: calculate_specificity(point),
  })
}

fn risks(text: &str) -> Option<[Risk; 3]> {
  let mut parts = text.split('|');
  let points = [
    risk(parts.next()?)?,
    risk(parts.next()?)?,
    risk(parts.next()?)?,
  ];
  parts.next().is_none().then_some(points)
}

fn vorp(text: &str) -> Option<VorpScore> {
  let mut parts = text.split('|').map(str::trim);
  let (v, o, r, p) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
  if parts.next().is_some() || [v, o, r, p].contains(&"") {
    return None;
  }
  Some(VorpScore::new(
    validate_v_dimension(v),
    validate_o_dimension(o),
    validate_r_dimension(r),
    validate_p_dimension(p),
  ))
}

pub fn validate(index: usize, text: &str) -> Result<(), &'static str> {
  if !text.contains('|') {
    return Ok(());
  }
  match index {
    2 if risks(text).is_none() => {
      Err("Provide three categorized risks separated by |. Example prefix: technical: ")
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
        .filter(|e| e.event_type == "AnswerRecorded")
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
      points.iter().all(|r| r.specificity >= 0.30)
        && points.iter().map(|r| r.specificity).sum::<f64>() / 3.0 >= 0.60
    })
  }
  pub fn vorp_pass(&self) -> bool {
    self
      .vorp
      .as_ref()
      .is_some_and(|v| v.score >= 0.75 && v.weakest_dimension().1 >= 0.70)
  }
}

#[cfg(test)]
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
}
