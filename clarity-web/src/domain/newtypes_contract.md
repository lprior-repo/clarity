# Domain Contract — `clarity-web/src/domain/newtypes.rs`

| Field | Value |
|---|---|
| **Bead** | `cl-0n6` |
| **Module** | `clarity-web/src/domain/newtypes.rs` |
| **Contract status** | **AUTHORED** (supersedes `INFERRED` clauses in `proofs/newtypes-proof-plan.md §3`) |
| **Author** | `rust-contract` |
| **Date** | 2026-06-21 |

---

## 1. Ubiquitous Language

### 1.1 Value Objects

#### `AnswerId` — Non-empty answer identifier
- **Type**: `newtype(String)` wrapping a non-empty, non-whitespace-only string.
- **Domain**: Any `String` `s` where `!s.trim().is_empty()`.
- **Invariant**: The inner `String` is stored verbatim — surrounding whitespace is **preserved** and is **not** a rejection trigger.
- **Ex-example**: `"  abc  "` is valid; `"   "` (whitespace-only) is invalid.
- **Serde**: `try_from = "String"` / `into = "String"`. JSON round-trip is identity for well-formed input.

#### `StepId` — Non-empty step identifier
- Same contract as `AnswerId`. Identical `try_from` body pattern.
- **Invariant**: `!s.trim().is_empty()`; inner string stored verbatim.

#### `BeadId` — Non-empty bead identifier
- Same contract as `AnswerId`. Identical `try_from` body pattern.
- **Invariant**: `!s.trim().is_empty()`; inner string stored verbatim.

#### `AnswerValue` — Arbitrary user answer text
- **Type**: `newtype(String)` with **no validation constraints**.
- **Domain**: Any `String`, including the empty string.
- **Serde**: `#[serde(transparent)]`. JSON representation is the inner string verbatim.
- **Default**: `AnswerValue::default()` is the empty string.

#### `Timestamp` — RFC 3339 formatted wall-clock time
- **Type**: `newtype(String)` wrapping a valid RFC 3339 / ISO-8601 timestamp.
- **Domain**: Any `String` `s` where `!s.trim().is_empty()` AND `chrono::DateTime::parse_from_rfc3339(&s).is_ok()`.
- **Construction**: `Timestamp::now()` calls `chrono::Utc::now().to_rfc3339()` — a wall-clock read.
- **Serde**: `try_from = "String"` / `into = "String"`.

### 1.2 Error Variant

#### `NewtypeError::Empty`
Single-variant error. Covers **all** validation failure modes:
- Empty string input.
- Whitespace-only string input (per `s.trim().is_empty()`).
- Malformed RFC 3339 input for `Timestamp`.

**Contractual decision (Q2 — ratified):** Collapsing RFC 3339 parse errors onto `NewtypeError::Empty` is **contractual**. `Timestamp` is a pure format wrapper; distinguishing "malformed RFC 3339" from "empty" does not change the recovery path for any caller. A separate `NewtypeError::Malformed` variant is **not required**.

### 1.3 Trait Surface

| Trait | For | Contract |
|---|---|---|
| `TryFrom<String>` | `AnswerId`, `StepId`, `BeadId` | `Ok(Self(s))` iff `!s.trim().is_empty()`; inner stored verbatim |
| `TryFrom<String>` | `Timestamp` | `Ok(Self(s))` iff `!s.trim().is_empty()` AND RFC 3339 parse succeeds |
| `FromStr` | All five | Equivalent to `try_from(s.to_string())` — round-trips identically |
| `From<X> for String` | All five | `String::from(x) == x.0` — identity extraction |
| `From<String>`, `From<&str>` | `AnswerValue` | Identity conversion; inner preserved verbatim |
| `From<AnswerValue> for String` | `AnswerValue` | Identity conversion |
| `as_str()` | All five | Returns `&self.0[..]` — full inner string as `&str` |
| `Display::fmt` | All five | Writes inner `String` verbatim to formatter |
| `Default` | `AnswerValue` | Empty string (inner `String::default()`) |
| `Default` | `Timestamp` | Delegates to `Timestamp::now()` — RFC 3339 wall-clock time |
| `Serialize` / `Deserialize` | All five | Serde round-trip is identity for well-formed input |

---

## 2. Typestates

All five newtypes are **always-valid** after successful construction:

| Type | Conditionally-valid? | Validation point | Post-validation state |
|---|---|---|---|
| `AnswerId` | **Yes** | `try_from` / `new` / `from_str` | Inner string is non-empty after trim; always valid |
| `StepId` | **Yes** | `try_from` / `new` / `from_str` | Inner string is non-empty after trim; always valid |
| `BeadId` | **Yes** | `try_from` / `new` / `from_str` | Inner string is non-empty after trim; always valid |
| `AnswerValue` | **No** | None — unconstrained | Always valid (including empty) |
| `Timestamp` | **Yes** | `try_from` / `new` / `from_str` / `now` | Inner string is RFC 3339 parseable; always valid |

