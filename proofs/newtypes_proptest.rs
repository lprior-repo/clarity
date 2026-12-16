//! Property-based tests for `clarity-web/src/domain/newtypes.rs`.
//!
//! | Field | Value |
//! |---|---|
//! | Bead | `cl-0n6` |
//! | Target | `clarity-web/src/domain/newtypes.rs` |
//! | Lane | **P** (proptest) — PO-NT-P-01..P-09 |
//! | Output | `proofs/newtypes_proptest.rs` |
//!
//! # Proptest obligations
//!
//! - PO-NT-P-01: AnswerId boundary (whitespace-only → Err, non-whitespace → Ok verbatim)
//! - PO-NT-P-02: StepId boundary (same as P-01)
//! - PO-NT-P-03: BeadId boundary (same as P-01)
//! - PO-NT-P-04: FromStr(s) ≡ try_from(s.to_string()) for all three ID types
//! - PO-NT-P-05: Timestamp boundary (valid RFC 3339 → Ok, else → Err)
//! - PO-NT-P-06: Timestamp::default().as_str() parses via chrono
//! - PO-NT-P-07: Display round-trip: format!("{}", t) == t.as_str() for all 5 types
//! - PO-NT-P-08: AnswerValue round-trip: new/from/as_str/From impls
//! - PO-NT-P-09: serde_json round-trip for all 5 types
//!
//! # Lint constraints
//!
//! `clarity-web/src/domain/mod.rs` denies `unwrap_used`, `expect_used` at module
//! level. Proptest bodies use `?` or `if let / else` instead of `.unwrap()` to
//! satisfy this constraint. The proptest file lives outside the domain module tree
//! (at `proofs/newtypes_proptest.rs`) to avoid triggering the deny lints during
//! normal compilation of the library.
//!
//! # Wiring note
//!
//! This file lives at `proofs/newtypes_proptest.rs` per the proof-writer brief.
//! To execute it as a `cargo test` integration test, copy or move the file to
//! `clarity-web/tests/newtypes_proptest.rs`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::float_cmp,
    clippy::needless_collect,
    clippy::match_same_arms
)]

use clarity_web::domain::{
    AnswerId, AnswerValue, BeadId, StepId, Timestamp,
};
use proptest::prelude::*;
use std::str::FromStr;

// ============================================================
// Helpers
// ============================================================

fn is_whitespace_only(s: &str) -> bool {
    s.trim().is_empty()
}

// ============================================================
// PO-NT-P-01: AnswerId boundary
// ============================================================

proptest! {
    #[test]
    fn proptest_answer_id_boundary(s in ".*") {
        if is_whitespace_only(&s) {
            // Whitespace-only → Err
            let result = AnswerId::try_from(s.clone());
            prop_assert!(result.is_err(), "AnswerId should reject whitespace-only string: {:?}", s);
        } else {
            // Non-whitespace → Ok with inner verbatim
            let result = AnswerId::try_from(s.clone());
            prop_assert!(result.is_ok(), "AnswerId should accept non-whitespace string: {:?}", s);
            if let Ok(id) = result {
                prop_assert_eq!(id.as_str(), s.as_str(), "AnswerId inner should be verbatim for {:?}", s);
            }
        }
    }
}

// ============================================================
// PO-NT-P-02: StepId boundary
// ============================================================

proptest! {
    #[test]
    fn proptest_step_id_boundary(s in ".*") {
        if is_whitespace_only(&s) {
            let result = StepId::try_from(s.clone());
            prop_assert!(result.is_err(), "StepId should reject whitespace-only string: {:?}", s);
        } else {
            let result = StepId::try_from(s.clone());
            prop_assert!(result.is_ok(), "StepId should accept non-whitespace string: {:?}", s);
            if let Ok(id) = result {
                prop_assert_eq!(id.as_str(), s.as_str(), "StepId inner should be verbatim for {:?}", s);
            }
        }
    }
}

// ============================================================
// PO-NT-P-03: BeadId boundary
// ============================================================

