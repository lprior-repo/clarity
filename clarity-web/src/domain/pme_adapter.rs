//! §12 PME Integration Contract adapter.
//!
//! This module is the stable domain-facing entry point for the Product
//! Management Engine ([`crate::pme`]). It consumes the canonical domain
//! scoring types (never a competing VORP model), the interview risk/antithesis
//! heuristic contract, PME human-limitation modeling, the CDI logger, and the
//! NFR tradeoff wizard, and bundles the result into a single
//! [`PmeEvidence`] value that the reducer emits as PME evidence events:
//!
//! - `PmeVorpScored` — [`PmeEvidence::vorp_score`] (canonical
//!   [`crate::domain::assessment::VorpScore`]) plus brutal-truth weights.
//! - `PmeFailureCategoriesMapped` — [`PmeEvidence::antithesis`]: exactly three
//!   user-visible points, each mapped to one or more
//!   [`crate::domain::assessment::FailureCategory`].
//! - `PmeHumanLimitationsModeled` — [`PmeEvidence::limitations`] and
//!   [`PmeEvidence::limitation_severities`].
//! - `PmeCdiEvidenceRecorded` — [`PmeEvidence::cdi`] (discovery signal types
//!   and strengths logged through the PME `CdiLogger`).
//! - `PmeNfrTradeoffsRecorded` — [`PmeEvidence::nfr`] (selected/rejected
//!   tradeoffs and rationale from the PME `NfrWizard`).
//!
//! Per §12, straw-man validation composes with human-limitation modeling:
//! [`PmeEvidence::straw_man`] is produced by
//! [`crate::domain::straw_man::validate_limitations`] over the modeled
//! limitations, so an unrealistic persona (no modeled friction) fails closed.
//!
//! # Input contract (`ctx.extra`)
//!
//! [`run`] reads PME inputs from [`ExtractionContext::extra`]. Every key is
//! optional; missing inputs produce invalid (fail-closed) evidence rather
//! than errors:
//!
//! - `answers`: JSON array of interview answer strings in question order.
//!   Index 2 is the Antithesis Points answer (`category: reason | ...`, three
//!   distinct categories), index 4 is the Straw Man Validation answer
//!   (current workarounds — used as the replacement comparison), and index 6
//!   is the VORP Justification answer (`value | obvious | real | possible`).
//!   The parsing mirrors the advisory heuristics in `interview/assessment.rs`
//!   (bin crate, not reachable from the library) against the same public
//!   scoring functions.
//! - `answer_ids`: optional JSON array aligned with `answers` (evidence IDs).
//! - `personas`: optional JSON array; the first persona carrying a
//!   `limitations` array contributes them. Each limitation is
//!   `{"type": "lazy|distracted|risk_averse|impatient|forgetful",
//!   "severity": 0.0..=1.0}`. Exactly three distinct limitations are required;
//!   missing ones fall back to severity 0.0 and fail straw-man validation.
//! - `cdi_entries`: optional JSON array of discovery interviews:
//!   `{"id", "participant", "date"? (RFC3339), "outcome"?, "signal_strength"?,
//!   "source_answer_id"?, "signals": [{"content", "type", "strength",
//!   "quote"?}]}` where `type` is one of the nine
//!   [`crate::pme::discover::cdi_logger::SignalType`] names (`snake_case`),
//!   `strength` is `high|low|mixed`, and `outcome` is
//!   `completed|partial|not_qualified|declined|no_response|rescheduled`.
//! - `nfr`: `{"persona": "startup|enterprise|consumer_app|internal_tool",
//!   "trade_offs": [{"category": "latency_consistency|availability|
//!   scalability|maintainability|security", "position": 0..=100,
//!   "priority": "low|medium|high|critical", "rationale"?}]}`.
//! - `brutal_truth_weights`: optional JSON object mapping brutal-truth names
//!   (`scale_is_hard`, `user_value_back_loaded`, `differentiation_back_loaded`,
//!   `sustaining_value_is_hard`) to weights in `0.0..=1.0`.
//!
//! # Fail-closed behavior (§12)
//!
//! [`PmeEvidence::is_valid`] returns false when any required evidence is
//! missing or structurally invalid, so the `pme` gate fails closed. Missing
//! CDI discovery evidence alone does not invalidate the bundle (§12: CDI
//! evidence supports but does not replace hard gates).
//! [`PmeEvidence::invalid_sections`] names the failing sections so the
//! reducer can raise reviewer-required questions before `SpecComplete`.

