#![allow(
  clippy::unwrap_used,
  clippy::expect_used,
  clippy::panic,
  clippy::float_cmp,
  clippy::needless_collect,
  clippy::unnecessary_debug_formatting,
  clippy::match_same_arms,
  clippy::option_if_let_else,
  clippy::suspicious_else_formatting,
  clippy::manual_let_else,
  clippy::match_wild_err_arm,
  clippy::match_like_matches_macro
)]
//! Red Queen Adversarial Testing for Intent Module
//!
//! These tests attempt to break the gap and conflict invariants through:
//! 1. Serde deserialization attacks (constructing invalid states via JSON)
//! 2. Edge cases (empty strings, unicode, boundary values)
//! 3. Fuzzing (random inputs, malformed data)
//!
//! Gaps and conflicts are flat records (`resolved`/`resolution` and `chosen`).
//! Their invariants are enforced by the `InterviewSession` mutators
//! (`resolve_gap`, `resolve_conflict`), not by the serde layer.

use crate::intent::interview::types::{
  Conflict, ConflictDetectionError, ConflictResolution, Gap, InterviewSession, RustProfile,
};
use crate::intent::validation::rule::Rule;

/// Build a session with one pending gap whose id is `gap_id`.
fn session_with_gap(gap_id: &str) -> InterviewSession {
  let mut session = InterviewSession::new(
    "test".to_string(),
    RustProfile::RustWebService,
    "2026-01-01T00:00:00Z".to_string(),
  );
  session.gaps.push(Gap {
    id: gap_id.to_string(),
    ..Gap::default()
  });
  session
}

/// Build a session with one pending conflict offering `option_count` options.
fn session_with_conflict(option_count: usize) -> InterviewSession {
  let mut session = InterviewSession::new(
    "test".to_string(),
    RustProfile::RustWebService,
    "2026-01-01T00:00:00Z".to_string(),
  );
  session.conflicts.push(Conflict {
    id: "conflict-1".to_string(),
    options: (0..option_count)
      .map(|i| ConflictResolution {
        option: format!("opt{i}"),
        ..ConflictResolution::default()
      })
      .collect(),
    ..Conflict::default()
  });
  session
}

/// Full JSON object for a `Gap`. `resolved` and `resolution` are raw JSON
/// fragments; `extra` is appended verbatim as additional object members.
fn gap_json(resolved: &str, resolution: &str, extra: &str) -> String {
  format!(
    r#"{{"id":"g","field":"f","description":"d","blocking":true,"suggested_default":"","why_needed":"","round":1,"resolved":{resolved},"resolution":{resolution}{extra}}}"#
  )
}

/// Full JSON object for a `Conflict`. `chosen` is a raw JSON fragment.
fn conflict_json(chosen: &str) -> String {
  format!(
    r#"{{"id":"c","between":["a","b"],"description":"d","impact":"i","options":[{{"option":"o","description":"","tradeoffs":"","recommendation":false}}],"chosen":{chosen}}}"#
  )
}

mod serde_attacks {
  use super::*;

  /// A resolved gap with an empty resolution deserializes, because serde does
  /// not validate. `resolve_gap` is the guard that rejects empty text.
  #[test]
  fn gap_serde_allows_empty_resolution_but_session_validates() {
    let gap: Gap = serde_json::from_str(&gap_json("true", "\"\"", "")).unwrap();
    assert!(gap.resolved);
    assert!(gap.resolution.is_empty());

    let mut session = session_with_gap("g");
    assert!(session.resolve_gap("g", "").is_err());
  }

  /// Whitespace-only resolution also deserializes, and the session rejects it.
  #[test]
  fn gap_serde_allows_whitespace_resolution() {
    let gap: Gap = serde_json::from_str(&gap_json("true", "\"   \"", "")).unwrap();
    assert!(gap.resolved);
    assert_eq!(gap.resolution, "   ");

    let mut session = session_with_gap("g");
    assert!(session.resolve_gap("g", "   ").is_err());
  }

  /// A negative chosen index deserializes, and `resolve_conflict` rejects it.
  #[test]
  fn conflict_serde_allows_negative_index() {
    let conflict: Conflict = serde_json::from_str(&conflict_json("-1")).unwrap();
    assert_eq!(conflict.chosen, Some(-1));

    let mut session = session_with_conflict(10);
    assert!(matches!(
      session.resolve_conflict("conflict-1", -1),
      Err(ConflictDetectionError::NegativeOptionIndex(-1))
    ));
  }

