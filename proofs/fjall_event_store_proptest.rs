// =============================================================================
// Property-based tests for `clarity-web/src/storage/fjall_event_store.rs`.
//
// | Field        | Value                                                    |
// |--------------|----------------------------------------------------------|
// | Bead         | `cl-kse` (storage test hardening)                         |
// | Lane         | P (proptest) — complements the V (Verus) and K (Kani) specs |
// | Target       | `clarity-web/src/storage/fjall_event_store.rs`            |
// | Installed at | `clarity-web/tests/fjall_event_store_proptest.rs`         |
//
// Obligations (provisional `OB-FJ-P-*` IDs; replace once proof-planner formalizes):
//
// - OB-FJ-P-01: 24-byte event key = 16-byte sha256 session prefix + 8-byte
//   big-endian seq; prefix bytes equal the leading digest bytes of
//   `canonical_sha256`; distinct seqs produce distinct, strictly ordered keys.
// - OB-FJ-P-02: ordering monotonicity across multiple committed batches: raw
//   keys strictly ascending == envelope seq ascending; `load_events` returns
//   the global seq order across batch boundaries.
// - OB-FJ-P-03: batch atomicity boundaries: empty and oversized (>128) batches
//   rejected with zero writes; exact cap accepted; mid-batch gap and mixed
//   session rejected all-or-nothing; stale restart yields SequenceConflict
//   with committed state preserved and contiguous resume still committing.
// - OB-FJ-P-04: crash recovery: a partial batch left on disk plus reopen must
//   yield the exact contiguous prefix with no torn merge; a torn record must
//   surface as `Serialization` with the intact prefix below it intact; appends
//   must continue from the raw head even when a value is torn.
//
// Determinism: fixed case count, fresh tempdir per case, no shared state.
// =============================================================================

#![allow(clippy::unwrap_used, clippy::expect_used)] // proptest shrinking contract

use clarity_web::storage::fjall_event_store::{
  canonical_sha256, event_key, session_key_prefix, EventEnvelope, FjallEventStore, FjallStoreError,
};
use fjall::{Database, KeyspaceCreateOptions, PersistMode};
use proptest::prelude::*;
use serde_json::json;

const BATCH_CAP: usize = 128;

fn envelope(session: &str, seq: u64) -> EventEnvelope {
  EventEnvelope {
    session_id: session.to_string(),
    seq,
    event_id: format!("evt-{seq:06}"),
    event_type: "InterviewStarted".to_string(),
    payload: json!({ "seq": seq }),
    created_at: "2026-06-21T00:00:00Z".to_string(),
    idempotency_key: format!("idem-{seq}"),
    schema_version: "1.0.0".to_string(),
    actor: "Proptest".to_string(),
    prev_event_hash: None,
    event_hash: None,
  }
}

fn hex_digest_bytes(canonical: &str) -> Result<Vec<u8>, std::io::Error> {
  let hex = canonical
    .strip_prefix("sha256:")
    .ok_or_else(|| std::io::Error::other(format!("missing sha256 prefix: {canonical}")))?;
  if hex.len() != 64 {
    return Err(std::io::Error::other(format!("digest hex must be 64 chars, got {}", hex.len())));
  }
  hex.as_bytes()
    .chunks(2)
    .map(|pair| {
      let text =
        std::str::from_utf8(pair).map_err(|error| std::io::Error::other(error.to_string()))?;
      u8::from_str_radix(text, 16).map_err(|error| std::io::Error::other(error.to_string()))
    })
    .collect()
}

fn open_raw_events(dir: &std::path::Path) -> Result<(Database, fjall::Keyspace), fjall::Error> {
  let db = Database::builder(dir).open()?;
  let events = db.keyspace("events", KeyspaceCreateOptions::default)?;
  Ok((db, events))
}