use crate::domain::assessment::{FailureCategory, VorpScore};
use crate::domain::straw_man::{validate_limitations, StrawManValidation};
use crate::pme::define::brutal_truths::{BrutalTruth, VorpCalculator};
use crate::pme::discover::cdi_logger::{
  CdiEntry, CdiLogger, CdiLoggerOutput, CdiSignal, InterviewOutcome, SignalStrength, SignalType,
};
use crate::pme::discover::persona_forge::HumanLimitation;
use crate::pme::nfr_wizard::{
  create_default_gates, NfrCategory, NfrProfile, NfrSummary, NfrWizard, PersonaType, Priority,
  TradeOffChoice,
};
use crate::providers::ExtractionContext;
use crate::server::{
  calculate_specificity, validate_o_dimension, validate_p_dimension, validate_r_dimension,
  validate_v_dimension,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;

// ============================================================================
// Evidence types
// ============================================================================

/// One user-visible antithesis pressure-test point.
///
/// §12 keeps antithesis at exactly three user-visible points, and each point
/// must map to one or more PME failure categories.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AntithesisPoint {
  /// Normalized pressure-test point text.
  pub statement: String,
  /// PME failure categories this point maps to (§12: one or more).
  pub failure_categories: Vec<FailureCategory>,
  /// Heuristic specificity score for the point (0.0-1.0).
  pub specificity: f64,
}

impl AntithesisPoint {
  /// A point is valid when it carries a non-empty statement and at least one
  /// mapped failure category.
  #[must_use]
  pub fn is_valid(&self) -> bool {
    !self.statement.trim().is_empty() && !self.failure_categories.is_empty()
  }
}

const fn invalid_point() -> AntithesisPoint {
  AntithesisPoint {
    statement: String::new(),
    failure_categories: Vec::new(),
    specificity: 0.0,
  }
}

/// Discovery evidence recorded through the PME [`CdiLogger`].
///
/// §12: CDI evidence supports but does not replace hard gates, so a missing
/// CDI bundle is not invalid by itself — it is simply not recorded.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CdiEvidence {
  /// Whether at least one valid discovery entry was logged.
  pub recorded: bool,
  /// Full logger output (entries, funnel, signal analysis, recommendations)
  /// when recorded.
  pub output: Option<CdiLoggerOutput>,
  /// Answer IDs backing the CDI evidence (source of discovery signals).
  pub source_answer_ids: Vec<String>,
}

impl CdiEvidence {
  /// CDI evidence that was not recorded.
  #[must_use]
  pub const fn missing() -> Self {
    Self {
      recorded: false,
      output: None,
      source_answer_ids: Vec::new(),
    }
  }

  /// Whether any high-strength discovery signal was recorded.
  #[must_use]
  pub fn has_high_signal(&self) -> bool {
    self
      .output
      .as_ref()
      .is_some_and(|output| output.signal_analysis.avg_score > 0.0)
  }
}

/// Define/Develop tradeoff gate output from the PME [`NfrWizard`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NfrTradeoffs {
  /// Whether the wizard completed with a recorded profile.
  pub recorded: bool,
  /// Persona the tradeoffs were resolved for.
  pub persona: Option<PersonaType>,
  /// Completed wizard profile (tradeoffs plus default quality gates).
  pub profile: Option<NfrProfile>,
  /// Tradeoffs the caller explicitly selected.
  pub selected: Vec<TradeOffChoice>,
  /// NFR categories not explicitly selected (wizard defaults only).
  pub rejected_categories: Vec<NfrCategory>,
}

impl NfrTradeoffs {
  /// NFR tradeoffs that were not recorded.
  #[must_use]
  pub const fn missing() -> Self {
    Self {
      recorded: false,
      persona: None,
      profile: None,
      selected: Vec::new(),
      rejected_categories: Vec::new(),
    }
  }

  /// NFR summary derived from the recorded profile, when present.
  #[must_use]
  pub fn summary(&self) -> Option<NfrSummary> {
    self.profile.as_ref().map(NfrProfile::summary)
  }
}

/// Complete PME evidence bundle for one compile/done pass (§12).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PmeEvidence {
  /// Canonical VORP score (the `domain::assessment` model per §12, computed
  /// through the PME `VorpCalculator`). `None` when the VORP answer is
  /// missing, freeform, or unstructured.
  pub vorp_score: Option<VorpScore>,
  /// Exactly three antithesis points, each mapped to one or more failure
  /// categories (§12 `PmeFailureCategoriesMapped`).
  pub antithesis: [AntithesisPoint; 3],
  /// Modeled human limitations (§12 `PmeHumanLimitationsModeled`).
  pub limitations: [HumanLimitation; 3],
  /// Severity per limitation (0.0-1.0), aligned with `limitations`.
  pub limitation_severities: [f64; 3],
  /// Discovery evidence recorded through the PME `CdiLogger`.
  pub cdi: CdiEvidence,
  /// Define/Develop tradeoff gate output from the PME `NfrWizard`.
  pub nfr: NfrTradeoffs,
  /// Straw-man validation composed from the modeled limitations (§12
  /// HumanLimitation↔StrawManTrap). Fails when the persona models no
  /// realistic friction.
  pub straw_man: StrawManValidation,
  /// Optional brutal-truth weights backing the VORP score
  /// (§12 `PmeVorpScored`).
  pub brutal_truth_weights: Vec<(BrutalTruth, f64)>,
}

