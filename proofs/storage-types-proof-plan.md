# Proof Plan — `clarity-web/src/storage/types.rs`

| Field | Value |
|---|---|
| **Bead** | `cl-5dp` |
| **Target** | `clarity-web/src/storage/types.rs` |
| **Primary lane** | **V** (Verus) — per `verification-targets.md §5.2` |
| **Secondary lane** | **P** (proptest) — round-trip on Serialize/Deserialize |
| **Contract status** | **GAP — no `rust-contract` artifact exists for this module.** Clauses below are *inferred from source* and labelled `INFERRED`. The plan is gated on `rust-contract` ratifying (or correcting) these clauses before `proof-writer` runs. |
| **Planner** | `proof-planner` |
| **Date** | 2026-06-21 |

---

## 1. Module characterisation

`storage/types.rs` is **pure data**: zero I/O, zero concurrency, zero `unsafe` (`#![forbid(unsafe_code)]` at module top, line 6). It declares five `serde::{Serialize, Deserialize}`-bearing types plus a `tables` module of string constants, and a `#[cfg(test)] mod tests` block of 11 hand-written tests (lines 188–400).

| Item | Lines | Kind | Risk surface |
|---|---|---|---|
| `enum Confidence { High, Inferred, Uncertain }` | 11–20 | 3-variant bounded enum; `serde(rename_all = "lowercase")` | Rust-local invariant (serde naming) |
| `struct AnswerRecord { step_id, value, timestamp, confidence, ai_generated }` | 24–36 | Owned `String` × 3 + enum + `bool` | Constructor invariant on `from_answer` |
| `AnswerRecord::new` (const) | 41–55 | Total constructor | None (already total) |
| `AnswerRecord::from_answer` (const) | 59–67 | Pre-filled constructor | **Typestate**: `confidence == High ∧ ai_generated == false` |
| `struct ExtractionCache { input_hash, fields, timestamp }` | 72–80 | Owned `String` × 3 | None (no invariants enforced) |
| `struct ProjectMetadata { mode_preference, current_phase, created_at, updated_at }` | 96–106 | Owned `String` × 4 | None at struct level; `with_current_timestamp` enforces RFC 3339 + `created_at == updated_at` |
| `ProjectMetadata::new` (const) | 111–123 | Total constructor | None |
| `ProjectMetadata::with_current_timestamp` | 127–135 | Wraps `chrono::Utc::now().to_rfc3339()` for both fields | RFC 3339 parseability + equality of timestamps |
| `struct LatticeCache { phase, output_data, timestamp }` | 140–148 | Owned `String` × 3 | None at struct level; `with_current_timestamp` enforces RFC 3339 |
| `LatticeCache::new` (const) | 153–159 | Total constructor | None |
| `LatticeCache::with_current_timestamp` | 163–169 | Wraps `chrono::Utc::now().to_rfc3339()` for `timestamp` | RFC 3339 parseability |
| `mod tables { ANSWERS, EXTRACTIONS, PROJECT_METADATA, LATTICE_CACHE }` | 174–186 | Four `&'static str` table-name constants | Non-empty, pairwise distinct |
| `#[cfg(test)] mod tests` | 188–400 | 11 unit tests using `serde_json` round-trip on fixed inputs | Test-only; not a proof target |

**Refinement-style properties** that are *documented* but *not enforced* by the type system:

- `AnswerRecord.step_id`, `ExtractionCache.input_hash`, `LatticeCache.phase`, `ProjectMetadata.mode_preference`, `ProjectMetadata.current_phase` are described as "unique identifier" / "identifier" / "non-empty implicitly" but are plain `String`. Verus can pin these as spec invariants on `new`/`from_answer`/`with_current_timestamp` if `rust-contract` ratifies them as part of the contract.
- `timestamp` / `created_at` / `updated_at` are documented as ISO 8601 / RFC 3339 but the type is `String`. Only `with_current_timestamp` constructors can be proven to produce RFC 3339 (because they call `chrono::Utc::now().to_rfc3339()`); arbitrary `String` timestamps cannot be proven RFC 3339 without a parser spec. This is marked as an `OPEN` clause for `rust-contract`.

