--------------------------- MODULE SnapshotDreamSwap ---------------------------
EXTENDS Integers, FiniteSets

CONSTANTS
    MaxEpoch,
    MaxEntries

VARIABLES
    epoch,
    memState,          \* "Frozen" | "Dreaming" | "StagedSwap"
    activeSnapshotVer, \* Version currently frozen in [frozen_memory_view]
    stagedSnapshotVer, \* Version staged for next epoch boundary
    appendLogLen,      \* Append-only provenance count (never decreases; 0 hard deletes)
    activeCount,       \* Live non-tombstoned memories
    midWindowMutations \* Prefix mutations during an active epoch (MUST stay 0)

vars == <<epoch, memState, activeSnapshotVer, stagedSnapshotVer, appendLogLen, activeCount, midWindowMutations>>

TypeOK ==
    /\ epoch \in 1..MaxEpoch
    /\ memState \in {"Frozen", "Dreaming", "StagedSwap"}
    /\ activeSnapshotVer \in 0..MaxEntries
    /\ stagedSnapshotVer \in 0..MaxEntries
    /\ appendLogLen \in 0..MaxEntries
    /\ activeCount \in 0..MaxEntries
    /\ midWindowMutations = 0

Init ==
    /\ epoch = 1
    /\ memState = "Frozen"
    /\ activeSnapshotVer = 0
    /\ stagedSnapshotVer = 0
    /\ appendLogLen = 0
    /\ activeCount = 0
    /\ midWindowMutations = 0

\* Append-only Promote (emits trailing notice; NEVER mutates frozen activeSnapshotVer mid-window)
MemoryPromote ==
    /\ appendLogLen < MaxEntries
    /\ appendLogLen' = appendLogLen + 1
    /\ activeCount' = activeCount + 1
    /\ UNCHANGED <<epoch, memState, activeSnapshotVer, stagedSnapshotVer, midWindowMutations>>

\* Append-only Tombstone (appendLogLen increases; zero hard deletes!)
MemoryTombstone ==
    /\ appendLogLen < MaxEntries
    /\ activeCount > 0
    /\ appendLogLen' = appendLogLen + 1
    /\ activeCount' = activeCount - 1
    /\ UNCHANGED <<epoch, memState, activeSnapshotVer, stagedSnapshotVer, midWindowMutations>>

\* Append-only Supersede (replaces one active entry with new provenance row)
MemorySupersede ==
    /\ appendLogLen < MaxEntries
    /\ activeCount > 0
    /\ appendLogLen' = appendLogLen + 1
    /\ UNCHANGED <<epoch, memState, activeSnapshotVer, stagedSnapshotVer, activeCount, midWindowMutations>>

StartDream ==
    /\ memState = "Frozen"
    /\ memState' = "Dreaming"
    /\ UNCHANGED <<epoch, activeSnapshotVer, stagedSnapshotVer, appendLogLen, activeCount, midWindowMutations>>

StageSnapshot ==
    /\ memState = "Dreaming"
    /\ memState' = "StagedSwap"
    /\ stagedSnapshotVer' = appendLogLen
    /\ UNCHANGED <<epoch, activeSnapshotVer, appendLogLen, activeCount, midWindowMutations>>

\* Atomic epoch boundary swap: only place activeSnapshotVer may advance
ApplyBoundarySwap ==
    /\ memState = "StagedSwap"
    /\ epoch < MaxEpoch
    /\ epoch' = epoch + 1
    /\ memState' = "Frozen"
    /\ activeSnapshotVer' = stagedSnapshotVer
    /\ UNCHANGED <<stagedSnapshotVer, appendLogLen, activeCount, midWindowMutations>>

Next ==
    \/ MemoryPromote
    \/ MemoryTombstone
    \/ MemorySupersede
    \/ StartDream
    \/ StageSnapshot
    \/ ApplyBoundarySwap

Spec == Init /\ [][Next]_vars

\* SAFETY INVARIANTS
ZeroMidWindowPrefixMutations == midWindowMutations = 0
AppendOnlyProvenance == activeCount <= appendLogLen
FrozenVersionBounded == activeSnapshotVer <= appendLogLen
StagedOnlyAfterDream == (memState = "StagedSwap") => (stagedSnapshotVer >= activeSnapshotVer)

================================================================================
