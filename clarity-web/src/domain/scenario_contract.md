# Scenario Contract — `clarity-web/src/domain/scenario.rs`

| Field | Value |
|---|---|
| **Bead** | `cl-zup` |
| **Module** | `clarity-web/src/domain/scenario.rs` |
| **Contract status** | **AUTHORED** (supersedes `INFERRED` clauses in `proofs/scenario-obligations.planned.jsonl`) |
| **Author** | `rust-contract` |
| **Date** | 2026-12-16 |

---

## 1. Ubiquitous Language

### 1.1 `HoleType` — a scenario gap category
- **Variants**: `DiscoveryHole`, `EdgeCaseHole`, `MotivationDropOff` (exactly 3).
- `all() -> &'static [Self]` returns all three, in declaration order (PO-SC-V-01/02).
- `label() -> &'static str` / `description() -> &'static str`: non-empty for every variant (PO-SC-V-03/04).
- `Display::fmt` writes `label()` verbatim (PO-SC-V-05; external_body trust boundary).

### 1.2 `Hole` — a single scenario hole with severity
- **Fields**: `hole_type: HoleType`, `description: String`, `severity: u8`.
- `new(hole_type, description)`: constructs with default severity (PO-SC-V-06).
- `with_severity(hole_type, description, severity)`: constructs with `severity.clamp(1, 5)` — result always in `[1, 5]` (PO-SC-V-07; `u8::clamp` extern_spec trust).
- `is_high_severity() -> bool`: `severity >= 4` (PO-SC-V-08).

### 1.3 `HolePunchingResults` — three optional explanations
- **Fields**: `discovery_hole: Option<String>`, `edge_case_hole: Option<String>`, `motivation_dropoff: Option<String>`. `None` = unaddressed; empty/whitespace-only normalized to `None`.
- `new()` / `empty()`: all fields `None` (PO-SC-V-09/10).
- `is_complete() -> bool`: all three fields `Some(s)` with `!s.trim().is_empty()` (PO-SC-V-13).
- `is_addressed(hole_type) -> bool`: the field for that hole_type is `Some(s)` with `!s.trim().is_empty()` (PO-SC-V-12).
- `address(hole_type, explanation)`: sets the field to `normalize_explanation(explanation)` (PO-SC-V-11).
- `explanation(hole_type) -> Option<&str>`: `as_deref()` of the field.
- `unaddressed_holes() -> Vec<HoleType>`: `HoleType::all()` filtered by `!is_addressed`.
- `addressed_count() -> usize`: count of `is_addressed`, range `0..=3`.
- `from_strings(discovery, edge_case, motivation)`: normalizes each via `normalize_explanation`.

### 1.4 `normalize_explanation(s: String) -> Option<String>` (private)
- `None` iff `s.trim().is_empty()`; else `Some(s)` (verbatim, whitespace preserved).

### 1.5 `ScenarioField` — three journey bullets
- **Fields**: `trigger: String`, `value_moment: String`, `feeling: String`.
- `new(trigger, value_moment, feeling)` / `empty()`.
- `is_complete() -> bool`: all three non-empty after trim.
- `is_bullets_complete()`, `is_trigger_empty()`, `is_value_moment_empty()`, `is_feeling_empty()`.

---

## 2. Typestates

`HolePunchingResults` is **conditionally-addressed**: each of the three fields is independently `None` (unaddressed) or `Some(non-empty-after-trim)` (addressed). `is_complete` is the conjunction of all three being addressed. `Hole.severity` is **always in `[1,5]`** after `with_severity` (clamp guarantees); `new` uses a default that is also in range.

---

## 3. Error Taxonomy

Scenario has **no error variants** — all constructors are infallible (`new`, `with_severity`, `from_strings`, `address`). Validation is via boolean predicates (`is_complete`, `is_addressed`), not `Result`. This is a deliberate design: hole-punching is a scoring/gap-analysis concern, not a parsing concern.

---

## 4. Workflows

### 4.1 Hole-Punching Workflow

```
HolePunchingResults::from_strings(d, e, m)
    │
    ▼
normalize_explanation each: trim().is_empty()? ──yes──► None
    │                                    ──no───► Some(verbatim)
    ▼
is_addressed(hole_type)?  ⇔  field Some(s) ∧ !s.trim().is_empty()
    │
    ▼
is_complete()  ⇔  all three addressed
addressed_count()  =  Σ is_addressed  ∈ 0..=3
unaddressed_holes()  =  HoleType::all() \ addressed
```

### 4.2 Severity Workflow

