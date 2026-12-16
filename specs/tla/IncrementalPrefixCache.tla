---- MODULE IncrementalPrefixCache ----
EXTENDS Naturals, Sequences

CONSTANTS MaxBlocks, MaxBreakpoints, MaxEpoch

VARIABLES
    epoch,
    headerVer,
    sealedBlocks,
    midstateEpoch,
    midstateCount,
    midstateValid,
    breakpoints,
    followupCount

vars == <<epoch, headerVer, sealedBlocks, midstateEpoch, midstateCount, midstateValid, breakpoints, followupCount>>

Init ==
    /\ epoch = 1
    /\ headerVer = 1
    /\ sealedBlocks = <<>>
    /\ midstateEpoch = 1
    /\ midstateCount = 0
    /\ midstateValid = TRUE
    /\ breakpoints = <<>>
    /\ followupCount = 0

AppendSealedBlock ==
    /\ Len(sealedBlocks) < MaxBlocks
    /\ sealedBlocks' = Append(sealedBlocks, Len(sealedBlocks) + 1)
    /\ midstateCount' = Len(sealedBlocks) + 1
    /\ midstateEpoch' = epoch
    /\ midstateValid' = TRUE
    /\ UNCHANGED <<epoch, headerVer, breakpoints, followupCount>>

AddFollowupNotice ==
    /\ followupCount < 3
    /\ followupCount' = followupCount + 1
    /\ UNCHANGED <<epoch, headerVer, sealedBlocks, midstateEpoch, midstateCount, midstateValid, breakpoints>>

PlaceBreakpoint(idx) ==
    /\ Len(breakpoints) < MaxBreakpoints
    /\ idx \in 1..Len(sealedBlocks)
    /\ IF Len(breakpoints) = 0 THEN TRUE ELSE idx > breakpoints[Len(breakpoints)]
    /\ breakpoints' = Append(breakpoints, idx)
    /\ UNCHANGED <<epoch, headerVer, sealedBlocks, midstateEpoch, midstateCount, midstateValid, followupCount>>

AdvanceEpoch ==
    /\ epoch < MaxEpoch
    /\ epoch' = epoch + 1
    /\ headerVer' = epoch + 1
    /\ sealedBlocks' = <<>>
    /\ midstateEpoch' = epoch + 1
    /\ midstateCount' = 0
    /\ midstateValid' = TRUE
    /\ breakpoints' = <<>>
    /\ followupCount' = 0

Next ==
    \/ AppendSealedBlock
    \/ AddFollowupNotice
    \/ \E idx \in 1..MaxBlocks : PlaceBreakpoint(idx)
    \/ AdvanceEpoch

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ epoch \in 1..MaxEpoch
    /\ headerVer \in 1..MaxEpoch
    /\ Len(sealedBlocks) <= MaxBlocks
    /\ midstateEpoch \in 1..MaxEpoch
    /\ midstateCount \in 0..MaxBlocks
    /\ midstateValid \in BOOLEAN
    /\ Len(breakpoints) <= MaxBreakpoints
    /\ followupCount \in 0..3

MidstateMatchesFullPrefix ==
    /\ midstateValid
    /\ midstateEpoch = headerVer
    /\ midstateCount = Len(sealedBlocks)

BreakpointsStrictlyMonotonic ==
    \A i \in 1..(Len(breakpoints) - 1) : breakpoints[i] < breakpoints[i + 1]

BreakpointsWithinBounds ==
    \A i \in 1..Len(breakpoints) : breakpoints[i] <= Len(sealedBlocks)

BreakpointsCapped ==
    Len(breakpoints) <= MaxBreakpoints

HeaderFrozenInEpoch ==
    headerVer = epoch

====
