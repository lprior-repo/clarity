// =============================================================================
// File:         proofs/lattice_quality_proptest.rs
// Lane:         proptest (P) — secondary
// Bead:         cl-dv5 / cl-kse (V support) / cl-klw (boundary)
// Target:       clarity-web/src/lattice/quality.rs, clarity-web/src/domain/assessment.rs,
//               clarity-web/src/server.rs (calculate_specificity)
// Plan ref:     verification-targets.md §5.4
// Tool:         proptest 1.10.0 (dev-dependency of clarity-web; bundled with cargo)
//
// UPSTREAM NOTE
// -------------
// No approved proof plan exists yet for this module (`proof-planner` has not
// run, so no `proof-obligations.planned.jsonl` with formal IDs is on disk).
// Obligation IDs in this file (`OB-LQ-P-NN`) are PROVISIONAL — they must be
// replaced with planner-assigned IDs once `proof-planner` formalizes the
// module. The writeup `proofs/lattice_quality-writeup.md` records this gap.
//
// INTEGRATION
// -----------
// This file is installed as `clarity-web/tests/lattice_quality_proptest.rs` so
// cargo auto-discovers it as an integration test:
//
//     cargo test -p clarity-web --test lattice_quality_proptest -- --nocapture
//
// SCOPE
// -----
// Property-based tests for the lattice quality scoring surface:
//
//   - Range validation + exact `passes` semantics (`score >= t`, inclusive)
//   - Boundary matrix at the exact gate set {0, 29, 30, 31, 69, 70, 71, 100}
//   - Monotonicity: passes antitone in threshold, monotone in score, verdict
//     never drops as quality rises (QualityScore overall, VorpScore dominance)
//   - `calculate_quality` production lane: exact MINIMUM_GATE verdict with
//     pinned dimension scores [60, 90, 100, 100, 0] and issue breakdown
//   - Per-dimension production matrices: consistency, testability,
//     completeness, clarity, security pinned to derived contract values
//   - cl-klw Q3/Q7 f64 boundary band: exact 0.30/0.70 literals from the
//     production heuristic, one-ulp below/above artifacts, rounding-rescue
//     divergence between the raw f64 gate and the integer gate
//   - Enum exhaustive coverage: every QualityDimension, IssueSeverity,
//     QualityError member exercised end-to-end
//   - JSON round-trip fidelity for every serializable type
//   - `QualityDimension::all` cardinality/distinctness, `MINIMUM_GATE` value,
//     `get_dimension` / `get_issues` correctness, idempotence
//
// KNOWN LIMITATION (contract §12 Q1 / KNOWN-LIMITATION-1):
// `passes(t)` compares `score >= t` directly while `assessment::score()` rounds
// the raw f64 to an integer before gating. A raw score of 0.29999999999999993
// fails the raw >= 0.30 gate yet rescues to integer 30 and passes the integer
// gate. The band properties pin both lanes separately instead of asserting
// cross-lane equivalence.
// =============================================================================

#![allow(clippy::unwrap_used, clippy::expect_used)] // proptest contract: shrinking requires panic-able assertions
#![allow(clippy::float_cmp)] // boundary band pins exact f64 literals and ulp artifacts
#![allow(clippy::cast_possible_truncation)]

use clarity_web::domain::assessment::{round_score, VorpScore};
use clarity_web::lattice::quality::{
  calculate_quality, Answer, DimensionScore, EarsRequirementRef, InversionControl, IssueSeverity,
  QualityDimension, QualityError, QualityIssue, QualityScore, MINIMUM_GATE,
};
use clarity_web::server::calculate_specificity;
use proptest::prelude::*;

// =============================================================================
// §1  Arbitrary-instance generators
// =============================================================================

/// The exact gate boundary set: both sides of 30 (Q3 integer gate) and 70
/// (MINIMUM_GATE), plus the domain extremes.
const BOUNDARY_SCORES: &[u8] = &[0, 29, 30, 31, 69, 70, 71, 100];

fn arb_boundary_score() -> impl Strategy<Value = u8> {
  proptest::sample::select(BOUNDARY_SCORES)
}

fn arb_quality_dimension() -> impl Strategy<Value = QualityDimension> {
  proptest::sample::select(QualityDimension::all())
}

fn arb_issue_severity() -> impl Strategy<Value = IssueSeverity> {
  proptest::sample::select(&[
    IssueSeverity::Warning,
    IssueSeverity::Error,
    IssueSeverity::Critical,
  ])
}

fn arb_short_string(min: usize, max: usize) -> impl Strategy<Value = String> {
  proptest::collection::vec(proptest::arbitrary::any::<char>(), min..=max)
    .prop_map(|v| v.into_iter().collect())
}

fn arb_answer() -> impl Strategy<Value = Answer> {
  (
    arb_short_string(1, 24), // step_id
    arb_short_string(0, 64), // value
    arb_short_string(0, 32), // timestamp
  )
    .prop_map(|(step_id, value, timestamp)| Answer {
      step_id,
      value,
      timestamp,
    })
}

fn arb_ears_requirement_ref() -> impl Strategy<Value = EarsRequirementRef> {
  (
    arb_short_string(1, 16),
    arb_short_string(0, 64),
    any::<bool>(),
  )
    .prop_map(|(id, text, has_acceptance_criteria)| EarsRequirementRef {
      id,
      text,
      has_acceptance_criteria,
    })
}

fn arb_inversion_control() -> impl Strategy<Value = InversionControl> {
  (any::<bool>(), 0usize..=1000).prop_map(|(has_inversion_tests, inverted_count)| {
    InversionControl {
      has_inversion_tests,
      inverted_count,
    }
  })
}

fn arb_dimension_score() -> impl Strategy<Value = DimensionScore> {
  (arb_quality_dimension(), 0u8..=100).prop_map(|(d, s)| {
    // In-range input — `new` is total over [0, 100] by OB-LQ-P-01.
    DimensionScore::new(d, s).expect("in-range score must be Ok")
  })
}

fn arb_quality_issue() -> impl Strategy<Value = QualityIssue> {
  (
    arb_quality_dimension(),
    arb_issue_severity(),
    arb_short_string(1, 64),
  )
    .prop_map(|(dimension, severity, message)| QualityIssue::new(dimension, severity, message))
}

fn arb_quality_score() -> impl Strategy<Value = QualityScore> {
  (
    0u8..=100,
    proptest::collection::vec(arb_dimension_score(), 0..=5),
    proptest::collection::vec(arb_quality_issue(), 0..=3),
  )
    .prop_map(|(overall, dimensions, issues)| {
      // Valid range by construction — `new` accepts overall ∈ [0, 100].
      QualityScore::new(overall, dimensions, issues).expect("valid overall must be Ok")
    })
}

