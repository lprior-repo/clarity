# Lattice Quality Proof Contract

| Field | Value |
|---|---|
| **Cluster** | lattice_quality |
| **Module** | `clarity-web/src/lattice/quality.rs` |
| **Contract status** | **AUTHORED** |
| **clause_origin** | `AUTHORED` |
| **Author** | proof-lattice-quality |
| **Date** | 2026-12-16 |
| **Production contract** | `clarity-web/src/lattice/quality_contract.md` (bead `cl-m9o`) |
| **Obligations** | `proofs/lattice_quality-obligations.planned.jsonl` (48 rows, `proof-obligation/v1`) |
| **Trusted base** | `proofs/lattice_quality-trusted-base.jsonl` (8 rows, `trusted-base-ledger/v1`) |

Proof-side companion to the production contract `clarity-web/src/lattice/quality_contract.md`. Maps each proof obligation's key clause to its requirement ID. There is no `REQ-LQ-2`.

## Clause → requirement_id

| requirement_id | Key clause | Obligations |
|---|---|---|
| REQ-LQ-1 | `MINIMUM_GATE` constant is exactly 70. | P-16 (+N: L1/M1/T1/X1) |
| REQ-LQ-3 | `QualityDimension::all()` returns exactly the 5 documented variants, in declaration order. | V-01/V-02, P-17 |
| REQ-LQ-4 | `QualityDimension::label` returns a non-empty string for every variant. | V-03, P-18 |
| REQ-LQ-5 | `QualityDimension::description` returns a non-empty string for every variant. | V-04, P-19 |
| REQ-LQ-6 | `DimensionScore::new` returns `Ok` iff `0 <= score <= 100` (rejects outside); field copy is faithful. | V-05/V-06, P-01/P-02 |
| REQ-LQ-7 | `DimensionScore::passes` is monotone non-decreasing in score and non-increasing in threshold. | V-07/V-08, P-03/P-04 |
| REQ-LQ-8 | `QualityScore::new` returns `Ok` iff `0 <= overall <= 100`; `overall` copy is faithful. | V-09, P-05 |
| REQ-LQ-9 | `QualityScore::passes` is monotone non-decreasing in overall. | V-10, P-06 |
| REQ-LQ-10 | `calculate_quality`: `Err(EmptyAnswers)` iff `answers.is_empty()`; `Ok` ⇒ exactly 5 dimensions and `overall == floor(sum/5)`; arithmetic overflow-safe; robust against adversarial `Answer`/`EarsRequirementRef` input; refinement type `DimensionScore.score ∈ [0,100]`. | V-11/V-12, P-07..P-10/P-12..P-15 (+N: K1/F1/Z1) |
| REQ-LQ-11 | `floor(sum of 5 scores in [0,100])` is in `[0,100]`. | V-13 |
| REQ-LQ-12 | `serde_json` round-trip preserves values for `QualityScore`, `DimensionScore`, `EarsRequirementRef`, `InversionControl`, `IssueSeverity`, `QualityDimension`, `QualityIssue`, `QualityError`. | P-20..P-27 |
| REQ-LQ-13 | `calculate_quality` is deterministic/idempotent/pure: same inputs produce same outputs. | V-14, P-11 |

(All obligation IDs are prefixed `OB-LQ-`.)

## Lane coverage (48 obligations)

- **V — Verus**: 14 (V-01..V-14). Pure local invariants; spec-only artifact `proofs/lattice_quality_verus.rs`; `verus_mode="exec+spec"`.
- **P — proptest**: 27 (P-01..P-27). Artifact `proofs/lattice_quality_proptest.rs`; `model_bounds=["proptest default 256 cases; default shrink budget"]`.
- **not_applicable**: 7 — K1/kani, F1/flux, Z1/cargo-fuzz (REQ-LQ-10 overflow/refinement/robustness); L1/loom, M1/miri, T1/tlaplus, X1/cargo-test (REQ-LQ-1 concurrency/temporal/UB/exercise-only). Not installed / not applicable per `verification-targets.md` §3; `status="not_applicable"`, `required=false`.

## Trusted boundaries

Recorded in `proofs/lattice_quality-trusted-base.jsonl` (TB-LQ-1..TB-LQ-8): the five `calculate_*` heuristic bodies (unverified algorithm, `assumption`); `serde_json` round-trip (`external_body`); `String`/`Vec`/slice stdlib semantics (`std_library`); the closed `QualityDimension` enum (`type-system-fact`); the Verus `Seq<char>` equality model (`assumption`); the 7 `*Spec` mirror ↔ production-type correspondence (manual-review boundary, review entry #7, `assumption`); and the `spec_calculate_quality` deliberate simplification (review finding F2, `spec_simplification`).

## Notes

- `clause_origin=AUTHORED` on all 48 obligations (supersedes any `INFERRED` clauses).
- Traceability: obligations key on `REQ-LQ-*`; the production contract keys on proof seeds `PS-LQ-01..PS-LQ-10` and obligation IDs `OB-LQ-*`. This contract bridges `REQ-LQ-*` to clauses; see `quality_contract.md` §6 for the proof-seed mapping.