  #[test]
  fn conflict_serde_allows_i32_min() {
    let conflict: Conflict = serde_json::from_str(&conflict_json("-2147483648")).unwrap();
    assert_eq!(conflict.chosen, Some(i32::MIN));
  }

  #[test]
  fn conflict_serde_allows_i32_max() {
    let conflict: Conflict = serde_json::from_str(&conflict_json("2147483647")).unwrap();
    assert_eq!(conflict.chosen, Some(i32::MAX));
  }

  /// Malformed gap JSON is rejected by serde.
  #[test]
  fn gap_malformed_json_rejected() {
    let cases = vec![
      r"{}".to_string(),
      r"null".to_string(),
      r#""open""#.to_string(),
      r"[]".to_string(),
      r#"{"id":"g"}"#.to_string(),
      gap_json("\"yes\"", "\"\"", ""),
      gap_json("1", "\"\"", ""),
      gap_json("true", "null", ""),
    ];

    for json in cases {
      let result: Result<Gap, _> = serde_json::from_str(&json);
      assert!(result.is_err(), "Should reject malformed JSON: {json}");
    }
  }

  /// Extra members on a gap are ignored by serde, as documented.
  #[test]
  fn gap_extra_fields_ignored() {
    let json = gap_json("false", "\"\"", ",\"extra\":\"malicious\",\"hack\":true");
    let gap: Gap = serde_json::from_str(&json).unwrap();
    assert!(!gap.resolved);
    assert_eq!(gap.id, "g");
  }

  /// Malformed conflict JSON is rejected by serde.
  #[test]
  fn conflict_malformed_json_rejected() {
    let cases = vec![
      r"{}".to_string(),
      r"null".to_string(),
      r#""pending""#.to_string(),
      conflict_json("\"not a number\""),
      conflict_json("1.5"),
      conflict_json("\"0\""),
    ];

    for json in cases {
      let result: Result<Conflict, _> = serde_json::from_str(&json);
      assert!(result.is_err(), "Should reject malformed JSON: {json}");
    }
  }

  /// Gap serialization round-trips correctly.
  #[test]
  fn gap_roundtrip_serialization() {
    let gap = Gap {
      id: "gap-test".to_string(),
      field: "test_field".to_string(),
      description: "Test gap".to_string(),
      blocking: true,
      suggested_default: "default".to_string(),
      why_needed: "reasons".to_string(),
      round: 1,
      resolved: true,
      resolution: "fixed".to_string(),
    };

    let json = serde_json::to_string(&gap).unwrap();
    let restored: Gap = serde_json::from_str(&json).unwrap();
    assert_eq!(gap, restored);
  }

  /// Conflict serialization round-trips correctly.
  #[test]
  fn conflict_roundtrip_serialization() {
    let conflict = Conflict {
      id: "conflict-test".to_string(),
      between: ("a".to_string(), "b".to_string()),
      description: "test conflict".to_string(),
      impact: "high".to_string(),
      options: vec![ConflictResolution::default()],
      chosen: Some(0),
    };

    let json = serde_json::to_string(&conflict).unwrap();
    let restored: Conflict = serde_json::from_str(&json).unwrap();
    assert_eq!(conflict, restored);
  }
}

// ============================================================================
// PART 2: EDGE CASES
// ============================================================================

mod edge_cases {
  use super::*;

  /// Unicode gap resolutions are accepted when they contain visible text.
  #[test]
  fn gap_unicode_resolution() {
    let unicode_cases = vec![
      "日本語の解決策",
      "решение",
      "🚀 ship it",
      "e\u{0301}",
      "\u{200B}zero-width",
    ];

    for resolution in unicode_cases {
      let mut session = session_with_gap("g");
      assert!(
        session.resolve_gap("g", resolution).is_ok(),
        "Should accept unicode: {resolution:?}"
      );
    }
  }

  /// Empty and whitespace-only gap resolutions are rejected.
  #[test]
  fn gap_empty_and_whitespace_resolution_rejected() {
    let empty_cases = vec!["", " ", "\t", "\n", "\r\n", "   \t  "];

    for resolution in empty_cases {
      let mut session = session_with_gap("g");
      let result = session.resolve_gap("g", resolution);
      assert!(
        result.is_err(),
        "Should reject empty/whitespace: {:?} (len={})",
        resolution,
        resolution.len()
      );
      assert!(
        !session.gaps[0].resolved,
        "Rejected resolve must not mark gap resolved"
      );
    }
  }

