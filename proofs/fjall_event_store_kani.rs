// =============================================================================
// Kani harness source for `clarity-web/src/storage/fjall_event_store.rs`
//
// Beads: cl-d7w (wiring) / cl-kse (K-lane execution)
// Lane:  Kani (K) secondary — see verification-targets.md §5.2
// =============================================================================
//
// This file is compiled into the `clarity-web` crate as a Kani-only module via
// `clarity-web/src/lib.rs`:
//
//     #[cfg(kani)]
//     #[path = "../../proofs/fjall_event_store_kani.rs"]
//     mod kani_proofs;
//
// The `#[cfg(kani)]` gate keeps the harnesses out of normal `cargo build`,
// `cargo test`, and `cargo clippy`. `cargo kani` sets `--cfg kani`, compiles
// this module, and exposes the harnesses as `kani_proofs::verify_*`.
//
// # Running
//
//     # List the harnesses
//     cargo kani list --manifest-path clarity-web/Cargo.toml
//
//     # Run one harness
//     cargo kani --manifest-path clarity-web/Cargo.toml \
//         --harness kani_proofs::verify_event_key_length_is_24_bytes
//
//     # Run every harness (the `--harness` filter is a substring match; there
//     # is no glob support, so `kani_proofs::*` does not match — use the
//     # `kani_proofs::` prefix to select all of them)
//     cargo kani --manifest-path clarity-web/Cargo.toml --harness kani_proofs::
//
// # Claim-to-harness map
//
//   PO-K1  verify_event_key_length_is_24_bytes
//          key-length invariant for arbitrary session_id and seq.
//   PO-K2  verify_event_key_ends_with_seq_be_bytes
//          suffix invariant; the last 8 bytes are seq.to_be_bytes().
//   PO-K3  verify_event_key_starts_with_session_prefix
//          prefix invariant; first 16 bytes equal session_key_prefix.
//   PO-K4  verify_distinct_sequences_produce_distinct_keys
//          seq_a != seq_b ⇒ key_a != key_b (collision-freeness).
//   PO-K5  verify_event_key_ordering_preserves_seq_order
//          seq_a < seq_b ⇒ key_a < key_b (lexicographic monotonicity).
//   PO-K6  verify_canonical_sha256_length_is_71
//          canonical sha256 string length is 7 + 64 = 71.
//   PO-K7  verify_canonical_sha256_starts_with_sha256_prefix
//          the prefix invariant on canonical_sha256.
//   PO-K8  verify_session_key_prefix_length_is_16
//          session_key_prefix always returns exactly 16 bytes.
//   PO-K9  verify_event_key_panic_free_at_extremes
//          no panic / overflow at u64::MIN, u64::MAX, empty string,
//          very long string (panic-freedom boundary).
//
// # Bounds and unwinding
//
// Symbolic SHA-256 under CBMC needs an unwind bound of at least 64: sha2
// initializes its `GenericArray<u8, U64>` block buffer through a 64-iteration
// loop, and Kani's `bounded_any::<String, N>` runs a UTF-8 chunk scan bounded
// by N. Every harness therefore uses `#[kani::unwind(128)]` — the 64-byte
// loop plus a safety margin.
//
// `kani::any::<String>()` is unavailable (`Arbitrary` is not implemented for
// `String`), so symbolic session ids use `kani::bounded_any::<_, 32>()`: a
// bounded proof over every session id up to 32 bytes. `seq` stays fully
// symbolic (`u64` implements `Arbitrary`), so the key-space arithmetic (BE
// suffix, distinctness, ordering) is proved over the whole u64 domain. These
// are bounded model-checking proofs: they establish the invariants for all
// inputs within the stated bounds.
// =============================================================================

#![cfg_attr(kani, allow(unused))]
#![cfg_attr(kani, allow(dead_code))]

use crate::storage::fjall_event_store::{
  canonical_sha256, event_key, session_key_prefix, SESSION_HASH_BYTES,
};