/// Deterministic answer set whose `calculate_quality` overall lands exactly on
/// MINIMUM_GATE (70): completeness 60 + consistency 90 + testability 100 +
/// clarity 100 + security 0 → mean 70. The always/never pair (answers 10/11)
/// yields exactly one contradiction of ten pairs → consistency 90 + 1 warning.
fn boundary_exact_gate_answers() -> Vec<Answer> {
  let mk = |step_id: &str, value: &str| Answer {
    step_id: step_id.to_string(),
    value: value.to_string(),
    timestamp: "2026-12-16T00:00:00Z".to_string(),
  };
  vec![
    mk("user_goal", "ship the weekly report pipeline"),
    mk("actors", "ops team"),
    mk("preconditions", "data warehouse is populated"),
    mk("weekly_report", "reports arrive every monday"),
    mk("dashboard_metrics", "the dashboard shows totals"),
    mk("nightly_export", "export runs at night"),
    mk("csv_delivery", "csv lands in s3"),
    mk("chat_alerts", "alerts go to chat"),
    mk("retention_policy", "retention is ninety days"),
    mk("access_log", "access is always logged"),
    mk("backfill_rule", "the system must never backfill"),
  ]
}

fn boundary_exact_gate_ears() -> Vec<EarsRequirementRef> {
  vec![
    EarsRequirementRef {
      id: "q1".into(),
      text: "the system shall report".into(),
      has_acceptance_criteria: true,
    },
    EarsRequirementRef {
      id: "q2".into(),
      text: "the system shall export".into(),
      has_acceptance_criteria: true,
    },
    EarsRequirementRef {
      id: "q3".into(),
      text: "the system shall alert".into(),
      has_acceptance_criteria: true,
    },
  ]
}

fn boundary_exact_gate_inversion() -> InversionControl {
  InversionControl {
    has_inversion_tests: true,
    inverted_count: 0,
  }
}

