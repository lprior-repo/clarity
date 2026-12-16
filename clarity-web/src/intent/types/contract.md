# Intent Types Contract — `clarity-web/src/intent/types/behavior.rs`

| Field | Value |
|---|---|
| **Bead** | `cl-ooz` |
| **Module** | `clarity-web/src/intent/types/behavior.rs` (236 LOC: 119 production + 117 test) |
| **Artifact version** | `contract/v1` |
| **Author** | `rust-contract` |
| **Date** | 2026-12-16 |
| **Contract status** | **AUTHORED** — canonical contract for this module. Ratifies or corrects every `INFERRED` clause in `proofs/behavior-proof-plan.md §3` (REQ-BH-1..REQ-BH-14) and resolves the three open algebraic decisions in that section. |
| **Supersedes** | The earlier `behavior_contract.md` draft in this directory (retained as a historical record; this file is the single canonical contract) and all `INFERRED` clause text in the proof plan. |

---

## 1. Ubiquitous Language

| Term | Type | Definition |
|---|---|---|
| `Behavior` | Struct | A named, verifiable unit of intent; the primitive of the intent-DSL type algebra. Five fields: `name`, `description`, `verification`, `preconditions`, `postconditions`. |
| `Behavior::new(name)` | Constructor | Partial function, total on valid snake_case names; produces the **canonical empty element**. |
| Canonical empty element | Law L1 | `Behavior::new(s)` on success yields `description == ""`, `verification == None`, `preconditions == []`, `postconditions == []`. |
| snake_case name | Predicate | `is_ascii_lowercase(first_char) ∧ all(remaining chars ∈ {lowercase, digit, '_'})`. |
| `MAX_PRECONDITIONS` | Contract constant | Exact numeric bound = **20**; **part of the public contract** (see §2, Decision 1). |
| `MAX_POSTCONDITIONS` | Contract constant | Exact numeric bound = **20**; **part of the public contract** (see §2, Decision 1). |
| `with_description` | Builder | Owned (consumes `self`); replaces `description` only. |
| `with_verification` | Builder | Owned (consumes `self`); **replaces** the `verification` slot with `Some(v)` (see §2, Decision 2). |
| `add_precondition` / `add_postcondition` | Builder | Mutable fluent (`&mut self -> &mut Self`); appends one `String`; **public contract** (see §2, Decision 3). |
| `validate` | Predicate | `Ok(()) ⇔ preconditions.len() ≤ MAX ∧ postconditions.len() ≤ MAX`. |
| `Behavior` serde surface | Law L7 | `Serialize + Deserialize` derived; round-trip is a structural isomorphism. |

---

## 2. Resolved Algebraic Decisions

These answer the three open questions in `proofs/behavior-proof-plan.md §3`. They are now **closed**; `proof-writer` may proceed.

### Decision 1 — `MAX_PRECONDITIONS = 20` / `MAX_POSTCONDITIONS = 20`: contract or implementation detail?

**DECIDED: CONTRACTUAL INVARIANTS.** Both bounds are part of the public contract as exact named constants.

**Basis:**
1. **Observable via `TypeError` payloads.** `TypeError::TooManyPreconditions(String, usize, usize)` and `TooManyPostconditions(String, usize, usize)` (`type_error.rs:58–63`) carry the bound as the **third tuple field**; callers that pattern-match observe it.
2. **Baked into the display template.** The `#[error("... (maximum {2})")]` attributes format the bound into the user-facing message; changing the constant without the template would misreport.
3. **Proof-boundary dependency.** PO-V8 and PO-V13 reference the bound directly in their Verus specs.

**Proof implication:** specs MUST reference the **named bound** (`MAX_PRECONDITIONS` / `MAX_POSTCONDITIONS`), not the bare literal `20`, so spec and source stay in sync if the constant changes. Changing either constant is a **breaking change to the error surface**.

### Decision 2 — `with_verification`: replacement or accumulation?