// -----------------------------------------------------------------------------
// PO-K1 — key length invariant: event_key always returns 24 bytes
// -----------------------------------------------------------------------------
//
// session_key_prefix yields SESSION_HASH_BYTES (16) bytes and the big-endian
// seq adds 8, so the key is always 16 + 8 = 24 bytes regardless of input.
#[kani::proof]
#[kani::unwind(128)]
fn verify_event_key_length_is_24_bytes() {
  let session_id: String = kani::bounded_any::<_, 32>();
  let seq: u64 = kani::any();

  kani::cover!(seq == 0, "sequence zero boundary reachable");
  kani::cover!(seq == u64::MAX, "sequence u64::MAX boundary reachable");
  kani::cover!(session_id.is_empty(), "empty session_id reachable");

  let key = event_key(&session_id, seq);
  assert_eq!(key.len(), SESSION_HASH_BYTES + 8);
}

// -----------------------------------------------------------------------------
// PO-K2 — suffix invariant: last 8 bytes are seq.to_be_bytes()
// -----------------------------------------------------------------------------
#[kani::proof]
#[kani::unwind(128)]
fn verify_event_key_ends_with_seq_be_bytes() {
  let session_id: String = kani::bounded_any::<_, 32>();
  let seq: u64 = kani::any();
  let key = event_key(&session_id, seq);

  let be = seq.to_be_bytes();
  kani::cover!(be == [0u8; 8], "BE encoding zero boundary");
  kani::cover!(be[0] == 0xFF, "BE high byte at u64::MAX");

  // The key's last 8 bytes must equal the BE encoding of seq.
  assert_eq!(&key[SESSION_HASH_BYTES..], &be[..]);
}

// -----------------------------------------------------------------------------
// PO-K3 — prefix invariant: first 16 bytes equal session_key_prefix
// -----------------------------------------------------------------------------
#[kani::proof]
#[kani::unwind(128)]
fn verify_event_key_starts_with_session_prefix() {
  let session_id: String = kani::bounded_any::<_, 32>();
  let seq: u64 = kani::any();
  let key = event_key(&session_id, seq);
  let prefix = session_key_prefix(&session_id);

  kani::cover!(prefix.len() == SESSION_HASH_BYTES, "prefix length reachable");
  assert_eq!(&key[..SESSION_HASH_BYTES], &prefix[..]);
  assert_eq!(key.len(), prefix.len() + 8);
}

// -----------------------------------------------------------------------------
// PO-K4 — collision-freeness: distinct sequences produce distinct keys
// -----------------------------------------------------------------------------
//
// This is the keyspace-arithmetic property that pairs with the Verus proof
// PO-V4 (key_distinct_proof). Kani reaches it by symbolic reasoning over the
// full u64 domain (modulo kani::assume); Verus reaches it by logical
// injectivity of BE encoding. The two lanes are independent and complementary.
#[kani::proof]
#[kani::unwind(128)]
fn verify_distinct_sequences_produce_distinct_keys() {
  let session_id: String = kani::bounded_any::<_, 32>();
  let seq_a: u64 = kani::any();
  let seq_b: u64 = kani::any();

  kani::assume(seq_a != seq_b);

  kani::cover!(seq_a == 0 && seq_b == 1, "low boundary distinct");
  kani::cover!(seq_a == u64::MAX - 1 && seq_b == u64::MAX,
                "high boundary distinct");

  let key_a = event_key(&session_id, seq_a);
  let key_b = event_key(&session_id, seq_b);
  assert_ne!(key_a, key_b);
}

// -----------------------------------------------------------------------------
// PO-K5 — lexicographic monotonicity: BE encoding preserves order
// -----------------------------------------------------------------------------
//
// This is the invariant that makes `keyspace.prefix(...)` produce events in
// `seq` order when iterated by Fjall. Production's `load_events` relies on
// this implicitly.
#[kani::proof]
#[kani::unwind(128)]
fn verify_event_key_ordering_preserves_seq_order() {
  let session_id: String = kani::bounded_any::<_, 32>();
  let seq_a: u64 = kani::any();
  let seq_b: u64 = kani::any();

  kani::assume(seq_a < seq_b);

  let key_a = event_key(&session_id, seq_a);
  let key_b = event_key(&session_id, seq_b);
  assert!(key_a < key_b);
}