// =============================================================================
// §2  Properties — algebraic contract
// =============================================================================

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    // ---------- OB-LQ-P-01: DimensionScore::new accepts in-range scores ----------

    #[test]
    fn prop_dimension_score_new_in_range(d in arb_quality_dimension(), s in 0u8..=100) {
        let r = DimensionScore::new(d, s);
        prop_assert!(r.is_ok(), "in-range score {:?} rejected: {:?}", s, r);
        let ds = r.unwrap();
        prop_assert_eq!(ds.score, s);
        prop_assert_eq!(ds.dimension, d);
    }

    // ---------- OB-LQ-P-02: DimensionScore::new rejects out-of-range scores ----------

    #[test]
    fn prop_dimension_score_new_rejects_too_high(d in arb_quality_dimension(), s in 101u8..=255) {
        let r = DimensionScore::new(d, s);
        prop_assert!(r.is_err(), "out-of-range score {:?} accepted: {:?}", s, r);
        prop_assert!(
            matches!(r, Err(QualityError::InvalidScore(_))),
            "expected InvalidScore, got {:?}",
            r
        );
    }

    // ---------- OB-LQ-P-03: DimensionScore::passes is antitone in threshold ----------
    // A score passing a higher threshold also passes every lower threshold.

    #[test]
    fn prop_dimension_passes_antitone_in_threshold(
        d in arb_quality_dimension(),
        score in 0u8..=100,
        t_lo in 0u8..=100,
        t_hi in 0u8..=100,
    ) {
        prop_assume!(t_hi >= t_lo);
        let s = DimensionScore::new(d, score).unwrap();
        if s.passes(t_hi) {
            prop_assert!(
                s.passes(t_lo),
                "antitonicity violated: score={:?} t_lo={:?} t_hi={:?}",
                score, t_lo, t_hi
            );
        }
    }

    // ---------- OB-LQ-P-04: QualityScore::new validates overall range ----------

    #[test]
    fn prop_quality_score_new_validates_overall(
        overall in any::<u8>(),
        dims in proptest::collection::vec(arb_dimension_score(), 0..=5),
        issues in proptest::collection::vec(arb_quality_issue(), 0..=3),
    ) {
        let r = QualityScore::new(overall, dims, issues);
        if overall <= 100 {
            prop_assert!(r.is_ok(), "valid overall {:?} rejected: {:?}", overall, r);
            let q = r.unwrap();
            prop_assert_eq!(q.overall, overall);
        } else {
            prop_assert!(r.is_err(), "invalid overall {:?} accepted: {:?}", overall, r);
            prop_assert!(
                matches!(r, Err(QualityError::InvalidScore(_))),
                "expected InvalidScore, got {:?}",
                r
            );
        }
    }

    // ---------- OB-LQ-P-05: calculate_quality with empty answers returns EmptyAnswers ----------

    #[test]
    fn prop_calculate_quality_empty_answers(
        ears in proptest::collection::vec(arb_ears_requirement_ref(), 0..=3),
        inv in arb_inversion_control(),
    ) {
        let answers: Vec<Answer> = vec![];
        let r = calculate_quality(&answers, &ears, &inv);
        prop_assert!(matches!(r, Err(QualityError::EmptyAnswers)));
    }

    // ---------- OB-LQ-P-06: calculate_quality overall is in [0, 100] ----------

    #[test]
    fn prop_calculate_quality_overall_in_range(
        answers in proptest::collection::vec(arb_answer(), 1..=8),
        ears in proptest::collection::vec(arb_ears_requirement_ref(), 0..=5),
        inv in arb_inversion_control(),
    ) {
        let r = calculate_quality(&answers, &ears, &inv);
        prop_assert!(r.is_ok(), "non-empty answers unexpectedly failed: {:?}", r);
        let q = r.unwrap();
        prop_assert!(q.overall <= 100, "overall out of range: {:?}", q.overall);
        // u8 is non-negative by type; q.overall >= 0 is automatic.
    }

    // ---------- OB-LQ-P-07: calculate_quality returns exactly 5 dimensions ----------

    #[test]
    fn prop_calculate_quality_five_dimensions(
        answers in proptest::collection::vec(arb_answer(), 1..=8),
        ears in proptest::collection::vec(arb_ears_requirement_ref(), 0..=5),
        inv in arb_inversion_control(),
    ) {
        let r = calculate_quality(&answers, &ears, &inv);
        prop_assert!(r.is_ok());
        let q = r.unwrap();
        prop_assert_eq!(
            q.dimensions.len(),
            5,
            "calculate_quality must always return 5 dimensions"
        );
    }

    // ---------- OB-LQ-P-08: calculate_quality returns each of the 5 distinct dimensions ----------

    #[test]
    fn prop_calculate_quality_distinct_dimensions(
        answers in proptest::collection::vec(arb_answer(), 1..=8),
        ears in proptest::collection::vec(arb_ears_requirement_ref(), 0..=5),
        inv in arb_inversion_control(),
    ) {
        let r = calculate_quality(&answers, &ears, &inv);
        prop_assume!(r.is_ok());
        let q = r.unwrap();
        let dims: Vec<_> = q.dimensions.iter().map(|d| d.dimension).collect();
        let unique: std::collections::HashSet<_> = dims.iter().copied().collect();
        prop_assert_eq!(unique.len(), 5, "all 5 dimensions must be unique");
        let all = QualityDimension::all();
        for d in &dims {
            prop_assert!(
                all.contains(d),
                "returned dimension {:?} not in QualityDimension::all()",
                d
            );
        }
    }

    // ---------- OB-LQ-P-09: calculate_quality is idempotent (deterministic) ----------

    #[test]
    fn prop_calculate_quality_idempotent(
        answers in proptest::collection::vec(arb_answer(), 1..=8),
        ears in proptest::collection::vec(arb_ears_requirement_ref(), 0..=5),
        inv in arb_inversion_control(),
    ) {
        let r1 = calculate_quality(&answers, &ears, &inv);
        let r2 = calculate_quality(&answers, &ears, &inv);
        prop_assert_eq!(r1, r2, "calculate_quality must be deterministic");
    }

    // ---------- OB-LQ-P-10: All issues reference a documented dimension ----------

    #[test]
    fn prop_issues_reference_documented_dimension(q in arb_quality_score()) {
        let all = QualityDimension::all();
        for issue in &q.issues {
            prop_assert!(
                all.contains(&issue.dimension),
                "issue dimension {:?} not in QualityDimension::all()",
                issue.dimension
            );
        }
    }

    // ---------- OB-LQ-P-11: get_dimension returns the matching DimensionScore ----------

    #[test]
    fn prop_get_dimension_returns_match(d in arb_dimension_score()) {
        let q = QualityScore::new(50, vec![d], vec![]).unwrap();
        let got = q.get_dimension(d.dimension);
        prop_assert!(got.is_some());
        prop_assert_eq!(got.unwrap().score, d.score);
        prop_assert_eq!(got.unwrap().dimension, d.dimension);
    }

    // ---------- OB-LQ-P-12: get_dimension returns None for an absent dimension ----------

    #[test]
    fn prop_get_dimension_returns_none_for_absent(
        present in arb_dimension_score(),
        absent in arb_quality_dimension(),
    ) {
        prop_assume!(present.dimension != absent);
        let q = QualityScore::new(50, vec![present], vec![]).unwrap();
        prop_assert!(q.get_dimension(absent).is_none());
    }

    // ---------- OB-LQ-P-13: get_issues filters by dimension ----------

    #[test]
    fn prop_get_issues_filters_by_dimension(
        target in arb_quality_dimension(),
        other in arb_quality_dimension(),
        target_issues in proptest::collection::vec(arb_short_string(1, 32), 0..=3),
        other_count in 0usize..=3,
    ) {
        prop_assume!(target != other);
        let issues: Vec<QualityIssue> = target_issues
            .into_iter()
            .map(|m| QualityIssue::new(target, IssueSeverity::Warning, m))
            .chain(
                (0..other_count).map(|i| {
                    QualityIssue::new(other, IssueSeverity::Warning, format!("other-{i}"))
                }),
            )
            .collect();
        let q = QualityScore::new(50, vec![], issues.clone()).unwrap();
        let filtered = q.get_issues(target);
        let expected_count = issues.iter().filter(|i| i.dimension == target).count();
        prop_assert_eq!(filtered.len(), expected_count);
    }

    // ---------- OB-LQ-P-14: MINIMUM_GATE constant equals 70 ----------

    #[test]
    fn prop_minimum_gate_constant_value(_dummy in 0u8..1) {
        prop_assert_eq!(MINIMUM_GATE, 70);
    }

    // ---------- OB-LQ-P-15: QualityDimension::all() has 5 elements, all distinct ----------

    #[test]
    fn prop_quality_dimension_all_cardinality_and_distinctness(_dummy in 0u8..1) {
        let all = QualityDimension::all();
        prop_assert_eq!(all.len(), 5, "QualityDimension::all must have 5 elements");
        let unique: std::collections::HashSet<_> = all.iter().copied().collect();
        prop_assert_eq!(unique.len(), 5, "all elements must be distinct");
    }

    // ---------- OB-LQ-P-16: label() is non-empty for every variant ----------

    #[test]
    fn prop_label_nonempty(d in arb_quality_dimension()) {
        prop_assert!(!d.label().is_empty());
    }

    // ---------- OB-LQ-P-17: description() is non-empty for every variant ----------

    #[test]
    fn prop_description_nonempty(d in arb_quality_dimension()) {
        prop_assert!(!d.description().is_empty());
    }

    // ---------- OB-LQ-P-18: passes is exactly `score >= threshold` (inclusive) ----------

    #[test]
    fn prop_passes_exact_semantics(d in arb_quality_dimension(), s in 0u8..=100, t in 0u8..=100) {
        let ds = DimensionScore::new(d, s).unwrap();
        prop_assert_eq!(ds.passes(t), s >= t, "score {:?} vs gate {:?}", s, t);
    }

    // ---------- OB-LQ-P-19: boundary triple at each gate ----------
    // score == t passes; score == t - 1 fails; score == t + 1 passes.

    #[test]
    fn prop_passes_boundary_triple(t in arb_boundary_score(), d in arb_quality_dimension()) {
        let at = DimensionScore::new(d, t).unwrap();
        prop_assert!(at.passes(t), "score {} must pass gate {} inclusively", t, t);

        if t > 0 {
            let below = DimensionScore::new(d, t - 1).unwrap();
            prop_assert!(!below.passes(t), "score {} must fail gate {}", t - 1, t);
        }

        if t < 100 {
            let above = DimensionScore::new(d, t + 1).unwrap();
            prop_assert!(above.passes(t), "score {} must pass gate {}", t + 1, t);
        }
    }

    // ---------- OB-LQ-P-20: passes is monotone in score ----------
    // Raising the score never drops the verdict at a fixed gate.

    #[test]
    fn prop_passes_monotone_in_score(
        d in arb_quality_dimension(),
        s_lo in 0u8..=100,
        s_hi in 0u8..=100,
        t in 0u8..=100,
    ) {
        prop_assume!(s_hi >= s_lo);
        let lo = DimensionScore::new(d, s_lo).unwrap();
        let hi = DimensionScore::new(d, s_hi).unwrap();
        if lo.passes(t) {
            prop_assert!(
                hi.passes(t),
                "dim {:?}: score {} passed {} but score {} failed",
                d, s_lo, t, s_hi
            );
        }
    }

    // ---------- OB-LQ-P-21: boundary cross-product matrix on both integer lanes ----------

    #[test]
    fn prop_passes_boundary_matrix_exact(
        s in arb_boundary_score(),
        t in arb_boundary_score(),
        d in arb_quality_dimension(),
    ) {
        let ds = DimensionScore::new(d, s).unwrap();
        prop_assert_eq!(ds.passes(t), s >= t, "dim {:?}: score {} vs gate {}", d, s, t);

        let qs = QualityScore::new(s, vec![], vec![]).unwrap();
        prop_assert_eq!(qs.passes(t), s >= t, "quality overall {} vs gate {}", s, t);
    }

    // ---------- OB-LQ-P-22: QualityScore verdict antitone in threshold ----------

    #[test]
    fn prop_quality_verdict_antitone_in_threshold(q in arb_quality_score(), t_lo in 0u8..=100, t_hi in 0u8..=100) {
        prop_assume!(t_hi >= t_lo);
        if q.passes(t_hi) {
            prop_assert!(
                q.passes(t_lo),
                "overall {} passed gate {} but failed lower gate {}",
                q.overall, t_hi, t_lo
            );
        }
    }

    // ---------- OB-LQ-P-23: QualityScore::passes is exactly `overall >= threshold` ----------

    #[test]
    fn prop_quality_passes_exact(q in arb_quality_score(), t in 0u8..=100) {
        prop_assert_eq!(q.passes(t), q.overall >= t);
    }
}

