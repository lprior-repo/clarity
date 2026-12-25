# Local Clarity interviews

The verified local toolchain uses Rust 1.97.0-nightly with Cargo, rustfmt and Clippy, Moon 2.6.9 and CUE 0.18.0. Fjall requires Rust 1.90 or newer. Run these commands from the repository root.

```sh
moon run clarity-web:build
scripts/clarity-plan --profile rust-cli --output "$HOME/my-first-plan"
```

Choose a new directory under an existing parent for each saved draft. Omit `--output` to print the draft instead. CUE is required to compile a new draft either way. With `--output`, the runner checks `cue version` before changing the session. Without `--output`, you can answer questions and pause without CUE. If validation is unavailable when you finish, your answers are already saved. Install CUE or use the [offline Linux kit](local-kit.md), then use the printed resume command. Keep plaintext drafts outside version control.

All profiles currently share the same 17 prompts. A profile labels the draft and adds one line of testing guidance to the generated task. It does not tailor the questions yet.

## Exit codes

| Code | Meaning |
|------|--------|
| 0 | Success; `/pause` stops the interview cleanly |
| 1 | Internal serialization failure (`SerializationFailed`) |
| 2 | CLI usage failure: invalid arguments (`UsageError` with `--json`), malformed listing cursor (`InvalidPage`), oversized input (`InputTooLarge`), blank/control-character answer (`InvalidAnswer`), or undecodable input encoding (`InputEncodingInvalid`) |
| 3 | Command not allowed in current state (`CommandNotAllowedInState`), stale question sequence (`StaleQuestion`), skip limit exceeded (`SkipLimitExceeded`), or stdin closed before an answer was given (`StdinClosed`) |
| 4 | Hard gate failure: release gates pending without `--draft` (`GateScoreBelowThreshold`), reviewer panel failure (`ReviewerFailed`) |
| 5 | Schema or artifact validation failure (`SchemaValidationFailed`, `ArtifactGenerationIncomplete`) |
| 6 | Lock/concurrency failure: database already open (`DatabaseAlreadyOpen`), session lock held, mismatched or expired |
| 7 | Storage, projection, export, or tool setup failure: session not found (`SessionNotFound`), Fjall commit failed (`FjallCommitFailed`), idempotency-key collision (`IdempotencyKeyCollision`), storage corruption detected (`StorageCorruptionDetected`), unknown commit outcome (`CommitOutcomeUnknown`), export write failed (`ExportWriteFailed`), export outcome unknown (`ExportOutcomeUnknown`), projection out of sync (`ProjectionOutOfSync`), unavailable CUE validation (`CueUnavailable`), or unavailable review environment (`ReviewUnavailable`) |
| 8 | AI/provider failure: provider unavailable or an invalid AI response after retries. The current CLI drives the local deterministic `clarity-local` provider, so this code is reserved for real provider integrations |
| 9 | Privacy/security failure: raw export or `beads emit` without a recorded consent event (`RawExportRequiresExplicitConsent`) |
| 10 | `bd` emission failure: conflicting or ambiguous issue key (`BdKeyCollision`, `BdExistingIssueAmbiguous`), unusable inventory (`BdUnavailable`), or an unconfirmed create (`BdEmissionPartialFailure`) |
| 11 | Recovery/degraded-state block: the session is in `RecoveredDegraded` and cannot complete the command (`RecoveredDegraded`) |
| 12 | Interview exhausted: the repair budget is depleted and the session reached the terminal `InterviewExhausted` state (`InterviewExhausted`) |
| 130 | Ctrl-C interrupted the run |

## During the interview

Each answer is one line of up to 64 KiB (spec §6A.5). The runner saves it before asking the next question. Enter `/pause` to stop. Find a session ID and continue with the following commands.

```sh
target/debug/clarity-web sessions list
scripts/clarity-plan --resume SESSION_ID --output "$HOME/continued-plan"
```

The printed resume command includes your output path. At an answer prompt, `/pause` exits 0, end of input before a complete line exits 3 without saving a partial answer, and Ctrl-C exits 130. Direct `interview answer` and `interview revise` report the saved checkpoint if interrupted while waiting for a line, without recording the unfinished input. If the command has already started saving, an interrupt does not roll it back. LF and CRLF line endings don't count against the 64 KiB limit. If a write returns `CommitOutcomeUnknown` (exit 7), check `interview status SESSION_ID` before retrying. The new answer may already be present.

