# Intent Contract — `clarity-web/src/intent/types/behavior.rs`

| Field | Value |
|---|---|
| **Bead** | `cl-ooz` |
| **Module** | `clarity-web/src/intent/types/behavior.rs` |
| **Contract status** | **AUTHORED** (supersedes `INFERRED` clauses in `proofs/behavior-obligations.planned.jsonl`) |
| **Author** | `rust-contract` |
| **Date** | 2026-12-16 |

---

## 1. Ubiquitous Language

### 1.1 Aggregate Root

#### `Behavior` — a single verifiable behavior with criteria
- **Fields**: `name: String` (snake_case), `description: String` (`#[serde(default)]`), `verification: Option<Verification>` (`#[serde(default)]`), `preconditions: Vec<String>` (`#[serde(default)]`), `postconditions: Vec<String>` (`#[serde(default)]`).
- **Serde**: derived `Serialize`/`Deserialize`; all non-`name` fields default on absence. JSON round-trip is identity for a `Behavior::new`-constructed value.

### 1.2 Name Classifier — `is_valid_behavior_name(name: &str) -> bool`

Predicate, private to the module. Contract:
- **Ok iff** first char is ASCII lowercase letter **AND** every char is ASCII lowercase letter | ASCII digit | `_`.
- Empty string → `false` (`chars.next()` is `None`).
- Uppercase first char → `false`. Non-ASCII bytes → `false`.

### 1.3 Error Variant

#### `TypeError::InvalidBehaviorName(String)`
Fires from `Behavior::new` when `is_valid_behavior_name` is `false`. Carries the offending input string verbatim.

#### `TypeError::TooManyPreconditions(name, len, MAX)` / `TooManyPostconditions(name, len, MAX)`
Fire from `Behavior::validate` when the respective `Vec` length **exceeds** `MAX = 20` (i.e. `len > 20`; `len == 20` is valid).

### 1.4 Trait Surface

| Trait / method | For | Contract |
|---|---|---|
| `Behavior::new(name)` | — | `Ok(Self)` iff `is_valid_behavior_name(name)`; `Ok`-arm is canonical-empty (`description` empty, `verification` `None`, both `Vec`s empty); `Err(InvalidBehaviorName(name))` otherwise |
| `with_description(self, desc)` | `Behavior` | Replaces **only** `description` (struct update `description: desc, ..self`); all other fields preserved verbatim |
| `with_verification(self, v)` | `Behavior` | Replaces **only** `verification` to `Some(v)`; all other fields preserved |
| `add_precondition(&mut self, c)` | `Behavior` | `push` to tail; preserves insertion order; **no deduplication**; returns `&mut Self` |
| `add_postcondition(&mut self, c)` | `Behavior` | Symmetric to `add_precondition` on `postconditions` |
| `validate(&self)` | `Behavior` | `Ok(())` iff `preconditions.len() <= 20 ∧ postconditions.len() <= 20`; else the first-exceeded bound's error |
| `Serialize`/`Deserialize` | `Behavior` | Round-trip identity (PO-P1) |

---

## 2. Typestates

`Behavior` is **conditionally-valid**: `new` guarantees a valid name and canonical-empty remainder, but `validate` is a separate, opt-in check for the condition-count bounds. A `Behavior` built by `new` and never mutated always passes `validate` (both `Vec`s length 0 ≤ 20). After `add_precondition`/`add_postcondition` pushes, `validate` may fail only if the bound is exceeded.

There is no way to construct a `Behavior` with an invalid name through the public API — `new` is the sole constructor and enforces the name predicate.

---

## 3. Error Taxonomy

### 3.1 Variant Inventory (behavior-scoped)

```
TypeError::InvalidBehaviorName(name)      ← new(), name fails classifier
TypeError::TooManyPreconditions(name,len,20)   ← validate(), preconditions.len() > 20
TypeError::TooManyPostconditions(name,len,20)  ← validate(), postconditions.len() > 20
```

### 3.2 Error Fires When

| Call site | Condition | Variant |
|---|---|---|
| `Behavior::new("Foo")` | first char not lowercase | `InvalidBehaviorName("Foo")` |
| `Behavior::new("my-behavior")` | `-` not in allowed set | `InvalidBehaviorName("my-behavior")` |
| `Behavior::new("")` | empty → classifier `false` | `InvalidBehaviorName("")` |
| `Behavior::new("snake_case_1")` | all chars valid | `Ok` |
| `validate` after 21 `add_precondition` | `21 > 20` | `TooManyPreconditions(name, 21, 20)` |
| `validate` after exactly 20 pushes | `20 > 20` false | `Ok` |

---

## 4. Workflows

### 4.1 Construction + Validation Workflow

```
name: String
    │
    ▼
is_valid_behavior_name(name)?  ──false──►  Err(InvalidBehaviorName(name))
    │
   true
    │
    ▼
Ok(Behavior { name, description:"", verification:None,
              preconditions:[], postconditions:[] })   ← canonical-empty
    │
    ▼ (optional builder chain)
with_description / with_verification   ← replace-one-field, preserve rest
    │
    ▼ (optional mutators)
add_precondition / add_postcondition   ← push, order-preserving, no dedup
    │
    ▼ (opt-in)
validate()  ──len>20?──► TooMany{Pre,Post}conditions
    │
   len<=20
    │
    ▼
Ok(())
```