// =============================================================================
// §3  Properties — VorpScore dual gate (mean >= 0.75 AND weakest >= 0.70)
// =============================================================================

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    // ---------- OB-LQ-P-24: score is the clamped arithmetic mean ----------
    // Note: main clamps each dimension to [0,1], rounds it to six decimals,
    // then averages and rounds the mean (assessment.rs VorpScore::new, F8 fix).

    #[test]
    fn prop_vorp_score_is_clamped_mean(
        v in -1e6f64..=1e6, o in -1e6f64..=1e6, r in -1e6f64..=1e6, p in -1e6f64..=1e6,
    ) {
        let vs = VorpScore::new(v, o, r, p);
        let expected = round_score(
            (round_score(v.clamp(0.0, 1.0))
                + round_score(o.clamp(0.0, 1.0))
                + round_score(r.clamp(0.0, 1.0))
                + round_score(p.clamp(0.0, 1.0)))
                / 4.0,
        );
        prop_assert_eq!(vs.score, expected,
            "score {} != clamped mean of raw inputs {} {} {} {}", vs.score, v, o, r, p);
    }

    // ---------- OB-LQ-P-25: each component is clamped into [0.0, 1.0] ----------

    #[test]
    fn prop_vorp_clamps_components(
        v in -1e6f64..=1e6, o in -1e6f64..=1e6, r in -1e6f64..=1e6, p in -1e6f64..=1e6,
    ) {
        let vs = VorpScore::new(v, o, r, p);
        for c in [vs.value_score, vs.obvious_score, vs.real_score, vs.possible_score] {
            prop_assert!((0.0..=1.0).contains(&c), "component {} out of [0,1]", c);
        }
        let (_, wv) = vs.weakest_dimension();
        prop_assert!((0.0..=1.0).contains(&wv), "weakest {} out of [0,1]", wv);
    }

    // ---------- OB-LQ-P-26: passes() is exactly (mean >= 0.75 AND weakest >= 0.70) ----------

    #[test]
    fn prop_vorp_passes_exact(
        v in 0.0f64..=1.0, o in 0.0f64..=1.0, r in 0.0f64..=1.0, p in 0.0f64..=1.0,
    ) {
        let vs = VorpScore::new(v, o, r, p);
        let (_, wv) = vs.weakest_dimension();
        let expected = vs.score >= 0.75 && wv >= 0.70;
        prop_assert_eq!(vs.passes(), expected,
            "score={:.17} weakest={:.17} passes={}", vs.score, wv, vs.passes());
    }

    // ---------- OB-LQ-P-27: weakest_dimension returns the minimum clamped component ----------

    #[test]
    fn prop_vorp_weakest_is_min(
        v in 0.0f64..=1.0, o in 0.0f64..=1.0, r in 0.0f64..=1.0, p in 0.0f64..=1.0,
    ) {
        let vs = VorpScore::new(v, o, r, p);
        let (_, wv) = vs.weakest_dimension();
        for c in [vs.value_score, vs.obvious_score, vs.real_score, vs.possible_score] {
            prop_assert!(wv <= c, "weakest {} > component {}", wv, c);
        }
    }

    // ---------- OB-LQ-P-29: component-wise dominance never lowers the verdict ----------

    #[test]
    fn prop_vorp_dominance_never_lowers_verdict(
        v in 0.0f64..=1.0, o in 0.0f64..=1.0, r in 0.0f64..=1.0, p in 0.0f64..=1.0,
        dv in 0.0f64..=1.0, do_ in 0.0f64..=1.0, dr in 0.0f64..=1.0, dp in 0.0f64..=1.0,
    ) {
        let lo = VorpScore::new(v, o, r, p);
        let hi = VorpScore::new(
            (v + dv).min(1.0), (o + do_).min(1.0), (r + dr).min(1.0), (p + dp).min(1.0),
        );
        prop_assert!(hi.score >= lo.score, "mean dropped under dominance");
        prop_assert!(
            hi.weakest_dimension().1 >= lo.weakest_dimension().1,
            "weakest dropped under dominance"
        );
        if lo.passes() {
            prop_assert!(hi.passes(), "verdict dropped under component-wise dominance");
        }
    }
}

/// OB-LQ-P-28 — VorpScore dual-gate boundary exactness.
/// Mean exactly 0.75 with weakest exactly 0.70 passes inclusively; mean 0.7475
/// fails on the mean gate alone (weakest 0.74 is fine); weakest one-ulp below
/// 0.70 fails on the weakest gate alone (mean 0.925 is fine).
#[test]
fn prop_vorp_dual_gate_boundary_exact() {
  // Mean exactly 0.75, weakest exactly 0.70 -> both gates pass inclusively.
  let at_both = VorpScore::new(0.70, 0.80, 0.75, 0.75);
  assert!(at_both.passes(), "mean 0.75 + weakest 0.70 must pass");

  // Mean 0.7475 < 0.75 -> fails on mean gate; weakest 0.74 >= 0.70 is fine.
  let mean_fail = VorpScore::new(0.74, 0.75, 0.75, 0.75);
  assert!(
    !mean_fail.passes(),
    "mean 0.7475 must fail the 0.75 mean gate"
  );
  assert!(
    mean_fail.weakest_dimension().1 >= 0.70,
    "weakest gate must not be the binding one"
  );

  // Weakest exactly 0.70, mean 0.925 -> passes.
  let weakest_ok = VorpScore::new(0.70, 1.0, 1.0, 1.0);
  assert!(
    weakest_ok.passes(),
    "weakest 0.70 must pass the 0.70 floor inclusively"
  );

  // Weakest strictly below 0.70 -> fails the weakest gate; mean is fine.
  // 0.699999 is the largest six-decimal value strictly below the 0.70 floor,
  // so it survives assessment.rs's round_score (a raw one-ULP artifact would
  // be rounded back onto 0.70 and spuriously pass).
  let below_floor = 0.699999_f64;
  assert!(
    below_floor < 0.70,
    "0.699999 must sit strictly below the floor"
  );
  let weakest_fail = VorpScore::new(below_floor, 1.0, 1.0, 1.0);
  assert!(
    !weakest_fail.passes(),
    "weakest below 0.70 must fail the floor"
  );
  assert!(weakest_fail.weakest_dimension().1 < 0.70);
}