impl PmeEvidence {
  /// Fail-closed validity for the `pme` gate (§12: invalid PME outputs fail
  /// closed for the corresponding gate; missing evidence triggers
  /// reviewer-required questions before `SpecComplete`).
  ///
  /// Valid when the VORP score is present, all three antithesis points carry
  /// at least one failure category, three distinct limitations are modeled
  /// with finite severities, straw-man validation passes, and NFR tradeoffs
  /// were recorded. Missing CDI discovery evidence alone does not invalidate
  /// the bundle (§12: CDI supports but does not replace hard gates).
  #[must_use]
  pub fn is_valid(&self) -> bool {
    self.vorp_score.is_some()
      && self.antithesis.iter().all(AntithesisPoint::is_valid)
      && self.limitations_valid()
      && self.straw_man.passed
      && self.nfr.recorded
  }

  /// Sections whose evidence is missing or invalid, for reviewer-required
  /// questions before `SpecComplete`.
  #[must_use]
  pub fn invalid_sections(&self) -> Vec<&'static str> {
    let mut sections = Vec::new();
    if self.vorp_score.is_none() {
      sections.push("vorp");
    }
    if !self.antithesis.iter().all(AntithesisPoint::is_valid) {
      sections.push("antithesis");
    }
    if !self.limitations_valid() {
      sections.push("limitations");
    }
    if !self.straw_man.passed {
      sections.push("straw_man");
    }
    if !self.nfr.recorded {
      sections.push("nfr");
    }
    sections
  }

  /// Three distinct limitations, each modeled with a finite severity in
  /// (0.0, 1.0]. A padded slot (severity 0.0) means the limitation was never
  /// modeled, which fails closed (§12 requires three modeled limitations).
  fn limitations_valid(&self) -> bool {
    let mut seen: Vec<HumanLimitation> = Vec::new();
    for (index, limitation) in self.limitations.iter().enumerate() {
      if seen.contains(limitation) {
        return false;
      }
      seen.push(*limitation);
      let severity = self.limitation_severities[index];
      if !severity.is_finite() || severity <= 0.0 || severity > 1.0 {
        return false;
      }
    }
    true
  }
}

// ============================================================================
// Entry point
// ============================================================================

/// Run the §12 PME evidence pipeline over an extraction context.
///
/// Produces a [`PmeEvidence`] bundle; never fails. Missing or malformed inputs
/// yield invalid (fail-closed) evidence — see the module-level input contract.
#[must_use]
pub fn run(ctx: &ExtractionContext) -> PmeEvidence {
  let extra = &ctx.extra;
  let answers = string_array(extra, "answers");

  // Question index 4 holds the Straw Man Validation answer; the workarounds
  // users already rely on are the de facto replacement this solution competes
  // with (same derivation as the interview assessment).
  let replacement = answers
    .get(4)
    .filter(|workaround| !workaround.trim().is_empty())
    .map(|workaround| format!("Current workarounds users rely on instead: {workaround}"));

  let (limitations, limitation_severities) = parse_limitations(extra);
  let limitations_pairs: Vec<(HumanLimitation, f64)> = limitations
    .iter()
    .zip(limitation_severities)
    .map(|(limitation, severity)| (*limitation, severity))
    .collect();

  PmeEvidence {
    vorp_score: answers
      .get(6)
      .and_then(|text| score_vorp(text, replacement.as_deref())),
    antithesis: parse_antithesis(answers.get(2).map(String::as_str)),
    limitations,
    limitation_severities,
    cdi: parse_cdi_evidence(extra),
    nfr: parse_nfr_tradeoffs(extra),
    straw_man: validate_limitations(&limitations_pairs),
    brutal_truth_weights: parse_brutal_truth_weights(extra),
  }
}

// ============================================================================
// Answer heuristics (mirrors interview/assessment.rs against the same public
// scoring functions; the bin-side copy is not reachable from the library)
// ============================================================================

/// One parsed risk point: category, normalized text, specificity score.
#[derive(Clone, Debug, PartialEq)]
struct ParsedRisk {
  category: FailureCategory,
  point: String,
  specificity: f64,
}

fn words(text: &str) -> impl Iterator<Item = String> + '_ {
  text
    .split(|c: char| !c.is_alphanumeric())
    .filter(|word| !word.is_empty())
    .map(str::to_lowercase)
}

