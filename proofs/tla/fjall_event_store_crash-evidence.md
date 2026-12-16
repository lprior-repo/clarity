# TLA+ crash-recovery model evidence — `storage/fjall_event_store.rs`

Bead: `cl-kse` T-lane (P0). verification-targets.md §5.2 lane T — separate TLA+ spec
for write-batch + crash/recovery ordering. Owner lane: TLA+ (TLC via java; the
`tlc` wrapper resolves to `java -cp tla2tools.jar tlc2.TLC`).

## Artifacts

| File | Role |
|---|---|
| `proofs/tla/fjall_event_store_crash.tla` | TLA+ spec (module `fjall_event_store_crash`) |
| `proofs/tla/fjall_event_store_crash.cfg` | TLC config (`LiveSpec`, bounds, invariants, property) |

## Toolchain

- Java: Eclipse Adoptium 27.0.1.1 (OK).
- `tla2tools.jar`: `/home/lewis/.local/share/mise/installs/github-tlaplus-tlaplus/latest/tla2tools.jar`
  (TLC2 Version 2026.12.06.053005, rev ee917f6).
- SANY2 Version 2.2.
- `tla-plus` CLI: MISSING (per bead). `apalache`: not installed. TLC invoked directly.

## Commands + results

### 1. Parse / semantic / lint (SANY)

```
$ tla2sany proofs/tla/fjall_event_store_crash.tla
****** SANY2 Version 2.2 created 08 July 2020
Semantic processing of module fjall_event_store_crash
Linting of module fjall_event_store_crash
```

No errors. Module parses, type-checks, lints clean.

### 2. TLC model check — primary config (`.cfg` bounds)

```
$ tlc -config proofs/tla/fjall_event_store_crash.cfg proofs/tla/fjall_event_store_crash.tla
```

Bounds: `Sessions = {"s1","s2"}`, `MaxSeq = 6`, `MaxBatch = 4` (scaled proxy for the
real 128-event batch cap; bounded model checking, no symmetry reduction).

Result: **`Model checking completed. No error has been found.`**

- 2,059 states generated, **350 distinct states** found, 0 left on queue.
- Complete state graph depth: **10**; avg outdegree 1, max 8, 95th percentile 6.
- Implied-temporal checking ran (1 satisfiability branch) → `PendingDrains` checked.
- Fingerprint-collision probability (optimistic): `val = 3.2E-14` → negligible; the
  complete reachable state space was checked.

Checked and **holding on every reachable state**:

| Kind | Name | Meaning |
|---|---|---|
| Invariant | `TypeOK` | committed/durable ⊆ SeqRange, durable ⊆ committed |
| Invariant | `CommittedPrefix` | visible keyspace state is a gap-free prefix from seq 1 |
| Invariant | `DurablePrefix` | recovered durable state is a gap-free prefix from seq 1 |
| Invariant | `LockHoldsPending` | unsynced entries exist only while writer lock held |
| Property | `PendingDrains` | under WF(SyncBatch), committed-but-unsynced ⇒ eventually durable |

**No deadlock** state exists (TLC reports deadlock as an error; none found). By
construction `Reopen` is always enabled, so every state has ≥1 enabled action.

**No counterexample.**

### 3. TLC model check — larger bounds (robustness cross-check)

```
$ tlc -config /tmp/big.cfg proofs/tla/fjall_event_store_crash.tla
# Sessions={"s1","s2"}, MaxSeq=8, MaxBatch=5, same invariants + property
```

Result: **No error.** 4,267 states generated, **702 distinct states**, depth 10,
max outdegree 10. All four invariants + `PendingDrains` hold.

## Model ↔ Rust refinement map

`append_with_sync` (clarity-web/src/storage/fjall_event_store.rs:147) → TLA+ action:

| TLA+ action | Rust counterpart |
|---|---|
| `IsBatch(b)` | `InvalidBatch` validation: nonempty, `len <= 128`, single session, contiguous seq range |
| `CommitBatch` + `Min(b)=Head(s)+1` | `follows_head` check (`prefix(session).next_back()` == `event_key(session, first_seq-1)`, or empty head ⇒ first_seq=1), then `batch.commit()` |
| `SyncBatch` | `db.persist(PersistMode::SyncAll)` success |
| `SyncFailOptimistic` / `SyncFailPessimistic` | commit/persist error → `*writable = false` (writer poisoned), `CommitOutcomeUnknown`; sync landed vs. unsynced entries lost |
| `CrashFlush` / `CrashLoss` | process kill between commit and sync; WAL replay recovers vs. loses unsynced entries |
| `Reopen` | `FjallEventStore::open`: fresh `Mutex::new(true)` (writable), Fjall WAL/memtable recovery makes committed entries visible + durable |

Key semantics captured: the keyspace read (`next_back`) sees **committed-but-unsynced**
entries, so `committed` (visible) is distinguished from `durable` (SyncAll-synced); the
writer mutex serializes the commit→sync window (`inSync`); a failed commit poisons the
writer until reopen.

## Modeling note (found during verification)

The initial spec used `\UNION` for set union in the `committed` EXCEPT update. TLC's
SANY accepted it but the operator silently behaved as a no-op, collapsing the state
space to 2 distinct states (commits never landed). Fixed to `\cup`; the state space then
expanded to the real graph (350/702 distinct states) and all invariants were re-verified.
This is why the larger-bounds cross-check matters: it would have surfaced the collapse.