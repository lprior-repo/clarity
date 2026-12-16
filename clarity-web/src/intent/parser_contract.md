# Parser Contract — `clarity-web/src/intent/parser.rs`

| Field | Value |
|---|---|
| **Bead** | `bd-5dp-parser-contract` |
| **Module** | `clarity-web/src/intent/parser.rs` |
| **Contract status** | **AUTHORED** (supersedes `INFERRED` clauses in `proofs/parser-obligations.planned.jsonl`) |
| **Author** | `rust-contract` |
| **Date** | 2026-12-16 |

---

## 1. Ubiquitous Language

### 1.1 Error taxonomy — `ParseError` (closed, 4 variants)
- **Type**: `enum ParseError` derives `Debug + Error + Clone + PartialEq + Eq`.
- **Variants**:
  - `JsonError(String)` — JSON syntax/structure error.
  - `MissingField(String)` — required field absent (`name`, `version`).
  - `InvalidType { field: String, expected: String, actual: String }` — field present but wrong type.
  - `EmptyField(String)` — required field present but empty/whitespace-only after sanitize.
- **Invariant**: closed set of 4; every parse failure maps to exactly one variant.

### 1.2 Entry points
- `parse_spec(json: &str) -> Result<Spec, ParseError>` — sanitizes input, deserializes, validates required fields (`name`, `version`); optional fields use serde defaults.
- `parse_spec_from_value(value: &Value) -> Result<Spec, ParseError>` — same result from a pre-parsed `serde_json::Value`.
- `sanitize_string(s: &str) -> String` — strips null bytes, trims leading/trailing whitespace.
- `validate_spec(spec: &Spec) -> Result<(), ParseError>` — post-parse validation (empty-field detection).

---

## 2. Contract clauses (authoritative)

| Clause | Statement | Lane |
|---|---|---|
| C-PA-1 | **Round-trip identity**: for a well-formed `Spec`, `parse_spec(&serde_json::to_string(&spec).unwrap_or_default()) == Ok(spec)` (`PartialEq + Eq`). | proptest |
| C-PA-2 | **Deterministic re-serialize**: re-serializing a parsed `Spec` yields identical JSON; re-parsing yields the same `Spec`. | proptest |
| C-PA-3 | **`sanitize_string` idempotence**: `sanitize(sanitize(s)) == sanitize(s)`. | proptest |
| C-PA-4 | **Null-byte totality**: `sanitize_string(s)` output contains no `\0` for any input `s`. | proptest |
| C-PA-5 | **Trim totality**: `sanitize_string(s)` output has no leading/trailing whitespace. | proptest |
| C-PA-6 | **Panic-freedom**: `parse_spec` never panics on arbitrary bytes (adversarial input). | proptest + fuzz |
| C-PA-7 | **Malformed JSON → `JsonError`**: unclosed-brace / invalid JSON yields `ParseError::JsonError(_)`. | proptest |
| C-PA-8 | **Non-object root → `InvalidType`**: root is not a JSON object yields `ParseError::InvalidType { field: "root", expected: "object", actual: _ }`. | proptest |
| C-PA-9 | **Missing `name` → `MissingField`**: absent `name` field yields `ParseError::MissingField("name")`. | proptest |
| C-PA-10 | **Whitespace-only `name` → `EmptyField`**: `name` present but empty after sanitize yields `ParseError::EmptyField("name")`. | proptest |
| C-PA-11 | **Wrong-type `name` → `InvalidType`**: `name` as number yields `ParseError::InvalidType { field: "name", expected: "string", actual: "number" }`. | proptest |
| C-PA-12 | **Entry-point agreement**: `parse_spec_from_value(v)` and `parse_spec(&v.to_string())` produce identical `Result<Spec, ParseError>`. | proptest |
| C-PA-13 | **Validation stability**: a validating `Spec` stays validating across JSON round-trip; a failing validation (`EmptyField`) fails identically (same variant + field). | proptest |
| C-PA-14 | **Defaulted-field preservation**: every optional defaulted field (`features`, `invariants`, `anti_patterns`, per-feature `behaviors`) survives round-trip. | proptest |
| C-PA-15 | **Fuzz panic-freedom**: `parse_spec` is panic-free on arbitrary `&[u8]`. | cargo-fuzz |

---

## 3. Ratified decisions

- **Required fields**: `name` and `version` are required; absence → `MissingField`, empty-after-sanitize → `EmptyField`. Optional fields use serde defaults and are preserved (C-PA-14).
- **Sanitize order**: `parse_spec` sanitizes *before* deserialize (null-byte strip + trim), so `EmptyField` reflects post-sanitize emptiness.
- **Error variant closure**: exactly 4 variants (C-PA-7..11 cover all); no fifth error class is contractually recognised.

---

## 4. Trusted base

- `serde_json` deserialize/serialize trusted; round-trip properties (C-PA-1/2/14) are the compensating evidence.
- `Spec` struct shape (fields + serde defaults) is a type-system fact at spec-write time.
- No `unsafe` in the module (`#![forbid(unsafe_code)]`).