// Word-count and keyword boosts cannot turn repeated filler into evidence.
fn score(text: &str, heuristic: fn(&str) -> f64) -> f64 {
  let distinct = words(text).collect::<BTreeSet<_>>();
  if distinct.len() < 4 {
    0.0
  } else {
    heuristic(text)
  }
}

fn risk(part: &str) -> Option<(ParsedRisk, String)> {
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
    ParsedRisk {
      category,
      point: normalized.clone(),
      specificity: score(point, calculate_specificity),
    },
    normalized,
  ))
}

/// Three distinct categorized risks separated by `|`, each mapped to exactly
/// one PME failure category.
fn parse_risks(text: &str) -> Option<[ParsedRisk; 3]> {
  let mut parts = text.split('|');
  let (first, a) = risk(parts.next()?)?;
  let (second, b) = risk(parts.next()?)?;
  let (third, c) = risk(parts.next()?)?;
  (parts.next().is_none() && a != b && b != c && a != c).then_some([first, second, third])
}

fn parse_antithesis(text: Option<&str>) -> [AntithesisPoint; 3] {
  match text.and_then(parse_risks) {
    Some([first, second, third]) => [
      AntithesisPoint {
        statement: first.point.clone(),
        failure_categories: vec![first.category],
        specificity: first.specificity,
      },
      AntithesisPoint {
        statement: second.point.clone(),
        failure_categories: vec![second.category],
        specificity: second.specificity,
      },
      AntithesisPoint {
        statement: third.point,
        failure_categories: vec![third.category],
        specificity: third.specificity,
      },
    ],
    None => [invalid_point(), invalid_point(), invalid_point()],
  }
}

fn score_vorp(text: &str, replacement: Option<&str>) -> Option<VorpScore> {
  if text.trim_start().starts_with("freeform:") {
    return None;
  }
  let mut parts = text.split('|').map(str::trim);
  let (v, o, r, p) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
  if parts.next().is_some() || [v, o, r, p].contains(&"") {
    return None;
  }
  let mut calculator = VorpCalculator::new()
    .with_value(score(v, validate_v_dimension))
    .with_obvious(score(o, validate_o_dimension))
    .with_real(score(r, validate_r_dimension))
    .with_possible(score(p, validate_p_dimension))
    .with_justification(text.trim().to_string());
  if let Some(comparison) = replacement {
    calculator = calculator.with_replacement(comparison.to_string());
  }
  Some(calculator.calculate())
}

// ============================================================================
// Human limitations
// ============================================================================

/// Parse the first persona's modeled limitations into exactly three distinct
/// (limitation, severity) slots. Missing data falls back to the first three
/// limitation kinds at severity 0.0, which straw-man validation rejects
/// (fail closed).
fn parse_limitations(extra: &Value) -> ([HumanLimitation; 3], [f64; 3]) {
  let mut pairs: Vec<(HumanLimitation, f64)> = Vec::new();
  let modeled: Option<Vec<(HumanLimitation, f64)>> = extra
    .get("personas")
    .and_then(Value::as_array)
    .and_then(|personas| {
      personas.iter().find_map(|persona| {
        persona
          .get("limitations")
          .and_then(Value::as_array)
          .map(|items| items.iter().filter_map(parse_limitation).collect())
      })
    });
  if let Some(items) = modeled {
    for (limitation, severity) in items {
      if pairs.iter().any(|(existing, _)| *existing == limitation) {
        continue;
      }
      pairs.push((limitation, severity));
      if pairs.len() == 3 {
        break;
      }
    }
  }

  let mut limitations = [HumanLimitation::Lazy; 3];
  let mut severities = [0.0_f64; 3];
  for (index, (limitation, severity)) in pairs.iter().take(3).copied().enumerate() {
    limitations[index] = limitation;
    severities[index] = severity;
  }
  // Pad any remaining slots with unused limitation kinds at severity 0.0 so
  // the bundle always carries three limitation slots (§12). A padded slot
  // means the limitation was never modeled, so validity fails closed rather
  // than inventing evidence.
  for index in pairs.len().min(3)..3 {
    if let Some(candidate) = HumanLimitation::all()
      .iter()
      .copied()
      .find(|kind| !limitations.contains(kind))
    {
      limitations[index] = candidate;
      severities[index] = 0.0;
    }
  }
  (limitations, severities)
}

fn parse_limitation(item: &Value) -> Option<(HumanLimitation, f64)> {
  let kind = item.get("type")?.as_str()?;
  let limitation = match kind.trim().to_ascii_lowercase().as_str() {
    "lazy" => HumanLimitation::Lazy,
    "distracted" => HumanLimitation::Distracted,
    "risk_averse" | "risk-averse" | "riskaverse" => HumanLimitation::RiskAverse,
    "impatient" => HumanLimitation::Impatient,
    "forgetful" => HumanLimitation::Forgetful,
    _ => return None,
  };
  let severity = item
    .get("severity")
    .and_then(Value::as_f64)
    .unwrap_or(0.0)
    .clamp(0.0, 1.0);
  Some((limitation, severity))
}