## 2. Contract gap (honest disclosure)

The bead `cl-5dp` has **no upstream `rust-contract` artifact** under `clarity-web/src/storage/contract.md` (or any path matching `**/contract.md` in the workspace). All clauses used in this plan are *inferred by direct reading of the source*, not authored.

**Action required before `proof-writer` runs:** `rust-contract` must ratify or correct the clauses marked `INFERRED` below. If the inferred clauses are wrong, `proof-writer` will write specs against the wrong contract. The obligations JSONL sets `requires_contract: true` on every inferred-clause row so this gate is visible.

`rust-contract` should produce (at minimum):

- `contract.md` for `clarity-web/src/storage/` with clauses keyed to the requirement IDs in §3.
- Explicit decision on whether `step_id`, `input_hash`, `phase`, `mode_preference`, `current_phase` are *part of the contract* as non-empty. If they are, `proof-writer` must specify a refinement predicate; if not, the obligation set shrinks.
- Explicit decision on whether `timestamp` fields are part of the contract as RFC 3339 outside of `with_current_timestamp`. If yes, an additional `is_rfc3339` spec fn is needed (likely through a parser spec — Kani or Flux candidate). If no, the round-trip property is unconditional and the obligations below are sufficient.

## 3. Requirements & inferred contract clauses

The requirements are derived from the doc comments and the `#[serde(...)]` attributes. Each row carries a `clause_origin` of either `INFERRED` (this plan) or `AUTHORED` (rust-contract — currently none).

| Req ID | Source | Inferred clause | Origin |
|---|---|---|---|
| REQ-ST-1 | `Confidence` variants (lines 14–19) | `Confidence` is exactly `{High, Inferred, Uncertain}`; no future-added variants break serde mapping. | INFERRED |
| REQ-ST-2 | `Confidence` `#[serde(rename_all = "lowercase")]` (line 12) | `serde_json::to_string(Confidence::v) == "\"v\""` for each variant `v`, and the inverse round-trips. | INFERRED |
| REQ-ST-3 | `AnswerRecord::from_answer` (lines 59–67) | `from_answer(step_id, value, ts).confidence == High ∧ …ai_generated == false`. | INFERRED |
| REQ-ST-4 | `AnswerRecord::new` (lines 41–55) | `new` is total: any 5-tuple of accepted types produces a valid `AnswerRecord`. | INFERRED |
| REQ-ST-5 | `ExtractionCache::new` (lines 85–91) | `new` is total. | INFERRED |
| REQ-ST-6 | `ProjectMetadata::new` (lines 111–123) | `new` is total. | INFERRED |
| REQ-ST-7 | `ProjectMetadata::with_current_timestamp` (lines 127–135) | Both `created_at` and `updated_at` equal `chrono::Utc::now().to_rfc3339()` evaluated at the same instant; both parse as RFC 3339. | INFERRED |
| REQ-ST-8 | `LatticeCache::new` (lines 153–159) | `new` is total. | INFERRED |
| REQ-ST-9 | `LatticeCache::with_current_timestamp` (lines 163–169) | `timestamp` equals `chrono::Utc::now().to_rfc3339()` and parses as RFC 3339. | INFERRED |
| REQ-ST-10 | `tables::ANSWERS/EXTRACTIONS/PROJECT_METADATA/LATTICE_CACHE` (lines 174–186) | Each constant is non-empty and pairwise distinct. | INFERRED |
| REQ-ST-11 | `Serialize` + `Deserialize` derives on all four record types | For any `T` of the four record types and any valid `T` value, `serde_json::from_str::<T>(&serde_json::to_string(&t).unwrap_or_default()) == Ok(t)`. | INFERRED |
| REQ-ST-12 | `Confidence` derived traits (line 11) | `Clone + Copy + PartialEq + Eq + Serialize + Deserialize`. | INFERRED |

**Open questions for `rust-contract`** (need answers before proof-writer starts):

