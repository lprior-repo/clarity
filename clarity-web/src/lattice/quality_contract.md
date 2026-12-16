# Lattice Quality Contract — `clarity-web/src/lattice/quality.rs`

| Field | Value |
|---|---|
| **Bead** | `cl-m9o` |
| **Module** | `clarity-web/src/lattice/quality.rs` |
| **Contract status** | **AUTHORED** (supersedes `INFERRED` clauses in `proofs/lattice_quality-obligations.planned.jsonl`) |
| **Author** | `rust-contract` |
| **Date** | 2026-12-16 |

---

## 1. Ubiquitous Language

### 1.1 Value Objects

#### `QualityDimension` — one of five scoring dimensions
- **Variants**: `Completeness`, `Consistency`, `Testability`, `Clarity`, `Security` (exactly 5).
- `all() -> &'static [QualityDimension]` returns all five, in declaration order.
- `label() -> &'static str` / `description() -> &'static str`: non-empty for every variant.

#### `DimensionScore` — a score for one dimension
- **Fields**: `dimension: QualityDimension`, `score: u8`.
- **Construction** `new(dimension, score)`: `Ok` iff `score ∈ 0..=100` (u8 range match); else `Err(QualityError::InvalidScore(invalid.to_string()))`. Field copy is **faithful** (no mutation of `score`).
- `passes(threshold) -> bool`: `score >= threshold`.

#### `QualityScore` — aggregate score
- **Fields**: `overall: u8`, `dimensions: Vec<DimensionScore>`, `issues: Vec<QualityIssue>`.
- **Construction** `new(overall, dimensions, issues)`: `Ok` iff `overall ∈ 0..=100`; else `Err(InvalidScore(invalid.to_string()))`. `overall` copy is **faithful**.
- `passes(threshold) -> bool`: `overall >= threshold`.
- `get_dimension(d) -> Option<&DimensionScore>`: first dimension matching `d`.

#### `QualityError`
- `InvalidScore(String)` — score out of `0..=100`.
- `EmptyAnswers` — `calculate_quality` called with empty `answers`.

### 1.2 Aggregation — `calculate_quality(answers, ears, inversion) -> Result<QualityScore, QualityError>`

Contract:
- **`Err(EmptyAnswers)`** iff `answers.is_empty()`.
- **`Ok`** otherwise, with:
  - `q.dimensions.len() == 5` (Completeness, Consistency, Testability, Clarity, Security).
  - `q.overall == floor((d1 + d2 + d3 + d4 + d5) / 5)` computed in `u32` then `u8::try_from` (OB-LQ-V-12/V-13).
  - Each dimension score independently in `0..=100`.

---

## 2. Typestates

`DimensionScore` and `QualityScore` are **conditionally-valid** after `new`: the score/overall field is guaranteed `0..=100` only on the `Ok` arm. A `DimensionScore` never exists with an out-of-range score through the public constructor. `calculate_quality` produces a `QualityScore` whose `overall` is in `0..=100` by construction (integer division of five `0..=100` values yields `0..=100`; the `u8::try_from` is a defensive guard that cannot fire for valid inputs).

---

## 3. Error Taxonomy

### 3.1 Variant Inventory

```
QualityError::InvalidScore(String)   ← DimensionScore::new / QualityScore::new, score ∉ 0..=100
QualityError::EmptyAnswers           ← calculate_quality, answers.is_empty()
```

### 3.2 Error Fires When

| Call site | Condition | Variant |
|---|---|---|
| `DimensionScore::new(d, 101)` | `101 ∉ 0..=100` | `InvalidScore("101")` |
| `DimensionScore::new(d, 0)` | `0 ∈ 0..=100` | `Ok` |
| `DimensionScore::new(d, 100)` | `100 ∈ 0..=100` | `Ok` |
| `QualityScore::new(101, ..)` | `101 ∉ 0..=100` | `InvalidScore("101")` |
| `calculate_quality(&[], ..)` | `answers.is_empty()` | `EmptyAnswers` |
| `calculate_quality(&[a], ..)` | non-empty | `Ok` with 5 dimensions |

---

## 4. Workflows

### 4.1 Quality Scoring Workflow

```
answers: &[Answer], ears: &[EarsRequirementRef], inversion: &InversionControl
    │
    ▼
answers.is_empty()?  ──yes──►  Err(EmptyAnswers)
    │
   no
    │
    ▼
calculate_{completeness,consistency,testability,clarity,security}
    │  (each yields DimensionScore with score ∈ 0..=100)
    ▼
dimensions = vec![5 DimensionScore]
    │
    ▼
overall = u32::sum(d.score) / 5   ──u8::try_from──►  overall ∈ 0..=100
    │
    ▼
QualityScore::new(overall, dimensions, issues)  ──overall ∈ 0..=100──►  Ok
```