Session listings show the 100 most recently updated sessions by default. Use `sessions list --limit 25` to change the page size (1 to 1000). Copy the printed continuation command or pass the JSON `next_cursor` unchanged to `--after`. A malformed cursor returns `InvalidPage` and exit code 2. Listings use the latest saved state on each call; start again without `--after` to see sessions updated while you were paging.

If you see a stale question warning, resume before answering again. A second terminal may have saved an answer. The runner checks the displayed sequence number before appending. A mismatched sequence returns `StaleQuestion` with exit code 3. Scripts using the binary directly must pass `--expected-seq` with the `last_seq` from `--json interview resume`.

After the 17 normal prompts, compilation may request a repair for a failed gate. Resume and answer the repair prompt, then compile again to recheck the new evidence. A repair replaces that answer in the next draft without erasing the original from local history. The live repair count is separate from the normal question count. If gates still fail after 30 repair answers, compilation returns exit 12; export the evidence or revise the session to start over with a fresh repair budget.

To save a private draft from the current answers without responding to a pending repair, use `scripts/clarity-plan --resume SESSION_ID --draft-only --output NEW_DIRECTORY`. Saving a draft does not approve it for release.

If another command has the same database open, the CLI returns `DatabaseAlreadyOpen` with exit code 6. After Ctrl-C the planner waits for its active operation before stopping. Check `interview status SESSION_ID` before retrying: the answer may already have been saved even if the terminal did not display the next question. Never remove the database lock file to force a retry.

If status reports that sanitized JSONL is out of sync, run `target/debug/clarity-web interview resume SESSION_ID --rebuild-projection`. The Fjall database remains authoritative; rebuilding does not change your pending question or saved answers.

The final three prompts ask for testable requirements. For example, a CLI that saves plans might use these statements.

- The CLI shall preserve saved answers across restarts.
- When an interview resumes, the CLI shall display the first unanswered question.
- If an answer is stale, the CLI shall not save it.

## Correct an answer

Run this command with a partial or completed session. Choose an answered question from the menu, then enter the replacement on one line. You can also use `--revise 15` to go directly to question 15.

```sh
scripts/clarity-plan --resume SESSION_ID --revise --output "$HOME/revised-plan"
```

The revision gets a new session ID. All other answers carry over, so check that later answers still make sense. A partial interview continues at the next unanswered question. The original database entries and saved files remain intact. Prior reviews apply only to the original session. Revisions cannot erase sensitive data from the source.

For automation, read the source sequence from `interview status SESSION_ID --json`, then supply the replacement on standard input to `interview revise SESSION_ID --question N --expected-seq SEQ`. Other terminals can still check status or rebuild the transcript while you type. If another answer advances the source session, revision returns `StaleQuestion` (exit 3) without creating a new session. Aborted sessions reject revisions with `CommandNotAllowedInState` (exit 3).

## Score the proposal

A freeform answer works for each prompt. To get text scores, enter the following answers on one line each. The vertical bar separates parts.

- For question 3, enter three risks in the form `technical: reason | adoption: reason | resources: reason`. Other categories are `problem`, `business`, `timing` and `competition`. Give three distinct reasons. Case, spacing and punctuation alone do not distinguish them. Each specificity score must reach 0.30 and the mean must reach 0.60.
- For question 7, enter four explanations in order using `benefit | how users notice | evidence of need | how to deliver`. Each dimension must reach 0.70 and the mean must reach 0.75.

Each scored part needs at least four distinct words to earn any points. Use the prefix `freeform:` for a longer shell pipeline with multiple vertical bars to skip scoring. A single pipe in ordinary prose or a logical OR is accepted.

These scores use word counts, numbers and keywords. They cannot verify claims or replace review. Freeform answers appear as unassessed. A low or missing score still allows a draft. Inspect `assessment.json` for the individual scores, source event IDs and pending release status.

## Review the result

The output directory contains `kirk.json` with 16 ordered sections and `spec.json` with three requirements. Each cites source event IDs. The runner also writes a proposed implementation task in `bead.json` and its gate assessment in `assessment.json`. It checks the three artifacts against their CUE schemas and syncs all four files before publishing the folder in one rename. If validation fails, fix the environment and resume the session to retry compilation.

If the planner reports `DraftOutcomeUnknown` (exit 7), inspect the requested output directory before retrying. All four files may already be present. To save another copy, use a new directory; the planner will not replace an existing one.

