---- MODULE fjall_event_store_crash ----
(***************************************************************************)
(* Crash-recovery model for clarity-web/src/storage/fjall_event_store.rs  *)
(* (verification-targets.md §5.2, lane T — bead cl-kse T-lane).           *)
(*                                                                         *)
(* Models FjallEventStore::append_with_sync:                              *)
(*   1. batch validation (1..=128 contiguous single-session events)       *)
(*   2. head check via events.prefix(session).next_back() — the keyspace  *)
(*      read sees committed-but-unsynced entries too                      *)
(*   3. fjall batch.commit() -> db.persist(PersistMode::SyncAll)          *)
(*      window where a process crash leaves durability unknown            *)
(*   4. CommitOutcomeUnknown poisoning of the writer mutex                *)
(*      (writable = false) until reopen                                   *)
(*   5. FjallEventStore::open recovery: fresh Mutex::new(true), WAL       *)
(*      replay makes committed entries visible again                     *)
(*                                                                         *)
(* Refinement map (TLA+ action -> Rust):                                  *)
(*   CommitBatch        <-> batch.commit() inside append_with_sync        *)
(*   SyncBatch          <-> db.persist(SyncAll) success                  *)
(*   SyncFailOptimistic <-> commit/persist error where the sync actually *)
(*                          landed (CommitOutcomeUnknown, writer poisoned) *)
(*   SyncFailPessimistic<-> commit/persist error where unsynced entries  *)
(*                          were lost (visible state rolls back)          *)
(*   CrashFlush         <-> process kill; WAL replay recovers all        *)
(*                          committed entries                            *)
(*   CrashLoss          <-> process kill; unsynced entries lost          *)
(*   Reopen             <-> FjallEventStore::open (fresh writer mutex,   *)
(*                          Fjall WAL/memtable recovery)                 *)
(*   HeadOK (in CommitBatch) <-> follows_head check: previous key ==     *)
(*                          event_key(session, first_seq - 1), or no     *)
(*                          head and first_seq == 1                     *)
(*   IsBatch            <-> InvalidBatch validation: nonempty,          *)
(*                          <= MaxBatch, single session, contiguous     *)
(*                          sequence range                              *)
(*                                                                         *)
(* Variables:                                                             *)
(*   committed[s]  events keyspace visible state for session s           *)
(*                 (durable + unsynced committed entries)                *)
(*   durable[s]    subset synced by SyncAll (survives total media loss)  *)
(*   writable      writer mutex flag; false after CommitOutcomeUnknown   *)
(*   inSync        writer lock held across the commit -> sync window     *)
(*                                                                         *)
(* Bounds: Sessions = 2 model sessions, MaxSeq = 6, MaxBatch = 4         *)
(* (models the real 128-event batch cap). No symmetry reduction used.    *)
(***************************************************************************)

EXTENDS Integers, FiniteSets

CONSTANTS Sessions, MaxSeq, MaxBatch

ASSUME /\ Sessions # {}
       /\ IsFiniteSet(Sessions)
       /\ MaxSeq \in Nat
       /\ MaxSeq >= 1
       /\ MaxBatch \in Nat
       /\ MaxBatch >= 1

SeqRange == 1..MaxSeq

VARIABLES committed, durable, writable, inSync

vars == <<committed, durable, writable, inSync>>

(* Highest sequence number visible in the session keyspace; 0 when empty. *)
(* Mirrors events.prefix(session_key_prefix).next_back().                 *)
Head(s) ==
  IF committed[s] = {}
  THEN 0
  ELSE CHOOSE i \in committed[s] : \A j \in committed[s] : j <= i

(* A valid batch: contiguous sequence range, bounded size, within bounds. *)
(* Mirrors InvalidBatch checks in append_with_sync (single session is    *)
(* structural here: each CommitBatch picks exactly one session).         *)
IsBatch(b) ==
  \E a \in SeqRange :
    \E k \in 1..MaxBatch :
      /\ a + k - 1 <= MaxSeq
      /\ b = {i \in SeqRange : a <= i /\ i <= a + k - 1}

Min(b) == CHOOSE i \in b : \A j \in b : i <= j

Pending(s) == committed[s] \ durable[s]

Init ==
  /\ committed = [s \in Sessions |-> {}]
  /\ durable = [s \in Sessions |-> {}]
  /\ writable = TRUE
  /\ inSync = FALSE