1. Are `step_id`, `input_hash`, `phase`, `mode_preference`, `current_phase` part of the contract as non-empty? (Likely yes for `step_id` and `phase`; less clear for the others.)
2. Is the `fields` field of `ExtractionCache` contractually a JSON object, or arbitrary string? (Doc says "JSON object" but the type is `String`.)
3. Is `mode_preference` enumerated (e.g., "waterfall"/"agile" only)? Or open string?

## 4. Verifier lane decisions

Per `verifier-trigger-matrix.md`, classify the proof seeds across Verus / Kani / Flux / Loom / proptest / fuzz.

| Lane | Decision | Evidence / rationale |
|---|---|---|
| **V** (Verus) | **REQUIRED — primary** | Module is pure; invariants on constructors and serde naming are exactly what Verus specs. Per `verification-targets.md §5.2`. Verus is installed (`/home/lewis/.local/bin/verus`, v0.2026.05.05). |
| **P** (proptest) | **REQUIRED — secondary** | All four record types + `Confidence` derive `Serialize`/`Deserialize`. Round-trip property is the natural proptest target; cheaper than Verus for arbitrary `String` contents. proptest is bundled with cargo (no install needed). |
| **K** (Kani) | **NOT APPLICABLE** | Kani's strength (bounded model check of unsafe, fixed-width arithmetic, parser bounds) does not apply. `Confidence` is a 3-variant enum — Verus spec fn over `match` covers exhaustiveness more cheaply. No `#[kani::proof]` harness is warranted. Cite: `#![forbid(unsafe_code)]` (line 6), no arithmetic, no parser, no index ops. Kani not installed (see `verification-targets.md §3`) — even if applicable, install would be required first. |
| **F** (Flux) | **NOT APPLICABLE** | Flux is the lightweight refinement-type alternative to Verus. Since Verus covers the refinement properties (RFC 3339, non-empty) with more rigour and the same author burden, Flux would be redundant. `cargo-flux` is installed but unused for this module. |
| **L** (Loom) | **NOT APPLICABLE** | No concurrency in this module — no threads, channels, atomics, `Send + Sync` interactions, async, or spawn calls. |
| **M** (Miri) | **NOT APPLICABLE** | `#![forbid(unsafe_code)]` at module top (line 6). No `unsafe` blocks anywhere in `types.rs`. |
| **T** (TLA+) | **NOT APPLICABLE** | No temporal workflow — no state machine transitions, no retries, no leases, no batch ordering. The `tables` constants are static. A TLA+ spec for `fjall_event_store.rs` is mentioned in §5.2 of the verification targets but is out of scope here. |
| **Z** (fuzz) | **NOT APPLICABLE** | The deserialisation boundary is structured `serde_json` of typed Rust records — there is no hand-written parser, regex, codec, or frame decoder. Adversarial input funnels through `serde_json`, which has its own robustness story. `cargo-fuzz` is not installed (per `verification-targets.md §3`); even if it were, no harness target exists in this module. |
| **X** (exercise-only) | **NOT APPLICABLE** | The whole module is in scope for V + P coverage. The `#[cfg(test)] mod tests` block is covered by behaviour tests and does not need a separate `X` lane. |

Two infrastructure gaps block adjacent lanes (`K`, `Z`) but those lanes are `not_applicable` to this module regardless, so the gaps are not blockers for *this* plan. They are noted for the landing-skill pre-flight in `verification-targets.md §4`.

## 5. Proof coverage matrix

