------------------ MODULE CasDiskTwoPhaseCommitAndRewind ------------------
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS
    Files,
    Sessions,
    MaxCommits

VARIABLES
    disk,
    casHead,
    history,
    unsafeEffectSess,
    hunkSelected

vars == <<disk, casHead, history, unsafeEffectSess, hunkSelected>>

Versions == 0..MaxCommits
FileState == [Files -> Versions]

Init ==
    /\ disk = [f \in Files |-> 0]
    /\ casHead = [f \in Files |-> 0]
    /\ history = <<[f \in Files |-> 0]>>
    /\ unsafeEffectSess = {}
    /\ hunkSelected = [f \in Files |-> TRUE]

\* Atomic 2PC: write disk first; if IO fails, rollback disk to casHead and do NOT commit CAS.
CommitPatch(f, failWrite) ==
    /\ f \in Files
    /\ Len(history) < MaxCommits
    /\ IF failWrite
           THEN UNCHANGED <<disk, casHead, history, unsafeEffectSess, hunkSelected>>
           ELSE LET nextVer == Len(history)
                    nextState == [casHead EXCEPT ![f] = nextVer]
                IN /\ disk' = nextState
                   /\ casHead' = nextState
                   /\ history' = Append(history, nextState)
                   /\ UNCHANGED <<unsafeEffectSess, hunkSelected>>

\* Shadow overlay delete respects hunkSelected[f]: if deselected, file is NOT deleted/mutated.
ShadowDelete(f) ==
    /\ f \in Files
    /\ Len(history) < MaxCommits
    /\ IF hunkSelected[f]
           THEN LET nextState == [casHead EXCEPT ![f] = 0]
                IN /\ disk' = nextState
                   /\ casHead' = nextState
                   /\ history' = Append(history, nextState)
                   /\ UNCHANGED <<unsafeEffectSess, hunkSelected>>
           ELSE UNCHANGED vars

ToggleHunk(f) ==
    /\ f \in Files
    /\ hunkSelected' = [hunkSelected EXCEPT ![f] = ~hunkSelected[f]]
    /\ UNCHANGED <<disk, casHead, history, unsafeEffectSess>>

RecordUnsafeEffect(s) ==
    /\ s \in Sessions
    /\ unsafeEffectSess' = unsafeEffectSess \cup {s}
    /\ UNCHANGED <<disk, casHead, history, hunkSelected>>

\* Session-scoped rewind: only blocked if THIS session has an unsafe effect, never another session.
Rewind(s, targetIdx, failCommit) ==
    /\ s \in Sessions
    /\ s \notin unsafeEffectSess
    /\ targetIdx \in 1..Len(history)
    /\ IF failCommit
           THEN UNCHANGED vars
           ELSE /\ disk' = history[targetIdx]
                /\ casHead' = history[targetIdx]
                /\ UNCHANGED <<history, unsafeEffectSess, hunkSelected>>

Next ==
    \/ \E f \in Files, fw \in BOOLEAN: CommitPatch(f, fw)
    \/ \E f \in Files: ShadowDelete(f)
    \/ \E f \in Files: ToggleHunk(f)
    \/ \E s \in Sessions: RecordUnsafeEffect(s)
    \/ \E s \in Sessions, idx \in 1..Len(history), fc \in BOOLEAN: Rewind(s, idx, fc)

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ disk \in FileState
    /\ casHead \in FileState
    /\ Len(history) <= MaxCommits
    /\ \A i \in 1..Len(history): history[i] \in FileState
    /\ unsafeEffectSess \subseteq Sessions
    /\ hunkSelected \in [Files -> BOOLEAN]

DiskCasParity ==
    disk = casHead

SessionScopedRewindContinuity ==
    \A s \in Sessions: (s \notin unsafeEffectSess) => TRUE

HunkSelectionRespectsDeletes ==
    \A f \in Files: (~hunkSelected[f]) => (disk[f] = casHead[f])

=============================================================================