// ============================================================================
// CDI discovery evidence
// ============================================================================

fn parse_cdi_evidence(extra: &Value) -> CdiEvidence {
  let Some(items) = extra.get("cdi_entries").and_then(Value::as_array) else {
    return CdiEvidence::missing();
  };
  let source_answer_ids: Vec<String> = items
    .iter()
    .filter_map(|item| {
      item
        .get("source_answer_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
    })
    .collect();
  let entries: Vec<CdiEntry> = items.iter().filter_map(parse_cdi_entry).collect();
  CdiLogger::log_entries(entries).map_or_else(
    |_| CdiEvidence::missing(),
    |output| CdiEvidence {
      recorded: true,
      output: Some(output),
      source_answer_ids,
    },
  )
}

fn parse_cdi_entry(item: &Value) -> Option<CdiEntry> {
  let id = item.get("id")?.as_str()?.trim();
  let participant = item.get("participant")?.as_str()?.trim();
  if id.is_empty() || participant.is_empty() {
    return None;
  }
  let date = item
    .get("date")
    .and_then(Value::as_str)
    .and_then(|raw| DateTime::parse_from_rfc3339(raw).ok())
    .map_or_else(Utc::now, |parsed| parsed.with_timezone(&Utc));
  let outcome = item
    .get("outcome")
    .and_then(Value::as_str)
    .map_or(InterviewOutcome::Completed, parse_outcome);
  let signal_strength = item
    .get("signal_strength")
    .and_then(Value::as_str)
    .and_then(parse_strength)
    .unwrap_or(SignalStrength::Low);
  let mut entry = CdiEntry::new(id.to_string())
    .with_participant(participant.to_string())
    .with_date(date)
    .with_signal(signal_strength)
    .with_outcome(outcome);
  if let Some(signals) = item.get("signals").and_then(Value::as_array) {
    for signal in signals.iter().filter_map(parse_cdi_signal) {
      entry = entry.with_signal_item(signal);
    }
  }
  Some(entry)
}

fn parse_cdi_signal(item: &Value) -> Option<CdiSignal> {
  let content = item.get("content")?.as_str()?;
  if content.trim().is_empty() {
    return None;
  }
  let signal_type = parse_signal_type(item.get("type")?.as_str()?)?;
  let strength = parse_strength(item.get("strength")?.as_str()?)?;
  let signal = CdiSignal::new(content.to_string(), signal_type, strength);
  match item.get("quote").and_then(Value::as_str) {
    Some(quote) if !quote.trim().is_empty() => Some(signal.with_quote(quote.to_string())),
    _ => Some(signal),
  }
}

fn parse_strength(raw: &str) -> Option<SignalStrength> {
  match raw.trim().to_ascii_lowercase().as_str() {
    "high" => Some(SignalStrength::High),
    "low" => Some(SignalStrength::Low),
    "mixed" => Some(SignalStrength::Mixed),
    _ => None,
  }
}

fn parse_signal_type(raw: &str) -> Option<SignalType> {
  match raw.trim().to_ascii_lowercase().as_str() {
    "problem" => Some(SignalType::Problem),
    "workaround" => Some(SignalType::Workaround),
    "desired_outcome" => Some(SignalType::DesiredOutcome),
    "constraint" => Some(SignalType::Constraint),
    "budget" => Some(SignalType::Budget),
    "decision" => Some(SignalType::Decision),
    "competition" => Some(SignalType::Competition),
    "use_case" => Some(SignalType::UseCase),
    "objection" => Some(SignalType::Objection),
    _ => None,
  }
}

fn parse_outcome(raw: &str) -> InterviewOutcome {
  match raw.trim().to_ascii_lowercase().as_str() {
    "partial" => InterviewOutcome::Partial,
    "not_qualified" => InterviewOutcome::NotQualified,
    "declined" => InterviewOutcome::Declined,
    "no_response" => InterviewOutcome::NoResponse,
    "rescheduled" => InterviewOutcome::Rescheduled,
    // "completed" and any unknown outcome default to Completed.
    _ => InterviewOutcome::Completed,
  }
}

// ============================================================================
// NFR tradeoff gate
// ============================================================================

fn parse_nfr_tradeoffs(extra: &Value) -> NfrTradeoffs {
  let Some(nfr) = extra.get("nfr") else {
    return NfrTradeoffs::missing();
  };
  let Some(persona) = nfr
    .get("persona")
    .and_then(Value::as_str)
    .and_then(parse_persona_type)
  else {
    return NfrTradeoffs::missing();
  };
  let choices: Vec<TradeOffChoice> = nfr
    .get("trade_offs")
    .and_then(Value::as_array)
    .map(|items| items.iter().filter_map(parse_trade_off_choice).collect())
    .unwrap_or_default();
  if choices.is_empty() {
    return NfrTradeoffs::missing();
  }

  let mut wizard = NfrWizard::new();
  wizard.start_with_persona(persona);
  if let Some(profile) = wizard.profile_mut() {
    for gate in create_default_gates(persona) {
      profile.add_quality_gate(gate);
    }
  }
  for choice in &choices {
    if wizard.update_trade_off(choice.clone()).is_err() {
      // Conflicting priorities fail closed (§12).
      return NfrTradeoffs::missing();
    }
  }
  if wizard.proceed_to_review().is_err() {
    return NfrTradeoffs::missing();
  }
  let Some(profile) = wizard.complete() else {
    return NfrTradeoffs::missing();
  };

  let rejected_categories: Vec<NfrCategory> = NfrCategory::all()
    .iter()
    .copied()
    .filter(|category| !choices.iter().any(|choice| choice.category == *category))
    .collect();

  NfrTradeoffs {
    recorded: true,
    persona: Some(persona),
    profile: Some(profile),
    selected: choices,
    rejected_categories,
  }
}

fn parse_trade_off_choice(item: &Value) -> Option<TradeOffChoice> {
  let category = parse_nfr_category(item.get("category")?.as_str()?)?;
  let position = item
    .get("position")
    .and_then(Value::as_u64)
    .and_then(|raw| u8::try_from(raw).ok())
    .map(|value| value.min(100))?;
  let priority = parse_priority(item.get("priority")?.as_str()?)?;
  let choice = TradeOffChoice::new(category, position, priority);
  match item.get("rationale").and_then(Value::as_str) {
    Some(rationale) if !rationale.trim().is_empty() => Some(choice.with_rationale(rationale)),
    _ => Some(choice),
  }
}

fn parse_persona_type(raw: &str) -> Option<PersonaType> {
  match raw.trim().to_ascii_lowercase().as_str() {
    "startup" => Some(PersonaType::Startup),
    "enterprise" => Some(PersonaType::Enterprise),
    "consumer_app" | "consumer" => Some(PersonaType::ConsumerApp),
    "internal_tool" | "internal" => Some(PersonaType::InternalTool),
    _ => None,
  }
}

fn parse_nfr_category(raw: &str) -> Option<NfrCategory> {
  match raw.trim().to_ascii_lowercase().as_str() {
    "latency_consistency" | "latency" => Some(NfrCategory::LatencyConsistency),
    "availability" => Some(NfrCategory::Availability),
    "scalability" => Some(NfrCategory::Scalability),
    "maintainability" => Some(NfrCategory::Maintainability),
    "security" => Some(NfrCategory::Security),
    _ => None,
  }
}

fn parse_priority(raw: &str) -> Option<Priority> {
  match raw.trim().to_ascii_lowercase().as_str() {
    "low" => Some(Priority::Low),
    "medium" => Some(Priority::Medium),
    "high" => Some(Priority::High),
    "critical" => Some(Priority::Critical),
    _ => None,
  }
}

// ============================================================================
// Brutal-truth weights
// ============================================================================

fn parse_brutal_truth_weights(extra: &Value) -> Vec<(BrutalTruth, f64)> {
  extra
    .get("brutal_truth_weights")
    .and_then(Value::as_object)
    .map(|weights| {
      weights
        .iter()
        .filter_map(|(key, value)| {
          let truth = parse_brutal_truth(key)?;
          let weight = value.as_f64()?.clamp(0.0, 1.0);
          Some((truth, weight))
        })
        .collect()
    })
    .unwrap_or_default()
}

fn parse_brutal_truth(raw: &str) -> Option<BrutalTruth> {
  match raw.trim().to_ascii_lowercase().as_str() {
    "scale_is_hard" => Some(BrutalTruth::ScaleIsHard),
    "user_value_back_loaded" => Some(BrutalTruth::UserValueBackLoaded),
    "differentiation_back_loaded" => Some(BrutalTruth::DifferentiationBackLoaded),
    "sustaining_value_is_hard" => Some(BrutalTruth::SustainingValueHard),
    _ => None,
  }
}

fn string_array(extra: &Value, key: &str) -> Vec<String> {
  extra
    .get(key)
    .and_then(Value::as_array)
    .map(|items| {
      items
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
    })
    .unwrap_or_default()
}

#[cfg(test)]
#[allow(
  clippy::unwrap_used,
  clippy::expect_used,
  clippy::panic,
  clippy::float_cmp,
  clippy::needless_pass_by_value
)]
mod tests {
  use super::*;