There is no `Option<AnswerId>` or `Result<AnswerId>` stored in any field. The type system enforces validity. The only way to construct an invalid instance is via an explicit `unsafe` block or a bug in this module — both are forbidden by `unsafe_code = "forbid"` at workspace and module level.

---

## 3. Error Taxonomy

### 3.1 Variant Inventory

```
NewtypeError::Empty
  └── Trigger: s.trim().is_empty()  [AnswerId, StepId, BeadId]
  └── Trigger: s.trim().is_empty() OR parse_from_rfc3339 fails [Timestamp]
```

**No other variants exist.** This is a deliberate design decision:
- `Timestamp` parse failures and empty-input failures both indicate "this string cannot be used as a Timestamp" — callers handle both identically (reject/return error).
- Adding `NewtypeError::Malformed` would increase the error surface without changing any caller behaviour.

### 3.2 Error Fires When

| Call site | Condition | Variant emitted |
|---|---|---|
| `AnswerId::try_from("")` | `s.trim().is_empty()` | `Empty` |
| `AnswerId::try_from("   ")` | `s.trim().is_empty()` | `Empty` |
| `AnswerId::try_from("  abc  ")` | `!s.trim().is_empty()` | `Ok` (stored verbatim as `"  abc  "`) |
| `Timestamp::try_from("not-a-timestamp")` | `parse_from_rfc3339` fails | `Empty` |
| `Timestamp::try_from("2026-01-01T00:00:00Z")` | parse succeeds | `Ok` |

---

## 4. Workflows

### 4.1 Validated Identifier Workflow (AnswerId / StepId / BeadId)

```
External Input (String)
        │
        ▼
  try_from(s)  ──trim().is_empty()?──► Yes ──► Err(NewtypeError::Empty)
        │
       No
        │
        ▼
  Ok(Self(s))  ──inner stored verbatim──►  Always-valid instance
        │
        ▼
   as_str()  ──returns &self.0[..]────►  &str view of inner
   Display::fmt  ──writes inner────────►  Formatted output
   Into<String>  ──extracts inner────►  Original String
   serde JSON  ──round-trip──────────►  Identity
```

**No state transitions after construction.** The instance is immutable and permanently valid.

### 4.2 Timestamp Workflow

```
External Input (String)
        │
        ▼
  try_from(s)  ──trim().is_empty()?──► Yes ──► Err(NewtypeError::Empty)
        │
       No
        │
        ▼
  parse_from_rfc3339(&s)  ──fails?──► Yes ──► Err(NewtypeError::Empty)
        │
       No
        │
        ▼
  Ok(Self(s))  ──inner stored verbatim──►  Always-valid RFC 3339 instance
        │
        ▼
  Timestamp::now()  ──chrono::Utc::now()──►  Wall-clock RFC 3339 instance
  Timestamp::default()  ──delegates to now()──►  Same as above
```

### 4.3 AnswerValue Workflow

```
Any String (including "")
        │
        ▼
  AnswerValue::new(s) / From<String> / From<&str>
        │
        ▼
  Always-valid instance (no validation)
        │
        ▼
  as_str() / Display / Into<String> / serde(透明)
```

---

## 5. Hazards

### 5.1 Clippy Lint Hazard (F-BLOCK-2 from plan-review)

**Hazard**: `#[cfg(test)]` proptest functions placed inside `clarity-web/src/domain/newtypes.rs` will fail `cargo clippy` because `clarity-web/src/domain/mod.rs:7–9` unconditionally denies `clippy::unwrap_used`, `clippy::expect_used`, and `clippy::panic` at module level — these attributes are **not** gated by `cfg(test)`.

**Impact**: Any `.expect(...)` in a proptest body inside the domain module tree will cause a **compile error**, not just a lint warning.

**Resolution** (per repair-guide Change 2): proof-writer should create proptest at `clarity-web/tests/newtypes_proptest.rs` (outside the `domain/` module tree), OR use `.unwrap_or_default()` / `.unwrap_or_else(|_| ...)` instead of `.expect(...)` in test bodies, OR add `#[allow(clippy::expect_used, clippy::unwrap_used)]` to each test function.

### 5.2 Panic-Prone Sites Inventory (for this module only)

Per `formal-verification-report.md §3` (cl-2vr finding), `clarity-web` has 901 panic-prone sites across the crate. **This module (`newtypes.rs`) has zero panic-prone sites.** Verified by direct inspection:
- 0 × `.unwrap()`
- 0 × `.expect(...)`
- 0 × `panic!`
- 0 × `todo!`
- 0 × `unimplemented!`
- 0 × `unsafe` blocks