**Keep the files private.** Answers, local drafts and the session database contain plaintext. Omit credentials and personal information. Set `CLARITY_FJALL_ROOT` consistently to choose a private database directory. The separate `interview export SESSION_ID` command saves only event metadata as JSONL and omits all answer payloads. `interview export SESSION_ID --raw --export-consent` records consent and includes private payloads. Without `--export-consent`, a raw export exits 9 with `RawExportRequiresExplicitConsent`.

If export returns `ExportOutcomeUnknown` or the process stops before reporting success, inspect `interview status SESSION_ID` and the `clarity-export-*.jsonl` files in the database directory before retrying. A private file may already exist even without a completion receipt. In JSON status, `data.pending_raw_exports` lists unconfirmed raw requests by event ID, destination hash and source sequence. A new raw export still requires fresh consent and does not confirm an earlier attempt. `ExportWriteFailed` means the attempt did not publish a final file.

`gates run SESSION_ID --draft` checks interview coverage, the three scenario gaps and the three requirement patterns; a scored interview (questions 3 and 7 parsed) adds the antithesis and VORP gates. Each result lists its source event IDs. Use `interview status SESSION_ID --json` to check partial progress. Without `--draft`, the command exits with code 4 while release gates are pending. A session can reach `SpecComplete` after local gates and CUE validation pass. That does not approve the draft for release or substitute for independent review.

After an interrupted AI operation, `interview status SESSION_ID` warns if the provider outcome is still unconfirmed. With `--json`, `data.pending_ai_effects` gives the latest pending request per effect, its attempt number, and the ambiguity event ID when one was recorded. A verdict for an earlier attempt does not clear a newer one. Checking status does not call the provider or retry the request.

OpenCode-backed operations have at most three attempts, including JSON repair. An invalid response on the last attempt returns a provider error instead of sending another request.

OpenCode session and message replies may contain at most 1 MiB of response data each. If a successful reply exceeds that limit, Clarity stops reading it without retrying. An ordinary call returns `AiResponseTooLarge`; a JSON repair reports the size error as the reason it failed. The reported byte count may be a lower bound for streamed replies. Oversized error details are discarded without changing how Clarity handles the HTTP status.

## Review the implementation task

Run `target/debug/clarity-web beads generate SESSION_ID` for the proposed change and acceptance criteria. Add `--json` for the full draft, schema hash, content hash and local ID. The command validates the bead with CUE. Use `scripts/clarity-plan --resume SESSION_ID --output NEW_DIRECTORY` to save it with the rest of the draft.

The task carries every interview answer, so an implementer can work from it alone. It has separate tests for the primary scenario, the event requirement, the unwanted behavior, the edge case and the invariant. Recorded risks appear under `failure_modes`, out-of-scope items under `ai_hints.do_not`, and the reasons for the change under `background`. Its source event IDs connect the proposal to the interview. The ID is stable for the same session, task, schema and payload.

The task describes your project, not Clarity. Its Moon commands (`moon run :test` and `moon run :ci`) work in any Moon workspace that defines those tasks. The first phase tells the implementer to use the project's own commands if there is no Moon workspace.

Tasks generated before enhanced-bead schema 1.1.0 have different content and IDs. Save a new draft before running `clarity-review` on an older one. If you already ran `beads emit` for a session, keep that issue: emitting the session again after upgrading exits 10 (`LocalBeadMappingConflict`) instead of creating a second issue. This also applies if the earlier creation was never confirmed. The error then prints the `bd list` command that finds the issue. If there is none, retry with the Clarity version that requested it.

The task starts with open questions. Confirm source paths, concrete fixtures, access requirements, priority and effort before scheduling. Priority 2 and two hours are provisional defaults. Unresolved authentication decisions and real fixtures are null until confirmed. Final validation requires a confirmed access decision, a nonblank fixture for every success and failure test and no open clarifications. Each of the three required EARS lists must contain at least one requirement. Test names and instructions describe proposed work. They provide no proof that a test exists or passed.

To file the validated task from a `SpecComplete` session, check that `bd` points to the intended Beads database and run `clarity-web beads emit SESSION_ID --privacy-consent`. Without this flag the command exits 9 and creates nothing. A retry checks the issue key, saved hash and actual task body. If the key matches but the task body changed, Clarity exits 10 (`BdKeyCollision`) without overwriting the issue or creating a duplicate. Reformatting the JSON without changing its contents still matches. Ctrl-C exits 130; if it interrupted creation, the issue may already exist. If `interview status` warns that creation is unconfirmed, retry with consent in the same Beads database. Clarity resolves the original request: it confirms a matching issue if one already exists, or creates the issue if it is still missing.

