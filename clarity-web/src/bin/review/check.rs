//! Pure evidence checks, run only after typed JSON and CUE validation.
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub type Evidence = BTreeMap<&'static str, Vec<String>>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Envelope {
  pub bundle_hash: String,
  pub report: Report,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
  pub reviewer: String,
  verdict: Verdict,
  blocking_findings: Vec<Blocker>,
  warnings: Vec<Advisory>,
  pass_claims: Vec<PassClaim>,
  required_questions: Vec<String>,
  required_gate_rechecks: Vec<String>,
  pub confidence: Box<serde_json::value::RawValue>,
  pub reviewed_event_prefix_hash: String,
}

#[derive(Deserialize, Serialize)]
enum Verdict {
  Pass,
  Fail,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Blocker {
  finding_id: String,
  claim: String,
  gate_ids: Vec<String>,
  evidence_event_ids: Vec<String>,
  #[serde(default)]
  required_questions: Vec<String>,
  #[serde(default)]
  unrecoverable: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Advisory {
  warning_id: String,
  claim: String,
  evidence_event_ids: Vec<String>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PassClaim {
  gate_id: String,
  claim: String,
  evidence_event_ids: Vec<String>,
}

fn relevant(claim: &str, ids: &[String], allowed: &BTreeSet<&String>) -> bool {
  !claim.trim().is_empty()
    && !ids.is_empty()
    && ids.len() <= allowed.len()
    && ids.iter().all(|id| allowed.contains(id))
    && ids.iter().collect::<BTreeSet<_>>().len() == ids.len()
}

impl Blocker {
  fn valid(&self, evidence: &Evidence) -> bool {
    let gates: BTreeSet<_> = self.gate_ids.iter().map(String::as_str).collect();
    let cited: BTreeSet<_> = self.evidence_event_ids.iter().collect();
    let allowed: BTreeSet<_> = gates
      .iter()
      .filter_map(|gate| evidence.get(gate))
      .flatten()
      .collect();
    // Every ID must fit a named category, and every category must be represented.
    relevant(&self.claim, &self.evidence_event_ids, &allowed)
      && gates.iter().all(|name| {
        evidence
          .get(name)
          .is_some_and(|group| group.iter().any(|id| cited.contains(id)))
      })
  }
}

impl Report {
  fn valid_citations(&self, evidence: &Evidence) -> bool {
    let eligible = evidence.values().flatten().collect();
    self
      .warnings
      .iter()
      .all(|w| relevant(&w.claim, &w.evidence_event_ids, &eligible))
      && self.blocking_findings.iter().all(|f| f.valid(evidence))
      && self.pass_claims.iter().all(|c| {
        evidence
          .get(c.gate_id.as_str())
          .is_some_and(|ids| relevant(&c.claim, &c.evidence_event_ids, &ids.iter().collect()))
      })
  }

  fn failure(&self) -> &'static str {
    if self.blocking_findings.is_empty() {
      return "invalid_failure";
    }
    if self.blocking_findings.iter().any(|f| f.unrecoverable) {
      return "unrecoverable";
    }
    let mut questions = self.required_questions.iter().chain(
      self
        .blocking_findings
        .iter()
        .flat_map(|f| &f.required_questions),
    );
    if questions.any(|q| !q.trim().is_empty()) {
      "repair_requested"
    } else {
      "invalid_failure"
    }
  }

  pub fn check(&self, evidence: &Evidence, low_confidence: bool) -> &'static str {
    if !self.valid_citations(evidence) {
      return "invalid_evidence";
    }
    if matches!(self.verdict, Verdict::Fail) {
      return self.failure();
    }
    if !self.blocking_findings.is_empty()
      || !self.required_questions.is_empty()
      || !self.required_gate_rechecks.is_empty()
    {
      return "repair_requested";
    }
    if low_confidence {
      return "low_confidence";
    }
    if !evidence
      .keys()
      .all(|name| self.pass_claims.iter().any(|claim| claim.gate_id == *name))
    {
      return "missing_categories";
    }
    "evidence_checked"
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn report() -> serde_json::Result<Report> {
    Ok(Report {
      reviewer: "wardley".into(),
      verdict: Verdict::Pass,
      confidence: serde_json::value::to_raw_value(&0.75)?,
      reviewed_event_prefix_hash: String::new(),
      warnings: vec![],
      blocking_findings: vec![],
      required_questions: vec![],
      required_gate_rechecks: vec![],
      pass_claims: ["a", "b"]
        .map(|gate| PassClaim {
          gate_id: gate.into(),
          claim: "Evidence".into(),
          evidence_event_ids: vec![gate.into()],
        })
        .to_vec(),
    })
  }

  fn evidence() -> Evidence {
    Evidence::from([("a", vec!["a".into()]), ("b", vec!["b".into()])])
  }

  #[test]
  fn structural_checks_require_valid_category_coverage() -> serde_json::Result<()> {
    let mut r = report()?;
    assert_eq!(r.check(&evidence(), false), "evidence_checked");
    assert_eq!(r.check(&evidence(), true), "low_confidence");
    r.pass_claims.truncate(1);
    assert_eq!(r.check(&evidence(), false), "missing_categories");
    if let Some(first) = r.pass_claims.first_mut() {
      first.evidence_event_ids.push("a".into());
    }
    assert_eq!(r.check(&evidence(), false), "invalid_evidence");
    Ok(())
  }

  #[test]
  fn multiple_gates_and_low_confidence_preserve_evidenced_blockers() -> serde_json::Result<()> {
    let mut r = report()?;
    r.verdict = Verdict::Fail;
    r.pass_claims.clear();
    r.blocking_findings.push(Blocker {
      claim: "Gap".into(),
      gate_ids: vec!["a".into(), "b".into()],
      evidence_event_ids: vec!["a".into(), "b".into()],
      required_questions: vec![],
      unrecoverable: true,
      finding_id: "gap".into(),
    });
    assert_eq!(r.check(&evidence(), true), "unrecoverable");
    if let Some(f) = r.blocking_findings.first_mut() {
      f.evidence_event_ids.truncate(1);
    }
    assert_eq!(r.check(&evidence(), false), "invalid_evidence");
    Ok(())
  }

  #[test]
  fn missing_required_lists_fail_deserialization() {
    assert!(serde_json::from_str::<Report>(r#"{"reviewer":"sre","verdict":"Fail","confidence":0.8,"reviewed_event_prefix_hash":"x","required_gate_rechecks":[],"required_questions":[],"pass_claims":[],"blocking_findings":[]}"#).is_err());
  }
}