**DECIDED: REPLACEMENT (definitive).** The second call overwrites the first; there is no accumulation.

**Basis:**
1. The field is a single `Option<Verification>` slot (`behavior.rs:37`), not a `Vec`/`HashSet`.
2. `Self { verification: Some(v), ..self }` (`behavior.rs:79–82`) unconditionally sets the slot; there is no `push`, `extend`, or `or`-merge.
3. The right-most-wins law (L3, REQ-BH-10) is sound **only** under replacement. Under accumulation L3 would be unsound and PO-V10 would be the wrong obligation.

**Proof implication:** PO-V7 and PO-V10 assert replacement. If accumulation is ever wanted, the field type must change to `Vec<Verification>` (or a new `add_verification` method added); that is outside this contract.

### Decision 3 — `add_precondition(&mut self) -> &mut Self`: part of the public contract?

**DECIDED: YES — part of the public contract.**

**Basis:**
1. Visibility is `pub` (`behavior.rs:86`); no `pub(crate)` restriction, no `#[doc(hidden)]`.
2. `#[must_use]` is **deliberately absent** (contrast `with_description`/`with_verification`, which carry it) — the fluent return is the intended use; callers chain and discard the `&mut Self`.
3. The sibling `Feature::add_dependency(&mut self) -> &mut Self` (`feature.rs:74`) uses the identical pattern, confirming the house convention.
4. The fluent-builder law (L4, REQ-BH-11) **depends on this signature**; changing it to `()` or `-> Self` would break the chaining law.

**Proof implication:** PO-V4, PO-V11, PO-V12 assume the `&mut Self` aliasing return. Verus specs must track the self-aliasing with the `old` / `*self'` pattern and must **not** assume ownership transfer. The method is **not** content-idempotent (L5: adding the same string twice yields two entries).

---

## 3. Contract Clauses (AUTHORED)

Each clause is keyed to its requirement ID and proof-plan obligation ID. Every clause carries `clause_origin: AUTHORED` and a verdict against the inferred text in `behavior-proof-plan.md §3`.

### REQ-BH-1 / PO-V1 — snake_case name classifier

- **clause_origin:** `AUTHORED`
- **Verdict vs. plan §3:** **RATIFIED (as-is).** The inferred text is accurate. Clarifications: the predicate is **total** over `&str` (defined for all inputs, including `""`, which returns `false` for lack of a first char); the first-char check already satisfies the set-membership for the first char.
- **Clause:** `is_valid_behavior_name(s) -> true` **iff** `s.chars().next()` is `Some(first)` with `first.is_ascii_lowercase()`, **and** `s.chars().skip(1).all(|ch| ch.is_ascii_lowercase() ∨ ch.is_ascii_digit() ∨ ch == '_')`.

### REQ-BH-2 / PO-V2 — `Behavior::new` Ok/Err predicate

- **clause_origin:** `AUTHORED`
- **Verdict vs. plan §3:** **RATIFIED (as-is).**
- **Clause:** `Behavior::new(s).is_ok() ⇔ is_valid_behavior_name(&s)`. On failure the sole `Err` arm is `TypeError::InvalidBehaviorName(s)` carrying the rejected name **verbatim**; no other `TypeError` variant is reachable from `new` (`behavior.rs:56` is the only `return Err`).

### REQ-BH-3 / PO-V3 — Canonical empty element (L1)

- **clause_origin:** `AUTHORED`
- **Verdict vs. plan §3:** **RATIFIED (as-is).**
- **Clause:** If `Behavior::new(s) = Ok(b)` then `b.name == s`, `b.description == ""`, `b.verification == None`, `b.preconditions == []`, `b.postconditions == []`. This is the **identity element** of the builder algebra.

### REQ-BH-4 / PO-V4 — `add_precondition` append + preserve (L4, L5)

