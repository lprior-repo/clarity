// =============================================================================
// File:         proofs/scoring_proptest.rs (installed copy: clarity-web/tests/scoring_proptest.rs)
// Lane:         proptest (P) — boundary table + divergence windows
// Target:       clarity-web/src/server.rs              (calculate_specificity, validate_antithesis gate)
//               clarity-web/src/domain/assessment.rs   (VorpScore::passes: mean >= 0.75 && weakest >= 0.70)
//               clarity-web/src/kirk/progressive_discover.rs (VorpValidation::passes overall >= 0.7,
//                                                              AntithesisValidation::passes_quality_gate >= 0.7)
// Task:         cl-klw boundary proptest — assessment scoring gate
// =============================================================================
// Boundary values pinned (empirical, verified on this tree):
//   * 0.3                    — specificity gate boundary (server validate_antithesis: >= 0.3).
//   * 0.299999999999999988    — decimal artifact of f64(0.3); bits == 0x3fd3333333333333,
//                               parses to exactly f64(0.3), must NOT fail the gate.
//   * 0.30000000000000004     — exactly 1 ulp above 0.3 (0x3fd3333333333334), must pass.
//   * 0.7                     — Vorp dimension-floor / overall / antithesis gate boundary.
//
// Contract pinned:
//   1. Gate decision == rounded comparison (format!("{:.4}") then >= threshold) outside the
//      decimal-rounding divergence windows [0.29995, f64(0.3)) and [0.69995, f64(0.7)).
//   2. Inside each divergence window the raw f64 gate's actual behavior is pinned (raw fails
//      where the rounded comparison passes — the artifact class F64Rounding is fixing).
//   3. Boundary inclusivity: >= semantics at the exact boundary bits for every gate.
//   4. Emitted scores are clean: serde shortest-round-trip forms ("0.3", never the 52-digit
//      expansion), bit-exact round-trips, and calculate_specificity's arithmetic reproduced
//      bit-for-bit.
// =============================================================================

#![allow(
  clippy::unwrap_used,
  clippy::expect_used,
  clippy::panic,
  clippy::float_cmp
)]

use clarity_web::domain::assessment::VorpScore;
use clarity_web::kirk::progressive_discover::{AntithesisValidation, VorpValidation};
use clarity_web::server::calculate_specificity;
use proptest::prelude::*;

const GATE_SPECIFICITY: f64 = 0.3;
const GATE_DIMENSION: f64 = 0.7;
const BITS_0_3: u64 = 0x3fd3333333333333;
const BITS_0_3_1_ULP: u64 = 0x3fd3333333333334;
const BITS_0_7: u64 = 0x3fe6666666666666;

fn bits(x: f64) -> u64 {
  x.to_bits()
}

fn from_bits(b: u64) -> f64 {
  f64::from_bits(b)
}

/// Decimal rounding the server.rs validate_antithesis gate applies before comparing.
fn round4(x: f64) -> f64 {
  format!("{:.4}", x).parse::<f64>().unwrap_or(x)
}

/// Bit-exact mirror of calculate_specificity's arithmetic: base words/20 capped at 20
/// tokens, +0.15 per digit group, +0.1 per specific term, floored at 1.0. Boosts only
/// apply when at least one token exists (empty text yields 0.0 with no boosts).
fn expected_specity(word_count: usize, digits: bool, term: bool) -> f64 {
  let bounded = word_count.min(20);
  let mut s = f64::from(u8::try_from(bounded).unwrap()) / 20.0;
  if digits {
    s += 0.15;
  }
  if term {
    s += 0.1;
  }
  s.min(1.0)
}

fn spec_text(word_count: usize, digits: bool, term: bool) -> String {
  let mut tokens: Vec<String> = (0..word_count).map(|i| format!("tok{i}")).collect();
  if term && !tokens.is_empty() {
    tokens[0] = "because".to_string();
  }
  if digits && !tokens.is_empty() {
    let last = tokens.len() - 1;
    tokens[last] = format!("{}42x", tokens[last]);
  }
  tokens.join(" ")
}