proptest! {
    #[test]
    fn proptest_bead_id_boundary(s in ".*") {
        if is_whitespace_only(&s) {
            let result = BeadId::try_from(s.clone());
            prop_assert!(result.is_err(), "BeadId should reject whitespace-only string: {:?}", s);
        } else {
            let result = BeadId::try_from(s.clone());
            prop_assert!(result.is_ok(), "BeadId should accept non-whitespace string: {:?}", s);
            if let Ok(id) = result {
                prop_assert_eq!(id.as_str(), s.as_str(), "BeadId inner should be verbatim for {:?}", s);
            }
        }
    }
}

// ============================================================
// PO-NT-P-04: FromStr(s) ≡ try_from(s.to_string()) for all three ID types
// ============================================================

proptest! {
    #[test]
    fn proptest_from_str_equivalence_answer_id(s in ".*") {
        let try_result = AnswerId::try_from(s.clone());
        let from_str_result = AnswerId::from_str(&s);
        match (try_result, from_str_result) {
            (Ok(t1), Ok(t2)) => {
                prop_assert_eq!(t1.as_str(), t2.as_str());
            },
            (Err(e1), Err(e2)) => {
                prop_assert_eq!(format!("{:?}", e1), format!("{:?}", e2));
            },
            _ => {
                prop_assert!(false, "try_from and from_str must agree for {:?}", s);
            }
        }
    }
}

proptest! {
    #[test]
    fn proptest_from_str_equivalence_step_id(s in ".*") {
        let try_result = StepId::try_from(s.clone());
        let from_str_result = StepId::from_str(&s);
        match (try_result, from_str_result) {
            (Ok(t1), Ok(t2)) => {
                prop_assert_eq!(t1.as_str(), t2.as_str());
            },
            (Err(e1), Err(e2)) => {
                prop_assert_eq!(format!("{:?}", e1), format!("{:?}", e2));
            },
            _ => {
                prop_assert!(false, "try_from and from_str must agree for {:?}", s);
            }
        }
    }
}

proptest! {
    #[test]
    fn proptest_from_str_equivalence_bead_id(s in ".*") {
        let try_result = BeadId::try_from(s.clone());
        let from_str_result = BeadId::from_str(&s);
        match (try_result, from_str_result) {
            (Ok(t1), Ok(t2)) => {
                prop_assert_eq!(t1.as_str(), t2.as_str());
            },
            (Err(e1), Err(e2)) => {
                prop_assert_eq!(format!("{:?}", e1), format!("{:?}", e2));
            },
            _ => {
                prop_assert!(false, "try_from and from_str must agree for {:?}", s);
            }
        }
    }
}

// ============================================================
// PO-NT-P-05: Timestamp boundary (valid RFC 3339 → Ok, else → Err)
// ============================================================

proptest! {
    #[test]
    fn proptest_timestamp_try_from(s in ".*") {
        let parseable = chrono::DateTime::parse_from_rfc3339(&s).is_ok();
        let result = Timestamp::try_from(s.clone());
        if parseable && !is_whitespace_only(&s) {
            prop_assert!(result.is_ok(), "Timestamp should accept RFC 3339 parseable string: {:?}", s);
            if let Ok(ts) = result {
                prop_assert_eq!(ts.as_str(), s.as_str(), "Timestamp inner should be verbatim for {:?}", s);
            }
        } else {
            prop_assert!(result.is_err(), "Timestamp should reject non-RFC-3339 or whitespace string: {:?}", s);
        }
    }
}

// ============================================================
// PO-NT-P-06: Timestamp::default().as_str() parses via chrono
// ============================================================

proptest! {
    #[test]
    fn proptest_timestamp_default_roundtrip(_i in 0..64) {
        let ts = Timestamp::default();
        let parsed: Result<chrono::DateTime<chrono::Utc>, _> = ts.as_str().parse();
        prop_assert!(parsed.is_ok(), "Timestamp::default().as_str() must parse as RFC 3339: {:?}", ts.as_str());
    }
}