```
with_severity(hole_type, desc, severity)
    │
    ▼
severity.clamp(1, 5)   ──always──►  Hole { severity ∈ [1,5] }
    │
    ▼
is_high_severity()  ⇔  severity >= 4
```

---

## 5. Hazards

### 5.1 Trusted Boundary Hazards

| Boundary | Trust | Hazard if violated |
|---|---|---|
| `u8::clamp(1, 5)` | stdlib contract | `with_severity` severity outside `[1,5]`; `is_high_severity` misfires |
| `str::trim()` / `trim().is_empty()` | stdlib contract (Verus lacks str::trim spec) | `is_complete`/`is_addressed`/`normalize_explanation` mis-evaluate; empty explanations treated as addressed |
| `Option::is_some_and` | stdlib contract | address predicate wrong |
| `Display::fmt` (HoleType) | Rust Display contract | formatted output diverges from `label()` |
| serde round-trip (HolePunchingResults/ScenarioField) | extern library contract | stored scenario diverges from constructed |

### 5.2 Panic-Prone Sites

Scenario module is panic-free: no `.unwrap()`/`.expect()`/`panic!`/`todo!`/`unsafe`. `HoleType::all()` returns a `&'static` slice; indexing is exhaustive over the 3 variants (no out-of-bounds). `addressed_count`/`unaddressed_holes` iterate `HoleType::all()` (fixed length 3), so no allocation blowup.

### 5.3 Trim Semantics Edge

`normalize_explanation` preserves the **original** string (including surrounding whitespace) when non-empty after trim — it does **not** store `s.trim()`. `"  abc  "` → `Some("  abc  ")`. `"   "` → `None`. Proofs must assert verbatim preservation, not trimmed storage.

---

## 6. Proof Seeds

| # | Source location | Property | Lane | Obligation |
|---|---|---|---|---|
| PS-SC-01 | `scenario.rs:37-45` (`HoleType::all`) | returns exactly 3 variants | V | PO-SC-V-01/02 |
| PS-SC-02 | `scenario.rs:47-55` (`label`) | non-empty for all variants | V | PO-SC-V-03 |
| PS-SC-03 | `scenario.rs:57-64` (`description`) | non-empty for all variants | V | PO-SC-V-04 |
| PS-SC-04 | `scenario.rs:66-76` (`Display`) | `format!("{}", ht) == ht.label()`; external_body | V | PO-SC-V-05 |
| PS-SC-05 | `scenario.rs:90-101` (`Hole::new`) | default severity in `[1,5]` | V | PO-SC-V-06 |
| PS-SC-06 | `scenario.rs:103-109` (`with_severity`) | `severity.clamp(1,5)` ∈ `[1,5]` | V | PO-SC-V-07 |
| PS-SC-07 | `scenario.rs:113-115` (`is_high_severity`) | `severity >= 4` | V | PO-SC-V-08 |
| PS-SC-08 | `scenario.rs:144-157` (`new`/`empty`) | all fields `None` | V | PO-SC-V-09/10 |
| PS-SC-09 | `scenario.rs:237-245` (`normalize_explanation`) | `None ⇔ trim().is_empty()`; verbatim else | V | PO-SC-V-11 |
| PS-SC-10 | `scenario.rs:159-174` (`is_complete`) | all three addressed | V | PO-SC-V-13 |
| PS-SC-11 | `scenario.rs:176-195` (`is_addressed`) | per-field trim predicate | V | PO-SC-V-12 |
| PS-SC-12 | `scenario.rs:197-207` (`address`) | sets normalized field | V | PO-SC-V-11 |
| PS-SC-13 | `scenario.rs:247-260` (`from_strings`) | normalizes each input | V | PO-SC-V-11 |
| PS-SC-14 | `scenario.rs` serde derives | round-trip identity | P | PO-SC-P-05 |

---

## 7. Open Domain Decisions

### Q1 — Whitespace-only explanation is unaddressed
**RATIFIED AS-IS**: `normalize_explanation` treats `"   "` (whitespace-only) as `None` (unaddressed). Only non-empty-after-trim strings count as addressed. This is the single source of truth for `is_addressed`/`is_complete`/`address`.

### Q2 — Verbatim storage after trim check
**RATIFIED AS-IS**: non-empty explanations are stored verbatim (surrounding whitespace preserved), not trimmed. `explanation()` returns the verbatim string. Proofs must not assert trimmed equality.

### Q3 — `HoleType::all()` as the sole iteration source
**RATIFIED AS-IS**: `unaddressed_holes`/`addressed_count` iterate `HoleType::all()` (fixed 3), guaranteeing `addressed_count ∈ 0..=3` and no missing/extra hole types. Any new HoleType variant must be added to `all()` or the counts break.