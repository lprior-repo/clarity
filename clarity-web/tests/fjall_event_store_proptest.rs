#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

//! =============================================================================
//! File:         `proofs/fjall_event_store_proptest.rs`
//! Lane:         P (proptest) — primary for the key-encoding + append gates;
//!               store-level tests complement the Verus V-lane specs in
//!               `proofs/fjall_event_store_verus.rs` §8–§9 (PO-V8..PO-V13).
//! Bead:         cl-kse (V-lane), cl-55u (Seq consistency), cl-28r (no impact)
//! Target:       `clarity-web/src/storage/fjall_event_store.rs` (~380 LOC)
//! Plan ref:     `verification-targets.md` §5.2
//! Tool:         proptest 1.10.0 (dev-dependency of clarity-web)
//!
//! Wiring: install as `clarity-web/tests/fjall_event_store_proptest.rs`;
//! run with `cargo test -p clarity-web --test fjall_event_store_proptest`.
//! No production code is modified by this artifact.
//!
//! Scope:
//!   - Key encoding: `event_key` shape (24 bytes = 16-byte sha256 prefix +
//!     8-byte big-endian seq), prefix distinctness across sessions, tie of
//!     `session_key_prefix` to `canonical_sha256`, lexicographic seq order
//!     (the invariant `load_events` relies on), `canonical_sha256` shape.
//!   - Append gates (`append_batch_sync_all` / `append_event_sync_all`):
//!     empty/oversized batch, mixed session, seq gap, fresh-session head
//!     requirement, duplicate seq, u64 boundary conflicts and
//!     `checked_add` overflow.
//!   - `session_page`: limit bounds, cursor validation, newest-first order,
//!     payload nulling, per-session dedup, cursor filtering continuity.
//!
//! Each test cites `fjall_event_store.rs` lines against the production
//! behavior it constrains.
//! =============================================================================

use clarity_web::storage::fjall_event_store::{
  canonical_sha256, event_key, session_key_prefix, EventEnvelope, FjallEventStore, FjallStoreError,
};
use proptest::prelude::*;
use serde_json::json;
use sha2::{Digest, Sha256};

// -----------------------------------------------------------------------------
// Strategies and helpers
// -----------------------------------------------------------------------------

/// Distinct session ids by construction; P-FJ-02 asserts prefix distinctness.
const SESSION_POOL: [&str; 8] = [
  "alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf", "hotel",
];

/// Stamps that round-trip through `chrono::DateTime::parse_from_rfc3339` +
/// `to_rfc3339_opts(AutoSi, true)` unchanged (required by `valid_cursor`,
/// `fjall_event_store.rs:22-33`), same length so lexicographic order equals
/// chronological order for `session_page` cursor comparison.
const STAMP_POOL: [&str; 5] = [
  "2026-01-01T00:00:00Z",
  "2026-02-01T00:00:00Z",
  "2026-03-01T00:00:00Z",
  "2026-04-01T12:30:45Z",
  "2026-05-15T23:59:59Z",
];

fn arb_session() -> impl Strategy<Value = &'static str> {
  proptest::sample::select(SESSION_POOL.to_vec())
}

fn arb_seq() -> impl Strategy<Value = u64> {
  1u64..=4096
}

/// Deterministic envelope for `(session, seq)` at the given stamp.
fn envelope(session: &str, seq: u64, stamp: &str) -> EventEnvelope {
  EventEnvelope {
    session_id: session.to_string(),
    seq,
    event_id: format!("evt-{session}-{seq}"),
    event_type: "InterviewStarted".to_string(),
    payload: json!({ "kind": "session", "seq": seq }),
    created_at: stamp.to_string(),
    idempotency_key: format!("idk-{session}-{seq}"),
    schema_version: "1".to_string(),
    actor: "proptest".to_string(),
    prev_event_hash: None,
    event_hash: None,
  }
}

/// Fresh store in a temp directory (fjall locks the database path).
fn fresh_store() -> (FjallEventStore, tempfile::TempDir) {
  let dir = tempfile::tempdir().unwrap();
  let store = FjallEventStore::open(dir.path()).unwrap();
  (store, dir)
}

fn contiguous_batch(session: &str, from: u64, len: usize) -> Vec<EventEnvelope> {
  (0..len as u64)
    .map(|offset| envelope(session, from + offset, STAMP_POOL[0]))
    .collect()
}

// -----------------------------------------------------------------------------
// Pure key-encoding / hash properties
// -----------------------------------------------------------------------------