// ============================================================
// PO-NT-P-07: Display round-trip: format!("{}", t) == t.as_str() for all 5 types
// ============================================================

proptest! {
    #[test]
    fn proptest_display_roundtrip_answer_id(s in ".*") {
        if is_whitespace_only(&s) {
            return Ok(());
        }
        let id = AnswerId::try_from(s.clone())?;
        let formatted = format!("{}", id);
        prop_assert_eq!(formatted.as_str(), id.as_str(), "format!() must equal as_str() for AnswerId");
    }
}

proptest! {
    #[test]
    fn proptest_display_roundtrip_step_id(s in ".*") {
        if is_whitespace_only(&s) {
            return Ok(());
        }
        let id = StepId::try_from(s.clone())?;
        let formatted = format!("{}", id);
        prop_assert_eq!(formatted.as_str(), id.as_str(), "format!() must equal as_str() for StepId");
    }
}

proptest! {
    #[test]
    fn proptest_display_roundtrip_bead_id(s in ".*") {
        if is_whitespace_only(&s) {
            return Ok(());
        }
        let id = BeadId::try_from(s.clone())?;
        let formatted = format!("{}", id);
        prop_assert_eq!(formatted.as_str(), id.as_str(), "format!() must equal as_str() for BeadId");
    }
}

proptest! {
    #[test]
    fn proptest_display_roundtrip_timestamp(_i in 0..64) {
        let ts = Timestamp::default();
        let formatted = format!("{}", ts);
        prop_assert_eq!(formatted.as_str(), ts.as_str(), "format!() must equal as_str() for Timestamp");
    }
}

proptest! {
    #[test]
    fn proptest_display_roundtrip_answer_value(s in ".*") {
        let v = AnswerValue::new(s.clone());
        let formatted = format!("{}", v);
        prop_assert_eq!(formatted.as_str(), v.as_str(), "format!() must equal as_str() for AnswerValue");
    }
}

// ============================================================
// PO-NT-P-08: AnswerValue round-trip: new/from/as_str/From impls
// ============================================================

proptest! {
    #[test]
    fn proptest_answer_value_roundtrip(s in ".*") {
        // (a) new(s).as_str() == s.as_str()
        let v = AnswerValue::new(s.clone());
        prop_assert_eq!(v.as_str(), s.as_str(), "AnswerValue::new must preserve string");

        // (b) String::from(AnswerValue::new(s)) == s
        let s2 = std::string::String::from(v.clone());
        prop_assert_eq!(s2.as_str(), s.as_str(), "String::from must extract inner");

        // (c) AnswerValue::from(s.as_str()).as_str() == s.as_str()
        let v2 = AnswerValue::from(s.as_str());
        prop_assert_eq!(v2.as_str(), s.as_str(), "AnswerValue::from(&str) must preserve string");

        // (d) AnswerValue::default().as_str() == ""
        let v_default = AnswerValue::default();
        prop_assert!(v_default.is_empty(), "AnswerValue::default() must be empty");
    }
}

// ============================================================
// PO-NT-P-09: serde_json round-trip for all 5 types
// ============================================================

proptest! {
    #[test]
    fn proptest_serde_roundtrip_answer_id(s in ".*") {
        if is_whitespace_only(&s) {
            return Ok(());
        }
        let id = AnswerId::try_from(s.clone())?;
        let json = serde_json::to_string(&id)?;
        let roundtrip = serde_json::from_str::<AnswerId>(&json)?;
        prop_assert_eq!(roundtrip.as_str(), id.as_str(), "serde_json round-trip must preserve AnswerId");
    }
}

proptest! {
    #[test]
    fn proptest_serde_roundtrip_step_id(s in ".*") {
        if is_whitespace_only(&s) {
            return Ok(());
        }
        let id = StepId::try_from(s.clone())?;
        let json = serde_json::to_string(&id)?;
        let roundtrip = serde_json::from_str::<StepId>(&json)?;
        prop_assert_eq!(roundtrip.as_str(), id.as_str(), "serde_json round-trip must preserve StepId");
    }
}

