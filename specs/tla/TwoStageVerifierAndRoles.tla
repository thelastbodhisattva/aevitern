--------------------------- MODULE TwoStageVerifierAndRoles ---------------------------
EXTENDS Integers, FiniteSets

CONSTANTS
    MaxDepth,      \* Must be 1 (strict depth-1 delegation cap)
    MaxAttempts

VARIABLES
    verifierState,   \* "Idle" | "StageARunning" | "StageARejected" | "StageAPassed" | "StageBRunning" | "Approved" | "StageBRejected"
    stageAExitZero,  \* BOOLEAN
    stageBUsedProse, \* MUST stay FALSE (Stage B strictly uses stored SQLite/git state)
    falseApprovals,  \* MUST stay 0 (Stage A fail NEVER approved)
    activeDepth,     \* 0 (Coordinator) or 1 (Worker) -- never > MaxDepth
    deadlineState,   \* "Running" | "Cancelling" | "Terminated"
    orphanPids,      \* Must be 0 once Terminated
    attempts

vars == <<verifierState, stageAExitZero, stageBUsedProse, falseApprovals, activeDepth, deadlineState, orphanPids, attempts>>

TypeOK ==
    /\ verifierState \in {"Idle", "StageARunning", "StageARejected", "StageAPassed", "StageBRunning", "Approved", "StageBRejected"}
    /\ stageAExitZero \in BOOLEAN
    /\ stageBUsedProse = FALSE
    /\ falseApprovals = 0
    /\ activeDepth \in 0..MaxDepth
    /\ deadlineState \in {"Running", "Cancelling", "Terminated"}
    /\ orphanPids \in 0..2
    /\ attempts \in 0..MaxAttempts

Init ==
    /\ verifierState = "Idle"
    /\ stageAExitZero = FALSE
    /\ stageBUsedProse = FALSE
    /\ falseApprovals = 0
    /\ activeDepth = 0
    /\ deadlineState = "Running"
    /\ orphanPids = 0
    /\ attempts = 0

DelegateWorker ==
    /\ deadlineState = "Running"
    /\ activeDepth < MaxDepth
    /\ activeDepth' = activeDepth + 1
    /\ UNCHANGED <<verifierState, stageAExitZero, stageBUsedProse, falseApprovals, deadlineState, orphanPids, attempts>>

ReturnWorker ==
    /\ activeDepth > 0
    /\ activeDepth' = activeDepth - 1
    /\ UNCHANGED <<verifierState, stageAExitZero, stageBUsedProse, falseApprovals, deadlineState, orphanPids, attempts>>

BeginStageA ==
    /\ deadlineState = "Running"
    /\ verifierState \in {"Idle", "StageARejected", "StageBRejected"}
    /\ attempts < MaxAttempts
    /\ verifierState' = "StageARunning"
    /\ stageAExitZero' = FALSE
    /\ orphanPids' = 1
    /\ attempts' = attempts + 1
    /\ UNCHANGED <<stageBUsedProse, falseApprovals, activeDepth, deadlineState>>

SettleStageAPass ==
    /\ verifierState = "StageARunning"
    /\ deadlineState = "Running"
    /\ verifierState' = "StageAPassed"
    /\ stageAExitZero' = TRUE
    /\ orphanPids' = 0
    /\ UNCHANGED <<stageBUsedProse, falseApprovals, activeDepth, deadlineState, attempts>>

SettleStageAFail ==
    /\ verifierState = "StageARunning"
    /\ verifierState' = "StageARejected"
    /\ stageAExitZero' = FALSE
    /\ orphanPids' = 0
    /\ UNCHANGED <<stageBUsedProse, falseApprovals, activeDepth, deadlineState, attempts>>

\* Stage B strictly requires StageAPassed (stageAExitZero = TRUE) and uses stored state only
BeginStageB ==
    /\ deadlineState = "Running"
    /\ verifierState = "StageAPassed"
    /\ stageAExitZero = TRUE
    /\ verifierState' = "StageBRunning"
    /\ stageBUsedProse' = FALSE
    /\ UNCHANGED <<stageAExitZero, falseApprovals, activeDepth, deadlineState, orphanPids, attempts>>

SettleStageBApprove ==
    /\ verifierState = "StageBRunning"
    /\ stageAExitZero = TRUE
    /\ verifierState' = "Approved"
    /\ UNCHANGED <<stageAExitZero, stageBUsedProse, falseApprovals, activeDepth, deadlineState, orphanPids, attempts>>

SettleStageBReject ==
    /\ verifierState = "StageBRunning"
    /\ verifierState' = "StageBRejected"
    /\ UNCHANGED <<stageAExitZero, stageBUsedProse, falseApprovals, activeDepth, deadlineState, orphanPids, attempts>>

\* Hard deadline cancellation & OS process-tree kill -> 0 orphan PIDs
TriggerDeadline ==
    /\ deadlineState = "Running"
    /\ deadlineState' = "Cancelling"
    /\ UNCHANGED <<verifierState, stageAExitZero, stageBUsedProse, falseApprovals, activeDepth, orphanPids, attempts>>

FinishTeardown ==
    /\ deadlineState = "Cancelling"
    /\ deadlineState' = "Terminated"
    /\ orphanPids' = 0
    /\ activeDepth' = 0
    /\ UNCHANGED <<verifierState, stageAExitZero, stageBUsedProse, falseApprovals, attempts>>

Next ==
    \/ DelegateWorker
    \/ ReturnWorker
    \/ BeginStageA
    \/ SettleStageAPass
    \/ SettleStageAFail
    \/ BeginStageB
    \/ SettleStageBApprove
    \/ SettleStageBReject
    \/ TriggerDeadline
    \/ FinishTeardown

Spec == Init /\ [][Next]_vars

\* SAFETY INVARIANTS
ZeroFalseApprovals == (verifierState = "Approved") => stageAExitZero
StageBNeverRunsWithoutStageA == (verifierState = "StageBRunning") => stageAExitZero
StageBNeverUsesBuilderProse == stageBUsedProse = FALSE
StrictDepthOneCap == activeDepth <= 1
ZeroOrphansOnTermination == (deadlineState = "Terminated") => (orphanPids = 0 /\ activeDepth = 0)

================================================================================
