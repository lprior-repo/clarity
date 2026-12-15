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

If another command has the same database open, the CLI returns `DatabaseAlreadyOpen` with exit code 6. Wait for the command to finish and resume the session. After an interruption, check `interview status SESSION_ID` before retrying. The answer may already have been saved even if the terminal did not display the next question. Never remove the database lock file to force a retry.

The final three prompts ask for testable requirements. For example, a CLI that saves plans might use these statements.

- The CLI shall preserve saved answers across restarts.
- When an interview resumes, the CLI shall display the first unanswered question.
- If an answer is stale, the CLI shall not save it.

## Correct an answer

Run this command with a partial or completed session. Choose an answered question from the menu, then enter the replacement on one line. You can also use `--revise 15` to go directly to question 15.

```sh
scripts/clarity-plan --resume SESSION_ID --revise --output ./revised-plan
```

The revision gets a new session ID. All other answers carry over, so check that later answers still make sense. A partial interview continues at the next unanswered question. The original database entries and saved files remain intact. Prior reviews apply only to the original session. Revisions cannot erase sensitive data from the source.

For automation, read the source sequence from `interview status SESSION_ID --json`, then supply the replacement on standard input to `interview revise SESSION_ID --question N --expected-seq SEQ`. The operation checks the source sequence and writes the revised history in one synchronous batch. Aborted sessions reject revisions.

## Score the proposal

A freeform answer works for each prompt. To get text scores, enter the following answers on one line each. The vertical bar separates parts.

- For question 3, enter three risks in the form `technical: reason | adoption: reason | resources: reason`. Other categories are `problem`, `business`, `timing` and `competition`. Give a concrete reason for each risk. Each specificity score must reach 0.30 and the mean must reach 0.60.
- For question 7, enter four explanations in order using `benefit | how users notice | evidence of need | how to deliver`. Each dimension must reach 0.70 and the mean must reach 0.75.

These scores use word counts, numbers and keywords. They cannot verify claims or replace review. Freeform answers appear as unassessed. A low or missing score still allows a draft. Inspect `assessment.json` for the individual scores, source event IDs and pending release status.

## Review the result

The output directory contains `kirk.json` with 16 ordered sections and `spec.json` with three requirements. Each cites source event IDs. The runner also writes one proposed implementation task in `bead.json`. It checks all three artifacts against their CUE schemas before creating the output directory. If validation fails, fix the environment and resume the session to retry compilation. The runner validates and syncs all four files in a staging folder before publishing the folder in one rename.

**Keep the files private.** Answers, local drafts and the session database contain plaintext. Omit credentials and personal information. Set `CLARITY_FJALL_ROOT` consistently to choose a private database directory. The separate `interview export SESSION_ID` command saves only event metadata as JSONL and omits all answer payloads. Raw export is disabled.

`gates run SESSION_ID --draft` checks interview coverage, the three scenario gaps and the three requirement patterns. Each result lists its source event IDs. Use `interview status SESSION_ID --json` to check partial progress. Without `--draft`, the command exits with code 4 while release gates are pending. The draft still requires substantive review. Full scoring, independent reviewer approval and external issue emission remain unavailable. No interview is promoted to `SpecComplete`.

## Review the implementation task

Run `target/debug/clarity-web beads generate SESSION_ID` for the proposed change and acceptance criteria. Add `--json` for the full draft, schema hash, content hash and local ID. The command produces a draft in memory. Use `scripts/clarity-plan --resume SESSION_ID --output NEW_DIRECTORY` to validate and save it.

The task maps one scenario to success and failure tests, research questions, implementation steps and verification checkpoints. Its source event IDs connect the proposal to the interview. The ID is stable for the same session, task, schema and payload.

The task starts with open questions. Confirm source paths, concrete fixtures, access requirements, priority and effort before scheduling. Priority 2, two hours and no new authentication requirement are provisional defaults. Test names and instructions describe proposed work. They provide no proof that a test exists or passed. No issue is sent to an external tracker.

## Verify locally

```sh
python3 tests/dogfood.py
python3 tests/review.py
moon run clarity-web:test -- --no-fail-fast
moon run clarity-web:quick
```

The Python test uses temporary sessions, exercises pause and resume in separate processes, checks stale submissions and validates both output files with CUE.

## Check an independent review

Use the same session database and toolchain that produced the saved bundle.

```sh
scripts/clarity-review ./my-first-plan --prepare ./review-checklists
scripts/clarity-review ./my-first-plan --report ./wardley-report.json
```

The checker rebuilds the plan from the live session and compares all four saved files byte for byte. Reformatting JSON also changes the bytes. If they differ, keep the originals and resume the session into a new directory. A bundle hash binds the exact files and reviewer schema. A separate event prefix hash identifies the source history.

Each checklist contains one role's scope, allowed event IDs, missing evidence and the two hashes. The checklists omit answer text and verdicts. Reviewers need to examine the relevant evidence separately. An event ID alone cannot establish that a claim is correct.

Save each independent assessment as a private JSON object with two fields. Use the checklist's `bundle_hash` and a `report` object conforming to `#ReviewerReport` in [the CUE schema](../schemas/reviewer-report.cue). Copy the checklist's `reviewed_event_prefix_hash` into the report. Use category keys from `eligible_event_ids` as claim `gate_id` values. Repeat `--report` for up to six distinct roles. Keep the report files alongside the bundle for later checks. The command reads them locally and writes status JSON to stdout.

The checker returns 4 for pending release review, 5 for an invalid bundle or report and 7 for an unavailable tool. Check the individual statuses in the JSON. `evidence_checked` means citations, coverage and confidence meet the local structural checks. Identity, independence and substantive accuracy still require verification. Current sessions lack some evidence families, including recovery tests and privacy events. There is no automatic release approval.


## Check local recovery

Run `moon run clarity-web:test --updateCache -- --test fjall_recovery` to exercise two writers competing for one sequence, cross-process contention, isolation between database roots and reopening after an abrupt process exit. The tests use temporary databases. Abrupt exit occurs after a successful synchronous write. This covers process loss at that boundary. Power loss, disk failure and interrupted writes before sync require separate testing.