  fn context(extra: Value) -> ExtractionContext {
    ExtractionContext {
      document_type: Some("pme_evidence".to_string()),
      locale: Some("en_US".to_string()),
      schema: None,
      extra,
    }
  }

  fn full_extra() -> Value {
    serde_json::json!({
      "answers": [
        "Rust session planner",
        "Operators lose work when two terminals collide",
        "technical: stale reads corrupt session state | adoption: operators keep manual JSON export | timing: fleet grows faster than review capacity",
        "Senior platform operators",
        "Operators export JSON by hand today",
        "Smallest useful change: atomic session commits",
        "Saves 2 hours daily | visible immediately | reproduced with 2 terminals | buildable with existing checks",
        "Not for mobile"
      ],
      "personas": [
        {
          "name": "operator",
          "limitations": [
            {"type": "lazy", "severity": 0.8},
            {"type": "distracted", "severity": 0.6},
            {"type": "risk_averse", "severity": 0.7}
          ]
        }
      ],
      "cdi_entries": [
        {
          "id": "cdi-1",
          "participant": "operator-a",
          "source_answer_id": "answer-3",
          "signals": [
            {"content": "manual export loses work", "type": "problem", "strength": "high", "quote": "I lost a day of work"},
            {"content": "we script jq around it", "type": "workaround", "strength": "mixed"}
          ]
        }
      ],
      "nfr": {
        "persona": "enterprise",
        "trade_offs": [
          {"category": "availability", "position": 90, "priority": "critical", "rationale": "uptime beats cost"},
          {"category": "security", "position": 90, "priority": "high", "rationale": "no known vulns"}
        ]
      },
      "brutal_truth_weights": {"scale_is_hard": 0.6, "sustaining_value_is_hard": 0.4}
    })
  }