/// OB-LQ-P-30 — VorpScore survives a serde_json round-trip.
#[test]
fn prop_vorp_score_json_roundtrip() {
  let vs = VorpScore::new(0.82, 0.71, 0.93, 0.66).with_justification("probe".to_string());
  let json = serde_json::to_string(&vs).expect("serialize");
  let back: VorpScore = serde_json::from_str(&json).expect("deserialize");
  assert_eq!(back.score, vs.score);
  assert_eq!(back.value_score, vs.value_score);
  assert_eq!(back.obvious_score, vs.obvious_score);
  assert_eq!(back.real_score, vs.real_score);
  assert_eq!(back.possible_score, vs.possible_score);
  assert_eq!(back.justification, vs.justification);
}

// =============================================================================
// §4  Properties — calculate_quality production lane
// =============================================================================

/// OB-LQ-P-31 — A production-shaped interview whose `calculate_quality` overall
/// lands exactly on MINIMUM_GATE passes the gate inclusively and fails one above.
/// Dimension scores pinned to the derived contract values
/// [completeness 60, consistency 90, testability 100, clarity 100, security 0];
/// issue breakdown pinned to 3 Errors + 1 Warning (Consistency).
#[test]
fn prop_exact_minimum_gate_verdict() {
  let answers = boundary_exact_gate_answers();
  let ears = boundary_exact_gate_ears();
  let inv = boundary_exact_gate_inversion();
  let q = calculate_quality(&answers, &ears, &inv).expect("boundary interview must succeed");

  assert_eq!(
    q.overall, MINIMUM_GATE,
    "overall must land exactly on the gate"
  );
  assert!(
    q.passes(MINIMUM_GATE),
    "overall == gate must pass inclusively"
  );
  assert!(
    !q.passes(MINIMUM_GATE + 1),
    "overall == gate must fail one above"
  );

  let dims: Vec<(QualityDimension, u8)> = q
    .dimensions
    .iter()
    .map(|d| (d.dimension, d.score))
    .collect();
  assert_eq!(
    dims,
    vec![
      (QualityDimension::Completeness, 60),
      (QualityDimension::Consistency, 90),
      (QualityDimension::Testability, 100),
      (QualityDimension::Clarity, 100),
      (QualityDimension::Security, 0),
    ],
    "dimension scores must match the derived contract values"
  );

  let errors: Vec<&QualityIssue> = q
    .issues
    .iter()
    .filter(|i| i.severity == IssueSeverity::Error)
    .collect();
  assert_eq!(errors.len(), 3, "expected 3 errors, got {:?}", errors);
  let warnings: Vec<&QualityIssue> = q
    .issues
    .iter()
    .filter(|i| i.severity == IssueSeverity::Warning)
    .collect();
  assert_eq!(warnings.len(), 1, "expected 1 warning, got {:?}", warnings);
  assert_eq!(warnings[0].dimension, QualityDimension::Consistency);

  // The always/never contradiction must be the flagged one.
  assert!(
    warnings[0].message.contains("potential contradictions"),
    "consistency warning must cite contradictions: {:?}",
    warnings[0].message
  );
}

/// OB-LQ-P-32 — Consistency dimension through production: identical values score
/// 100, an always/never pair scores 0 (ratio 100), unrelated values score 100.
#[test]
fn prop_consistency_production_matrix() {
  let mk = |value: &str| Answer {
    step_id: "step".into(),
    value: value.into(),
    timestamp: "2026-12-16T00:00:00Z".into(),
  };
  let inv = InversionControl {
    has_inversion_tests: false,
    inverted_count: 0,
  };

  let identical =
    calculate_quality(&[mk("ship the report"), mk("ship the report")], &[], &inv).unwrap();
  assert_eq!(
    identical
      .get_dimension(QualityDimension::Consistency)
      .unwrap()
      .score,
    100,
    "identical values must not contradict"
  );

  let contradicted = calculate_quality(
    &[
      mk("access is always logged"),
      mk("the system must never backfill"),
    ],
    &[],
    &inv,
  )
  .unwrap();
  assert_eq!(
    contradicted
      .get_dimension(QualityDimension::Consistency)
      .unwrap()
      .score,
    0,
    "always/never pair must drive consistency to 0"
  );

  let unrelated = calculate_quality(&[mk("alpha"), mk("beta")], &[], &inv).unwrap();
  assert_eq!(
    unrelated
      .get_dimension(QualityDimension::Consistency)
      .unwrap()
      .score,
    100,
    "unrelated values must not contradict"
  );
}

/// OB-LQ-P-33 — Testability dimension through production: empty ears score 0
/// with an Error issue; all ears with criteria score 100 with no warnings;
/// one of two scores 50 with a Warning.
#[test]
fn prop_testability_production_matrix() {
  let answers = vec![Answer {
    step_id: "s1".into(),
    value: "do it".into(),
    timestamp: "t".into(),
  }];
  let inv = InversionControl {
    has_inversion_tests: false,
    inverted_count: 0,
  };
  let ears_all = vec![
    EarsRequirementRef {
      id: "q1".into(),
      text: "a".into(),
      has_acceptance_criteria: true,
    },
    EarsRequirementRef {
      id: "q2".into(),
      text: "b".into(),
      has_acceptance_criteria: true,
    },
  ];
  let ears_half = vec![
    EarsRequirementRef {
      id: "q1".into(),
      text: "a".into(),
      has_acceptance_criteria: true,
    },
    EarsRequirementRef {
      id: "q2".into(),
      text: "b".into(),
      has_acceptance_criteria: false,
    },
  ];

  let empty = calculate_quality(&answers, &[], &inv).unwrap();
  assert_eq!(
    empty
      .get_dimension(QualityDimension::Testability)
      .unwrap()
      .score,
    0,
    "empty ears must score 0"
  );
  let empty_errors: Vec<&QualityIssue> = empty
    .get_issues(QualityDimension::Testability)
    .into_iter()
    .filter(|i| i.severity == IssueSeverity::Error)
    .collect();
  assert_eq!(
    empty_errors.len(),
    1,
    "empty ears must raise exactly one Error"
  );

  let full = calculate_quality(&answers, &ears_all, &inv).unwrap();
  assert_eq!(
    full
      .get_dimension(QualityDimension::Testability)
      .unwrap()
      .score,
    100,
    "all ears with criteria must score 100"
  );
  assert!(
    full.get_issues(QualityDimension::Testability).is_empty(),
    "no testability issues expected when every ear has criteria"
  );

  let half = calculate_quality(&answers, &ears_half, &inv).unwrap();
  assert_eq!(
    half
      .get_dimension(QualityDimension::Testability)
      .unwrap()
      .score,
    50,
    "1 of 2 ears with criteria must score 50"
  );
  let half_warnings: Vec<&QualityIssue> = half
    .get_issues(QualityDimension::Testability)
    .into_iter()
    .filter(|i| i.severity == IssueSeverity::Warning)
    .collect();
  assert_eq!(
    half_warnings.len(),
    1,
    "missing criteria must raise a Warning"
  );
}

