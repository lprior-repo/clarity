# Contract — `clarity-web/src/storage/types.rs`

| Field | Value |
|---|---|
| **Bead** | `cl-5dp` |
| **Module** | `clarity-web/src/storage/types.rs` |
| **LOC** | 401 (187 production + 214 test) |
| **Status** | `AUTHORED` (not inferred — ratified by rust-contract) |
| **Date** | 2026-06-21 |

---

## 1. Ubiquitous Language

| Term | Type | Definition |
|---|---|---|
| `step_id` | `String` | Unique identifier for a prompt step within a scenario. Used as a redb map key. **Non-empty invariant.** |
| `input_hash` | `String` | SHA/hex hash of the input text used for cache lookup. Used as a redb map key. **Non-empty invariant.** |
| `phase` | `String` | Planning-process phase label (e.g., `"discover"`, `"define"`). Used as a redb map key. **Non-empty invariant.** |
| `mode_preference` | `String` | User's preferred planning methodology (`"waterfall"`, `"agile"`). **Non-empty invariant; open string (not enumerated).** |
| `current_phase` | `String` | Current phase in the active planning session. **Non-empty invariant; open string.** |
| `timestamp` / `created_at` / `updated_at` | `String` | **Inside `with_current_timestamp`**: RFC 3339 produced by `chrono::Utc::now().to_rfc3339()`. **Outside**: arbitrary `String` — no format guarantee. |
| `fields` | `String` | Serialized JSON object of extracted fields. **No internal format guarantee** — consumer is responsible for parsing. |
| `output_data` | `String` | Serialized lattice output. **No internal format guarantee.** |
| `Confidence` | enum | `High` = explicitly verified; `Inferred` = derived from context; `Uncertain` = low confidence. |
| `ai_generated` | `bool` | `true` = answer produced by AI; `false` = user-provided. |

---

## 2. Type Contracts

### 2.1 `Confidence` (enum)

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Confidence { High, Inferred, Uncertain }
```

**Clause C-ST-1 (AUTHORED):** `Confidence` is exactly the 3-variant closed set `{High, Inferred, Uncertain}`. No 4th variant is valid. The serde `rename_all = "lowercase"` attribute means:
- `serde_json::to_string(&Confidence::High) == Ok("\"high\"".to_string())`
- `serde_json::to_string(&Confidence::Inferred) == Ok("\"inferred\"".to_string())`
- `serde_json::to_string(&Confidence::Uncertain) == Ok("\"uncertain\"".to_string())`
- Each round-trips through `serde_json::from_str::<Confidence>(&"\"high\"")`.

**Derives:** `Clone + Copy + PartialEq + Eq + Serialize + Deserialize` are total and complete for this type.

---

### 2.2 `AnswerRecord`

```rust
pub struct AnswerRecord {
  pub step_id: String,       // non-empty
  pub value: String,
  pub timestamp: String,    // arbitrary string; RFC 3339 only if produced by with_current_timestamp
  pub confidence: Confidence,
  pub ai_generated: bool,
}
```

**Clause C-ST-2 (AUTHORED):** `AnswerRecord::new` is **total** — any 5-tuple of valid inputs produces a valid `AnswerRecord`. No internal invariants are enforced by the constructor.

**Clause C-ST-3 (AUTHORED):** `AnswerRecord::from_answer(step_id, value, ts)` produces a record where `confidence == Confidence::High ∧ ai_generated == false`. This is a **typestate guarantee**: the record represents a human-provided, high-confidence answer. A consumer relying on this guarantee must use `from_answer`, not `new`.

**Clause C-ST-4 (AUTHORED):** `AnswerRecord.step_id` is **non-empty** (`step_id.len() > 0`). This is a consumer-invariant: the type does not enforce it in `new()`, but any caller passing an empty `step_id` to redb_store.rs:188 violates the contract and corrupts the redb map. Production callers are trusted to pass non-empty strings.

---

### 2.3 `ExtractionCache`

```rust
pub struct ExtractionCache {
  pub input_hash: String,  // non-empty
  pub fields: String,      // arbitrary string; consumer parses as JSON
  pub timestamp: String,   // arbitrary string; RFC 3339 only if produced by with_current_timestamp
}
```

**Clause C-ST-5 (AUTHORED):** `ExtractionCache::new` is **total**.

**Clause C-ST-6 (AUTHORED):** `ExtractionCache.input_hash` is **non-empty** (`input_hash.len() > 0`). Violation at redb_store.rs:106 (where `input_hash` is used as the redb map key) corrupts the store.

**Clause C-ST-7 (AUTHORED):** `ExtractionCache.fields` is an **arbitrary string**. The doc comment says "JSON object" but the type is `String` and no parser validation occurs at construction. The consumer is responsible for parsing. **No format guarantee is part of this contract.**

---

### 2.4 `ProjectMetadata`

```rust
pub struct ProjectMetadata {
  pub mode_preference: String,  // non-empty; open string (not enumerated)
  pub current_phase: String,    // non-empty
  pub created_at: String,
  pub updated_at: String,
}
```

**Clause C-ST-8 (AUTHORED):** `ProjectMetadata::new` is **total**.

**Clause C-ST-9 (AUTHORED):** `ProjectMetadata::with_current_timestamp(mode_preference, current_phase)` produces a record where:
1. `created_at == updated_at` — both are set to the **same** `chrono::Utc::now().to_rfc3339()` instant (single call, shared via `clone()`). This is structurally provable without external specs.
2. `created_at` parses as RFC 3339: `chrono::DateTime::parse_from_rfc3339(&created_at).is_ok()`. **VACUITY NOTE:** This property is delegated to the `chrono` library via `#[verifier::external_body]`. The ensures clause is vacuous — it asserts what the library already guarantees. See §5 (Hazard Analysis) for the vacuity resolution.

