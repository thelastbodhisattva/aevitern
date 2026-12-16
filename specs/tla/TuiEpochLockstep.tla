---- MODULE TuiEpochLockstep ----
EXTENDS Naturals

CONSTANTS MaxEpoch, MaxLines, ViewportHeight, MaxVer

VARIABLES
    hudEpoch,
    styleEpoch,
    memEpoch,
    mcpEpoch,
    poolEpoch,
    logLines,
    scrollOffset,
    dirty,
    renderedVersion,
    stateVersion

vars == <<hudEpoch, styleEpoch, memEpoch, mcpEpoch, poolEpoch, logLines, scrollOffset, dirty, renderedVersion, stateVersion>>

MaxScroll(n) == IF n > ViewportHeight THEN n - ViewportHeight ELSE 0

Init ==
    /\ hudEpoch = 1
    /\ styleEpoch = 1
    /\ memEpoch = 1
    /\ mcpEpoch = 1
    /\ poolEpoch = 1
    /\ logLines = 1
    /\ scrollOffset = 0
    /\ dirty = TRUE
    /\ renderedVersion = 0
    /\ stateVersion = 1

AppendLog ==
    /\ logLines < MaxLines
    /\ stateVersion < MaxVer
    /\ logLines' = logLines + 1
    /\ stateVersion' = stateVersion + 1
    /\ dirty' = TRUE
    /\ UNCHANGED <<hudEpoch, styleEpoch, memEpoch, mcpEpoch, poolEpoch, scrollOffset, renderedVersion>>

ScrollUp ==
    /\ scrollOffset > 0
    /\ stateVersion < MaxVer
    /\ scrollOffset' = scrollOffset - 1
    /\ stateVersion' = stateVersion + 1
    /\ dirty' = TRUE
    /\ UNCHANGED <<hudEpoch, styleEpoch, memEpoch, mcpEpoch, poolEpoch, logLines, renderedVersion>>

ScrollDown ==
    /\ scrollOffset < MaxScroll(logLines)
    /\ stateVersion < MaxVer
    /\ scrollOffset' = scrollOffset + 1
    /\ stateVersion' = stateVersion + 1
    /\ dirty' = TRUE
    /\ UNCHANGED <<hudEpoch, styleEpoch, memEpoch, mcpEpoch, poolEpoch, logLines, renderedVersion>>

CompactLockstep ==
    /\ hudEpoch < MaxEpoch
    /\ stateVersion < MaxVer
    /\ hudEpoch' = hudEpoch + 1
    /\ styleEpoch' = styleEpoch + 1
    /\ memEpoch' = memEpoch + 1
    /\ mcpEpoch' = mcpEpoch + 1
    /\ poolEpoch' = poolEpoch + 1
    /\ stateVersion' = stateVersion + 1
    /\ dirty' = TRUE
    /\ UNCHANGED <<logLines, scrollOffset, renderedVersion>>

RenderFrame ==
    /\ dirty
    /\ renderedVersion' = stateVersion
    /\ dirty' = FALSE
    /\ UNCHANGED <<hudEpoch, styleEpoch, memEpoch, mcpEpoch, poolEpoch, logLines, scrollOffset, stateVersion>>

Next ==
    \/ AppendLog
    \/ ScrollUp
    \/ ScrollDown
    \/ CompactLockstep
    \/ RenderFrame

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ hudEpoch \in 1..MaxEpoch
    /\ styleEpoch \in 1..MaxEpoch
    /\ memEpoch \in 1..MaxEpoch
    /\ mcpEpoch \in 1..MaxEpoch
    /\ poolEpoch \in 1..MaxEpoch
    /\ logLines \in 0..MaxLines
    /\ scrollOffset \in 0..MaxLines
    /\ dirty \in BOOLEAN
    /\ renderedVersion \in 0..MaxVer
    /\ stateVersion \in 0..MaxVer

AllEpochsInLockstep ==
    /\ hudEpoch = styleEpoch
    /\ styleEpoch = memEpoch
    /\ memEpoch = mcpEpoch
    /\ mcpEpoch = poolEpoch

ScrollWithinBounds ==
    scrollOffset <= MaxScroll(logLines)

DirtyFlagNeverDropsMutation ==
    ~dirty => renderedVersion = stateVersion

====