proptest! {
  // ---------- P-FJ-01: event_key shape = 16-byte prefix + 8-byte BE seq ----------
  #[test]
  fn prop_event_key_shape(session in arb_session(), seq in arb_seq()) {
    let key = event_key(session, seq);
    let prefix = session_key_prefix(session);
    let be = seq.to_be_bytes();
    prop_assert_eq!(key.len(), 24, "prefix(16) + be_bytes(8) must total 24");
    prop_assert_eq!(&key[..16], prefix.as_slice());
    prop_assert_eq!(&key[16..], be.as_slice());
  }

  // ---------- P-FJ-02: distinct sessions get distinct prefixes; seq injective ----------
  #[test]
  fn prop_key_injectivity(
    i in 0usize..SESSION_POOL.len(),
    j in 0usize..SESSION_POOL.len(),
    seq_a in arb_seq(),
    seq_b in arb_seq(),
  ) {
    prop_assume!(i != j);
    let (s_a, s_b) = (SESSION_POOL[i], SESSION_POOL[j]);
    // sha256 of distinct ids must not collide in the first 16 bytes.
    prop_assert_ne!(session_key_prefix(s_a), session_key_prefix(s_b));
    // Same session, distinct seqs => distinct keys.
    if seq_a != seq_b {
      prop_assert_ne!(event_key(s_a, seq_a), event_key(s_a, seq_b));
    }
  }

  // ---------- P-FJ-03: session_key_prefix ties to canonical_sha256 ----------
  #[test]
  fn prop_prefix_matches_canonical_sha256(session in arb_session()) {
    let prefix = session_key_prefix(session);
    let hex = canonical_sha256(session.as_bytes());
    // canonical_sha256 is "sha256:" + 64 lowercase hex chars; the prefix is
    // the first 16 bytes = hex chars [7..39).
    prop_assert_eq!(hex.len(), 71);
    let expected: Vec<u8> = (7..39)
      .step_by(2)
      .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
      .collect();
    prop_assert_eq!(prefix, expected);
  }

  // ---------- P-FJ-04: canonical_sha256 shape and digest agreement ----------
  #[test]
  fn prop_canonical_sha256_shape(bytes in proptest::collection::vec(any::<u8>(), 0..256)) {
    let hex = canonical_sha256(&bytes);
    prop_assert_eq!(hex.len(), 71, "sha256: (7) + 64 hex chars");
    prop_assert!(hex.starts_with("sha256:"));
    prop_assert!(hex[7..].chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
    prop_assert_eq!(hex, format!("sha256:{:x}", Sha256::digest(&bytes)));
  }

  // ---------- P-FJ-05: event_key lexicographic order equals seq order ----------
  // `load_events` scans the keyspace by prefix in key order; this is the
  // invariant that makes replay order equal sequence order (PO-V9 tie).
  #[test]
  fn prop_event_key_order_follows_seq(session in arb_session(), seq_a in arb_seq(), seq_b in arb_seq()) {
    if seq_a < seq_b {
      prop_assert!(
        event_key(session, seq_a) < event_key(session, seq_b),
        "big-endian seq bytes must order keys identically to u64 seqs"
      );
    }
  }
}

// -----------------------------------------------------------------------------
// Store-level gate tests (deterministic; fresh tempdir per test)
// -----------------------------------------------------------------------------

/// S-01: contiguous batch round-trips in exact sequence order.
/// Constrains `append_with_sync` contiguity loop + `load_events` ordering.
#[test]
fn store_contiguous_batch_roundtrips() {
  let (store, _dir) = fresh_store();
  let batch = contiguous_batch("alpha", 1, 6);
  store.append_batch_sync_all(&batch).unwrap();
  let loaded = store.load_events("alpha").unwrap();
  assert_eq!(loaded.len(), 6);
  for (idx, event) in loaded.iter().enumerate() {
    assert_eq!(
      event.seq,
      idx as u64 + 1,
      "replay order must match seq order"
    );
    assert_eq!(
      event.payload,
      json!({ "kind": "session", "seq": idx as u64 + 1 })
    );
  }
}

/// S-02: empty batch rejected before any head work.
#[test]
fn store_empty_batch_rejected() {
  let (store, _dir) = fresh_store();
  assert_eq!(
    store.append_batch_sync_all(&[]),
    Err(FjallStoreError::InvalidBatch)
  );
}

/// S-03: batch size bounds — 128 accepted, 129 rejected.
#[test]
fn store_batch_size_bounds() {
  let (store_over, _) = fresh_store();
  assert_eq!(
    store_over.append_batch_sync_all(&contiguous_batch("alpha", 1, 129)),
    Err(FjallStoreError::InvalidBatch)
  );
  let (store_ok, _dir) = fresh_store();
  store_ok
    .append_batch_sync_all(&contiguous_batch("alpha", 1, 128))
    .unwrap();
  assert_eq!(store_ok.load_events("alpha").unwrap().len(), 128);
}

/// S-04: mixed session inside one batch rejected.
#[test]
fn store_mixed_session_rejected() {
  let (store, _dir) = fresh_store();
  let batch = vec![
    envelope("alpha", 1, STAMP_POOL[0]),
    envelope("alpha", 2, STAMP_POOL[0]),
    envelope("bravo", 3, STAMP_POOL[0]),
  ];
  assert_eq!(
    store.append_batch_sync_all(&batch),
    Err(FjallStoreError::InvalidBatch)
  );
}

/// S-05: seq gap inside one batch rejected.
#[test]
fn store_seq_gap_rejected() {
  let (store, _dir) = fresh_store();
  let batch = vec![
    envelope("alpha", 1, STAMP_POOL[0]),
    envelope("alpha", 2, STAMP_POOL[0]),
    envelope("alpha", 4, STAMP_POOL[0]),
  ];
  assert_eq!(
    store.append_batch_sync_all(&batch),
    Err(FjallStoreError::InvalidBatch)
  );
}

/// S-06: fresh session must start at seq 1.
#[test]
fn store_fresh_session_requires_seq_one() {
  let (store, _dir) = fresh_store();
  assert_eq!(
    store.append_batch_sync_all(&[envelope("bravo", 3, STAMP_POOL[0])]),
    Err(FjallStoreError::SequenceConflict { received: 3 })
  );
}

/// S-07: a batch continues exactly after the committed head.
#[test]
fn store_continues_after_head() {
  let (store, _dir) = fresh_store();
  store
    .append_event_sync_all(&envelope("alpha", 1, STAMP_POOL[0]))
    .unwrap();
  store
    .append_batch_sync_all(&contiguous_batch("alpha", 2, 2))
    .unwrap();
  let loaded = store.load_events("alpha").unwrap();
  let seqs: Vec<u64> = loaded.iter().map(|e| e.seq).collect();
  assert_eq!(seqs, vec![1, 2, 3]);
}

/// S-08: duplicate seq against an existing head is a conflict.
#[test]
fn store_duplicate_seq_conflicts() {
  let (store, _dir) = fresh_store();
  store
    .append_event_sync_all(&envelope("alpha", 1, STAMP_POOL[0]))
    .unwrap();
  assert_eq!(
    store.append_event_sync_all(&envelope("alpha", 1, STAMP_POOL[0])),
    Err(FjallStoreError::SequenceConflict { received: 1 })
  );
}

/// S-09: u64 boundaries — extreme-seq head conflict, fresh-session extreme
/// conflict, and `checked_add` overflow past `u64::MAX` inside a batch.
#[test]
fn store_u64_boundaries() {
  let (store, _dir) = fresh_store();
  store
    .append_batch_sync_all(&contiguous_batch("alpha", 1, 128))
    .unwrap();
  // Head is 128; a batch starting at MAX-1 fails the head check.
  assert_eq!(
    store.append_batch_sync_all(&[
      envelope("alpha", u64::MAX - 1, STAMP_POOL[0]),
      envelope("alpha", u64::MAX, STAMP_POOL[0]),
    ]),
    Err(FjallStoreError::SequenceConflict {
      received: u64::MAX - 1
    })
  );
  // Fresh session starting at MAX-1: head is None, checked_sub(1) = MAX-2,
  // which matches neither (None, Some(0)) nor the (Some(head), ..) arm.
  assert_eq!(
    store.append_batch_sync_all(&[envelope("beta", u64::MAX - 1, STAMP_POOL[0])]),
    Err(FjallStoreError::SequenceConflict {
      received: u64::MAX - 1
    })
  );
  // Fresh session whose batch overflows checked_add past u64::MAX:
  // offsets 0,1,2 relative to first seq MAX-1 give MAX-1, MAX, None.
  // The contiguity loop runs before the head gate, so this isolates the
  // overflow: item.seq 1 != None => InvalidBatch.
  let batch_overflow = vec![
    envelope("gamma", u64::MAX - 1, STAMP_POOL[0]),
    envelope("gamma", u64::MAX, STAMP_POOL[0]),
    envelope("gamma", 1, STAMP_POOL[0]),
  ];
  assert_eq!(
    store.append_batch_sync_all(&batch_overflow),
    Err(FjallStoreError::InvalidBatch)
  );
  // A successful small batch followed by an extreme-seq batch: the head
  // gate rejects the jump from 2 to MAX-1.
  let (store2, _) = fresh_store();
  store2
    .append_batch_sync_all(&[
      envelope("epsilon", 1, STAMP_POOL[0]),
      envelope("epsilon", 2, STAMP_POOL[0]),
    ])
    .unwrap();
  assert_eq!(
    store2.load_events("epsilon").unwrap().len(),
    2,
    "the (None, Some(0)) head arm accepts a fresh seq-1 batch"
  );
  assert_eq!(
    store2.append_batch_sync_all(&[
      envelope("epsilon", u64::MAX - 1, STAMP_POOL[0]),
      envelope("epsilon", u64::MAX, STAMP_POOL[0]),
    ]),
    Err(FjallStoreError::SequenceConflict {
      received: u64::MAX - 1
    })
  );
}

/// S-10: `session_page` limit bounds.
#[test]
fn store_page_limit_bounds() {
  let (store, _dir) = fresh_store();
  store
    .append_event_sync_all(&envelope("alpha", 1, STAMP_POOL[0]))
    .unwrap();
  store
    .append_event_sync_all(&envelope("bravo", 1, STAMP_POOL[1]))
    .unwrap();
  store
    .append_event_sync_all(&envelope("charlie", 1, STAMP_POOL[2]))
    .unwrap();
  assert_eq!(
    store.session_page(0, None),
    Err(FjallStoreError::InvalidPage)
  );
  assert_eq!(
    store.session_page(1001, None),
    Err(FjallStoreError::InvalidPage)
  );
  let (page, next) = store.session_page(1, None).unwrap();
  assert_eq!(page.len(), 1);
  assert_eq!(page[0].session_id, "charlie", "largest cursor stamp wins");
  assert_eq!(next.as_deref(), Some("2026-03-01T00:00:00Z/charlie"));
  let (page_all, next_all) = store.session_page(1000, None).unwrap();
  assert_eq!(page_all.len(), 3);
  assert_eq!(next_all, None);
  // Newest-first ordering by cursor string.
  assert_eq!(page_all[0].session_id, "charlie");
  assert_eq!(page_all[1].session_id, "bravo");
  assert_eq!(page_all[2].session_id, "alpha");
}

/// S-11: `session_page` cursor validation.
#[test]
fn store_page_cursor_validation() {
  let (store, _dir) = fresh_store();
  store
    .append_event_sync_all(&envelope("alpha", 1, STAMP_POOL[0]))
    .unwrap();
  assert_eq!(
    store.session_page(10, Some("garbage")),
    Err(FjallStoreError::InvalidPage)
  );
  assert_eq!(
    store.session_page(10, Some("2026-01-01T00:00:00Z/")),
    Err(FjallStoreError::InvalidPage)
  );
  assert_eq!(
    store.session_page(10, Some("2026-01-01T00:00:00+01:00/alpha")),
    Err(FjallStoreError::InvalidPage),
    "non-zero UTC offset must be rejected"
  );
  assert_eq!(
    store.session_page(10, Some("not-a-date/alpha")),
    Err(FjallStoreError::InvalidPage)
  );
  let (page, _) = store
    .session_page(10, Some("2026-02-01T00:00:00Z/zzz"))
    .unwrap();
  assert_eq!(page.len(), 1, "alpha cursor is before the filter");
}

/// S-12: `session_page` dedups to newest-per-session, nulls payloads, and the
/// cursor filter resumes exactly where the previous page stopped.
#[test]
fn store_page_dedup_payload_null_and_cursor_continuity() {
  let (store, _dir) = fresh_store();
  store
    .append_batch_sync_all(&contiguous_batch("alpha", 1, 3))
    .unwrap();
  store
    .append_event_sync_all(&envelope("bravo", 1, STAMP_POOL[1]))
    .unwrap();
  store
    .append_event_sync_all(&envelope("charlie", 1, STAMP_POOL[2]))
    .unwrap();

  let (page, _next) = store.session_page(1000, None).unwrap();
  assert_eq!(page.len(), 3);
  assert_eq!(page[0].session_id, "charlie");
  assert_eq!(page[1].session_id, "bravo");
  assert_eq!(page[2].session_id, "alpha");
  assert_eq!(page[2].seq, 3, "only the newest event per session survives");
  for event in &page {
    assert_eq!(
      event.payload,
      serde_json::Value::Null,
      "payloads must be stripped"
    );
  }
  // Cursor continuity: filtering strictly before bravo's cursor yields alpha.
  let (filtered, _) = store
    .session_page(1000, Some("2026-02-01T00:00:00Z/bravo"))
    .unwrap();
  assert_eq!(filtered.len(), 1);
  assert_eq!(filtered[0].session_id, "alpha");
  assert_eq!(filtered[0].seq, 3);
  // Page-of-1 keeps the newest stamp; its cursor resumes the next page.
  let (first, next_cursor) = store.session_page(1, None).unwrap();
  assert_eq!(first.len(), 1);
  assert_eq!(first[0].session_id, "charlie");
  assert_eq!(next_cursor.as_deref(), Some("2026-03-01T00:00:00Z/charlie"));
  let (rest, _) = store.session_page(1000, next_cursor.as_deref()).unwrap();
  assert_eq!(rest.len(), 2);
  assert_eq!(rest[0].session_id, "bravo");
  assert_eq!(rest[1].session_id, "alpha");
}
