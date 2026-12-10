--------------------------- MODULE WorkspaceOrchestration ---------------------------
EXTENDS Integers, FiniteSets

CONSTANTS
    Workers,        \* Set of worker IDs
    Files,          \* Set of repository files
    MaxHead         \* Maximum branch head version

VARIABLES
    warmupState,       \* "Cold" | "Warming" | "Warm"
    coldPrefillCalls,  \* Must NEVER exceed 1 (single-flight warmup)
    branchHead,        \* 0..MaxHead
    workerMode,        \* [Workers -> {"Idle", "ReadOnly", "DisjointWrite", "Done"}]
    workerExpected,    \* [Workers -> 0..MaxHead]
    workerWriteSet,    \* [Workers -> SUBSET Files]
    conflictRefusals   \* Count of ConflictPolicy::Refuse rejections

vars == <<warmupState, coldPrefillCalls, branchHead, workerMode, workerExpected, workerWriteSet, conflictRefusals>>

TypeOK ==
    /\ warmupState \in {"Cold", "Warming", "Warm"}
    /\ coldPrefillCalls \in 0..1
    /\ branchHead \in 0..MaxHead
    /\ workerMode \in [Workers -> {"Idle", "ReadOnly", "DisjointWrite", "Done"}]
    /\ workerExpected \in [Workers -> 0..MaxHead]
    /\ workerWriteSet \in [Workers -> SUBSET Files]
    /\ conflictRefusals \in 0..10

Init ==
    /\ warmupState = "Cold"
    /\ coldPrefillCalls = 0
    /\ branchHead = 0
    /\ workerMode = [w \in Workers |-> "Idle"]
    /\ workerExpected = [w \in Workers |-> 0]
    /\ workerWriteSet = [w \in Workers |-> {}]
    /\ conflictRefusals = 0

\* Single-flight warmup: strictly ONE cold prefill call transitions Cold -> Warming
StartWarmup ==
    /\ warmupState = "Cold"
    /\ warmupState' = "Warming"
    /\ coldPrefillCalls' = coldPrefillCalls + 1
    /\ UNCHANGED <<branchHead, workerMode, workerExpected, workerWriteSet, conflictRefusals>>

CompleteWarmup ==
    /\ warmupState = "Warming"
    /\ warmupState' = "Warm"
    /\ UNCHANGED <<coldPrefillCalls, branchHead, workerMode, workerExpected, workerWriteSet, conflictRefusals>>

\* Tier 2: Read-only fan-out launches ONLY after prefix is Warm (skips write-branch overhead)
LaunchReadOnlyWorker(w) ==
    /\ warmupState = "Warm"
    /\ workerMode[w] = "Idle"
    /\ workerMode' = [workerMode EXCEPT ![w] = "ReadOnly"]
    /\ UNCHANGED <<warmupState, coldPrefillCalls, branchHead, workerExpected, workerWriteSet, conflictRefusals>>

CompleteReadOnlyWorker(w) ==
    /\ workerMode[w] = "ReadOnly"
    /\ workerMode' = [workerMode EXCEPT ![w] = "Done"]
    /\ UNCHANGED <<warmupState, coldPrefillCalls, branchHead, workerExpected, workerWriteSet, conflictRefusals>>

\* Tier 4: Opt-in mechanically disjoint write worker (non-empty write_paths disjoint from all active writers)
LaunchDisjointWriter(w, f) ==
    /\ workerMode[w] = "Idle"
    /\ \A other \in Workers : (workerMode[other] = "DisjointWrite") => ~(f \in workerWriteSet[other])
    /\ workerMode' = [workerMode EXCEPT ![w] = "DisjointWrite"]
    /\ workerExpected' = [workerExpected EXCEPT ![w] = branchHead]
    /\ workerWriteSet' = [workerWriteSet EXCEPT ![w] = {f}]
    /\ UNCHANGED <<warmupState, coldPrefillCalls, branchHead, conflictRefusals>>

\* CAS commit under ConflictPolicy::Refuse: succeeds iff expected == branchHead, else refuses
CommitDisjointWriter(w) ==
    /\ workerMode[w] = "DisjointWrite"
    /\ IF workerExpected[w] = branchHead /\ branchHead < MaxHead THEN
          /\ branchHead' = branchHead + 1
          /\ workerMode' = [workerMode EXCEPT ![w] = "Done"]
          /\ workerWriteSet' = [workerWriteSet EXCEPT ![w] = {}]
          /\ UNCHANGED <<warmupState, coldPrefillCalls, workerExpected, conflictRefusals>>
       ELSE IF conflictRefusals < 10 THEN
          /\ conflictRefusals' = conflictRefusals + 1
          /\ workerMode' = [workerMode EXCEPT ![w] = "Idle"]
          /\ workerWriteSet' = [workerWriteSet EXCEPT ![w] = {}]
          /\ UNCHANGED <<warmupState, coldPrefillCalls, branchHead, workerExpected>>
       ELSE
          FALSE

Next ==
    \/ StartWarmup
    \/ CompleteWarmup
    \/ (\E w \in Workers : LaunchReadOnlyWorker(w) \/ CompleteReadOnlyWorker(w) \/ CommitDisjointWriter(w))
    \/ (\E w \in Workers, f \in Files : LaunchDisjointWriter(w, f))

Spec == Init /\ [][Next]_vars

\* SAFETY INVARIANTS
SingleFlightWarmup == coldPrefillCalls <= 1
ReadOnlyOnlyWhenWarm == \A w \in Workers : (workerMode[w] = "ReadOnly") => (warmupState = "Warm")
DisjointActiveWriteSets ==
    \A w1, w2 \in Workers :
        (w1 # w2 /\ workerMode[w1] = "DisjointWrite" /\ workerMode[w2] = "DisjointWrite") =>
            (workerWriteSet[w1] \cap workerWriteSet[w2] = {})

================================================================================