  /// Conflict index boundaries against the option count.
  #[test]
  fn conflict_index_boundaries() {
    assert!(session_with_conflict(0)
      .resolve_conflict("conflict-1", 0)
      .is_err());
    assert!(session_with_conflict(1)
      .resolve_conflict("conflict-1", 0)
      .is_ok());
    assert!(session_with_conflict(1)
      .resolve_conflict("conflict-1", 1)
      .is_err());
    assert!(session_with_conflict(1)
      .resolve_conflict("conflict-1", i32::MAX)
      .is_err());
    assert!(session_with_conflict(1)
      .resolve_conflict("conflict-1", -1)
      .is_err());
  }

  /// A resolved gap can be resolved again; the newer text replaces the older.
  #[test]
  fn gap_resolve_twice_replaces_text() {
    let mut session = session_with_gap("g");
    assert!(session.resolve_gap("g", "first").is_ok());
    assert!(session.resolve_gap("g", "second").is_ok());
    assert_eq!(session.gaps[0].resolution, "second");
  }

  /// A conflict cannot be resolved twice.
  #[test]
  fn conflict_double_resolution_rejected() {
    let mut session = session_with_conflict(5);
    assert!(session.resolve_conflict("conflict-1", 0).is_ok());
    assert!(matches!(
      session.resolve_conflict("conflict-1", 1),
      Err(ConflictDetectionError::ConflictAlreadyResolved(_))
    ));
    assert_eq!(session.conflicts[0].chosen, Some(0));
  }

  /// Very long gap resolutions are stored intact.
  #[test]
  fn gap_very_long_resolution() {
    let long_resolution = "x".repeat(1_000_000);
    let mut session = session_with_gap("g");
    assert!(session.resolve_gap("g", &long_resolution).is_ok());
    assert_eq!(session.gaps[0].resolution, long_resolution);
  }

  /// Very long gap IDs are accepted.
  #[test]
  fn session_very_long_gap_id() {
    let long_id = "gap-".to_string() + &"x".repeat(10_000);
    let mut session = session_with_gap(&long_id);

    let result = session.resolve_gap(&long_id, "resolution");
    assert!(result.is_ok());
  }

  /// Profile parsing normalizes case and rejects unicode look-alikes.
  #[test]
  fn profile_unicode_and_case_handling() {
    use std::str::FromStr;

    assert!(
      RustProfile::from_str("RUST-CLI").is_ok(),
      "Profile normalizes case, so 'RUST-CLI' -> 'rust-cli' is accepted"
    );
    assert!(
      RustProfile::from_str("API").is_err(),
      "Bare 'API' is not a profile name"
    );

    let unicode_inputs = vec!["rüst-cli", "rust-cli\u{0301}", "事件"];
    for input in unicode_inputs {
      assert!(
        RustProfile::from_str(input).is_err(),
        "Should reject unicode/unknown profile: {input:?}"
      );
    }
  }

  /// Test numeric edge cases for `Rule::Range`.
  #[test]
  fn rule_range_edge_cases() {
    // NaN and infinity are representable in f64
    let rule = Rule::range(f64::NAN, f64::INFINITY);
    assert_eq!(rule.name(), "range");

    // Negative to positive range
    let rule = Rule::range(f64::MIN, f64::MAX);
    assert_eq!(rule.name(), "range");

    // Reversed range (min > max) - allowed by constructor
    let rule = Rule::range(100.0, 0.0);
    assert_eq!(rule.name(), "range");
  }
}

// ============================================================================
// PART 3: FUZZING-STYLE TESTS
// ============================================================================

mod fuzzing {
  use super::*;

  /// Fuzz gap resolution text; none of these may panic.
  #[test]
  fn fuzz_gap_resolution() {
    for pattern in generate_fuzz_strings() {
      let mut session = session_with_gap("g");
      let blank = pattern.trim().is_empty();
      let result = session.resolve_gap("g", &pattern);
      assert_eq!(
        result.is_err(),
        blank,
        "Blank check mismatch for {pattern:?}"
      );
    }
  }

  /// Fuzz conflict indices against several option counts; none may panic.
  #[test]
  fn fuzz_conflict_resolution() {
    let indices = vec![
      i32::MIN,
      i32::MIN + 1,
      -100,
      -1,
      0,
      1,
      100,
      i32::MAX - 1,
      i32::MAX,
    ];

    // Option counts are bounded by the Vec length, so usize::MAX is unrepresentable.
    let option_counts = vec![0, 1, 2, 100];

    for index in indices {
      for count in &option_counts {
        let mut session = session_with_conflict(*count);
        let result = session.resolve_conflict("conflict-1", index);
        if index < 0 {
          assert!(result.is_err(), "Negative index must be rejected: {index}");
        }
        if usize::try_from(index).map_or(true, |i| i >= *count) {
          assert!(
            result.is_err(),
            "Out-of-range index must be rejected: {index}/{count}"
          );
        }
      }
    }
  }