// -----------------------------------------------------------------------------
// PO-K6 — canonical_sha256 length: 7 + 64 = 71 chars exactly
// -----------------------------------------------------------------------------
//
// Bounded input: any byte slice up to 64 bytes. 64 covers most real-world
// inputs (an EventEnvelope payload). Larger inputs would still hit the same
// fixed 32-byte SHA-256 digest, but bounding the input keeps CBMC tractable.
// The digest is always 32 bytes, so the hex form is always 64 chars and the
// total length is 7 + 64 = 71.
#[kani::proof]
#[kani::unwind(128)]
fn verify_canonical_sha256_length_is_71() {
  let bytes: Vec<u8> = kani::bounded_any::<_, 64>();

  kani::cover!(bytes.is_empty(), "empty input covered");
  kani::cover!(bytes.len() == 64, "max bounded input covered");

  let s = canonical_sha256(&bytes);
  assert_eq!(s.len(), 7 + 64);
}

// -----------------------------------------------------------------------------
// PO-K7 — canonical_sha256 prefix: starts with "sha256:"
// -----------------------------------------------------------------------------
#[kani::proof]
#[kani::unwind(128)]
fn verify_canonical_sha256_starts_with_sha256_prefix() {
  let bytes: Vec<u8> = kani::bounded_any::<_, 64>();
  let s = canonical_sha256(&bytes);
  assert!(s.starts_with("sha256:"));

  // Stronger: every char of the 7-char prefix is exactly the literal
  // "sha256:".
  let prefix_bytes = s.as_bytes();
  assert_eq!(prefix_bytes[0], b's');
  assert_eq!(prefix_bytes[1], b'h');
  assert_eq!(prefix_bytes[2], b'a');
  assert_eq!(prefix_bytes[3], b'2');
  assert_eq!(prefix_bytes[4], b'5');
  assert_eq!(prefix_bytes[5], b'6');
  assert_eq!(prefix_bytes[6], b':');
}

// -----------------------------------------------------------------------------
// PO-K8 — session_key_prefix length: always 16 bytes
// -----------------------------------------------------------------------------
//
// The SHA-256 digest is a fixed 32-byte GenericArray; truncating it to
// SESSION_HASH_BYTES (16) always yields exactly 16 bytes.
#[kani::proof]
#[kani::unwind(128)]
fn verify_session_key_prefix_length_is_16() {
  let session_id: String = kani::bounded_any::<_, 32>();

  kani::cover!(session_id.is_empty(), "empty session_id covered");

  let prefix = session_key_prefix(&session_id);
  assert_eq!(prefix.len(), SESSION_HASH_BYTES);
}

// -----------------------------------------------------------------------------
// PO-K9 — panic-freedom at u64 extremes
// -----------------------------------------------------------------------------
//
// This is the "no_overflow" panic-freedom harness. It exercises event_key at
// every u64 boundary (MIN, MAX, MAX-1) and at the string boundary (empty /
// long). Reaching the end without panicking proves the key-space path is
// panic-free at the checked boundaries. The inputs are concrete (not
// symbolic), so no `kani::cover!` is needed: the boundary enumeration is the
// proof.
#[kani::proof]
#[kani::unwind(128)]
fn verify_event_key_panic_free_at_extremes() {
  for session_id in ["", "a", "session-with-many-dashes-and-letters-1234567890"] {
    let _ = event_key(session_id, 0u64);
    let _ = event_key(session_id, 1u64);
    let _ = event_key(session_id, u64::MAX - 1);
    let _ = event_key(session_id, u64::MAX);
  }
}

// -----------------------------------------------------------------------------
// Negative harness — not_applicable
// -----------------------------------------------------------------------------
//
// No `#[kani::should_panic]` harness is warranted for this module: the public
// API returns `Result<T, FjallStoreError>` for fallible operations
// (`open`, `append_event_sync_all`, `load_events`), and the Fjall I/O is
// stubbed out in any in-process Kani run via the `-Z stubbing` flag.
// Asserting on a specific `Err` variant would require stub contracts that the
// production module does not yet export. When stub-verified contracts are
// added (`#[kani::stub_verified]`), a `verify_open_rejects_missing_directory`
// harness can be added here.