### 4.2 Monotonicity (OB-LQ-V-07/08, OB-LQ-P-03/04/06)

`passes(s, t) = (s >= t)`. Therefore:
- `s_hi >= s_lo` ⇒ `passes(s_hi, t) ⇒ passes(s_lo, t)` is **false in general** — higher score passing does not imply lower score passing. The obligation is stated as `s_hi >= s_lo implies passes(s_hi,t) ==> passes(s_lo,t)`, which holds only when `s_lo >= t`. Proof must encode the exact direction.
- `t_lo <= t_hi` ⇒ `passes(s, t_hi) ⇒ passes(s, t_lo)`: if score ≥ higher threshold, it ≥ lower threshold. **Holds.**

---

## 5. Hazards

### 5.1 Trusted Boundary Hazards

| Boundary | Trust | Hazard if violated |
|---|---|---|
| `u32` division / `u8::try_from` in `calculate_quality` | stdlib arithmetic contract | `overall` computation wrong or overflow unguarded |
| `String::to_string` in `InvalidScore(invalid.to_string())` | stdlib contract | error message fidelity |
| `Answer::step_id.contains(pattern)` / `value.trim().is_empty()` in dimension scorers | stdlib contract | dimension scores miscomputed |

### 5.2 Panic-Prone Sites

The dimension scorers use `saturating_mul`, `checked_div`, and `u8::try_from(...).map_or(...)` — **defensive, panic-free**. No `.unwrap()`/`.expect()`/`panic!` in production paths. `#![forbid(unsafe_code)]` active at module level.

### 5.3 Bound Edge

`DimensionScore::new` uses u8 range match `0..=100`. Score `100` is valid; `101` invalid. `calculate_quality` overall is `floor(sum/5)`; with five scores each ≤100, sum ≤500, floor ≤100 — the `u8::try_from` overflow guard is unreachable for valid inputs but retained as defense-in-depth.

---

## 6. Proof Seeds

| # | Source location | Property | Lane | Obligation |
|---|---|---|---|---|
| PS-LQ-01 | `quality.rs:70-79` (`QualityDimension::all`) | `all().len() == 5`, contains all variants | V | OB-LQ-V-01/02 |
| PS-LQ-02 | `quality.rs:81-90` (`label`/`description`) | non-empty for all variants | V | OB-LQ-V-03/04 |
| PS-LQ-03 | `quality.rs:112-118` (`DimensionScore::new`) | `Ok ⇔ 0<=score<=100`; faithful copy | V | OB-LQ-V-05/06, OB-LQ-P-01/02 |
| PS-LQ-04 | `quality.rs:120-122` (`DimensionScore::passes`) | monotonic in score & threshold | V | OB-LQ-V-07/08, OB-LQ-P-03/04 |
| PS-LQ-05 | `quality.rs:164-178` (`QualityScore::new`) | `Ok ⇔ 0<=overall<=100`; faithful overall copy | V | OB-LQ-V-09, OB-LQ-P-05 |
| PS-LQ-06 | `quality.rs:180-182` (`QualityScore::passes`) | monotonic in overall vs threshold | V | OB-LQ-V-10, OB-LQ-P-06 |
| PS-LQ-07 | `quality.rs:223-252` (`calculate_quality`) | `Err(EmptyAnswers) ⇔ answers.is_empty()` | V | OB-LQ-V-11 |
| PS-LQ-08 | `quality.rs:240-250` | `Ok ⇒ dimensions.len()==5 ∧ overall==floor(sum/5)` | V | OB-LQ-V-12/13 |
| PS-LQ-09 | `quality.rs:223-252` | extensional: equal args ⇒ equal result | V | OB-LQ-V-14 |
| PS-LQ-10 | dimension scorers `calculate_*` | runtime score bounds `0..=100` | P | OB-LQ-P-01..06 |

---

## 7. Open Domain Decisions

### Q1 — Overall aggregation direction
**RATIFIED AS-IS**: `overall = floor(sum of 5 dimension scores / 5)` via `u32` division. Not a weighted average. Proof seeds OB-LQ-V-12/13 encode exact integer division.

### Q2 — Monotonicity direction for score
**RATIFIED AS-IS**: `passes(s,t) = s >= t`. OB-LQ-V-07 (`s_hi >= s_lo ⇒ passes(s_hi)⇒passes(s_lo)`) holds only under `s_lo >= t`; the proof must not over-claim. OB-LQ-V-08 (threshold monotonicity) holds unconditionally.

### Q3 — `EmptyAnswers` as the sole pre-condition error
**RATIFIED AS-IS**: `calculate_quality` fails only on empty answers; dimension scorers never fail (they produce defensive in-range scores). No other error path exists in the aggregation.