#[test]
fn boundary_literals_have_exact_f64_landscape() {
  let three = 0.3_f64;
  let artifact = 0.299999999999999988_f64;
  let above = 0.30000000000000004_f64;
  // The artifact literal parses to exactly f64(0.3) — same bits, no distinct value.
  assert_eq!(bits(artifact), BITS_0_3);
  assert_eq!(bits(artifact), bits(three));
  // The above literal is genuinely distinct: exactly one ulp over 0.3.
  assert_eq!(bits(above), BITS_0_3_1_ULP);
  assert_eq!(bits(above), bits(three) + 1);
  // The heuristic's own division lands on the same bits.
  assert_eq!(bits(6.0 / 20.0), BITS_0_3);
  // All four named boundary values agree with the rounded comparison at 0.3.
  assert_eq!(bits(round4(three)), BITS_0_3);
  assert_eq!(bits(round4(artifact)), BITS_0_3);
  assert_eq!(bits(round4(above)), BITS_0_3);
  assert_eq!(bits(round4(0.7_f64)), BITS_0_7);
}

#[test]
fn specificity_gate_boundary_is_inclusive_and_rounding_agrees() {
  // 6 words, no digits, no terms: 6/20 lands exactly on f64(0.3) — the boundary itself.
  let s6 = calculate_specificity("alpha beta gamma delta epsilon zeta");
  assert_eq!(bits(s6), BITS_0_3);
  assert!(s6 >= GATE_SPECIFICITY); // raw gate passes at the boundary (inclusive)
  assert!(round4(s6) >= GATE_SPECIFICITY); // rounded gate agrees
  assert_eq!(s6 >= GATE_SPECIFICITY, round4(s6) >= GATE_SPECIFICITY);

  // 5 words: 0.25 exactly, both comparisons fail consistently.
  let s5 = calculate_specificity("alpha beta gamma delta epsilon");
  assert_eq!(bits(s5), bits(0.25));
  assert!(!(s5 >= GATE_SPECIFICITY));
  assert_eq!(s5 >= GATE_SPECIFICITY, round4(s5) >= GATE_SPECIFICITY);

  // 10 tokens + digits + "because": 0.5 + 0.15 + 0.1 == f64(0.75) exactly.
  let s10 =
    calculate_specificity("alpha1 beta2 gamma3 delta4 epsilon5 zeta6 eta7 theta8 because9 iota10");
  assert_eq!(bits(s10), bits(0.75));
  assert!(s10 >= GATE_SPECIFICITY);
  assert_eq!(s10 >= GATE_SPECIFICITY, round4(s10) >= GATE_SPECIFICITY);
}

#[test]
fn specificity_is_monotone_in_word_count() {
  let mut prev = calculate_specificity("");
  for w in 1..=25 {
    let s = calculate_specificity(&spec_text(w, false, false));
    assert!(
      s >= prev,
      "spec must be non-decreasing in word count: {prev} -> {s}"
    );
    prev = s;
  }
}
#[test]
fn vorp_dimension_floor_boundary_is_inclusive() {
  // Weakest dimension == f64(0.7) exactly: floor >= 0.70 passes (inclusive).
  let v = VorpScore::new(GATE_DIMENSION, 0.85, 0.85, 0.85);
  assert_eq!(bits(v.weakest_dimension().1), BITS_0_7);
  assert!(v.passes());
  assert_eq!(v.passes(), round4(GATE_DIMENSION) >= GATE_DIMENSION);

  // One ulp below the floor: fails.
  let v_below = VorpScore::new(from_bits(BITS_0_7 - 1), 0.85, 0.85, 0.85);
  assert!(!v_below.passes());
  assert_eq!(bits(v_below.weakest_dimension().1), BITS_0_7 - 1);

  // Mean gate at exactly 0.75: 0.75 x 4 mean == f64(0.75) exactly -> passes
  // (mean >= 0.75 inclusive, weakest 0.75 >= 0.70).
  let v_mean = VorpScore::new(0.75, 0.75, 0.75, 0.75);
  assert_eq!(bits(v_mean.score), bits(0.75));
  assert!(v_mean.passes());

  // Mean inside the divergence window [0.74995, 0.75): raw gate fails where the
  // rounded comparison passes. Mean == 0.749975 exactly (weakest 0.7499 >= 0.70).
  let v_window = VorpScore::new(0.7499, 0.75, 0.75, 0.75);
  assert!(!v_window.passes());
  assert!(round4(v_window.score) >= 0.75);

  // Dimension-floor divergence window: raw fails just below 0.70 where rounded passes.
  let v_div = VorpScore::new(0.69996, 0.85, 0.85, 0.85);
  assert!(!v_div.passes());
  assert!(round4(v_div.weakest_dimension().1) >= GATE_DIMENSION);
}

#[test]
fn vorp_overall_gate_boundary_is_inclusive() {
  let vv = VorpValidation::new(
    GATE_DIMENSION,
    GATE_DIMENSION,
    GATE_DIMENSION,
    GATE_DIMENSION,
  );
  assert_eq!(bits(vv.overall_score), BITS_0_7);
  assert!(vv.passes());
  assert_eq!(vv.passes(), round4(vv.overall_score) >= GATE_DIMENSION);
}