The panic-freedom basis for `newtypes.rs` is the module-level inventory, not the (inert) workspace lint configuration.

### 5.3 Trusted Boundary Hazards

| Boundary | Trust | Hazard if violated |
|---|---|---|
| `chrono::DateTime::parse_from_rfc3339` | Extern library contract | `Timestamp::try_from` accepts invalid format; `Timestamp` invariant broken |
| `chrono::Utc::now().to_rfc3339()` | Extern library contract | `Timestamp::now()` produces non-RFC-3339 string; invariant broken |
| `String::trim()` / `String::trim().is_empty()` | Verus stdlib spec assumed correct | Validator predicates mis-evaluated; illegal strings may enter |

### 5.4 Schema Drift Hazard

`newtypes-obligations.planned.jsonl` uses `"schema_version":"proof-obligations/v1"` (plural) and lacks `domain_claim` fields. This must be corrected to `"proof-obligation/v1"` (singular) with `domain_claim` on every row before proof-writer can consume the obligations machine-readably. **This is F-BLOCK-1 from the plan review** — a blocker for the obligation pipeline.

---

## 6. Proof Seeds

Each seed anchors a Verus or proptest obligation to a specific source location. Lane profile is a hint; final lane decisions belong to `proof-planner`.

### 6.1 AnswerId / StepId / BeadId Validator Seeds

| # | Source location | Property | Lane | Clause |
|---|---|---|---|---|
| PS-NT-01 | `newtypes.rs:59` (`AnswerId::try_from`) | `try_from(s).is_ok() ⇔ !s.trim().is_empty()`; on `Ok`, inner is `s` verbatim | V | REQ-NT-1 |
| PS-NT-02 | `newtypes.rs:115` (`StepId::try_from`) | Same as PS-NT-01 | V | REQ-NT-2 |
| PS-NT-03 | `newtypes.rs:171` (`BeadId::try_from`) | Same as PS-NT-01 | V | REQ-NT-3 |
| PS-NT-04 | `newtypes.rs:70` (`AnswerId::from_str`) | `from_str(s) == try_from(s.to_string())` equivalence | V | REQ-NT-4 |
| PS-NT-05 | `newtypes.rs:126` (`StepId::from_str`) | Same as PS-NT-04 | V | REQ-NT-5 |
| PS-NT-06 | `newtypes.rs:182` (`BeadId::from_str`) | Same as PS-NT-04 | V | REQ-NT-6 |
| PS-NT-07 | `newtypes.rs:38` (`AnswerId::as_str`) | `as_str() == &self.0[..]` | V | REQ-NT-10 |
| PS-NT-08 | `newtypes.rs:45` (`AnswerId::Display::fmt`) | `format!("{}", id) == id.0`; external_body for fmt machinery | V | REQ-NT-11 |
| PS-NT-09 | `newtypes.rs:51` (`From<AnswerId> for String`) | `String::from(id) == id.0` | V | REQ-NT-9 |
| PS-NT-10 | `newtypes.rs:33` (`AnswerId::new`) | Delegates to `try_from` — same contract as PS-NT-01 | V | REQ-NT-1 |

### 6.2 Timestamp Seeds

| # | Source location | Property | Lane | Clause |
|---|---|---|---|---|
| PS-NT-11 | `newtypes.rs:285–292` (`Timestamp::try_from`) | `is_ok() ⇔ (!s.trim().is_empty() ∧ parse_ok)`; on `Ok` inner is `s` verbatim; parse error collapses to `Empty` — **contractual** (see Q2 decision) | V | REQ-NT-7 |
| PS-NT-12 | `newtypes.rs:259` (`Timestamp::now`) | `result.as_str()` parses via `chrono::DateTime::parse_from_rfc3339`; extern_spec on chrono | V | REQ-NT-13 |
| PS-NT-13 | `newtypes.rs:299` (`Timestamp::from_str`) | Equivalence with `try_from(s.to_string())` | V | REQ-NT-8 |
| PS-NT-14 | `newtypes.rs:265` (`Timestamp::as_str`) | `as_str() == &self.0[..]` | V | REQ-NT-10 |
| PS-NT-15 | `newtypes.rs:271` (`Timestamp::Display::fmt`) | `format!("{}", ts) == ts.0`; external_body | V | REQ-NT-11 |
| PS-NT-16 | `newtypes.rs:305` (`Timestamp::default`) | Delegates to `now()` — same extern_spec chain as PS-NT-12 | V | REQ-NT-14 |
| PS-NT-17 | `newtypes.rs:276` (`From<Timestamp> for String`) | `String::from(ts) == ts.0` | V | REQ-NT-9 |

### 6.3 AnswerValue Seeds