/// OB-LQ-P-34 — Completeness dimension through production: all five required
/// step-id patterns filled score 100 with no errors; none filled score 0 with
/// exactly five Error issues.
#[test]
fn prop_completeness_production_matrix() {
  let inv = InversionControl {
    has_inversion_tests: false,
    inverted_count: 0,
  };
  let mk = |step_id: &str| Answer {
    step_id: step_id.into(),
    value: "filled".into(),
    timestamp: "t".into(),
  };

  let full = calculate_quality(
    &[
      mk("user_goal"),
      mk("actors"),
      mk("precondition"),
      mk("outcome"),
      mk("acceptance_criteria"),
    ],
    &[],
    &inv,
  )
  .unwrap();
  assert_eq!(
    full
      .get_dimension(QualityDimension::Completeness)
      .unwrap()
      .score,
    100,
    "all five patterns filled must score 100"
  );
  assert!(
    full.get_issues(QualityDimension::Completeness).is_empty(),
    "no completeness issues expected when all patterns are filled"
  );

  let none = calculate_quality(&[mk("unrelated_step")], &[], &inv).unwrap();
  assert_eq!(
    none
      .get_dimension(QualityDimension::Completeness)
      .unwrap()
      .score,
    0,
    "no patterns filled must score 0"
  );
  let errors: Vec<&QualityIssue> = none
    .get_issues(QualityDimension::Completeness)
    .into_iter()
    .filter(|i| i.severity == IssueSeverity::Error)
    .collect();
  assert_eq!(errors.len(), 5, "each missing pattern must raise an Error");
}

/// OB-LQ-P-35 — Clarity dimension through production: three jargon terms score
/// 100 - 15 = 85 with a density warning; four commas score 0 (complex ratio
/// 100) with a complexity warning; clean text scores 100 with no issues.
#[test]
fn prop_clarity_production_matrix() {
  let inv = InversionControl {
    has_inversion_tests: false,
    inverted_count: 0,
  };
  let mk = |value: &str| Answer {
    step_id: "s".into(),
    value: value.into(),
    timestamp: "t".into(),
  };

  let jargon = calculate_quality(&[mk("kubernetes microservice serverless")], &[], &inv).unwrap();
  assert_eq!(
    jargon
      .get_dimension(QualityDimension::Clarity)
      .unwrap()
      .score,
    85,
    "3 jargon terms must cost 15 points"
  );
  let jargon_warnings: Vec<&QualityIssue> = jargon
    .get_issues(QualityDimension::Clarity)
    .into_iter()
    .filter(|i| i.severity == IssueSeverity::Warning)
    .collect();
  assert_eq!(jargon_warnings.len(), 1, "jargon density > 2 must warn");

  let complex = calculate_quality(&[mk("a, b, c, d, e")], &[], &inv).unwrap();
  assert_eq!(
    complex
      .get_dimension(QualityDimension::Clarity)
      .unwrap()
      .score,
    0,
    "4 commas must drive the complex ratio to 100 and the score to 0"
  );
  let complex_warnings: Vec<&QualityIssue> = complex
    .get_issues(QualityDimension::Clarity)
    .into_iter()
    .filter(|i| i.severity == IssueSeverity::Warning)
    .collect();
  assert_eq!(complex_warnings.len(), 1, "complex sentence must warn");

  let clean = calculate_quality(&[mk("plain words here now")], &[], &inv).unwrap();
  assert_eq!(
    clean
      .get_dimension(QualityDimension::Clarity)
      .unwrap()
      .score,
    100,
    "clean text must score 100"
  );
  assert!(
    clean.get_issues(QualityDimension::Clarity).is_empty(),
    "clean text must raise no clarity issues"
  );
}

/// OB-LQ-P-36 — Security dimension through production: two covered areas plus
/// three mentions score 2*30 + 3*2 = 66 with an incomplete warning; full
/// coverage (3 areas, >= 5 mentions) scores 100 with no issues.
#[test]
fn prop_security_production_matrix() {
  let inv = InversionControl {
    has_inversion_tests: false,
    inverted_count: 0,
  };
  let mk = |value: &str| Answer {
    step_id: "s".into(),
    value: value.into(),
    timestamp: "t".into(),
  };

  let partial = calculate_quality(&[mk("login password encrypt")], &[], &inv).unwrap();
  assert_eq!(
    partial
      .get_dimension(QualityDimension::Security)
      .unwrap()
      .score,
    66,
    "authentication + encryption coverage (60) + 3 mentions (6) must score 66"
  );
  let partial_warnings: Vec<&QualityIssue> = partial
    .get_issues(QualityDimension::Security)
    .into_iter()
    .filter(|i| i.severity == IssueSeverity::Warning)
    .collect();
  assert_eq!(
    partial_warnings.len(),
    1,
    "missing validation area must warn"
  );
  assert!(
    partial_warnings[0].message.contains("validation"),
    "incomplete warning must name the missing area: {:?}",
    partial_warnings[0].message
  );

  let full = calculate_quality(
    &[mk(
      "login password encrypt tls validation sanitize escape csrf xss injection",
    )],
    &[],
    &inv,
  )
  .unwrap();
  assert_eq!(
    full
      .get_dimension(QualityDimension::Security)
      .unwrap()
      .score,
    100,
    "full coverage must cap at 100"
  );
  assert!(
    full.get_issues(QualityDimension::Security).is_empty(),
    "full coverage must raise no security issues"
  );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    // ---------- OB-LQ-P-37: degenerate inputs keep every dimension in [0, 100] ----------

    #[test]
    fn prop_calculate_quality_per_dimension_range(
        answers in proptest::collection::vec(arb_answer(), 1..=8),
        ears in proptest::collection::vec(arb_ears_requirement_ref(), 0..=5),
        inv in arb_inversion_control(),
    ) {
        let q = calculate_quality(&answers, &ears, &inv).expect("non-empty answers must succeed");
        prop_assert_eq!(q.dimensions.len(), 5);
        for d in &q.dimensions {
            prop_assert!(
                d.score <= 100,
                "dim {:?} score {} out of range",
                d.dimension, d.score
            );
        }
        prop_assert!(q.overall <= 100, "overall {} out of range", q.overall);
    }
}