proptest! {
    #[test]
    fn proptest_serde_roundtrip_bead_id(s in ".*") {
        if is_whitespace_only(&s) {
            return Ok(());
        }
        let id = BeadId::try_from(s.clone())?;
        let json = serde_json::to_string(&id)?;
        let roundtrip = serde_json::from_str::<BeadId>(&json)?;
        prop_assert_eq!(roundtrip.as_str(), id.as_str(), "serde_json round-trip must preserve BeadId");
    }
}

proptest! {
    #[test]
    fn proptest_serde_roundtrip_answer_value(s in ".*") {
        let v = AnswerValue::new(s.clone());
        let json = serde_json::to_string(&v)?;
        let roundtrip = serde_json::from_str::<AnswerValue>(&json)?;
        prop_assert_eq!(roundtrip.as_str(), v.as_str(), "serde_json round-trip must preserve AnswerValue");
    }
}

proptest! {
    #[test]
    fn proptest_serde_roundtrip_timestamp(_i in 0..64) {
        let ts = Timestamp::default();
        let json = serde_json::to_string(&ts)?;
        let roundtrip = serde_json::from_str::<Timestamp>(&json)?;
        prop_assert_eq!(roundtrip.as_str(), ts.as_str(), "serde_json round-trip must preserve Timestamp");
    }
}

// ============================================================
// PO-NT-P-10: Explicit boundary strings for the three ID types.
// Production semantics (newtypes.rs TryFrom impls): `s.trim().is_empty()`
// -> Err(Empty); otherwise the string is stored VERBATIM (no trimming).
// ============================================================

/// Boundary strings exercising both sides of the trim check:
/// empty, pure ASCII whitespace, mixed whitespace, single visible char,
/// padded non-whitespace (must round-trip verbatim), embedded whitespace.
const ID_BOUNDARIES: &[&str] = &[
    "",              // empty -> Err
    " ",              // single space -> Err
    "\t",             // tab only -> Err
    "\n",             // newline only -> Err
    "  \t\r\n  ",     // mixed whitespace -> Err
    "a",              // minimal non-whitespace -> Ok verbatim
    " a ",             // padded -> Ok, stored verbatim with padding intact
    "a\tb",           // embedded whitespace -> Ok verbatim
    "\u{00A0}",       // NBSP: Rust trim() treats it as whitespace -> Err
];

proptest! {
    #[test]
    fn proptest_id_explicit_boundaries(boundary in prop::sample::select(ID_BOUNDARIES)) {
        let s = boundary.to_string();
        let expect_ok = !is_whitespace_only(&s);

        // AnswerId
        let a = AnswerId::try_from(s.clone());
        prop_assert_eq!(a.is_ok(), expect_ok, "AnswerId boundary {:?}: expected ok={}", s, expect_ok);
        if let Ok(id) = a {
            prop_assert_eq!(id.as_str(), s.as_str(), "AnswerId must store verbatim: {:?}", s);
        }

        // StepId
        let st = StepId::try_from(s.clone());
        prop_assert_eq!(st.is_ok(), expect_ok, "StepId boundary {:?}: expected ok={}", s, expect_ok);
        if let Ok(id) = st {
            prop_assert_eq!(id.as_str(), s.as_str(), "StepId must store verbatim: {:?}", s);
        }

        // BeadId
        let b = BeadId::try_from(s.clone());
        prop_assert_eq!(b.is_ok(), expect_ok, "BeadId boundary {:?}: expected ok={}", s, expect_ok);
        if let Ok(id) = b {
            prop_assert_eq!(id.as_str(), s.as_str(), "BeadId must store verbatim: {:?}", s);
        }
    }
}

