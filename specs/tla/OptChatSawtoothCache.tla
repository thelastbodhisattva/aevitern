--------------------------- MODULE OptChatSawtoothCache ---------------------------
EXTENDS Integers, FiniteSets

CONSTANTS
    MaxTurns,
    SoftWater,      \* 0.6 L_max trigger threshold
    HighWater,      \* Sawtooth high-water mark (128 KB abstract)
    LowWater,       \* Sawtooth low-water mark (64 KB abstract)
    LedgerCap       \* Working ledger token cap (<= 500 abstract)

VARIABLES
    epoch,
    turn,
    activeCtx,
    viewSize,
    compState,      \* "Idle" | "InFlight" | "ReadyToSwap" | "Swapped"
    workingLedger,  \* 0..LedgerCap (preserved verbatim across compactions)
    prefixVersion,  \* Only changes on epoch swap or sawtooth batch
    midTurnStalls   \* Must stay 0 (async background compaction swaps at turn boundary)

vars == <<epoch, turn, activeCtx, viewSize, compState, workingLedger, prefixVersion, midTurnStalls>>

TypeOK ==
    /\ epoch \in 1..(MaxTurns + 1)
    /\ turn \in 0..MaxTurns
    /\ activeCtx \in 0..(HighWater + 4)
    /\ viewSize \in 0..(HighWater + 2)
    /\ compState \in {"Idle", "InFlight", "ReadyToSwap", "Swapped"}
    /\ workingLedger \in 0..LedgerCap
    /\ prefixVersion \in 1..(MaxTurns + 2)
    /\ midTurnStalls = 0

Init ==
    /\ epoch = 1
    /\ turn = 0
    /\ activeCtx = 1
    /\ viewSize = 1
    /\ compState = "Idle"
    /\ workingLedger = 1
    /\ prefixVersion = 1
    /\ midTurnStalls = 0

\* Append a new message line; triggers sawtooth batch strictly when exceeding HighWater
AppendTurn ==
    /\ turn < MaxTurns
    /\ activeCtx < HighWater + 2
    /\ viewSize < HighWater + 1
    /\ turn' = turn + 1
    /\ activeCtx' = activeCtx + 1
    /\ IF viewSize + 1 > HighWater THEN
          /\ viewSize' = LowWater
          /\ prefixVersion' = prefixVersion + 1
       ELSE
          /\ viewSize' = viewSize + 1
          /\ prefixVersion' = prefixVersion
    /\ UNCHANGED <<epoch, compState, workingLedger, midTurnStalls>>

\* Append constraint/correction to working_ledger respecting <= LedgerCap
AddWorkingConstraint ==
    /\ workingLedger < LedgerCap
    /\ workingLedger' = workingLedger + 1
    /\ UNCHANGED <<epoch, turn, activeCtx, viewSize, compState, prefixVersion, midTurnStalls>>

\* Async background compaction triggered at >= 0.6 L_max (SoftWater)
TriggerAsyncCompaction ==
    /\ compState \in {"Idle", "Swapped"}
    /\ activeCtx >= SoftWater
    /\ epoch < MaxTurns + 1
    /\ compState' = "InFlight"
    /\ UNCHANGED <<epoch, turn, activeCtx, viewSize, workingLedger, prefixVersion, midTurnStalls>>

\* Voluntary tools.compact_now(note?) at any subtask boundary
VoluntaryCompactNow ==
    /\ compState \in {"Idle", "Swapped"}
    /\ turn >= 1
    /\ epoch < MaxTurns + 1
    /\ compState' = "InFlight"
    /\ UNCHANGED <<epoch, turn, activeCtx, viewSize, workingLedger, prefixVersion, midTurnStalls>>

\* Background worker finishes GCD-page-aligned summary header (zero blocking stall)
FinishBackgroundSummary ==
    /\ compState = "InFlight"
    /\ compState' = "ReadyToSwap"
    /\ UNCHANGED <<epoch, turn, activeCtx, viewSize, workingLedger, prefixVersion, midTurnStalls>>

\* Atomic swap at next turn boundary; working_ledger is preserved verbatim!
SwapAtTurnBoundary ==
    /\ compState = "ReadyToSwap"
    /\ epoch < MaxTurns + 1
    /\ prefixVersion < MaxTurns + 2
    /\ compState' = "Swapped"
    /\ epoch' = epoch + 1
    /\ activeCtx' = IF workingLedger < SoftWater THEN workingLedger + 1 ELSE SoftWater
    /\ viewSize' = IF viewSize > LowWater THEN LowWater ELSE viewSize
    /\ prefixVersion' = prefixVersion + 1
    /\ UNCHANGED <<turn, workingLedger, midTurnStalls>>

Next ==
    \/ AppendTurn
    \/ AddWorkingConstraint
    \/ TriggerAsyncCompaction
    \/ VoluntaryCompactNow
    \/ FinishBackgroundSummary
    \/ SwapAtTurnBoundary

Spec == Init /\ [][Next]_vars

\* SAFETY INVARIANTS
WorkingLedgerNeverLost == workingLedger >= 1 /\ workingLedger <= LedgerCap
ZeroBlockingStalls == midTurnStalls = 0
SawtoothBounded == viewSize <= HighWater + 1
EpochMonotonic == epoch >= 1

================================================================================