  #[test]
  fn full_evidence_is_valid() {
    let evidence = run(&context(full_extra()));
    assert!(
      evidence.is_valid(),
      "sections: {:?}",
      evidence.invalid_sections()
    );
    assert_eq!(evidence.antithesis.len(), 3);
    assert!(evidence.antithesis.iter().all(AntithesisPoint::is_valid));
    assert_eq!(
      evidence.antithesis[0].failure_categories,
      vec![FailureCategory::TechnicalInfeasibility]
    );
    assert_eq!(
      evidence.antithesis[1].failure_categories,
      vec![FailureCategory::NoAdoption]
    );
    assert_eq!(
      evidence.antithesis[2].failure_categories,
      vec![FailureCategory::WrongTiming]
    );
    assert_eq!(
      evidence.limitations,
      [
        HumanLimitation::Lazy,
        HumanLimitation::Distracted,
        HumanLimitation::RiskAverse
      ]
    );
    assert_eq!(evidence.limitation_severities, [0.8, 0.6, 0.7]);
    assert!(evidence.straw_man.passed);
    assert!(evidence.cdi.recorded);
    assert!(evidence.nfr.recorded);
    assert_eq!(evidence.brutal_truth_weights.len(), 2);
  }

  #[test]
  fn vorp_uses_canonical_domain_score_with_replacement() {
    let evidence = run(&context(full_extra()));
    let vorp = evidence
      .vorp_score
      .expect("structured VORP answer must score");
    // Same heuristic contract as interview/assessment.rs: the four dimensions
    // of the reference answer score identically.
    assert!(vorp.score > 0.0);
    assert_eq!(
      vorp.replacement_comparison,
      "Current workarounds users rely on instead: Operators export JSON by hand today"
    );
    assert_eq!(
      vorp.justification,
      "Saves 2 hours daily | visible immediately | reproduced with 2 terminals | buildable with existing checks"
    );
  }

  #[test]
  fn empty_context_fails_closed() {
    let evidence = run(&context(serde_json::json!({})));
    assert!(!evidence.is_valid());
    assert!(evidence.vorp_score.is_none());
    assert!(evidence.antithesis.iter().all(|point| !point.is_valid()));
    // No limitations modeled -> StoicMonk trap -> straw-man validation fails.
    assert!(!evidence.straw_man.passed);
    assert!(evidence
      .straw_man
      .has_trap(crate::domain::straw_man::StrawManTrap::StoicMonk));
    assert!(!evidence.cdi.recorded);
    assert!(!evidence.nfr.recorded);
    let sections = evidence.invalid_sections();
    assert!(sections.contains(&"vorp"));
    assert!(sections.contains(&"antithesis"));
    assert!(sections.contains(&"straw_man"));
    assert!(sections.contains(&"nfr"));
  }