  /// Fuzz gap JSON; malformed input must fail without panicking.
  #[test]
  fn fuzz_gap_json() {
    let malformed_inputs = vec![
      r"{}}",
      r#"{"id":"#,
      r#"{"resolved":null}"#,
      r#"{"resolved":[]}"#,
      r#"{"resolved":{}}"#,
      r#"{"resolved":123}"#,
      r"[]",
      r#"[{"id":"g"}]"#,
      r#"{"id":"open\""}"#,
      r#"{"id":"open\u0000","resolved":false}"#,
    ];

    for input in malformed_inputs {
      let _ = serde_json::from_str::<Gap>(input);
    }
  }

  /// Fuzz conflict JSON; malformed input must fail without panicking.
  #[test]
  fn fuzz_conflict_json() {
    let malformed_inputs = vec![
      conflict_json("-999999999999"),
      conflict_json("0.1"),
      conflict_json("\"0\""),
      conflict_json("1e10"),
      conflict_json("0x10"),
      conflict_json("[0]"),
    ];

    for input in malformed_inputs {
      let _ = serde_json::from_str::<Conflict>(&input);
    }
  }

  /// Generate various fuzz strings.
  fn generate_fuzz_strings() -> Vec<String> {
    vec![
      // Empty and whitespace
      String::new(),
      " ".to_string(),
      "\t\n\r".to_string(),
      // Unicode edge cases (surrogates are not representable in Rust strings)
      "\u{0000}".to_string(),
      "\u{FFFD}".to_string(),
      "\u{FFFF}".to_string(),
      "\u{10FFFF}".to_string(),
      // Long strings
      "x".repeat(10000),
      // Special patterns
      "\\n\\r\\t".to_string(),
      "\"quoted\"".to_string(),
      "line1\nline2\nline3".to_string(),
      // Potential injection patterns
      "<script>alert(1)</script>".to_string(),
      "'; DROP TABLE gaps; --".to_string(),
      "${variable}".to_string(),
      "{{template}}".to_string(),
    ]
  }
}

// ============================================================================
// PART 4: STATE MACHINE INVARIANT TESTS
// ============================================================================

mod state_machine_invariants {
  use super::*;

  /// A gap starts unresolved with no resolution text.
  #[test]
  fn gap_default_is_unresolved() {
    let gap = Gap::default();
    assert!(!gap.resolved);
    assert!(gap.resolution.is_empty());
  }

  /// A conflict starts with no chosen option.
  #[test]
  fn conflict_default_is_pending() {
    let conflict = Conflict::default();
    assert_eq!(conflict.chosen, None);
  }

  /// Resolving a gap sets both the flag and the text.
  #[test]
  fn gap_resolution_sets_flag_and_text() {
    let mut session = session_with_gap("g");
    assert!(session.resolve_gap("g", "test").is_ok());
    assert!(session.gaps[0].resolved);
    assert_eq!(session.gaps[0].resolution, "test");
  }

  /// A rejected resolution leaves an already-resolved gap resolved.
  #[test]
  fn no_unresolve_allowed() {
    let mut session = session_with_gap("g");
    assert!(session.resolve_gap("g", "done").is_ok());
    assert!(session.resolve_gap("g", "").is_err());
    assert!(
      session.gaps[0].resolved,
      "Failed resolve must not clear the flag"
    );
    assert_eq!(session.gaps[0].resolution, "done");
  }
}

// ============================================================================
// PART 5: INTEGRATION-LEVEL ADVERSARIAL TESTS
// ============================================================================

mod integration_attacks {
  use super::*;

  /// Session JSON carrying a resolved gap with empty text still loads, and the
  /// flat fields reflect exactly what was stored.
  #[test]
  fn session_handles_serde_constructed_invalid_state() {
    let json = r#"{
      "id": "test",
      "profile": "rust-web-service",
      "created_at": "2026-01-01",
      "updated_at": "2026-01-01",
      "stage": "discovery",
      "rounds_completed": 0,
      "answers": [],
      "gaps": [{
        "id": "gap-1",
        "field": "test",
        "description": "test",
        "blocking": true,
        "suggested_default": "",
        "why_needed": "",
        "round": 1,
        "resolved": true,
        "resolution": ""
      }],
      "conflicts": [],
      "raw_notes": "",
      "current_phase": 1,
      "completed_phases": []
    }"#;