// =============================================================================
// §5  Properties — cl-klw f64 specificity boundary band (Q3 = 0.30, Q7 = 0.70)
// =============================================================================

/// OB-LQ-P-38 — The production heuristic lands exactly on the Q3 threshold:
/// six plain words yield specificity == 0.30 (6/20, no boosts), which passes
/// the raw f64 gate inclusively.
#[test]
fn prop_q3_boundary_exact_heuristic() {
  let text = "Six plain words here now today";
  let specificity = calculate_specificity(text);
  assert_eq!(
    specificity, 0.3f64,
    "6/20 must equal the 0.30 literal exactly"
  );
  assert!(
    specificity >= 0.30,
    "exact-threshold text must pass the raw Q3 gate"
  );
}

/// OB-LQ-P-39 — Q3 one-ulp band: the one-ulp-below artifact fails the raw
/// >= 0.30 comparison (cl-klw failure mode) yet rescues to integer 30 and passes
/// the integer gate; the one-ulp-above artifact passes both lanes.
#[test]
fn prop_q3_ulp_band_rescue_divergence() {
  let below = f64::from_bits(0.3f64.to_bits() - 1);
  let above = f64::from_bits(0.3f64.to_bits() + 1);

  assert!(
    below < 0.30,
    "one-ulp-below must sit strictly below the gate"
  );
  assert!(
    above > 0.30,
    "one-ulp-above must sit strictly above the gate"
  );

  // Raw lane: inclusive comparison rejects the artifact.
  assert!(
    !(below >= 0.30),
    "raw gate must reject the one-ulp-below artifact"
  );
  assert!(
    above >= 0.30,
    "raw gate must accept the one-ulp-above artifact"
  );

  // Rescue lane: rounding maps the artifact back to integer 30.
  assert_eq!(
    (below * 100.0).round(),
    30.0,
    "ulp-below artifact must rescue to 30"
  );
  assert_eq!(
    (above * 100.0).round(),
    30.0,
    "ulp-above artifact must rescue to 30"
  );
  assert_eq!(
    (0.3f64 * 100.0).round(),
    30.0,
    "exact threshold must rescue to 30"
  );

  // Integer gate on the rescued value: inclusive pass at 30.
  let ds = DimensionScore::new(QualityDimension::Clarity, 30).unwrap();
  assert!(
    ds.passes(30),
    "rescued integer 30 must pass gate 30 inclusively"
  );
}

/// OB-LQ-P-40 — Q7 one-ulp band: one-ulp-below 0.7 fails the raw >= 0.70 gate
/// yet rescues to integer 70 (round(69.99999999999999) == 70) — the same
/// cl-klw divergence as Q3; one-ulp-above passes both lanes; the exact literal
/// rescues to 70.
#[test]
fn prop_q7_ulp_band_rescue_divergence() {
  let below = f64::from_bits(0.7f64.to_bits() - 1);
  let above = f64::from_bits(0.7f64.to_bits() + 1);

  assert!(
    below < 0.70,
    "one-ulp-below 0.7 must sit strictly below the gate"
  );
  assert!(
    above > 0.70,
    "one-ulp-above 0.7 must sit strictly above the gate"
  );

  // Raw lane rejects the artifact; rescue lane accepts it.
  assert!(
    !(below >= 0.70),
    "raw gate must reject the one-ulp-below artifact"
  );
  assert_eq!(
    (below * 100.0).round(),
    70.0,
    "ulp-below 0.7 must rescue to 70"
  );

  assert!(
    above >= 0.70,
    "raw gate must accept the one-ulp-above artifact"
  );
  assert_eq!(
    (above * 100.0).round(),
    70.0,
    "ulp-above 0.7 must rescue to 70"
  );
  assert_eq!(
    (0.7f64 * 100.0).round(),
    70.0,
    "exact threshold must rescue to 70"
  );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    // ---------- OB-LQ-P-41: raw and rescued gates are both monotone in score ----------

    #[test]
    fn prop_specificity_gates_monotone(s_lo in 0.0f64..=1.0, s_hi in 0.0f64..=1.0) {
        prop_assume!(s_hi >= s_lo);

        // Raw Q3 gate: >= 0.30 is monotone in score.
        if s_lo >= 0.30 {
            prop_assert!(s_hi >= 0.30, "raw Q3 gate dropped: {} -> {}", s_lo, s_hi);
        }

        // Rescued integer gate: round(s * 100) >= 30 is monotone in score.
        let rescue = |s: f64| (s * 100.0).round() >= 30.0;
        if rescue(s_lo) {
            prop_assert!(rescue(s_hi), "rescued gate dropped: {} -> {}", s_lo, s_hi);
        }
    }
}

// =============================================================================
// §6  Properties — exhaustive enum coverage
// =============================================================================

/// OB-LQ-P-42 — Every `QualityDimension` member exercises the full boundary
/// matrix around gates 30 and 70, keeps non-empty metadata, round-trips through
/// JSON, and is preserved by `QualityIssue`.
#[test]
fn prop_quality_dimension_exhaustive() {
  for d in QualityDimension::all() {
    // Boundary matrix around the Q3 integer gate (30).
    assert!(
      DimensionScore::new(*d, 30).unwrap().passes(30),
      "{:?}: 30 must pass gate 30",
      d
    );
    assert!(
      !DimensionScore::new(*d, 29).unwrap().passes(30),
      "{:?}: 29 must fail gate 30",
      d
    );
    assert!(
      DimensionScore::new(*d, 31).unwrap().passes(30),
      "{:?}: 31 must pass gate 30",
      d
    );

    // Boundary matrix around MINIMUM_GATE (70).
    assert!(
      DimensionScore::new(*d, 70).unwrap().passes(MINIMUM_GATE),
      "{:?}: 70 must pass gate 70",
      d
    );
    assert!(
      !DimensionScore::new(*d, 69).unwrap().passes(MINIMUM_GATE),
      "{:?}: 69 must fail gate 70",
      d
    );
    assert!(
      DimensionScore::new(*d, 71).unwrap().passes(MINIMUM_GATE),
      "{:?}: 71 must pass gate 70",
      d
    );

    // Metadata contract.
    assert!(!d.label().is_empty(), "{:?}: label must be non-empty", d);
    assert!(
      !d.description().is_empty(),
      "{:?}: description must be non-empty",
      d
    );

    // JSON round-trip of the variant itself.
    let json = serde_json::to_string(d).expect("serialize");
    let back: QualityDimension = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(back, *d, "{:?}: JSON round-trip lost the variant", d);

    // QualityIssue preserves the variant through JSON.
    let iss = QualityIssue::new(*d, IssueSeverity::Warning, "boundary probe".to_string());
    let json = serde_json::to_string(&iss).expect("serialize");
    let back: QualityIssue = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(
      back.dimension, *d,
      "{:?}: issue JSON round-trip lost the variant",
      d
    );
    assert_eq!(back.severity, IssueSeverity::Warning);
  }
}