// ============================================================
// PO-NT-P-11: Explicit Timestamp boundaries.
// Production semantics (newtypes.rs Timestamp TryFrom): trim check first,
// then `chrono::DateTime::parse_from_rfc3339(&s)` on the RAW string;
// success stores `s` verbatim.
// ============================================================

/// (raw string, expected parseability by chrono::parse_from_rfc3339 on raw input)
const TIMESTAMP_BOUNDARIES: &[(&str, bool)] = &[
    // Valid RFC 3339 forms.
    ("2024-01-15T10:30:00Z", true),
    ("2024-01-15T10:30:00+02:00", true),
    ("2024-01-15T10:30:00.123456789Z", true),
    ("1970-01-01T00:00:00Z", true),
    ("2024-12-31T23:59:59.999Z", true),
    // Invalid forms.
    ("2024-13-01T00:00:00Z", false),   // month 13
    ("2024-01-15T10:30:00", false),    // missing offset
    ("2024-01-15 10:30:00Z", true),    // chrono accepts space separator
    ("not-a-timestamp", false),
    ("2024-01-15T10:30:00Zextra", false),
];

proptest! {
    #[test]
    fn proptest_timestamp_explicit_boundaries(tb in prop::sample::select(TIMESTAMP_BOUNDARIES)) {
        let (raw, chrono_ok) = tb;
        let s = raw.to_string();
        // Cross-check our expectation against chrono itself (single source of truth).
        prop_assert_eq!(chrono::DateTime::parse_from_rfc3339(&s).is_ok(), chrono_ok,
            "chrono parse disagreement for {:?}", s);

        let result = Timestamp::try_from(s.clone());
        // Production: trim check passes (non-whitespace), then chrono parse on raw string.
        prop_assert_eq!(result.is_ok(), chrono_ok,
            "Timestamp boundary {:?}: expected ok={}", s, chrono_ok);
        if let Ok(ts) = result {
            prop_assert_eq!(ts.as_str(), s.as_str(), "Timestamp must store verbatim: {:?}", s);
        }
    }
}

/// Whitespace-padded valid RFC 3339: trim check passes (non-empty after trim),
/// but chrono parses the RAW padded string and rejects it -> Err.
/// Pins the exact interaction between the two gates.
proptest! {
    #[test]
    fn proptest_timestamp_whitespace_padded_rejected(pad in prop::sample::select(vec![" ", "\t", "\n", "  ", "\r\n"])) {
        let core = "2024-01-15T10:30:00Z";
        let padded = format!("{pad}{core}{pad}");
        let result = Timestamp::try_from(padded.clone());
        // chrono strict parse of the padded raw string must fail (padded whitespace).
        prop_assert!(chrono::DateTime::parse_from_rfc3339(&padded).is_err(),
            "chrono unexpectedly accepted padded string {:?}", padded);
        prop_assert!(result.is_err(), "Timestamp must reject whitespace-padded RFC3339: {:?}", padded);
    }
}

/// Generation-based boundary: any chrono-formatted RFC 3339 string must be
/// accepted by Timestamp::try_from and stored verbatim.
proptest! {
    #[test]
    fn proptest_timestamp_generated_rfc3339_accepted(
        secs in -62_135_596_800i64..=253_402_300_799i64,
        nanos in 0u32..1_000_000_000,
    ) {
        let dt = chrono::DateTime::from_timestamp(secs, nanos);
        if let Some(dt) = dt {
            let s = dt.to_rfc3339();
            let result = Timestamp::try_from(s.clone());
            prop_assert!(result.is_ok(), "generated RFC3339 must be accepted: {:?}", s);
            if let Ok(ts) = result {
                prop_assert_eq!(ts.as_str(), s.as_str(), "generated RFC3339 must be verbatim: {:?}", s);
                // And it must parse back.
                let reparsed: Result<chrono::DateTime<chrono::FixedOffset>, _> = ts.as_str().parse();
                prop_assert!(reparsed.is_ok(), "verbatim timestamp must re-parse: {:?}", ts.as_str());
            }
        }
    }
}