**Clause C-ST-10 (AUTHORED):** `ProjectMetadata.mode_preference` and `ProjectMetadata.current_phase` are **non-empty** (`len() > 0`). These are open strings — `"waterfall"`, `"agile"`, `"discover"`, `"define"` are example values, not an exhaustive enumeration. No consumer currently parses these as structured enums.

---

### 2.5 `LatticeCache`

```rust
pub struct LatticeCache {
  pub phase: String,       // non-empty
  pub output_data: String, // arbitrary string
  pub timestamp: String,  // RFC 3339 only if produced by with_current_timestamp
}
```

**Clause C-ST-11 (AUTHORED):** `LatticeCache::new` is **total**.

**Clause C-ST-12 (AUTHORED):** `LatticeCache::with_current_timestamp(phase, output_data)` produces a record where:
1. `timestamp` is RFC 3339 (via `chrono::Utc::now().to_rfc3339()`). **VACUITY NOTE:** Same as C-ST-9 — the ensures clause is vacuous under `#[verifier::external_body]`. See §5.

**Clause C-ST-13 (AUTHORED):** `LatticeCache.phase` is **non-empty** (`phase.len() > 0`). Violation at redb_store.rs:141 corrupts the store.

---

### 2.6 `tables` module

```rust
pub mod tables {
  pub const ANSWERS: &str = "answers";
  pub const EXTRACTIONS: &str = "extractions";
  pub const PROJECT_METADATA: &str = "project_metadata";
  pub const LATTICE_CACHE: &str = "lattice_cache";
}
```

**Clause C-ST-14 (AUTHORED):** Each constant is **non-empty** and the four are **pairwise distinct**. This is a compile-time fact via const evaluation.

---

## 3. Error Taxonomy

This module produces no errors — it is pure data. Errors that arise from these types originate in **consuming modules**:

| Error site | Error kind | Downstream module |
|---|---|---|
| `redb_store.rs:106` | Empty `input_hash` key corrupts redb map | `redb_store` |
| `redb_store.rs:141` | Empty `phase` key corrupts redb map | `redb_store` |
| `redb_store.rs:188` | Empty `step_id` key corrupts redb map | `redb_store` |
| `transcript_store` | Malformed `fields` JSON fails parsing | `transcript_store` |

No `Result`, `Error`, or `Try` types are defined in this module.

---

## 4. Boundary Map

```
┌─────────────────────────────────────────────────────────┐
│  PURE DATA LAYER (this module)                          │
│  Zero I/O, zero concurrency, zero unsafe                 │
│  #![forbid(unsafe_code)] at module top                   │
│                                                         │
│  Types: AnswerRecord, ExtractionCache,                  │
│         ProjectMetadata, LatticeCache, Confidence        │
│  Constructors: new, from_answer, with_current_timestamp │
│  Constants: tables::*                                    │
└─────────────────────────────────────────────────────────┘
         │                                    ▲
         ▼                                    │
┌──────────────────┐    serde_json           ┌──────────────────┐
│ STORAGE BOUNDARY │ ──────────────────────► │  PERSISTENCE     │
│ (redb / Fjall)   │  Serialize/Deserialize │  (redb_store,    │
└──────────────────┘                         │  fjall_event_store)│
         │                                    └──────────────────┘
         ▼
┌──────────────────┐
│  CHRONO BOUNDARY  │  chrono::Utc::now().to_rfc3339()
│  (time authority) │
└──────────────────┘
```