/// OB-LQ-P-43 — Every `IssueSeverity` member is preserved by `QualityIssue::new`
/// and survives a JSON round-trip.
#[test]
fn prop_issue_severity_exhaustive() {
  for sev in [
    IssueSeverity::Warning,
    IssueSeverity::Error,
    IssueSeverity::Critical,
  ] {
    let iss = QualityIssue::new(QualityDimension::Clarity, sev, "severity probe".to_string());
    assert_eq!(iss.severity, sev, "{:?}: severity not preserved", sev);
    let json = serde_json::to_string(&iss).expect("serialize");
    let back: QualityIssue = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(
      back.severity, sev,
      "{:?}: severity lost in JSON round-trip",
      sev
    );

    let json = serde_json::to_string(&sev).expect("serialize");
    let back: IssueSeverity = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(
      back, sev,
      "{:?}: severity enum lost in JSON round-trip",
      sev
    );
  }
}

/// OB-LQ-P-44 — Every `QualityError` member is reachable, distinct, and displays
/// a non-empty message. `EmptyAnswers` and `InvalidScore` are driven through
/// production paths; `DimensionFailed` is constructed directly.
#[test]
fn prop_quality_error_exhaustive() {
  let inv = InversionControl {
    has_inversion_tests: false,
    inverted_count: 0,
  };

  // EmptyAnswers via the production empty-input path.
  let empty_err = calculate_quality(&[], &[], &inv).unwrap_err();
  assert!(
    matches!(empty_err, QualityError::EmptyAnswers),
    "empty interview must yield EmptyAnswers, got {:?}",
    empty_err
  );
  assert!(
    !empty_err.to_string().is_empty(),
    "EmptyAnswers Display must be non-empty"
  );

  // InvalidScore via the production out-of-range path (dimension score 101).
  let bad_dim = DimensionScore::new(QualityDimension::Security, 101);
  assert!(bad_dim.is_err(), "dimension score 101 must be rejected");
  let invalid_err = bad_dim.unwrap_err();
  match &invalid_err {
    QualityError::InvalidScore(s) => assert_eq!(
      s.as_str(),
      "101",
      "InvalidScore must cite the rejected value"
    ),
    other => panic!("expected InvalidScore, got {:?}", other),
  };
  assert!(
    invalid_err.to_string().contains("101"),
    "InvalidScore Display must cite the value"
  );

  // InvalidScore via the overall range path.
  let bad_overall = QualityScore::new(101, vec![], vec![]);
  assert!(bad_overall.is_err(), "overall 101 must be rejected");
  assert!(matches!(
    bad_overall.unwrap_err(),
    QualityError::InvalidScore(_)
  ));

  // DimensionFailed constructed directly; distinctness pinned.
  let dim_err = QualityError::DimensionFailed("probe dimension".to_string());
  assert!(
    !dim_err.to_string().is_empty(),
    "DimensionFailed Display must be non-empty"
  );
  assert_ne!(dim_err, empty_err);
  assert_ne!(dim_err, invalid_err);
  assert_ne!(empty_err, invalid_err);
}

// =============================================================================
// §7  Properties — JSON round-trip fidelity
// =============================================================================

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    // ---------- OB-LQ-P-45: QualityScore JSON round-trip ----------

    #[test]
    fn prop_quality_score_json_roundtrip(q in arb_quality_score()) {
        let json = serde_json::to_string(&q).expect("serialize");
        let back: QualityScore = serde_json::from_str(&json).expect("deserialize");
        prop_assert_eq!(q, back);
    }

    // ---------- OB-LQ-P-46: DimensionScore JSON round-trip ----------

    #[test]
    fn prop_dimension_score_json_roundtrip(d in arb_dimension_score()) {
        let json = serde_json::to_string(&d).expect("serialize");
        let back: DimensionScore = serde_json::from_str(&json).expect("deserialize");
        prop_assert_eq!(d, back);
    }

    // ---------- OB-LQ-P-47: QualityIssue JSON round-trip ----------

    #[test]
    fn prop_quality_issue_json_roundtrip(i in arb_quality_issue()) {
        let json = serde_json::to_string(&i).expect("serialize");
        let back: QualityIssue = serde_json::from_str(&json).expect("deserialize");
        prop_assert_eq!(i, back);
    }

    // ---------- OB-LQ-P-48: Answer JSON round-trip ----------

    #[test]
    fn prop_answer_json_roundtrip(a in arb_answer()) {
        let json = serde_json::to_string(&a).expect("serialize");
        let back: Answer = serde_json::from_str(&json).expect("deserialize");
        prop_assert_eq!(a, back);
    }

    // ---------- OB-LQ-P-49: EarsRequirementRef JSON round-trip ----------

    #[test]
    fn prop_ears_requirement_ref_json_roundtrip(e in arb_ears_requirement_ref()) {
        let json = serde_json::to_string(&e).expect("serialize");
        let back: EarsRequirementRef = serde_json::from_str(&json).expect("deserialize");
        prop_assert_eq!(e, back);
    }

    // ---------- OB-LQ-P-50: InversionControl JSON round-trip ----------

    #[test]
    fn prop_inversion_control_json_roundtrip(i in arb_inversion_control()) {
        let json = serde_json::to_string(&i).expect("serialize");
        let back: InversionControl = serde_json::from_str(&json).expect("deserialize");
        prop_assert_eq!(i, back);
    }
}

/// OB-LQ-P-51 — The exact MINIMUM_GATE payload round-trips through serde_json
/// with full fidelity (ties the production verdict to the serializable form).
#[test]
fn prop_exact_gate_payload_json_roundtrip() {
  let q = calculate_quality(
    &boundary_exact_gate_answers(),
    &boundary_exact_gate_ears(),
    &boundary_exact_gate_inversion(),
  )
  .expect("boundary interview must succeed");
  let json = serde_json::to_string(&q).expect("serialize");
  let back: QualityScore = serde_json::from_str(&json).expect("deserialize");
  assert_eq!(q, back, "exact-gate payload must survive serde round-trip");
  assert_eq!(back.overall, MINIMUM_GATE);
  assert!(back.passes(MINIMUM_GATE));
}