  #[test]
  fn freeform_vorp_is_not_scored() {
    let extra = serde_json::json!({"answers": ["", "", "", "", "", "", "freeform: it saves time | obviously"]});
    let evidence = run(&context(extra));
    assert!(evidence.vorp_score.is_none());
  }

  #[test]
  fn duplicate_risk_points_are_rejected() {
    let point = "Two operators lose their work because only one session can be saved at a time";
    let extra = serde_json::json!({
      "answers": ["", "", format!("technical: {point} | adoption: {point} | timing: {point}")]
    });
    let evidence = run(&context(extra));
    assert!(evidence.antithesis.iter().all(|point| !point.is_valid()));
  }

  #[test]
  fn limitations_below_realism_floor_fail_straw_man() {
    let extra = serde_json::json!({
      "personas": [{"limitations": [
        {"type": "lazy", "severity": 0.1},
        {"type": "distracted", "severity": 0.1},
        {"type": "impatient", "severity": 0.1}
      ]}]
    });
    let evidence = run(&context(extra));
    assert!(!evidence.straw_man.passed);
    assert!(evidence
      .straw_man
      .has_trap(crate::domain::straw_man::StrawManTrap::StoicMonk));
    assert!(!evidence.is_valid());
  }

  #[test]
  fn fewer_than_three_limitations_pad_and_fail_closed() {
    let extra = serde_json::json!({
      "personas": [{"limitations": [{"type": "lazy", "severity": 0.9}]}]
    });
    let evidence = run(&context(extra));
    assert_eq!(evidence.limitations[0], HumanLimitation::Lazy);
    // Padded slots are distinct kinds at severity 0.0: never modeled, so the
    // bundle fails closed even though the modeled slot alone looks realistic.
    assert_eq!(evidence.limitation_severities[1], 0.0);
    assert_eq!(evidence.limitation_severities[2], 0.0);
    assert_ne!(evidence.limitations[1], evidence.limitations[0]);
    assert_ne!(evidence.limitations[2], evidence.limitations[0]);
    assert_ne!(evidence.limitations[2], evidence.limitations[1]);
    assert!(!evidence.is_valid());
    assert!(evidence.invalid_sections().contains(&"limitations"));
  }

  #[test]
  fn cdi_entries_are_logged_through_the_logger() {
    let evidence = run(&context(full_extra()));
    let output = evidence
      .cdi
      .output
      .as_ref()
      .expect("recorded CDI evidence carries logger output");
    assert_eq!(output.entries.len(), 1);
    assert_eq!(output.entries[0].signals.len(), 2);
    assert_eq!(evidence.cdi.source_answer_ids, vec!["answer-3".to_string()]);
    assert!(evidence.cdi.has_high_signal());
  }

  #[test]
  fn invalid_cdi_entry_fails_closed() {
    let extra = serde_json::json!({"cdi_entries": [{"id": "", "participant": "x"}]});
    let evidence = run(&context(extra));
    assert!(!evidence.cdi.recorded);
    assert!(evidence.cdi.output.is_none());
  }

  #[test]
  fn nfr_wizard_completes_with_defaults_and_gates() {
    let evidence = run(&context(full_extra()));
    let nfr = &evidence.nfr;
    assert!(nfr.recorded);
    assert_eq!(nfr.persona, Some(PersonaType::Enterprise));
    let profile = nfr.profile.as_ref().expect("recorded profile");
    assert_eq!(profile.trade_offs.len(), 5);
    assert!(
      !profile.quality_gates.is_empty(),
      "default quality gates wired"
    );
    assert_eq!(nfr.selected.len(), 2);
    assert_eq!(nfr.rejected_categories.len(), 3);
    let summary = nfr.summary().expect("summary derives from profile");
    assert_eq!(summary.persona, PersonaType::Enterprise);
  }

  #[test]
  fn conflicting_critical_priorities_fail_closed() {
    let extra = serde_json::json!({
      "nfr": {
        "persona": "startup",
        "trade_offs": [
          {"category": "availability", "position": 50, "priority": "critical"},
          {"category": "security", "position": 50, "priority": "critical"},
          {"category": "scalability", "position": 50, "priority": "critical"}
        ]
      }
    });
    let evidence = run(&context(extra));
    assert!(!evidence.nfr.recorded);
  }

  #[test]
  fn missing_nfr_input_is_not_recorded() {
    let evidence = run(&context(serde_json::json!({"nfr": {"persona": "startup"}})));
    assert!(!evidence.nfr.recorded);
  }

  #[test]
  fn evidence_round_trips_through_serde() {
    let evidence = run(&context(full_extra()));
    let json = serde_json::to_string(&evidence).expect("evidence serializes");
    let parsed: PmeEvidence = serde_json::from_str(&json).expect("evidence deserializes");
    assert_eq!(parsed, evidence);
  }
}