- **clause_origin:** `AUTHORED`
- **Verdict vs. plan §3:** **RATIFIED (as-is).**
- **Clause:** After `b.add_precondition(c)`: `b.preconditions == old(b.preconditions) ++ [c]` (exactly one element appended); `name`, `description`, `verification`, `postconditions` are byte-equal to `old(...)`; no deduplication; `Vec::len` increases by exactly 1. The `&mut Self` return aliases `self` in the post-state (Decision 3).

### REQ-BH-5 / PO-V5 — `add_postcondition` symmetric append (L4, L5)

- **clause_origin:** `AUTHORED`
- **Verdict vs. plan §3:** **RATIFIED (as-is).**
- **Clause:** Symmetric to REQ-BH-4 on `postconditions`.

### REQ-BH-6 / PO-V6 — `with_description` field-replace (L2)

- **clause_origin:** `AUTHORED`
- **Verdict vs. plan §3:** **RATIFIED (as-is).**
- **Clause:** `b.with_description(d)` returns `Self` with `result.description == d` and `result.{name, verification, preconditions, postconditions} == old(b).{...}`. Self-consuming (move) builder.

### REQ-BH-7 / PO-V7 — `with_verification` field-replace (L2)

- **clause_origin:** `AUTHORED`
- **Verdict vs. plan §3:** **RATIFIED (as-is).** Reinforces Decision 2.
- **Clause:** `b.with_verification(v)` returns `Self` with `result.verification == Some(v)` and all other fields copied from `old(b)`. Replacement, not accumulation.

### REQ-BH-8 / PO-V8 — `validate` bounded predicate

- **clause_origin:** `AUTHORED`
- **Verdict vs. plan §3:** **RATIFIED (as-is).** Reinforces Decision 1. Clarification: the two bound checks run **in order** — `preconditions` first, then `postconditions` — so a `TooManyPreconditions` error takes precedence when both lists are over bound.
- **Clause:** `validate(&self).is_ok() ⇔ self.preconditions.len() ≤ MAX_PRECONDITIONS ∧ self.postconditions.len() ≤ MAX_POSTCONDITIONS`. On failure: `Err(TooManyPreconditions(name.clone(), n, MAX_PRECONDITIONS))` iff `preconditions.len() > MAX_PRECONDITIONS` (where `n = preconditions.len()`); else `Err(TooManyPostconditions(name.clone(), n, MAX_POSTCONDITIONS))` iff `postconditions.len() > MAX_POSTCONDITIONS`. The boundary at exactly `MAX` is **inclusive-ok**; `MAX + 1` is **exclusive-err**. Specs reference the named bound, not the literal.

### REQ-BH-9 / PO-V9 — Builder commutativity (L2)

- **clause_origin:** `AUTHORED`
- **Verdict vs. plan §3:** **RATIFIED (as-is).**
- **Clause:** For any `b`, `d`, `v`: `b.with_description(d).with_verification(v) == b.with_verification(v).with_description(d)`, extensional across all 5 fields. The builders touch disjoint fields via `Self { field: x, ..self }`.

### REQ-BH-10 / PO-V10 — Right-most-wins (L3)

- **clause_origin:** `AUTHORED`
- **Verdict vs. plan §3:** **RATIFIED (as-is).** Holds only under Decision 2 (replacement).
- **Clause:** `b.with_description(d1).with_description(d2) == b.with_description(d2)` and `b.with_verification(v1).with_verification(v2) == b.with_verification(v2)`, extensional across all 5 fields. The second call's explicit field shadows the `..self` fallback.

### REQ-BH-11 / PO-V11 — Append order via fluent chain (L4)

- **clause_origin:** `AUTHORED`
- **Verdict vs. plan §3:** **RATIFIED (as-is).** Depends on Decision 3 (`&mut Self` signature). Clarification: the two chained calls share the same `*self` through the `&mut Self` return, so the second push observes the first.
- **Clause:** For any `b`, `x`, `y`: `b.add_precondition(x).add_precondition(y).preconditions == [x, y]`. The algebra is **list-shaped, not set-shaped**.