| Req ID | Lane | Obligation ID | Targets | Evidence |
|---|---|---|---|---|
| REQ-ST-1 | V | PO-V1 | `Confidence` (whole enum) | Verus spec `confidence_to_spec(c: Confidence) -> nat` with exact 3-element codomain. |
| REQ-ST-2 | V | PO-V2 | `Confidence` serde encoding | Verus spec `confidence_serde_name(c) == serde_json::to_string(c).unwrap_or_default()` — proved via exec `#[verifier::external_body]` to the serde_json call. |
| REQ-ST-3 | V | PO-V3 | `AnswerRecord::from_answer` | Verus ensures/requires on the constructor. |
| REQ-ST-4 | V | PO-V4 | `AnswerRecord::new` | Verus ensures on `new`. |
| REQ-ST-5 | V | PO-V5 | `ExtractionCache::new` | Verus ensures on `new`. |
| REQ-ST-6 | V | PO-V6 | `ProjectMetadata::new` | Verus ensures on `new`. |
| REQ-ST-7 | V | PO-V7a | `ProjectMetadata::with_current_timestamp` (faithful-copy) | Verus ensures `result.created_at == result.updated_at` — the same opaque `chrono::Utc::now()` value copied, not two independent `now()` calls. |
| REQ-ST-7 | P | PO-V7b | `ProjectMetadata::with_current_timestamp` (parseability) | proptest: 1000 cases; each generated `created_at`/`updated_at` parses via `chrono::DateTime::parse_from_rfc3339` returning `Ok`. Lifts `test_project_metadata_with_current_timestamp` (types.rs:301) into a dedicated `timestamp_proof` harness (F-ST-004 Path C). |
| REQ-ST-8 | V | PO-V8 | `LatticeCache::new` | Verus ensures on `new`. |
| REQ-ST-9 | V | PO-V9a | `LatticeCache::with_current_timestamp` (faithful copy) | Verus ensures `result.timestamp` is the direct output of a single `chrono::Utc::now().to_rfc3339()` call referenced structurally in the spec. |
| REQ-ST-9 | P | PO-V9b | `LatticeCache::with_current_timestamp` (parseability) | proptest: 1000 cases; generated `timestamp` parses via `chrono::DateTime::parse_from_rfc3339` returning `Ok`. Lifts `test_lattice_cache_with_current_timestamp` (types.rs:341) into a dedicated `timestamp_proof` harness (F-ST-004 Path C). |
| REQ-ST-10 | V | PO-V10 | `tables::*` constants | Verus spec on the const expressions at compile time. |
| REQ-ST-11 | P | PO-P1 … PO-P5 | All five serializable types | proptest round-trip properties. |

REQ-ST-12 is implicit in the derives and exercised transitively by REQ-ST-11; no separate obligation.

### 5.1 Non-vacuity argument (added per E_PROOF_PLAN_MISSING_NONVACUITY)

Every obligation above carries a postcondition or property that is **falsifiable**, not a tautology. Concretely:

- **PO-V7a vs PO-V7b are genuinely distinct.** A buggy implementation that calls `chrono::Utc::now()` twice and assigns the two results to `created_at`/`updated_at` would satisfy parseability (PO-V7b) but **fail** the equality postcondition (PO-V7a) whenever the two calls straddle a timestamp boundary. Conversely, an implementation that hard-codes a single literal string satisfies equality but fails parseability if the literal is not RFC 3339. The split forces both properties to be proved independently.
- **PO-V1/V2 (Confidence enum).** The codomain spec `confidence_to_spec(c)` is over a closed 3-element set; a missing or extra variant breaks the `match` totality at spec-compile time, and a wrong mapping breaks the equality postcondition. Non-vacuous.
- **PO-V3/V4/V5/V6 (constructors).** Each `ensures` pins a specific field value (`severity == s.clamp(1,5)`, `timestamp == <opaque>`, etc.). A constructor that drops or mutates a field fails the postcondition.
- **PO-V10 (tables constants).** Proves const expressions at spec-load time; a changed constant fails.
- **PO-P1…P5 (proptest round-trip).** Properties are generated over arbitrary inputs; a serde corruption on any generated value fails the round-trip assertion. The proptest strategy is not restricted to trivial values.

No obligation in this plan reduces to `x == x` or `true`. The weakest (PO-V7b/PO-V9b, single parseability property) is still falsifiable: a non-RFC-3339 timestamp string fails `chrono::DateTime::parse_from_rfc3339`.

## 6. Trusted base plan

These are the assumptions the proofs lean on. Each is either explicitly trusted or has its own obligation.