| # | Source location | Property | Lane | Clause |
|---|---|---|---|---|
| PS-NT-18 | `newtypes.rs:198` (`AnswerValue::new`) | `new(s).0 == s`; const fn; unconstrained by design | V | REQ-NT-12 |
| PS-NT-19 | `newtypes.rs:204` (`AnswerValue::is_empty`) | `is_empty() == self.0.is_empty()` | V | REQ-NT-12 |
| PS-NT-20 | `newtypes.rs:210` (`AnswerValue::as_str`) | `as_str() == &self.0[..]` | V | REQ-NT-12 |
| PS-NT-21 | `newtypes.rs:215` (`AnswerValue::Display::fmt`) | `format!("{}", v) == v.0`; external_body | V | REQ-NT-11 |
| PS-NT-22 | `newtypes.rs:221–237` (`From` impls) | All are identity conversions on inner String | V | REQ-NT-12, REQ-NT-23 |
| PS-NT-23 | `newtypes.rs:192` (`#[serde(transparent)]`) | JSON representation equals inner String verbatim | P | REQ-NT-16 |

### 6.4 Serde Boundary Seeds

| # | Source location | Property | Lane | Clause |
|---|---|---|---|---|
| PS-NT-24 | `newtypes.rs:24` (`AnswerId` serde attrs) | `serde_json round-trip is identity` for well-formed input | P | REQ-NT-15 |
| PS-NT-25 | `newtypes.rs:80` (`StepId` serde attrs) | Same as PS-NT-24 | P | REQ-NT-15 |
| PS-NT-26 | `newtypes.rs:136` (`BeadId` serde attrs) | Same as PS-NT-24 | P | REQ-NT-15 |
| PS-NT-27 | `newtypes.rs:245` (`Timestamp` serde attrs) | Same as PS-NT-24 | P | REQ-NT-15 |

---

## 7. Open Domain Decisions (Q1 / Q2 / Q3)

### Q1 — Surrounding Whitespace Preservation

**Decision: RATIFIED AS-IS — whitespace-only rejection is the FULL contract.**

`AnswerId` / `StepId` / `BeadId` accept strings with leading/trailing whitespace verbatim. The validator only checks `s.trim().is_empty()` (rejects if empty after trim) and stores the original string. `"  abc  "` is a valid `AnswerId`.

**Rationale**: The consuming modules (upstream/downstream of this module) that use these IDs only care that the ID is non-empty. Preserving verbatim whitespace avoids unnecessary allocation. If surrounding whitespace were also a rejection trigger, the fix would be `if s != s.trim() { Err(...) }` — but that would change the source, which is out of scope for this contract.

**Proof implication**: `PO-NT-V-01..V-03` must assert `on success inner == s` (verbatim), not `on success inner == s.trim()`.

### Q2 — Parse Error → NewtypeError::Empty

**Decision: RATIFIED AS-IS — collapsing onto `Empty` is contractual, not a bug.**

`Timestamp::try_from` emits `NewtypeError::Empty` for both empty/whitespace input AND malformed RFC 3339 input. No `NewtypeError::Malformed` variant exists.

**Rationale**: `Timestamp` is a pure format wrapper. Callers treat all validation failures identically (reject and propagate). Distinguishing "malformed" from "empty" does not change any recovery path. Adding a variant would increase the error surface without behavioural benefit.

**Proof implication**: `PO-NT-V-07` spec must not distinguish two error cases — one error variant, one failure mode for the spec.

### Q3 — AnswerValue Unconstrained

**Decision: RATIFIED AS-IS — `AnswerValue` is truly unconstrained.**

`AnswerValue` accepts any `String`, including empty. No validator invariants apply.

**Rationale**: Per source doc comment (line 190: "The value of an answer — can be empty"), this is an explicit design decision. `AnswerValue` represents user-provided text content that may legitimately be blank.

**Proof implication**: `PO-NT-V-22..V-23` and `PO-NT-P-08` stand as written. No refinement predicates required.

---

## 8. Downstream Contract Implications

The five newtypes in this module are **primitive value types** consumed throughout `clarity-web` and potentially the broader workspace. Any module that:
- Stores `AnswerId` / `StepId` / `BeadId` in a struct field
- Passes `Timestamp` across a serialization boundary
- Constructs any of these types from external input

…inherits the invariants of this contract:
1. **Non-empty IDs**: Only constructed via the `try_from` path; no `unsafe` can create an invalid ID.
2. **RFC 3339 Timestamps**: Only constructed via `try_from` or `now()`; always parseable.
3. **Unconstrained AnswerValue**: Accepts any string; no recovery needed for "invalid AnswerValue".
4. **Single error variant**: All newtype construction failures surface as `NewtypeError::Empty`.

---

*End of contract.*