#[test]
fn antithesis_gate_boundary_is_inclusive() {
  let at = AntithesisValidation::new(GATE_DIMENSION, vec![], true);
  assert!(at.passes_quality_gate());
  assert_eq!(
    at.passes_quality_gate(),
    round4(GATE_DIMENSION) >= GATE_DIMENSION
  );

  let at_below = AntithesisValidation::new(from_bits(BITS_0_7 - 1), vec![], false);
  assert!(!at_below.passes_quality_gate());

  let at_69 = AntithesisValidation::new(0.69, vec![], false);
  assert!(!at_69.passes_quality_gate());
  assert_eq!(at_69.passes_quality_gate(), round4(0.69) >= GATE_DIMENSION);
}

#[test]
fn emitted_scores_are_clean_shortest_roundtrip_forms() {
  let three = 0.3_f64;
  let artifact = 0.299999999999999988_f64;
  let above = 0.30000000000000004_f64;

  // f64(0.3) and its decimal artifact both emit as "0.3" — no long-form leak.
  assert_eq!(serde_json::to_string(&three).unwrap(), "0.3");
  assert_eq!(serde_json::to_string(&artifact).unwrap(), "0.3");
  // One ulp above is a genuinely distinct value: emits in shortest round-trip form.
  assert_eq!(
    serde_json::to_string(&above).unwrap(),
    "0.30000000000000004"
  );
  let above_back: f64 = serde_json::from_str(&serde_json::to_string(&above).unwrap()).unwrap();
  assert_eq!(bits(above_back), bits(above));
  assert_eq!(serde_json::to_string(&0.7_f64).unwrap(), "0.7");

  // VorpScore mean of four f64(0.3) values lands exactly on f64(0.3) and emits cleanly.
  let v = VorpScore::new(three, three, three, three);
  assert_eq!(bits(v.score), BITS_0_3);
  let json = serde_json::to_string(&v).unwrap();
  assert!(json.contains("\"score\":0.3,"));
  assert!(!json.contains("299999999999999988"));
}

#[test]
fn risks_triple_mean_gate_agrees_with_rounded_comparison() {
  // Three questions straddling the floor: one lands exactly on f64(0.3) (boundary,
  // inclusive), two land on f64(0.75) exactly (0.5 base + 0.15 digits + 0.1 term).
  let s_floor = calculate_specificity("alpha beta gamma delta epsilon zeta");
  let s_hi1 =
    calculate_specificity("alpha1 beta2 gamma3 delta4 epsilon5 zeta6 eta7 theta8 because9 iota10");
  let s_hi2 =
    calculate_specificity("one1 two2 three3 four4 five5 six6 seven7 eight8 nine9 because10");
  assert_eq!(bits(s_floor), BITS_0_3);
  assert_eq!(bits(s_hi1), bits(0.75));
  assert_eq!(bits(s_hi2), bits(0.75));

  // Floor gate (all >= 0.30): boundary inclusive -> passes.
  assert!(s_floor >= GATE_SPECIFICITY);
  // Mean gate (>= 0.60): (0.3 + 0.75 + 0.75)/3 ~= 0.6000000000000001 -> passes, and the
  // rounded comparison agrees.
  let mean = (s_floor + s_hi1 + s_hi2) / 3.0;
  assert!(mean >= 0.60);
  assert_eq!(mean >= 0.60, round4(mean) >= 0.60);
}