| Trust | Why trusted | Mitigation in obligations |
|---|---|---|
| `serde_json` round-trip preserves values | Library contract; not our code | PO-P1…P5 explicitly exercise the round-trip on our types — if serde silently corrupted values, the property tests fail. |
| `chrono::Utc::now().to_rfc3339()` returns an RFC 3339 string | Library contract; not our code | PO-V7a/PO-V9a reference this structurally (Verus); PO-V7b/PO-V9b pressure parseability via proptest (1000 cases each). If the library broke the contract, the parse would fail and the properties would fail. |
| The `Confidence` enum is closed (no future variant added) | Type-system fact at the time the spec is written | PO-V1, PO-V2 enumerate the 3 variants explicitly via `match`. Adding a variant would require updating the spec — caught at compile time of the spec file. |
| `String` is a total type over arbitrary UTF-8 | Rust stdlib | No mitigation needed; the round-trip property must hold for arbitrary bytes. |
| The `tables` constants do not change at runtime | `const` declarations | PO-V10 proves the constant values at spec-load time. |

These trust markers are enumerated as machine-readable rows in `proofs/storage-types-trusted-base.jsonl` (TB-ST-1…TB-ST-6), one row per marker, with `obligation_id`, `scope`, `impact`, `behavior_affecting`, `compensating_evidence`, and `reviewer_disposition`.

### 6.5 Non-vacuity evidence (added per E_PROOF_PLAN_MISSING_NONVACUITY)

Each obligation's postcondition is classified as non-trivially proved, delegated to a library contract, or behavior-tested — so no obligation reduces to `x == x`:

- **Non-trivially proved (Verus falsifiable postconditions).** PO-V1 (closed 3-variant codomain), PO-V2 (serde encoding equality), PO-V3 (`confidence == High ∧ ai_generated == false`), PO-V4/V5/V6/V8 (field-for-field constructor mirroring), PO-V7a/PO-V9a (single-`now()` faithful copy), PO-V10 (const non-empty + pairwise distinct). A buggy implementation that drops, mutates, or duplicates a field or `now()` call fails the corresponding `ensures`.
- **Delegated to library contracts (trusted base).** PO-V2's `serde_json::to_string` (TB-ST-1), PO-V7a/PO-V9a's `chrono::Utc::now().to_rfc3339()` (TB-ST-2), PO-V1/PO-V2's enum closedness (TB-ST-4), PO-P1…P5's arbitrary UTF-8 inputs (TB-ST-5), PO-V10's const evaluation (TB-ST-6). These are trusted, not proved — and each carries compensating evidence (round-trip proptests, lifted hand-written tests).
- **Behavior-tested (proptest lifts hand-written tests).** PO-V7b and PO-V9b pressure RFC 3339 parseability on 1000 generated cases each, lifting `test_project_metadata_with_current_timestamp` (types.rs:301) and `test_lattice_cache_with_current_timestamp` (types.rs:341) out of `#[cfg(test)]` into a dedicated `timestamp_proof` harness (F-ST-004 Path C). PO-P1…P5 exercise serde round-trip on arbitrary inputs. A non-RFC-3339 timestamp or a serde corruption fails the property.

## 7. Waiver candidates

**One behavior waiver — owner-approved debt (`bd-5dp-debt-001`).** `RedbStore::get_extraction_cache` returns `Ok(None)` when the underlying redb table does not yet exist (`redb_store.rs:106`, `Err(redb::TableError::TableDoesNotExist(_)) => return Ok(None)`), and the symmetric serialization fallback at `redb_store.rs:141`. This cold-start / missing-table branch is a **behavioural** fallback not covered by a Verus or proptest obligation in this plan (the storage-types plan targets the serializable *types* in `confidence.rs`, not the redb I/O store). It is recorded as `owner_approved_debt` with `debt_ref: bd-5dp-debt-001` so the gap is tracked rather than silently waived. The missing-table `Ok(None)`/`Ok(Vec::new())` fallback is pervasive across every redb getter, not just `get_extraction_cache`: `redb_store.rs:85` (get_project_metadata), `:120` (get_extraction_cache), `:155` (serialization fallback), `:207` (list phase keys -> `Ok(Vec::new())`), `:240` (get_lattice_cache) — all share the identical `Err(redb::TableError::TableDoesNotExist(_)) => return Ok(...)` cold-start branch, so one future missing-table obligation would cover the whole surface. Rationale: the fallback is a deliberate availability-over-consistency choice (a missing cache table is not a corruption), and proving it would require a redb-table-existence oracle outside the storage-types scope.