**Storage boundary:** All four record types cross the storage boundary via `serde_json::Serialize` / `serde_json::Deserialize`. The boundary is trusted to the serde_json library contract.

**Time boundary:** `chrono::Utc::now().to_rfc3339()` is the sole time authority. It appears only in `with_current_timestamp` constructors.

**No network boundary, no FFI boundary, no unsafe.**

---

## 5. Hazard Analysis

### H-ST-1: Empty map keys (rust-core invariant violation)
- **Severity:** High
- **Likelihood:** Medium — reachable through public `new()` constructors
- **Effect:** Redb map corruption: empty string key inserted at redb_store.rs:106/141/188; subsequent lookups by the correct key miss the entry.
- **Affected fields:** `step_id`, `input_hash`, `phase`, `mode_preference`, `current_phase`
- **Mitigation:** Contract asserts non-empty; production callers (redb_store) are trusted to validate before insertion. The proof bridge maps to redb_store behavior tests.
- **Residual risk:** Types cannot enforce non-empty without a newtype wrapper or a smart constructor that validates. Representable illegal state remains.

### H-ST-2: Vacuous RFC 3339 spec under external_body (proof obligation gap)
- **Severity:** Medium
- **Affected:** PO-V7b, PO-V9b (RFC 3339 parse property)
- **Mechanism:** `#[verifier::external_body]` on `chrono::DateTime::parse_from_rfc3339()` delegates the parse-success ensures to the library body. The spec proves nothing beyond the library's own contract.
- **Mitigation:** Reclassify PO-V7b/PO-V9b as proptest behavior tests (lifts existing `test_project_metadata_with_current_timestamp` / `test_lattice_cache_with_current_timestamp`). The structural equality `created_at == updated_at` (PO-V7a/PO-V9a) remains non-vacuous and verifiable by Verus.
- **Status:** Vacuity accepted and documented. Not a blocker — the behavioral property is covered by the test suite and proptest.

### H-ST-3: Arbitrary-string timestamp outside with_current_timestamp
- **Severity:** Low
- **Affected fields:** `timestamp` (AnswerRecord, ExtractionCache), `created_at`/`updated_at` (ProjectMetadata via `new()`)
- **Mechanism:** Any `String` is accepted. A consumer that deserializes and re-serializes loses no data, but cannot assume RFC 3339 format.
- **Mitigation:** Contract documents the scope of the RFC 3339 guarantee. Consumers that need RFC 3339 must use records created via `with_current_timestamp`.

### H-ST-4: ExtractionCache.fields as unvalidated JSON string
- **Severity:** Low
- **Affected:** `ExtractionCache.fields`
- **Mechanism:** The doc comment says "JSON object" but no parsing validation occurs at construction. An arbitrary string is accepted.
- **Mitigation:** Consumer (transcript_store) is responsible for parsing. If parsing fails, it is a consumer error, not a type invariant violation.

### H-ST-5: mode_preference and current_phase as open strings
- **Severity:** Low
- **Affected:** `ProjectMetadata.mode_preference`, `ProjectMetadata.current_phase`
- **Mechanism:** No enumerated set enforced. `"anything"` is accepted.
- **Mitigation:** No consumer currently parses these as enums. Open string is acceptable for current usage.

---

## 6. Clause Ratification Map

