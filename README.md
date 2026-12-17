# Clarity

> **Source of truth:** The target product PRD, architecture spec, domain contract, and bead-decomposition contract live in [`MASTER_DOC.md`](./MASTER_DOC.md). This README may describe current repository/development context; do not use it as the end-state specification.

## Try the local planning CLI

Clarity guides a Rust planning interview, saves each answer in Fjall and produces a private draft. See the [dogfooding guide](docs/dogfooding.md) for setup, resuming an interview and validating the output.

```sh
moon run clarity-web:build
scripts/clarity-plan --profile rust-cli --output "$HOME/my-first-plan"
```

Compiling a new draft requires CUE on PATH, whether you save it or print it. Keep plaintext plans outside your checkout. If you have the [offline Linux kit](docs/local-kit.md), it includes CUE and runs without a build.

## Table of Contents

- [Overview](#overview)
- [Architecture](#architecture)
- [Prerequisites](#prerequisites)
- [Quick Start](#quick-start)
- [Development Setup](#development-setup)
- [Available Commands](#available-commands)
- [Testing Philosophy](#testing-philosophy)
- [CI/CD Pipeline](#cicd-pipeline)
- [Project Structure](#project-structure)
- [Contributing](#contributing)
- [Troubleshooting](#troubleshooting)

## Overview

Clarity is a CLI-first Rust planning tool. It walks an operator through a 17-prompt EARS-style requirements interview, scores each answer, compiles the result into a CUE-validated spec and emits an enhanced bead for downstream tracking. Every step runs locally against an embedded Fjall event store; there is no HTTP server, no cloud dependency and no desktop framework.

The workspace has two crates:

- **`clarity-web`** — the primary CLI, domain logic, Fjall storage, AI provider integration and server functions
- **`e2e-tests`** — a Rust e2e library

Design constraints:

- **Zero-panic architecture**: workspace lints deny `unwrap`, `expect`, `panic`, `todo` and `unimplemented`; `unsafe` is forbidden
- **Type safety**: typed errors and `Result<T, E>` everywhere; no unchecked indexing or lossy casts in production code
- **Immutable, committed state**: every accepted answer is committed to Fjall before the next prompt, so sessions survive restarts

### The four binaries

| Binary | Source | Purpose |
|---|---|---|
| `clarity-web` | `clarity-web/src/main.rs` | Primary CLI: interview, gates, spec, beads and sessions |
| `clarity-plan` | `clarity-web/src/bin/clarity-plan.rs` | Guided interview runner that commits each answer and writes a CUE-validated private draft |
| `clarity-review` | `clarity-web/src/bin/clarity-review.rs` | Compares a saved plan against the live session and writes a reviewer report validated by `schemas/reviewer-report.cue` |
| `package-local` | `clarity-web/src/bin/package-local.rs` | Builds the offline Linux kit from HEAD |

### The planning pipeline

The pipeline drives an EARS interview → `KirkContract16` → enhanced bead:

1. `clarity-plan` runs the interview. Each answer is one UTF-8 line of up to 64 KiB, excluding the line ending. Each complete answer is saved before the next question; `/pause` stops and prints a resume command.
2. `clarity-web gates run --draft SESSION_ID` checks interview coverage, scenario gaps and requirement patterns. It never certifies release readiness.
3. `clarity-web spec compile SESSION_ID` produces the CUE-validated spec (`schemas/clarity-spec.cue`).
4. `clarity-web beads generate SESSION_ID` validates the enhanced bead locally (`schemas/enhanced-bead.cue`). Use `beads emit SESSION_ID --privacy-consent` only to create an issue in the intended Beads database.
5. `clarity-web sessions list` pages through saved sessions (`--limit`, `--after`).

## Architecture

### Workspace layout

```
clarity/
├── clarity-web/                # CLI, domain, storage, server functions
│   └── src/
│       ├── main.rs             # clarity-web CLI (interview/gates/spec/beads/sessions)
│       ├── bin/                # clarity-plan, clarity-review, package-local
│       ├── interview/          # interview session logic (bead, assessment)
│       ├── kirk/               # KirkContract16 and progressive discover
│       ├── lattice/            # quality scoring
│       ├── providers/          # AI provider integration
│       ├── server.rs           # server functions (rate limited)
│       └── storage/            # Fjall event store, redb transcript store
├── e2e-tests/                  # Rust e2e lib
├── schemas/                    # canonical CUE schemas
├── refactor code/              # Next.js web UI prototype
├── scripts/                    # launcher wrappers (clarity-plan, clarity-review, local-launcher, package-local)
└── docs/                       # dogfooding guide, local kit guide, contracts
```

### clarity-web

The `clarity-web` crate carries the whole planning domain:

- **Interview sessions** (`src/interview/`): session state, answer commits, revisions and assessment scoring. These are BIN modules exercised by the `clarity-web` binary's test target.
- **KirkContract16** (`src/kirk/`): the contract compiled from interview answers, including progressive discover and terminal integration.
- **Quality lattice** (`src/lattice/`): deterministic scoring of freeform answers (specificity, mean thresholds) without any provider call.
- **Providers** (`src/providers/`): AI provider resolution and extraction (e.g. OpenCode provider) used by the server functions.
- **Storage** (`src/storage/`): Fjall event store for sessions and a redb transcript store. Sessions live under `$XDG_DATA_HOME/clarity/fjall` or `$HOME/.local/share/clarity/fjall`; set `CLARITY_FJALL_ROOT` to override.

### Server functions

`clarity-web/src/server.rs` exposes plain server functions for AI-backed work: field extraction, field suggestion, quality scoring and straw-man validation. Provider initialization is a lazily-loaded singleton and requests are rate limited per session (10 requests/min). These are library functions for the CLI and the web UI to call — there is no HTTP server, no listening port and no frontend framework attached.

### Web UI

The web UI is a React 19 / Next.js app under [`refactor code/`](./refactor%20code). It renders the four Double Diamond phases: Discover, Define, Develop, and Deliver. From that directory, run `pnpm install --frozen-lockfile`, then `pnpm dev`. Run `pnpm lint` on Node.js 22.12 or newer to check the prototype sources.

On a narrow screen, switch between the Coach and Plan views. In Plan, select a task to add acceptance criteria, edge cases, and test specs. Answers and task details are kept in memory and cleared on reload. The prototype does not replace the CLI.

### CUE schemas

`schemas/` holds the canonical CUE schemas: `questions`, `kirk`, `enhanced-bead`, `reviewer-report`, `events` and `clarity-spec`. Saved drafts and reviewer reports are validated against them with CUE on PATH; `moon run clarity-web:schema-vet` vets the schemas themselves.

### Issue tracking and gates

- **`bd` (beads)** tracks all work; see [AGENTS.md](AGENTS.md) for the workflow.
- **Moon** runs the gates: `fmt`, `fmt-fix`, `clippy`, `quick`, `check`, `schema-vet`, `test`, `test-doc`, `test-unit`, `build`, `release` and `ci`.

## Prerequisites

- **Rust**: 1.90 or newer (Fjall requires it); the verified toolchain is Rust 1.97.0-nightly with Cargo, rustfmt and Clippy
- **Moon**: 2.6.9 or newer
- **CUE**: 0.18.0, required for spec and bead validation, saved drafts, and reviewer reports
- **Beads (`bd`)**: required only to emit issues

```bash
rustc --version && cargo --version
moon --version
cue version
```

Install Rust with `curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh` and Moon with `curl -fsSL https://moonrepo.dev/install/setup.sh | bash`.

## Quick Start

### 1. Clone the Repository

```bash
git clone https://github.com/lprior-repo/clarity.git
cd clarity
```

### 2. Build

```bash
moon run clarity-web:build
```

### 3. Run an interview

```bash
scripts/clarity-plan --profile rust-cli --output "$HOME/my-first-plan"
```

Choose a new output directory under an existing parent. Omit `--output` to print the draft in the terminal instead of saving files. Each answer is one line; enter `/pause` to save your place and continue later with the printed resume command. See the [dogfooding guide](docs/dogfooding.md) for scoring, revisions and review.

### 4. Verify it works

```bash
target/debug/clarity-web sessions list
```

Your session should appear. With `--output`, the runner checks for CUE before changing the session. Without `--output`, you can answer questions and pause without CUE. If you finish and compilation reports unavailable CUE (exit 7), install it and run the printed resume command; your answers are already saved.

## Development Setup

The project uses **MoonRepo** for build operations. Raw cargo commands work but bypass the cache and the gate definitions.

#### Quick iteration loop (cached)

```bash
moon run clarity-web:quick    # parallel format + lint check
```

#### Before committing

```bash
moon run clarity-web:fmt-fix  # auto-fix formatting
moon run clarity-web:ci       # full pipeline: fmt, clippy, test, test-doc
```

#### Running tests

```bash
moon run clarity-web:test       # all tests (workspace, all features)
moon run clarity-web:test-unit  # unit tests only
moon run clarity-web:test-doc   # documentation tests
```

Targeted runs go straight to cargo, e.g. `cargo test -p clarity-web interview` for the interview BIN-module tests.

#### Type checking

```bash
moon run clarity-web:check   # fast type check
moon run clarity-web:build   # debug build
```

## Available Commands

### Moon tasks

- **`moon run clarity-web:quick`** — fast format + lint check (cached)
- **`moon run clarity-web:fmt-fix`** — auto-fix formatting
- **`moon run clarity-web:fmt`** — check formatting
- **`moon run clarity-web:clippy`** — Clippy in strict mode (`-D warnings`)
- **`moon run clarity-web:check`** — fast type check
- **`moon run clarity-web:schema-vet`** — vet the canonical CUE schemas
- **`moon run clarity-web:test`** / **`test-unit`** / **`test-doc`** — test suites
- **`moon run clarity-web:build`** / **`release`** — debug / release builds
- **`moon run clarity-web:ci`** — full pipeline (fmt, clippy, test, test-doc)

### clarity-web CLI

```
clarity-web [--json] <command>
```

- `interview start --profile <PROFILE>` — start a session (profiles: `rust-cli`, `rust-library`, `rust-web-service`, `rust-async-service`, `rust-storage`, `rust-ui`, `rust-refactor`)
- `interview answer SESSION_ID [--expected-seq N]` — read one answer from stdin
- `interview revise SESSION_ID --question N --expected-seq N` — new session with one replaced answer
- `interview resume SESSION_ID [--rebuild-projection]` — continue a session; rebuild missing or stale sanitized JSONL when requested
- `interview status SESSION_ID` — show session state, prompt sequence, and projection status
- `interview export SESSION_ID [--raw --export-consent]` — export metadata by default; include private payloads only with explicit consent
- `interview abort SESSION_ID` — abort a session
- `gates run SESSION_ID [--draft]` — coverage, scenario gaps and requirement patterns
- `spec compile SESSION_ID` — compile the CUE-validated spec
- `beads generate SESSION_ID` — generate a locally validated enhanced bead
- `beads emit SESSION_ID --privacy-consent` — create or verify the matching issue in Beads
- `sessions list [--limit N] [--after CURSOR]` — page through saved sessions

`scripts/clarity-plan` and `scripts/clarity-review` are thin wrappers around the `clarity-plan` and `clarity-review` binaries; `scripts/package-local` builds the offline Linux kit.

## Testing Philosophy

This project follows **ATDD (Acceptance Test-Driven Development)** principles.

### Core Principles

1. **Write Tests First**: Always write tests before implementing features
2. **RED-GREEN-REFACTOR**: The TDD cycle is mandatory
3. **Test Failure Modes**: Don't test happy paths - test edge cases and errors
4. **Zero-Panic Code**: Tests should verify proper error handling
5. **Adversarial Testing**: Tests should actively try to break the code

### The ATDD Cycle

For every feature, follow this cycle:

```
1. READ  - Read the acceptance criteria
2. WRITE - Write a test that codifies those criteria
3. RED   - Run the test (it MUST fail)
4. GREEN - Implement minimal code to pass
5. REFACTOR - Improve code while keeping tests green
6. REPEAT - Until all criteria are covered
```

### What to Test

**✅ Test these:**
- Edge cases: empty strings, zero values, max limits
- Error paths: network failures, invalid data, timeouts
- Concurrent access: multiple connections, race conditions
- Resource limits: out of memory, connection pool exhaustion
- Invalid inputs: negative numbers, malformed UUIDs, bad UTF-8

**❌ Don't just test:**
- Happy paths (they're boring)
- Obvious behavior (1 + 1 = 2)
- Trivial getters/setters

### Zero-Panic Architecture

This project has strict rules, enforced by workspace lints:

- **No `unwrap()`** — use `?` or proper error handling
- **No `expect()`** — handle errors gracefully
- **No `panic!()`** — return `Result<T, E>` instead
- **No `todo!()` or `unimplemented!()`** — write tests first

**Example:**

```rust
// ❌ WRONG
fn get_user(id: &str) -> User {
    User::find(id).unwrap()
}

// ✅ CORRECT
fn get_user(id: &str) -> Result<User, DbError> {
    let user = User::find(id)?;
    Ok(user)
}
```

### Running Tests

```bash
moon run clarity-web:test
moon run clarity-web:test -- user::tests::test_create_user   # specific test
moon run clarity-web:test -- --nocapture                     # with output
```

The `interview` modules (`bead.rs`, `assessment.rs`) are BIN modules: their tests run under the `clarity-web` binary target, so use `cargo test -p clarity-web <filter>` for them. For more detailed testing guidelines, see [AGENTS.md](AGENTS.md).

## CI/CD Pipeline

The gate pipeline is defined in `.moon/tasks/rust.yml` and runs locally with `moon run clarity-web:ci`:

1. `fmt` — rustfmt check
2. `clippy` — Clippy in strict mode (`-D warnings`); any warning fails
3. `test` — all workspace tests with all features
4. `test-doc` — documentation tests

`schema-vet` vets the canonical CUE schemas and runs in CI. Before pushing, always run `moon run clarity-web:ci` and confirm it is green.

## Project Structure

```
clarity/
├── clarity-web/                # primary crate: CLI, domain, storage, server functions
│   ├── src/main.rs             # clarity-web binary
│   ├── src/bin/                # clarity-plan, clarity-review, package-local
│   ├── src/server.rs           # server functions (AI providers, rate limiting)
│   └── src/storage/            # Fjall event store, redb transcript store
├── e2e-tests/                  # Rust e2e lib
│   └── lib.rs
├── schemas/                    # canonical CUE schemas
│   ├── questions.cue
│   ├── kirk.cue
│   ├── enhanced-bead.cue
│   ├── reviewer-report.cue
│   ├── events.cue
│   └── clarity-spec.cue
├── refactor code/              # Next.js web UI prototype (React 19)
├── scripts/                    # launcher wrappers
│   ├── clarity-plan
│   ├── clarity-review
│   ├── local-launcher          # entry point shipped inside the offline kit
│   └── package-local
├── docs/                       # dogfooding guide, local kit guide, contracts
├── .beads/                     # beads issue tracker data
├── .moon/                      # MoonRepo task and toolchain configuration
├── AGENTS.md                   # development guidelines for AI agents
└── README.md                   # this file
```

## Contributing

We welcome contributions! Please follow these guidelines.

### For AI Agents

AI agents should read [AGENTS.md](AGENTS.md) for detailed development practices. Key requirements:

1. **Load Required Skills**: `holzman-rust` and `functional-rust` before any Rust work
2. **Follow ATDD**: write tests first, follow the RED-GREEN-REFACTOR cycle
3. **Use Moon Commands**: `moon run clarity-web:ci` before completing work
4. **Zero-Panic Code**: no `unwrap()`, `expect()`, or `panic!()`

### For Human Contributors

1. **Fork and clone** the repository and create a feature branch
2. **Verify your setup**: `moon run clarity-web:quick` and `moon run clarity-web:test`
3. **Write tests first**, then implement
4. **Run the full pipeline** (`moon run clarity-web:fmt-fix`, `moon run clarity-web:ci`) before pushing
5. **Open a pull request** with a clear description and reference to related beads issues

Follow conventional commits: `feat:`, `fix:`, `refactor:`, `test:`, `docs:`, `chore:`.

All submissions go through review: automated gates (`moon run clarity-web:ci`) plus human review for code quality and design.

We use "beads" (`bd`) for issue tracking. See [AGENTS.md](AGENTS.md) for details on working with beads.

## Troubleshooting

For interview workflows, scoring and review details, see the [dogfooding guide](docs/dogfooding.md). Common CLI exit codes:

| Exit code | Meaning | Action |
|---|---|---|
| 2 | Invalid page cursor (`InvalidPage`) | Pass the returned `next_cursor` unchanged to `--after` |
| 3 | Stale question (`StaleQuestion`) or command not allowed in state | Resume the session, or check `interview status SESSION_ID` |
| 6 | Database already open (`DatabaseAlreadyOpen`) | Wait for the other command to finish; never remove the lock file |
| 7 | CUE missing, or `CommitOutcomeUnknown` | Install CUE or use the offline kit; check `interview status SESSION_ID` before retrying |

Plaintext sessions live under `$XDG_DATA_HOME/clarity/fjall` (or `$HOME/.local/share/clarity/fjall`); set `CLARITY_FJALL_ROOT` to override. Keep that location consistent across commands and never commit it.

## License

MIT License (declared in the workspace `Cargo.toml`)

## Acknowledgments

Built with:
- [Rust](https://www.rust-lang.org/)
- [Fjall](https://crates.io/crates/fjall) — embedded event store
- [CUE](https://cuelang.org/) — schema validation
- [MoonRepo](https://moonrepo.dev/) — build system

## Resources

- [Rust Documentation](https://doc.rust-lang.org/)
- [MoonRepo Documentation](https://moonrepo.dev/docs)
- [Dogfooding guide](docs/dogfooding.md)
- [Offline Linux kit guide](docs/local-kit.md)

---

**Note**: This project follows strict functional programming and testing principles. For detailed development guidelines, see [AGENTS.md](AGENTS.md).