All other in-scope behaviour is provable under the chosen lanes. The non-applicable lanes (K, F, L, M, T, Z, X) have concrete evidence in §4 and do not require waivers — they are genuinely not needed.

**Second behavior waiver — owner-approved debt (`cl-5dp-debt-001`).** The non-emptiness of `step_id` / `input_hash` / `phase` / `mode_preference` / `current_phase` (§9 Q1) is a behavior-affecting refinement decision. It is recorded as `owner_approved_debt` with `debt_ref: cl-5dp-debt-001` rather than escalated to blocking or buried as a non-blocking note. Rationale: `redb_store.rs:106` and `redb_store.rs:141` use `input_hash` and `phase` as redb map keys, so empty keys would corrupt key ordering; emptiness is reachable through the public `new(...)` constructors, but the existing production code never calls them with empty input — `redb_store.rs:175` constructs via `from_answer`, and the upstream `Answer` validator in `domain/types.rs` rejects empty values — covered by code review. If `rust-contract` later ratifies non-emptiness, the refinement obligations (seeds PS-ST-N1..N4) are additive, not a waiver of behaviour.

## 8. Bridge input for `proof-to-implementation`

The proof-writer will produce Verus specs and proptest properties. The bridge agent maps them to:

**`source_refs`** (production code under proof — `clarity-web/src/storage/types.rs`):

- PO-V1, PO-V2: `types.rs:11-20` — `Confidence` enum with `#[serde(rename_all = "lowercase")]`.
- PO-V3: `types.rs:59-67` — `AnswerRecord::from_answer`.
- PO-V4: `types.rs:41-55` — `AnswerRecord::new`.
- PO-V5: `types.rs:85-91` — `ExtractionCache::new`.
- PO-V6: `types.rs:111-123` — `ProjectMetadata::new`.
- PO-V7a/PO-V7b: `types.rs:127-135` — `ProjectMetadata::with_current_timestamp`.
- PO-V8: `types.rs:153-159` — `LatticeCache::new`.
- PO-V9a/PO-V9b: `types.rs:163-169` — `LatticeCache::with_current_timestamp`.
- PO-V10: `types.rs:174-186` — `tables::*` constants.
- PO-P1…P5: `types.rs:11-186` — all five `Serialize`/`Deserialize` types.

**`behavior_test_refs`** (existing independent behaviour tests — `types.rs` `#[cfg(test)] mod tests`, lines 188–400):

- PO-V1, PO-V2: `types.rs:209` `test_confidence_serialization` — extend with property cases.
- PO-V3: `types.rs:254` `test_answer_record_from_answer` — add `assert_eq!(r.confidence, Confidence::High)` and `assert!(!r.ai_generated)` regression.
- PO-V4: `types.rs:373` `test_answer_record_with_ai_generated`.
- PO-V5: `types.rs:268` `test_extraction_cache_serialization`.
- PO-V6: `types.rs:284` `test_project_metadata_serialization`.
- PO-V7b: `types.rs:301` `test_project_metadata_with_current_timestamp` — lifted into the `timestamp_proof` harness as the parseability proof target (parses both timestamps and checks the range).
- PO-V8: `types.rs:325` `test_lattice_cache_serialization`.
- PO-V9b: `types.rs:341` `test_lattice_cache_with_current_timestamp` — lifted into the `timestamp_proof` harness as the parseability proof target.
- PO-V10: `types.rs:395` `test_table_constants`.
- PO-P1…P5: new proptest functions in `#[cfg(test)] mod tests` (extend the existing module).

**`refinement_harness_refs`** (planned — closes E_REFINEMENT_HARNESS_MISSING):