| Clause ID | Description | Status | Origin | Notes |
|---|---|---|---|---|
| C-ST-1 | `Confidence` 3-variant closed set + serde | **RATIFIED** | AUTHORED | Confirmed by plan REQ-ST-1, REQ-ST-2 |
| C-ST-2 | `AnswerRecord::new` total | **RATIFIED** | AUTHORED | Confirmed by REQ-ST-4 |
| C-ST-3 | `from_answer` typestate: High + !ai_generated | **RATIFIED** | AUTHORED | Confirmed by REQ-ST-3 |
| C-ST-4 | `step_id` non-empty | **RATIFIED** | AUTHORED | Q1 decision; redb_store.rs:188 consumer proof site |
| C-ST-5 | `ExtractionCache::new` total | **RATIFIED** | AUTHORED | Confirmed by REQ-ST-5 |
| C-ST-6 | `input_hash` non-empty | **RATIFIED** | AUTHORED | Q1 decision; redb_store.rs:106 consumer proof site |
| C-ST-7 | `fields` arbitrary string | **RATIFIED** | AUTHORED | Consumer parses; not enforced |
| C-ST-8 | `ProjectMetadata::new` total | **RATIFIED** | AUTHORED | Confirmed by REQ-ST-6 |
| C-ST-9a | `with_current_timestamp`: `created_at == updated_at` | **RATIFIED** | AUTHORED | Structural; non-vacuous Verus proof |
| C-ST-9b | `with_current_timestamp`: RFC 3339 parseability | **RATIFIED (VACUOUS)** | AUTHORED | Q3 decision; delegated to proptest behavior test |
| C-ST-10 | `mode_preference`, `current_phase` non-empty | **RATIFIED** | AUTHORED | Q1 decision; open string (not enumerated) |
| C-ST-11 | `LatticeCache::new` total | **RATIFIED** | AUTHORED | Confirmed by REQ-ST-8 |
| C-ST-12a | `with_current_timestamp`: structural timestamp | **RATIFIED** | AUTHORED | Structural; non-vacuous |
| C-ST-12b | `with_current_timestamp`: RFC 3339 parseability | **RATIFIED (VACUOUS)** | AUTHORED | Q3 decision; delegated to proptest |
| C-ST-13 | `phase` non-empty | **RATIFIED** | AUTHORED | Q1 decision; redb_store.rs:141 consumer proof site |
| C-ST-14 | `tables::*` non-empty and pairwise distinct | **RATIFIED** | AUTHORED | Confirmed by REQ-ST-10 |

**12 INFERRED → 15 AUTHORED clauses** (C-ST-1 through C-ST-14, with C-ST-9/C-ST-12 each split into a/b).

---

## 7. Open Refinement Questions — Resolved

| Q# | Question | Decision | Rationale |
|---|---|---|---|
| Q1 | Are `step_id`, `input_hash`, `phase`, `mode_preference`, `current_phase` contractually non-empty? | **YES — non-empty invariant** | redb map keys at redb_store.rs:106,141,188 are corrupted by empty strings. The contract asserts non-empty; consumer proof sites in redb_store prove adherence. |
| Q2 | Are timestamp fields RFC 3339 outside `with_current_timestamp`? | **NO — arbitrary String outside** | Only `with_current_timestamp` constructors produce RFC 3339 (single chrono call, shared via clone). The `new()` constructors accept any String. No timestamp parser spec needed for `new()` paths. |
| Q3 | How to resolve vacuity of PO-V7/V9 under `#[verifier::external_body]`? | **SPLIT + DOCUMENT VACUITY** | PO-V7a/PO-V9a: structural equality → Verus (non-vacuous). PO-V7b/PO-V9b: RFC 3339 parse → reclassified as proptest behavior test (lifts existing chrono tests). Vacuity explicitly documented as accepted risk. |

---

## 8. Proof Seed Intent (hint for proof-planner)

| Seed | Target | Lane hint | Intent |
|---|---|---|---|
| REQ-ST-1 | `Confidence` enum | Verus | Match exhaustiveness over 3 variants; codomain `{0,1,2}` |
| REQ-ST-2 | `Confidence` serde encoding | Verus + proptest | External body serde call; round-trip via proptest |
| REQ-ST-3 | `from_answer` typestate | Verus | `ensures` clause on constructor body |
| REQ-ST-4 | `AnswerRecord::new` totality | Verus | Faithful-copy postcondition |
| REQ-ST-5 | `ExtractionCache::new` totality | Verus | Faithful-copy postcondition |
| REQ-ST-6 | `ProjectMetadata::new` totality | Verus | Faithful-copy postcondition |
| REQ-ST-7a | `created_at == updated_at` | Verus | Structural equality; references single `now` clone |
| REQ-ST-7b | RFC 3339 parseability | proptest | Behavior test; lifts existing chrono test |
| REQ-ST-8 | `LatticeCache::new` totality | Verus | Faithful-copy postcondition |
| REQ-ST-9a | Structural timestamp | Verus | References chrono call directly |
| REQ-ST-9b | RFC 3339 parseability | proptest | Behavior test; lifts existing chrono test |
| REQ-ST-10 | `tables::*` distinctness | Verus | Compile-time const assertion |
| REQ-ST-11 | Serde round-trip all 5 types | proptest | Property-based round-trip |

---

*End of contract. Authored by `rust-contract` agent — bead `cl-5dp`.*