proptest! {
  /// calculate_specificity's arithmetic is bit-exactly reproducible, its >= 0.3 gate
  /// agrees with the rounded comparison outside the divergence window
  /// [0.29995, f64(0.3)), and inside that window the raw gate's actual behavior is
  /// pinned (raw fails, rounded passes).
  #[test]
  fn prop_specificity_gate_matches_rounded_comparison(
    word_count in 0usize..=25,
    digits in any::<bool>(),
    term in any::<bool>(),
  ) {
    let text = spec_text(word_count, digits, term);
    let spec = calculate_specificity(&text);
    let eff_digits = digits && word_count > 0;
    let eff_term = term && word_count > 0;
    prop_assert_eq!(bits(spec), bits(expected_specity(word_count, eff_digits, eff_term)));
    prop_assert!((0.0..=1.0).contains(&spec));

    let raw = spec >= GATE_SPECIFICITY;
    let rounded = round4(spec) >= GATE_SPECIFICITY;
    if spec >= from_bits(BITS_0_3) || spec < 0.29995 {
      prop_assert_eq!(raw, rounded);
    } else {
      // Divergence window [0.29995, f64(0.3)): raw fails, rounded passes.
      prop_assert!(!raw);
      prop_assert!(rounded);
    }
  }

  /// VorpScore dimension floor: the gate is `weakest >= 0.70` on raw f64. Boundary
  /// inclusivity pinned at exact f64(0.7) bits; agreement with the rounded comparison
  /// pinned outside the divergence window [0.69995, f64(0.7)).
  #[test]
  fn prop_vorp_dimension_floor_matches_rounded_comparison(
    dim in prop_oneof![
      (BITS_0_7 - 6..=BITS_0_7 + 6).prop_map(from_bits),
      (699950_i32..=700050).prop_map(|j| 0.69995 + f64::from(j) / 1e6),
    ],
  ) {
    let v = VorpScore::new(dim, 0.85, 0.85, 0.85);
    // Mean (dim + 3*0.85)/4 >= 0.8124 > 0.75 always, so passes() hinges on the floor.
    prop_assert_eq!(v.passes(), dim >= GATE_DIMENSION);
    // Clamp is identity in [0, 1]: the weakest dimension carries dim's exact bits.
    prop_assert_eq!(bits(v.weakest_dimension().1), bits(dim));

    let rounded = round4(dim) >= GATE_DIMENSION;
    if dim >= GATE_DIMENSION {
      prop_assert!(rounded); // at/above boundary: both pass
    } else if rounded {
      // Divergence window: raw fails, rounded would pass.
      prop_assert!(!v.passes());
      prop_assert!(dim >= 0.69994); // window starts at the decimal rounding grid
    } else {
      prop_assert!(!v.passes()); // below window: both fail
    }
  }

  /// Antithesis gate: `score >= 0.7` on raw f64 with the same boundary/divergence pins.
  #[test]
  fn prop_antithesis_gate_matches_rounded_comparison(
    score in prop_oneof![
      (BITS_0_7 - 6..=BITS_0_7 + 6).prop_map(from_bits),
      (699950_i32..=700050).prop_map(|j| 0.69995 + f64::from(j) / 1e6),
    ],
  ) {
    let gate = AntithesisValidation::new(score, vec![], true).passes_quality_gate();
    prop_assert_eq!(gate, score >= GATE_DIMENSION);

    let rounded = round4(score) >= GATE_DIMENSION;
    if score >= GATE_DIMENSION {
      prop_assert!(rounded);
    } else if rounded {
      prop_assert!(!gate);
      prop_assert!(score >= 0.69994);
    } else {
      prop_assert!(!gate);
    }
  }

  /// Emitted scores are clean: serde shortest-round-trip forms round-trip bit-exactly,
  /// exact f64(0.3) never leaks its long decimal form, and the 1-ulp-above artifact
  /// survives as a distinct value with its own shortest form.
  #[test]
  fn prop_emitted_scores_roundtrip_cleanly(
    score in prop_oneof![
      Just(0.3_f64),
      Just(0.299999999999999988_f64),
      Just(0.30000000000000004_f64),
      Just(0.7_f64),
      (BITS_0_3 - 4..=BITS_0_3 + 4).prop_map(from_bits),
      (299950_i32..=300050).prop_map(|j| 0.29995 + f64::from(j) / 1e6),
    ],
  ) {
    let json = serde_json::to_string(&score).unwrap();
    let back: f64 = serde_json::from_str(&json).unwrap();
    prop_assert_eq!(bits(back), bits(score));

    if bits(score) == BITS_0_3 {
      prop_assert_eq!(json.as_str(), "0.3"); // clean shortest form, no artifact leak
    }
    if bits(score) == BITS_0_3_1_ULP {
      prop_assert_eq!(json.as_str(), "0.30000000000000004");
    }
    // Gate stability under round-trip.
    prop_assert_eq!(score >= GATE_SPECIFICITY, back >= GATE_SPECIFICITY);

    // Struct emission: the score field round-trips bit-exactly, and an exact f64(0.3)
    // score emits as "0.3" inside the struct — never the long form.
    let v = VorpScore::new(score, score, score, score);
    let v_json = serde_json::to_string(&v).unwrap();
    let v_back: VorpScore = serde_json::from_str(&v_json).unwrap();
    prop_assert_eq!(bits(v_back.score), bits(v.score));
    if bits(v.score) == BITS_0_3 {
      prop_assert!(v_json.contains("\"score\":0.3,"));
      prop_assert!(!v_json.contains("299999999999999988"));
    }
  }
}