    let session: InterviewSession = serde_json::from_str(json).unwrap();
    assert!(session.gaps[0].resolved);
    assert_eq!(session.gaps[0].resolution, "");
  }

  /// Session JSON with an out-of-range chosen index still loads as stored.
  #[test]
  fn session_handles_serde_constructed_negative_index() {
    let json = r#"{
      "id": "test",
      "profile": "rust-web-service",
      "created_at": "2026-01-01",
      "updated_at": "2026-01-01",
      "stage": "discovery",
      "rounds_completed": 0,
      "answers": [],
      "gaps": [],
      "conflicts": [{
        "id": "conflict-1",
        "between": ["a", "b"],
        "description": "test",
        "impact": "test",
        "options": [
          {"option": "opt1", "description": "", "tradeoffs": "", "recommendation": false}
        ],
        "chosen": -999
      }],
      "raw_notes": "",
      "current_phase": 1,
      "completed_phases": []
    }"#;

    let session: InterviewSession = serde_json::from_str(json).unwrap();
    assert_eq!(session.conflicts[0].chosen, Some(-999));
  }

  /// Completely invalid session JSON fails gracefully.
  #[test]
  fn session_invalid_json_rejected() {
    let invalid_cases = vec![
      r#"{"id": null}"#,
      r#"{"profile": "invalid_profile"}"#,
      r#"{"stage": "unknown_stage"}"#,
      r#"{"rounds_completed": -1}"#,
      r#"{"answers": "not an array"}"#,
    ];

    for json in invalid_cases {
      let result: Result<InterviewSession, _> = serde_json::from_str(json);
      assert!(result.is_err(), "Should reject: {json}");
    }
  }

  /// Profile serde accepts only the exact canonical kebab-case names.
  #[test]
  fn profile_serde_attacks() {
    for valid in &[
      "rust-cli",
      "rust-library",
      "rust-web-service",
      "rust-async-service",
      "rust-storage",
      "rust-ui",
      "rust-refactor",
    ] {
      let json = format!("\"{valid}\"");
      let result: Result<RustProfile, _> = serde_json::from_str(&json);
      assert!(result.is_ok(), "Should accept profile: {valid}");
    }

    for invalid in &[
      "RUST-CLI",
      "Rust-Cli",
      "rust-cli ",
      " rust-cli",
      "rust-cli\n",
      "invalid",
      "",
      "rust_cli",
    ] {
      let json = format!("\"{invalid}\"");
      let result: Result<RustProfile, _> = serde_json::from_str(&json);
      assert!(result.is_err(), "Should reject profile: {invalid:?}");
    }
  }
}

// ============================================================================
// PART 6: VULNERABILITY SUMMARY TEST
// ============================================================================

mod vulnerability_summary {
  use super::*;

  /// Documents known limitations: serde can build states the mutators would refuse.
  #[test]
  fn documented_limitations() {
    // LIMITATION 1: Serde allows a resolved gap with empty text.
    // MITIGATION: InterviewSession::resolve_gap rejects empty text.
    let gap: Gap = serde_json::from_str(&gap_json("true", "\"\"", "")).unwrap();
    assert!(gap.resolved);
    let mut session = session_with_gap("g");
    assert!(session.resolve_gap("g", "").is_err());

    // LIMITATION 2: Serde allows a negative chosen index.
    // MITIGATION: InterviewSession::resolve_conflict rejects negative indices.
    let conflict: Conflict = serde_json::from_str(&conflict_json("-1")).unwrap();
    assert_eq!(conflict.chosen, Some(-1));
    let mut session = session_with_conflict(10);
    assert!(session.resolve_conflict("conflict-1", -1).is_err());
  }

  /// Every mutation path that changes gap or conflict state is guarded.
  #[test]
  fn all_transitions_guarded() {
    // Gap: unresolved -> resolved (guarded by non-empty text)
    let mut session = session_with_gap("g");
    assert!(session.resolve_gap("g", "valid").is_ok());
    assert!(session_with_gap("g").resolve_gap("g", "").is_err());

    // Conflict: pending -> resolved (guarded by index bounds)
    assert!(session_with_conflict(2)
      .resolve_conflict("conflict-1", 0)
      .is_ok());
    assert!(session_with_conflict(2)
      .resolve_conflict("conflict-1", -1)
      .is_err());
    assert!(session_with_conflict(1)
      .resolve_conflict("conflict-1", 1)
      .is_err());

    // Conflict: resolved -> resolved (forbidden)
    let mut session = session_with_conflict(5);
    assert!(session.resolve_conflict("conflict-1", 0).is_ok());
    assert!(session.resolve_conflict("conflict-1", 1).is_err());
  }
}