New Beads create requests record a stable idempotency key and a SHA-256 hash of the ordered argument list as compact JSON, including `create` and `--json`. If a retry would send different arguments for a pending request, Clarity exits 7 (`IdempotencyKeyCollision`) without running `bd create`.

The local audit log identifies which tasks were created, skipped, failed, or still pending for each emission. A reused issue records the hashes of the exact Beads lookup arguments and response, not a copy of the issue inventory.

## Verify locally

```sh
moon run clarity-web:test -- --no-fail-fast
moon run clarity-web:quick
```

The Rust integration tests run through Moon and use temporary sessions to check interruption, revision, scoring, evidence, packaging and CUE validation. Run the integration tests with CUE on PATH. Packaging rebuilds the committed HEAD in a clean checkout. Commit intended changes before running `tests/local-kit.sh` with `CUE_ARCHIVE` set.

With `bd` on PATH, run the opt-in emission checks against temporary Beads databases: `moon run clarity-web:test -- --exclude e2e-tests --test dogfood -- --ignored beads_issue`. These cover ordinary retries and recovery both when creation fails before writing an issue and when the issue exists but Clarity did not receive the confirmation.

Run the focused checks or build and verify a relocatable Linux archive with the following commands. The archive test runs the same Rust test against the extracted files with a minimal PATH.

```sh
moon run clarity-web:test -- --test dogfood --test requirements --test review --test workflow --test package --test local_kit
CUE_ARCHIVE=/path/to/cue_linux_amd64.tar.gz tests/local-kit.sh
```

## Check an independent review

Use the same session database and toolchain that produced the saved bundle.

```sh
scripts/clarity-review "$HOME/my-first-plan" --prepare "$HOME/review-checklists"
scripts/clarity-review "$HOME/my-first-plan" --report ./wardley-report.json
```

The checker rebuilds the plan from the live session and compares all four saved files byte for byte. Reformatting JSON also changes the bytes. If they differ, keep the originals and resume the session into a new directory. This includes older drafts that saved an out-of-sync transcript warning in `assessment.json`. Check `interview status` for current transcript warnings. The bundle hash binds the exact files and reviewer schema. The event prefix hash identifies the committed history through the draft’s artifact validation. Later activity, such as rebuilding a transcript, does not change the checklist for that draft. If an older report is marked `stale`, prepare a fresh checklist and recheck its citations before resubmitting.

Each checklist contains one role's scope, allowed event IDs, missing evidence and the two hashes. The checklists omit answer text and verdicts. `--prepare` writes all six checklists as one private directory and never replaces an existing path. If a write fails before publication, check space and permissions and retry at the same path. If the checker reports `ChecklistOutcomeUnknown`, the complete set may already be present: inspect the destination before retrying. Reviewers need to examine the relevant evidence separately. An event ID alone cannot establish that a claim is correct.

Save each independent assessment as a private JSON object with two fields. Use the checklist's `bundle_hash` and a `report` object conforming to `#ReviewerReport` in [the CUE schema](../schemas/reviewer-report.cue). Copy the checklist's `reviewed_event_prefix_hash` into the report. Use category keys from `eligible_event_ids` as claim `gate_id` values. Repeat `--report` for up to six distinct roles. Keep the report files alongside the bundle for later checks. The command reads them locally and writes status JSON to stdout.

Supply all required lists explicitly, even when empty. Cite at least one eligible event per category and keep all citations within the combined eligible events. CUE compares the submitted decimal directly. The `low_confidence` flag records confidence below 0.75 even when the status is `unrecoverable`.

The checker returns 4 for pending release review, 5 for an invalid bundle or report or an existing output path, 6 (`DatabaseAlreadyOpen`) if another Clarity command has the session database open, and 7 for environment or output errors, including an unconfirmed checklist write. Close the other Clarity command or restore CUE if it is missing, then retry against the same bundle and database. Ctrl-C during replay or report validation waits for that work to stop, removes the temporary copy and returns 130 (`Interrupted`) without publishing checklists.

Check the individual statuses in the JSON. `evidence_checked` means citations, coverage and confidence meet the local structural checks. Identity, independence and substantive accuracy still require verification. Current sessions lack some evidence families, including recovery tests and privacy events. There is no automatic release approval.


## Check local recovery

Run `moon run clarity-web:test -- --test fjall_recovery` to exercise two writers competing for one sequence, cross-process contention, isolation between database roots and reopening after an abrupt process exit. The tests use temporary databases. Abrupt exit occurs after a successful synchronous write. This covers process loss at that boundary. Power loss, disk failure and interrupted writes before sync require separate testing.