fn raw_prefix_entries(
  events: &fjall::Keyspace,
  prefix: &[u8],
) -> Result<Vec<(Vec<u8>, Vec<u8>)>, fjall::Error> {
  events
    .prefix(prefix.to_vec())
    .map(|guard| {
      let (key, value) = guard.into_inner()?;
      Ok((key.as_ref().to_vec(), value.as_ref().to_vec()))
    })
    .collect()
}

fn strictly_ascending(pairs: &[(Vec<u8>, Vec<u8>)]) -> bool {
  pairs.windows(2).all(|pair| pair[0].0 < pair[1].0)
}

proptest! {
  #![proptest_config(ProptestConfig { cases: 64, ..ProptestConfig::default() })]

  /// OB-FJ-P-01 + OB-FJ-P-02: key shape ties to the canonical digest, and
  /// multi-batch appends preserve strict key/seq ordering across boundaries.
  #[test]
  fn key_shape_and_cross_batch_ordering(
    session in prop_oneof![
      "[ -~]{1,24}",
      "[éüñ漢字]{1,6}",
    ],
    total in 130usize..=200,
    batch_size in 40usize..=BATCH_CAP,
  ) {
    let events: Vec<EventEnvelope> = (1..=u64::try_from(total)?)
      .map(|seq| envelope(&session, seq))
      .collect();
    let batches: Vec<Vec<EventEnvelope>> =
      events.chunks(batch_size).map(|chunk| chunk.to_vec()).collect();
    prop_assert!(batches.len() >= 2, "total exceeds the batch cap, so multiple batches are guaranteed");

    let dir = tempfile::tempdir()?;
    {
      let store = FjallEventStore::open(dir.path())?;
      for batch in &batches {
        store.append_batch_sync_all(batch)?;
      }
    }

    // Key shape: prefix equals the leading digest bytes; key = prefix + BE seq.
    let prefix = session_key_prefix(&session);
    prop_assert_eq!(prefix.len(), 16usize);
    let digest = hex_digest_bytes(&canonical_sha256(session.as_bytes()))?;
    prop_assert_eq!(digest.len(), 32usize);
    prop_assert_eq!(&digest[..16], prefix.as_slice());

    // Raw ordering across batch boundaries must be strictly ascending and
    // match contiguous seqs exactly.
    let entries = {
      let (_raw_db, events_ks) = open_raw_events(dir.path())?;
      raw_prefix_entries(&events_ks, &prefix)?
    };
    prop_assert_eq!(entries.len(), total);
    prop_assert!(strictly_ascending(&entries), "raw keys must strictly increase across batch boundaries");
    for (index, (key, value)) in entries.iter().enumerate() {
      let seq = u64::try_from(index + 1)?;
      prop_assert_eq!(key, &event_key(&session, seq));
      let decoded: EventEnvelope = serde_json::from_slice(value)?;
      prop_assert_eq!(decoded.seq, seq);
      prop_assert_eq!(&decoded.session_id, &session);
    }

    // Store-level load must equal the global seq order.
    let store = FjallEventStore::open(dir.path())?;
    prop_assert_eq!(store.load_events(&session)?, events, "load order must equal global seq order");
  }

  /// OB-FJ-P-03: atomicity boundaries across six generated phases.
  #[test]
  fn batch_atomicity_phases(
    session in "[ -~]{1,24}",
    length in 0usize..=130,
    gap_jump in 2u64..=5,
    stale_offset in 1usize..=10,
  ) {
    // Phase a+b (one store): empty batch, in-cap contiguous batch, oversized.
    let dir = tempfile::tempdir()?;
    let store = FjallEventStore::open(dir.path())?;
    let expected_loaded: Vec<EventEnvelope> = if length == 0 || length > BATCH_CAP {
      Vec::new()
    } else {
      (1..=u64::try_from(length)?)
        .map(|seq| envelope(&session, seq))
        .collect()
    };
    if length == 0 {
      prop_assert_eq!(store.append_batch_sync_all(&[]), Err(FjallStoreError::InvalidBatch));
    } else if length <= BATCH_CAP {
      store.append_batch_sync_all(&expected_loaded)?;
    } else {
      prop_assert_eq!(
        store.append_batch_sync_all(&expected_loaded),
        Err(FjallStoreError::InvalidBatch)
      );
    }
    prop_assert_eq!(store.load_events(&session)?, expected_loaded);
    drop(store);
    let entries = {
      let (_raw_db, events_ks) = open_raw_events(dir.path())?;
      raw_prefix_entries(&events_ks, &session_key_prefix(&session))?
    };
    prop_assert_eq!(entries.len(), expected_loaded.len());
    prop_assert!(strictly_ascending(&entries));
    for (index, (key, _value)) in entries.iter().enumerate() {
      let seq = u64::try_from(index + 1)?;
      prop_assert_eq!(key, &event_key(&session, seq));
    }

    // Phase c: oversized batch (129 > cap) rejected with zero writes.
    let dir = tempfile::tempdir()?;
    let store = FjallEventStore::open(dir.path())?;
    let oversized: Vec<EventEnvelope> = (1..=129).map(|seq| envelope(&session, seq)).collect();
    prop_assert_eq!(store.append_batch_sync_all(&oversized), Err(FjallStoreError::InvalidBatch));
    prop_assert!(store.load_events(&session)?.is_empty());
    drop(store);

    // Phase d: mid-batch gap — all-or-nothing, committed prefix untouched.
    let dir = tempfile::tempdir()?;
    let store = FjallEventStore::open(dir.path())?;
    let committed: Vec<EventEnvelope> = (1..=10).map(|seq| envelope(&session, seq)).collect();
    store.append_batch_sync_all(&committed)?;
    let mut gapped = committed.clone();
    gapped.push(envelope(&session, 10 + gap_jump));
    prop_assert_eq!(store.append_batch_sync_all(&gapped), Err(FjallStoreError::InvalidBatch));
    prop_assert_eq!(store.load_events(&session)?, committed, "gap rejection must not write partial batch");
    drop(store);

    // Phase e: mixed session mid-batch — rejected, both sessions untouched.
    let dir = tempfile::tempdir()?;
    let store = FjallEventStore::open(dir.path())?;
    let foreign = format!("{session}-foreign");
    let mut mixed: Vec<EventEnvelope> = (1..=4).map(|seq| envelope(&session, seq)).collect();
    mixed[2].session_id = foreign.clone();
    prop_assert_eq!(store.append_batch_sync_all(&mixed), Err(FjallStoreError::InvalidBatch));
    prop_assert!(store.load_events(&session)?.is_empty());
    prop_assert!(store.load_events(&foreign)?.is_empty());
    drop(store);

    // Phase f: stale restart — SequenceConflict, state preserved, resume works.
    let dir = tempfile::tempdir()?;
    let store = FjallEventStore::open(dir.path())?;
    let committed: Vec<EventEnvelope> = (1..=10).map(|seq| envelope(&session, seq)).collect();
    store.append_batch_sync_all(&committed)?;
    let stale_start = u64::try_from(stale_offset)?;
    let stale: Vec<EventEnvelope> = (stale_start..stale_start + 3)
      .map(|seq| envelope(&session, seq))
      .collect();
    prop_assert_eq!(
      store.append_batch_sync_all(&stale),
      Err(FjallStoreError::SequenceConflict { received: stale_start })
    );
    prop_assert_eq!(store.load_events(&session)?, committed, "stale rejection must preserve state");
    let next: Vec<EventEnvelope> = (11..=12).map(|seq| envelope(&session, seq)).collect();
    store.append_batch_sync_all(&next)?;
    prop_assert_eq!(store.load_events(&session)?, [committed, next].concat());
  }

  /// OB-FJ-P-04: crash recovery — partial batch leaves the exact contiguous
  /// prefix; a torn tail record fails loudly with the intact prefix preserved.
  #[test]
  fn crash_recovery_prefix_and_torn_tail(
    session in "[ -~]{1,24}",
    committed_count in 5usize..=130,
    tail_len in 7usize..=8,
    torn_offset in 0usize..=6,
  ) {
    prop_assert!(torn_offset < tail_len, "torn record must land inside the tail");
    let committed_count64 = u64::try_from(committed_count)?;
    let torn_offset64 = u64::try_from(torn_offset)?;
    let dir = tempfile::tempdir()?;
    let prefix = session_key_prefix(&session);

    {
      let store = FjallEventStore::open(dir.path())?;
      let committed: Vec<EventEnvelope> = (1..=committed_count64)
        .map(|seq| envelope(&session, seq))
        .collect();
      store.append_batch_sync_all(&committed)?;
    }

    // Crash mid-tail: keys for the whole tail land in order, but the torn
    // record's value is truncated mid-serialization.
    let tail: Vec<EventEnvelope> = ((committed_count64 + 1)..=(committed_count64 + u64::try_from(tail_len)?))
      .map(|seq| envelope(&session, seq))
      .collect();
    let torn_seq = committed_count64 + torn_offset64 + 1;
    let torn_full = serde_json::to_vec(&tail[torn_offset])?;
    let cut = torn_offset.min(torn_full.len() - 1);
    let torn_truncated = torn_full[..torn_full.len() - cut].to_vec();
    prop_assert!(!torn_truncated.is_empty());
    {
      let (raw_db, events_ks) = open_raw_events(dir.path())?;
      let mut batch = raw_db.batch();
      for event in &tail {
        let bytes = if event.seq == torn_seq {
          torn_truncated.clone()
        } else {
          serde_json::to_vec(event)?
        };
        batch.insert(&events_ks, event_key(&session, event.seq), bytes);
      }
      batch.commit()?;
      raw_db.persist(PersistMode::SyncAll)?;
    }

    let entries = {
      let (_raw_db, events_ks) = open_raw_events(dir.path())?;
      raw_prefix_entries(&events_ks, &prefix)?
    };
    let total = committed_count + tail_len;
    prop_assert_eq!(entries.len(), total);
    prop_assert!(strictly_ascending(&entries), "keys must stay contiguous across the torn tail");
    for (index, (key, value)) in entries.iter().enumerate() {
      let seq = u64::try_from(index + 1)?;
      prop_assert_eq!(key, &event_key(&session, seq));
      let full = serde_json::to_vec(&envelope(&session, seq))?;
      if index == committed_count + torn_offset {
        prop_assert_eq!(value, &torn_truncated, "torn record must be exactly the truncated bytes");
        prop_assert!(full.starts_with(&torn_truncated), "torn record must be a byte prefix of intact serialization");
        prop_assert!(torn_truncated.len() < full.len());
      } else {
        prop_assert_eq!(value, &full, "intact record must round-trip byte-exactly");
        let decoded: EventEnvelope = serde_json::from_slice(value)?;
        prop_assert_eq!(decoded, envelope(&session, seq));
      }
    }

    let store = FjallEventStore::open(dir.path())?;
    let error = store.load_events(&session).err().ok_or_else(|| {
      std::io::Error::other("torn record must fail deserialization")
    })?;
    prop_assert!(matches!(error, FjallStoreError::Serialization { .. }), "got {error:?}");

    // The torn value must not block key-space integrity: the next contiguous
    // append from the raw head still commits.
    let next_seq = u64::try_from(total + 1)?;
    store.append_event_sync_all(&envelope(&session, next_seq))?;
    drop(store);
    let entries = {
      let (_raw_db, events_ks) = open_raw_events(dir.path())?;
      raw_prefix_entries(&events_ks, &prefix)?
    };
    prop_assert_eq!(entries.len(), total + 1);
    prop_assert_eq!(
      entries.last().map(|(key, _value)| key.clone()),
      Some(event_key(&session, next_seq))
    );
  }
}