### REQ-BH-12 / PO-V12 — No deduplication (L5)

- **clause_origin:** `AUTHORED`
- **Verdict vs. plan §3:** **RATIFIED (as-is).**
- **Clause:** For any `b`, `s`: `b.add_precondition(s).add_precondition(s).preconditions.len() == 2` and both entries compare equal to `s`. No `contains`/`if` guard exists around the push (`behavior.rs:87`).

### REQ-BH-13 / PO-V13 — Validate monotonicity (L6)

- **clause_origin:** `AUTHORED`
- **Verdict vs. plan §3:** **RATIFIED (as-is).** Clarifications: conjunct (1) requires `validate(b).is_ok()` as stated (which also implies `postconditions` are within bound); conjunct (2) holds **unconditionally** because the `preconditions` check runs first (REQ-BH-8 ordering), so `len == MAX` followed by one append yields `Err(TooManyPreconditions(name, MAX+1, MAX))` regardless of `postconditions`.
- **Clause:** (1) If `b.preconditions.len() < MAX ∧ validate(b).is_ok()` then `validate(b.add_precondition(s)).is_ok()`. (2) If `b.preconditions.len() == MAX` then `validate(b.add_precondition(s)) == Err(TooManyPreconditions(name, MAX+1, MAX))`. (3) Symmetric for `postconditions`.

### REQ-BH-14 / PO-P1 — Serde round-trip (L7)

- **clause_origin:** `AUTHORED`
- **Verdict vs. plan §3:** **CORRECTED (minor).** The plan's inferred clause used `serde_json::to_string(&b).unwrap_or_default()`, which silently coerces a serialization failure to `""`. The ratified clause requires **`.unwrap()`**: no behavior impact (all five field types are infallibly serializable), but the spec must not mask a `to_string` failure. Clarification: the round-trip holds for **all** `Behavior` values, including over-bound ones, because `validate()` is a separate post-construction check and is **not** invoked during serde.
- **Clause:** For all `b: Behavior`: `serde_json::from_str::<Behavior>(&serde_json::to_string(&b).unwrap()) == Ok(b)`. All 5 fields (`String`, `String`, `Option<Verification>`, `Vec<String>`, `Vec<String>`) are serde-compatible; `Verification` (`verification.rs`) also derives `Serialize + Deserialize` over only `String` fields. The round-trip is a **structural isomorphism**.

---

## 4. Error Taxonomy

| Error variant | Origin | Payload | Trigger |
|---|---|---|---|
| `TypeError::InvalidBehaviorName(String)` | `Behavior::new` | The rejected name | `!is_valid_behavior_name(&name)` |
| `TypeError::TooManyPreconditions(String, usize, usize)` | `Behavior::validate` | `(name, actual_count, MAX=20)` | `preconditions.len() > MAX_PRECONDITIONS` |
| `TypeError::TooManyPostconditions(String, usize, usize)` | `Behavior::validate` | `(name, actual_count, MAX=20)` | `postconditions.len() > MAX_POSTCONDITIONS` |

All `TypeError` variants in this module are **deterministic** — same input always produces the same error. No probabilistic or timing-variant errors.

---

## 5. Type-System Invariants (Closed Set)

At contract-writing time `Behavior` has exactly **5 fields**. Clauses PO-V3, PO-V6, PO-V7 enumerate them explicitly; adding a 6th field breaks the Verus struct-literal specs at compile time, which is the correct enforcement mechanism.

The module is pure type algebra: **no I/O, no concurrency, no `unsafe`** (`#![forbid(unsafe_code)]` at module top, line 5, and workspace level). `Behavior` is constructed and consumed within one call; there is no retained lifecycle state inside the module.

---

*End of contract. This file is the single canonical contract for `intent/types/behavior.rs`; `behavior_contract.md` is retained only as a historical draft.*
