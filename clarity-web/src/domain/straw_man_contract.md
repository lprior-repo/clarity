# Straw Man Contract — `clarity-web/src/domain/straw_man.rs`

| Field | Value |
|---|---|
| **Bead** | `cl-vv2` |
| **Module** | `clarity-web/src/domain/straw_man.rs` |
| **Contract status** | **AUTHORED** (supersedes `INFERRED` clauses in `proofs/straw_man-obligations.planned.jsonl`) |
| **Author** | `rust-contract` |
| **Date** | 2026-12-16 |

---

## 1. Ubiquitous Language

### 1.1 Value Objects

#### `StrawManTrap` — closed enum of unrealistic-persona traps
- **Type**: `enum` with exactly 4 variants: `IrrationalActor`, `ManicPixieDreamUser`, `StoicMonk`, `YourClone`.
- **Derives**: `Debug + Clone + Copy + PartialEq + Eq + Serialize + Deserialize + Hash`.
- **Invariant**: closed set — no variant may be added without updating `all()`, `label()`, `description()`, and `checkbox_label()` match arms (compile-time totality).
- **Ex-examples of the domain concept**:
  - `IrrationalActor`: "Users will pay for features they don't need."
  - `ManicPixieDreamUser`: "Users will be delighted by all notifications."
  - `StoicMonk`: "Users will complete a 20-step onboarding flow."
  - `YourClone`: "Users will know to check the config file."

### 1.2 Aggregate Root

#### `StrawManValidation` — result of persona-vs-trap validation
- **Fields**: `traps_detected: Vec<StrawManTrap>`, `passed: bool`.
- **Derives**: `Debug + Clone + PartialEq + Eq + Serialize + Deserialize`.
- **Invariant**: `passed == traps_detected.is_empty()` (enforced by `is_valid()`; `new`/`passing`/`Default` all preserve it).

---

## 2. Contract clauses (authoritative)

| Clause | Statement | Law |
|---|---|---|
| C-SM-1 | `StrawManTrap::all()` returns `&[Self]` of length exactly 4, in the order `[IrrationalActor, ManicPixieDreamUser, StoicMonk, YourClone]`. | L8 (closed enumeration) |
| C-SM-2 | `∀ t ∈ StrawManTrap, all().contains(&t)` (totality of `all()`). | L8 |
| C-SM-3 | `StrawManTrap::label(t)` returns a non-empty `&'static str` for every variant; distinct per variant. | — |
| C-SM-4 | `StrawManTrap::description(t)` returns a `&'static str` of length > 20 for every variant. | — |
| C-SM-5 | `StrawManTrap::checkbox_label(t)` returns a non-empty `&'static str` ending with `'?'` for every variant. | — |
| C-SM-6 | `StrawManValidation::new(traps).passed == traps.is_empty()` ∧ `.traps_detected == traps` (verbatim, no dedup/reorder). | L9 |
| C-SM-7 | `StrawManValidation::passing()` yields `traps_detected == []` ∧ `passed == true` ∧ `is_valid() == true`. | — |
| C-SM-8 | `StrawManValidation::has_trap(v, t) ⇔ v.traps_detected.contains(&t)` (Vec bag semantics; duplicates ignored, order irrelevant). | L4 |
| C-SM-9 | `StrawManValidation::trap_count(v) == v.traps_detected.len()`. | L3 |
| C-SM-10 | `StrawManValidation::is_valid(v) ⇔ v.passed == v.traps_detected.is_empty()`. | L5 |
| C-SM-11 | `StrawManValidation::default() == StrawManValidation::passing()`. | L_total |
| C-SM-12 | Serde round-trip: for each `T ∈ {StrawManTrap, StrawManValidation}` and well-formed `x: T`, `serde_json::from_str::<T>(&serde_json::to_string(&x).unwrap_or_default()) == Ok(x)`. | — |

---

## 3. Open decisions (ratified)

- **`description()` length bound**: the plan upgraded the test convention at `straw_man.rs:200` (length > 20) to a spec-level invariant (C-SM-4). Ratified: length > 20 is the contract, not just a test assertion.
- **`checkbox_label()` suffix**: C-SM-5 ratifies the trailing `'?'` as contract (each checkbox label is a yes/no question).
- **`has_trap` semantics**: Vec bag semantics (C-SM-8) — duplicates in `traps_detected` do not change `has_trap` result; no dedup obligation.

---

## 4. Trusted base

- `Vec::contains` / `Vec::len` stdlib semantics trusted.
- `serde_json` round-trip trusted (exercised by proptest obligations).
- `StrawManTrap` closed 4-variant enum is a type-system fact at spec-write time.