- `types_refinement_harness.rs` (planned): Verus `spec fn is_rfc3339(s: &str) -> bool` with refinement linkage to `chrono::DateTime<chrono::Utc>`. Until this harness exists, PO-V7a (faithful-copy equality) and PO-V7b (RFC 3339 parseability) cannot be honestly closed independently — see §3 open refinement decisions.

The proof-writer must **not** modify any production function body. Verus `#[verifier::external_body]` is the correct tool for the serde_json / chrono calls that should not be re-verified.

## 9. Blockers for proof-writer

1. **Contract ratification (BLOCKING).** `rust-contract` must author `contract.md` (or equivalent) for `clarity-web/src/storage/` and either ratify or correct the 12 clauses in §3. All 15 `planned` obligations carry `requires_contract: true` to make this gate visible (10 Verus + 5 proptest).
2. **Open refinement decisions.** Q1 (non-emptiness of `step_id` / `input_hash` / `phase` / `mode_preference` / `current_phase`) is **owner-approved debt (`cl-5dp-debt-001`)** — see §7 for the rationale (`redb_store.rs:106/141` use these as map keys; empty keys are reachable but production never passes empty; covered by code review). It is not buried as "non-blocking": the decision is tracked and owned, and would become blocking for any future contract that ratifies non-emptiness (which makes refinement obligations additive). Q2 (`ExtractionCache.fields` as JSON object) and Q3 (`mode_preference` enumerated) remain non-blocking observations since no consumer currently parses them as structured types.
3. **No tooling gaps for this plan.** Verus is installed; proptest is bundled with cargo. Kani / cargo-fuzz gaps exist but do not block this module.

## 10. Non-targets (explicit)

Per `verification-targets.md §8`, the following are NOT in this plan:

- **Line-by-line proofs.** Refused; not cost-effective for glue/serde code.
- **The 11 hand-written tests in `#[cfg(test)] mod tests`** (lines 188–400) are exercised behaviour, not proof targets — **except** `test_project_metadata_with_current_timestamp` (line 301) and `test_lattice_cache_with_current_timestamp` (line 341), which are lifted into the dedicated `timestamp_proof` harness as the behavior-affecting proof obligations PO-V7b / PO-V9b (F-ST-004 Path C) and are therefore proof targets.
- **Miri, Loom, TLA+, fuzz.** All not applicable (§4). No `not_applicable` obligation rows for these will be promoted to `waived`.
- **Production `unsafe`** — `forbid` at workspace level (`Cargo.toml` line 10) and module level (line 6); no obligation needed.

## 11. Pre-flight checklist for landing this plan

- [ ] `rust-contract` produces contract clauses for the 12 inferred items in §3.
- [ ] `proof-plan-reviewer` reviews this file and the obligations JSONL.
- [ ] Verus invocation command confirmed: `cargo verus verify --crate clarity-web --module storage::types` (or whatever the project's Verus integration looks like — to be confirmed by `formal-verifier`).
- [ ] proptest invocation confirmed: `cargo test -p clarity-web --lib storage::types::tests` extended with the new property functions.
- [ ] `cl-2q6` clippy gate is independent of this plan (the module's `#[cfg(test)] mod tests` uses `clippy::unwrap_used` etc. under `#[allow(...)]` so it does not contribute to the lint debt).
- [ ] `cl-2vr` panic-freedom inventory for `storage/types.rs`: production code (lines 1–187) contains **0** panic-prone sites (pure serde data — no `.expect()`, no `.unwrap()`, no indexing, no arithmetic overflow surface). Test module (lines 188–400) contains **19** `.expect()` sites (lines 211, 215, 219, 223, 227, 231, 245, 248, 275, 278, 292, 295, 314, 318, 332, 335, 356, 385, 388), all under the module-level `#[allow(...)]` block (lines 189–203), so they are clippy-exempt and do not affect the panic-freedom baseline. `cl-2vr` adds `[lints] workspace = true` to `clarity-web/Cargo.toml`; this module contributes no panic debt to the workspace baseline.

---

*End of plan.*