### 4.2 Commutation (PO-V9 / PO-V10)

`with_description` and `with_verification` touch disjoint fields (struct update), so they **commute**: `b.with_description(d).with_verification(v) == b.with_verification(v).with_description(d)`. `with_description` applied twice is **right-most-wins** (PO-V10): the second `description` overwrites the first.

---

## 5. Hazards

### 5.1 Trusted Boundary Hazards

| Boundary | Trust | Hazard if violated |
|---|---|---|
| `char::is_ascii_lowercase` / `is_ascii_digit` | stdlib contract | Classifier mis-evaluates; invalid names accepted or valid rejected |
| `serde_json` round-trip (PO-P1) | extern library contract | JSON identity breaks; stored behavior diverges from constructed behavior |
| `Vec::push` order preservation | stdlib contract | PO-V11 order-preservation claim void |

### 5.2 Panic-Prone Sites

This module has **zero** panic-prone sites: no `.unwrap()`, no `.expect()`, no `panic!`, no `todo!`, no `unsafe` (`#![forbid(unsafe_code)]` active). The `#[cfg(test)] mod tests` carries a broad `#[allow(...)]` block but that is test-only and does not affect production panic-freedom.

### 5.3 Bound Edge (PO-F1 refinement)

`validate` uses strict `>` against `MAX_PRECONDITIONS = 20`. The refinement `preconditions.len() <= 20` (PO-F1) is exactly the complement of the error condition; `len == 20` is **valid**, `len == 21` is **invalid**. Any proof must not confuse `<=` with `<`.

---

## 6. Proof Seeds

| # | Source location | Property | Lane | Clause / Obligation |
|---|---|---|---|---|
| PS-BH-01 | `behavior.rs:17-24` (`is_valid_behavior_name`) | classifier shape: first lowercase ∧ rest lowercase∣digit∣`_` | V | REQ-BH-1 / PO-V1, PO-K1 |
| PS-BH-02 | `behavior.rs:54-65` (`new`) | `Ok ⇔ is_valid_behavior_name`; `Err` arm carries input verbatim | V | REQ-BH-2 / PO-V2 |
| PS-BH-03 | `behavior.rs:58-64` (`new` Ok-arm) | canonical-empty construction | V | REQ-BH-3 / PO-V3 |
| PS-BH-04 | `behavior.rs:86-90` (`add_precondition`) | push appends, preserves other fields | V | REQ-BH-4 / PO-V4 |
| PS-BH-05 | `behavior.rs:92-96` (`add_postcondition`) | symmetric to add_precondition | V | REQ-BH-5 / PO-V5 |
| PS-BH-06 | `behavior.rs:69-75` (`with_description`) | replaces only description | V | REQ-BH-6 / PO-V6 |
| PS-BH-07 | `behavior.rs:78-84` (`with_verification`) | replaces only verification | V | REQ-BH-7 / PO-V7 |
| PS-BH-08 | `behavior.rs:101-118` (`validate`) | `Ok ⇔ len<=20 ∧ len<=20`; correct error variant | V | REQ-BH-8 / PO-V8, PO-F1 |
| PS-BH-09 | `behavior.rs:69-84` | with_description ∘ with_verification commutes | V | REQ-BH-9 / PO-V9 |
| PS-BH-10 | `behavior.rs:69-75` | with_description right-most-wins | V | REQ-BH-10 / PO-V10 |
| PS-BH-11 | `behavior.rs:86-90` | precondition order preservation | V | REQ-BH-11 / PO-V11 |
| PS-BH-12 | `behavior.rs:86-90` | no deduplication | V | REQ-BH-12 / PO-V12 |
| PS-BH-13 | `behavior.rs:101-118` | validate monotonic w.r.t. add_precondition | V | REQ-BH-13 / PO-V13 |
| PS-BH-14 | `behavior.rs:29-44` (serde derives) | serde_json round-trip identity | P | REQ-BH-14 / PO-P1, PO-Z1 |
| PS-BH-15 | whole module | concurrency / UB / temporal / exercise coverage | V/P/L/M/T/X | PO-L1, PO-M1, PO-T1, PO-X1 |

---

## 7. Open Domain Decisions

### Q1 — Bound inclusivity
**RATIFIED AS-IS**: `validate` rejects only `len > 20`; `len == 20` is valid. Proof seeds must encode `<=` not `<`.

### Q2 — Error variant granularity
**RATIFIED AS-IS**: precondition and postcondition overflow are distinct variants (`TooManyPreconditions` vs `TooManyPostconditions`), each carrying `(name, len, MAX)`. `validate` checks preconditions first, so a behavior exceeding both bounds reports the precondition error.

### Q3 — `with_*` field-replacement semantics
**RATIFIED AS-IS**: `with_description`/`with_verification` use struct-update syntax, guaranteeing disjoint-field replacement and commutation. No validation is performed on the replaced value.