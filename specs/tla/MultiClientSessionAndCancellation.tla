----------------- MODULE MultiClientSessionAndCancellation -----------------
EXTENDS Naturals, Sequences

CONSTANTS
    MaxEpoch,
    MaxTurns

VARIABLES
    hudEpoch,
    memEpoch,
    styleEpoch,
    inFlight,
    cancelled,
    pendingCalls,
    answeredCalls

vars == <<hudEpoch, memEpoch, styleEpoch, inFlight, cancelled, pendingCalls, answeredCalls>>

Init ==
    /\ hudEpoch = 1
    /\ memEpoch = 1
    /\ styleEpoch = 1
    /\ inFlight = FALSE
    /\ cancelled = FALSE
    /\ pendingCalls = 0
    /\ answeredCalls = 0

StartPrompt ==
    /\ ~inFlight
    /\ pendingCalls < MaxTurns
    /\ inFlight' = TRUE
    /\ cancelled' = FALSE
    /\ pendingCalls' = pendingCalls + 1
    /\ UNCHANGED <<hudEpoch, memEpoch, styleEpoch, answeredCalls>>

\* Concurrent ACP session/cancel preempts an in-flight prompt.
CancelInFlight ==
    /\ inFlight
    /\ ~cancelled
    /\ cancelled' = TRUE
    /\ UNCHANGED <<hudEpoch, memEpoch, styleEpoch, inFlight, pendingCalls, answeredCalls>>

FinishPrompt ==
    /\ inFlight
    /\ inFlight' = FALSE
    /\ cancelled' = FALSE
    /\ answeredCalls' = pendingCalls
    /\ UNCHANGED <<hudEpoch, memEpoch, styleEpoch, pendingCalls>>

\* /compact is strictly guarded by ~inFlight and advances all 3 epoch holders in lockstep.
Compact ==
    /\ ~inFlight
    /\ hudEpoch < MaxEpoch
    /\ hudEpoch' = hudEpoch + 1
    /\ memEpoch' = memEpoch + 1
    /\ styleEpoch' = styleEpoch + 1
    /\ UNCHANGED <<inFlight, cancelled, pendingCalls, answeredCalls>>

\* /resume realigns hudEpoch, memEpoch, and styleEpoch to the resumed session's epoch.
ResumeSession(e) ==
    /\ ~inFlight
    /\ e \in 1..MaxEpoch
    /\ hudEpoch' = e
    /\ memEpoch' = e
    /\ styleEpoch' = e
    /\ UNCHANGED <<inFlight, cancelled, pendingCalls, answeredCalls>>

Next ==
    \/ StartPrompt
    \/ CancelInFlight
    \/ FinishPrompt
    \/ Compact
    \/ \E e \in 1..MaxEpoch: ResumeSession(e)

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ hudEpoch \in 1..MaxEpoch
    /\ memEpoch \in 1..MaxEpoch
    /\ styleEpoch \in 1..MaxEpoch
    /\ inFlight \in BOOLEAN
    /\ cancelled \in BOOLEAN
    /\ pendingCalls \in 0..MaxTurns
    /\ answeredCalls \in 0..MaxTurns

ResumeEpochRealignment ==
    (hudEpoch = memEpoch) /\ (memEpoch = styleEpoch)

NoCompactWhileInFlight ==
    inFlight => (hudEpoch = memEpoch /\ memEpoch = styleEpoch)

CancelPreemptsInFlightPrompt ==
    cancelled => inFlight

TranscriptToolCallAnswerBijection ==
    (~inFlight) => (answeredCalls = pendingCalls)

=============================================================================
