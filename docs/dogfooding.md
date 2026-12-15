# Local Clarity interviews

The verified local toolchain uses Rust 1.94.0 with Cargo, rustfmt and Clippy, Moon 1.30.0, Python 3.12 and CUE 0.14.2. Fjall requires Rust 1.90 or newer. Run these commands from the repository root.

```sh
moon run clarity-web:build --updateCache
scripts/clarity-plan --profile rust-cli --output ./my-first-plan
```

Use a new directory for each draft. Omit `--output` to print the draft in the terminal without running CUE. All profiles currently share the same 17 prompts. A profile labels the draft. It does not tailor the questions yet.

## During the interview

Each answer is one line of up to 8 KiB. The runner saves it before asking the next question. Enter `/pause` to stop. Find a session ID and continue with the following commands.

```sh
target/debug/clarity-web sessions list
scripts/clarity-plan --resume SESSION_ID --output ./continued-plan
```

If you see a stale question warning, resume before answering again. A second terminal may have saved an answer. The runner checks the displayed sequence number before appending. Scripts using the binary directly should pass `--expected-seq` with the `last_seq` from `--json interview resume`.

The final three prompts ask for testable requirements. For example, a CLI that saves plans might use these statements.

- The CLI shall preserve saved answers across restarts.
- When an interview resumes, the CLI shall display the first unanswered question.
- If an answer is stale, the CLI shall not save it.

## Score the proposal

A freeform answer works for each prompt. To get text scores, enter the following answers on one line each. The vertical bar separates parts.

- For question 3, enter three risks in the form `technical: reason | adoption: reason | resources: reason`. Other categories are `problem`, `business`, `timing` and `competition`. Give a concrete reason for each risk. Each specificity score must reach 0.30 and the mean must reach 0.60.
- For question 7, enter four explanations in order using `benefit | how users notice | evidence of need | how to deliver`. Each dimension must reach 0.70 and the mean must reach 0.75.

These scores use word counts, numbers and keywords. They cannot verify claims or replace review. Freeform answers appear as unassessed. A low or missing score still allows a draft. Inspect `assessment.json` for the individual scores, source event IDs and pending release status.

## Review the result

The output directory contains `kirk.json` with 16 ordered sections and `spec.json` with three requirements. Each cites source event IDs. The runner validates both against the repository CUE schemas. If validation fails, fix the environment and resume the session to retry compilation. A completed interview has no in-place editing command.

**Keep the files private.** Answers, local drafts and the session database contain plaintext. Omit credentials and personal information. Set `CLARITY_FJALL_ROOT` consistently to choose a private database directory. The separate `interview export SESSION_ID` command saves only event metadata as JSONL and omits all answer payloads. Raw export is disabled.

`gates run SESSION_ID --draft` checks interview coverage, the three scenario gaps and the three requirement patterns. Each result lists its source event IDs. Use `interview status SESSION_ID --json` to check partial progress. Without `--draft`, the command exits with code 4 while release gates are pending. The draft still requires substantive review. Full scoring, independent reviewer approval, enhanced bead generation and external issue emission remain unavailable. No interview is promoted to `SpecComplete`.

## Verify locally

```sh
python3 tests/dogfood.py
moon run clarity-web:test -- --no-fail-fast
moon run clarity-web:quick
```

The Python test uses temporary sessions, exercises pause and resume in separate processes, checks stale submissions and validates both output files with CUE.