(* batch.commit() succeeded: entries are visible in the keyspace (WAL +  *)
(* memtable) but not yet synced. The writer mutex is held across the    *)
(* commit -> sync window, so no other session may commit concurrently.  *)
CommitBatch ==
  \E s \in Sessions, b \in SUBSET SeqRange :
    /\ ~inSync
    /\ writable
    /\ IsBatch(b)
    (* Head check: batch must continue the visible head exactly. *)
    /\ Min(b) = Head(s) + 1
    /\ committed' = [committed EXCEPT ![s] = committed[s] \cup b]
    /\ durable' = durable
    /\ writable' = writable
    /\ inSync' = TRUE

(* db.persist(PersistMode::SyncAll) completed: everything visible is    *)
(* durable. Writer lock released.                                       *)
SyncBatch ==
  \E s \in Sessions :
    /\ inSync
    /\ Pending(s) # {}
    /\ durable' = [durable EXCEPT ![s] = committed[s]]
    /\ committed' = committed
    /\ writable' = writable
    /\ inSync' = FALSE

(* commit/persist failed (CommitOutcomeUnknown) and the sync actually   *)
(* landed: writer poisoned until reopen.                               *)
SyncFailOptimistic ==
  \E s \in Sessions :
    /\ inSync
    /\ Pending(s) # {}
    /\ durable' = [durable EXCEPT ![s] = committed[s]]
    /\ committed' = committed
    /\ writable' = FALSE
    /\ inSync' = FALSE

(* commit/persist failed (CommitOutcomeUnknown) and the unsynced        *)
(* entries were lost: visible state rolls back to the durable prefix,  *)
(* writer poisoned until reopen.                                       *)
SyncFailPessimistic ==
  \E s \in Sessions :
    /\ inSync
    /\ Pending(s) # {}
    /\ committed' = [committed EXCEPT ![s] = durable[s]]
    /\ durable' = durable
    /\ writable' = FALSE
    /\ inSync' = FALSE

(* Process crash; WAL replay recovers everything committed.            *)
CrashFlush ==
  /\ durable' = [s \in Sessions |-> committed[s]]
  /\ committed' = committed
  /\ writable' = writable
  /\ inSync' = FALSE

(* Process crash; unsynced entries lost, visible state rolls back to   *)
(* the durable prefix.                                                 *)
CrashLoss ==
  /\ committed' = [s \in Sessions |-> durable[s]]
  /\ durable' = durable
  /\ writable' = writable
  /\ inSync' = FALSE

(* FjallEventStore::open: fresh writer mutex, Fjall recovery replays the *)
(* WAL so every committed entry is visible and durable again.           *)
Reopen ==
  /\ durable' = [s \in Sessions |-> committed[s]]
  /\ committed' = committed
  /\ writable' = TRUE
  /\ inSync' = FALSE

Next ==
  CommitBatch \/ SyncBatch \/ SyncFailOptimistic \/ SyncFailPessimistic
           \/ CrashFlush \/ CrashLoss \/ Reopen

Spec == Init /\ [][Next]_vars

LiveSpec == Spec /\ WF_vars(SyncBatch)

(*-----------------------------------------------------------------------*)
(* Invariants                                                            *)
(*-----------------------------------------------------------------------*)

TypeOK ==
  /\ \A s \in Sessions :
       /\ committed[s] \subseteq SeqRange
       /\ durable[s] \subseteq committed[s]
  /\ writable \in BOOLEAN
  /\ inSync \in BOOLEAN

(* Snapshot consistency / recovery ordering: the visible keyspace state  *)
(* of every session is a gap-free prefix starting at sequence 1. No     *)
(* crash-recovery interleaving may introduce a hole.                     *)
CommittedPrefix ==
  \A s \in Sessions :
    committed[s] = {i \in SeqRange : i <= Cardinality(committed[s])}

(* The durable state recovered after any crash is likewise a gap-free    *)
(* prefix: reopening never resurrects a partial batch nor skips one.     *)
DurablePrefix ==
  \A s \in Sessions :
    durable[s] = {i \in SeqRange : i <= Cardinality(durable[s])}

(* Writer serialization: unsynced entries only exist while the writer   *)
(* lock is held across the commit -> sync window (append_with_sync holds *)
(* the mutex through commit().and_then(sync)).                          *)
LockHoldsPending ==
  ((\E s \in Sessions : Pending(s) # {}) => inSync)

(*-----------------------------------------------------------------------*)
(* Temporal property                                                     *)
(*-----------------------------------------------------------------------*)

(* Every committed-but-unsynced batch eventually becomes durable under  *)
(* weak fairness on SyncBatch: while pending entries exist, the lock is *)
(* held (LockHoldsPending), SyncBatch is continuously enabled, and WF   *)
(* forces it to occur.                                                 *)
PendingDrains ==
  []((\E s \in Sessions : Pending(s) # {}) => <> (durable = committed))

================================================================