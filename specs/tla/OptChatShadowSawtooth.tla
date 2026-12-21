---- MODULE OptChatShadowSawtooth ----
EXTENDS Naturals

CONSTANTS SoftWater, HighWater, KeepRecent, MaxTurns, MaxEpoch

VARIABLES
    epoch,
    prefixEpoch,
    windowMsgs,
    archiveLen,
    shadowState,
    shadowTargetEpoch,
    shadowCoveredArchive,
    lastSwappedFromEpoch

vars == <<epoch, prefixEpoch, windowMsgs, archiveLen, shadowState, shadowTargetEpoch, shadowCoveredArchive, lastSwappedFromEpoch>>

Init ==
    /\ epoch = 1
    /\ prefixEpoch = 1
    /\ windowMsgs = 0
    /\ archiveLen = 0
    /\ shadowState = "Idle"
    /\ shadowTargetEpoch = 0
    /\ shadowCoveredArchive = 0
    /\ lastSwappedFromEpoch = 0

AppendTurn ==
    /\ archiveLen < MaxTurns
    /\ windowMsgs < MaxTurns
    /\ archiveLen' = archiveLen + 1
    /\ windowMsgs' = windowMsgs + 1
    /\ UNCHANGED <<epoch, prefixEpoch, shadowState, shadowTargetEpoch, shadowCoveredArchive, lastSwappedFromEpoch>>

StartShadow ==
    /\ shadowState = "Idle"
    /\ windowMsgs >= SoftWater
    /\ windowMsgs > KeepRecent
    /\ epoch < MaxEpoch
    /\ shadowState' = "Compacting"
    /\ shadowTargetEpoch' = epoch + 1
    /\ shadowCoveredArchive' = archiveLen
    /\ UNCHANGED <<epoch, prefixEpoch, windowMsgs, archiveLen, lastSwappedFromEpoch>>

FinishShadow ==
    /\ shadowState = "Compacting"
    /\ shadowState' = "ReadyToSwap"
    /\ UNCHANGED <<epoch, prefixEpoch, windowMsgs, archiveLen, shadowTargetEpoch, shadowCoveredArchive, lastSwappedFromEpoch>>

CancelShadow ==
    /\ shadowState \in {"Compacting", "ReadyToSwap"}
    /\ shadowState' = "Idle"
    /\ shadowTargetEpoch' = 0
    /\ shadowCoveredArchive' = 0
    /\ UNCHANGED <<epoch, prefixEpoch, windowMsgs, archiveLen, lastSwappedFromEpoch>>

AtomicSwap ==
    /\ shadowState = "ReadyToSwap"
    /\ windowMsgs >= HighWater
    /\ shadowTargetEpoch = epoch + 1
    /\ epoch < MaxEpoch
    /\ epoch' = epoch + 1
    /\ prefixEpoch' = epoch + 1
    /\ windowMsgs' = KeepRecent + 1
    /\ lastSwappedFromEpoch' = epoch
    /\ shadowState' = "Idle"
    /\ shadowTargetEpoch' = 0
    /\ shadowCoveredArchive' = 0
    /\ UNCHANGED archiveLen

Next ==
    \/ AppendTurn
    \/ StartShadow
    \/ FinishShadow
    \/ CancelShadow
    \/ AtomicSwap

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ epoch \in 1..MaxEpoch
    /\ prefixEpoch \in 1..MaxEpoch
    /\ windowMsgs \in 0..MaxTurns
    /\ archiveLen \in 0..MaxTurns
    /\ shadowState \in {"Idle", "Compacting", "ReadyToSwap"}
    /\ shadowTargetEpoch \in 0..MaxEpoch
    /\ shadowCoveredArchive \in 0..MaxTurns
    /\ lastSwappedFromEpoch \in 0..MaxEpoch

PrefixFrozenDuringShadowInv ==
    (shadowState \in {"Compacting", "ReadyToSwap"}) =>
        (prefixEpoch = epoch /\ shadowTargetEpoch = epoch + 1)

MonotonicEpochSwapInv ==
    /\ lastSwappedFromEpoch < epoch
    /\ prefixEpoch = epoch

LosslessArchiveRecallInv ==
    /\ archiveLen >= shadowCoveredArchive
    /\ (windowMsgs > 0 => archiveLen > 0)
====
