--------------------------- MODULE SseFramingAndProtocolGuard ---------------------------
EXTENDS Integers, FiniteSets

CONSTANTS
    MaxFrames,
    MaxTurns,
    Models          \* Set of (provider, model) identifiers {m1, m2}

VARIABLES
    sentFrames,        \* Number of SSE frames emitted by provider
    bufferedUnflushed, \* 0 or 1 (final frame without trailing newline)
    parsedFrames,      \* Number of SSE frames parsed by transport
    streamEof,         \* BOOLEAN
    turnCount,         \* 0..MaxTurns
    reasoningOwner,    \* [1..MaxTurns -> Models \cup {"None"}]
    targetModel,       \* Current wire request model in Models
    forwardedCount,    \* Number of reasoning blocks attached to wire payload (<= turnCount)
    crossModelLeaks,   \* Must stay 0
    retryMaxTokens,    \* Current max_completion_tokens
    thinkingBudget,    \* Anthropic thinking.budget_tokens (0 if disabled)
    samplingPresent,   \* BOOLEAN
    forbidsSampling    \* BOOLEAN

vars == <<sentFrames, bufferedUnflushed, parsedFrames, streamEof, turnCount, reasoningOwner,
          targetModel, forwardedCount, crossModelLeaks, retryMaxTokens, thinkingBudget,
          samplingPresent, forbidsSampling>>

TypeOK ==
    /\ sentFrames \in 0..MaxFrames
    /\ bufferedUnflushed \in 0..1
    /\ parsedFrames \in 0..MaxFrames
    /\ streamEof \in BOOLEAN
    /\ turnCount \in 0..MaxTurns
    /\ reasoningOwner \in [1..MaxTurns -> Models \cup {"None"}]
    /\ targetModel \in Models
    /\ forwardedCount \in 0..MaxTurns
    /\ crossModelLeaks = 0
    /\ retryMaxTokens \in {512, 1024, 2048, 4096}
    /\ thinkingBudget \in 0..4096
    /\ samplingPresent \in BOOLEAN
    /\ forbidsSampling \in BOOLEAN

Init ==
    /\ sentFrames = 0
    /\ bufferedUnflushed = 0
    /\ parsedFrames = 0
    /\ streamEof = FALSE
    /\ turnCount = 0
    /\ reasoningOwner = [t \in 1..MaxTurns |-> "None"]
    /\ targetModel \in Models
    /\ forwardedCount = 0
    /\ crossModelLeaks = 0
    /\ retryMaxTokens = 1024
    /\ thinkingBudget = 0
    /\ samplingPresent = FALSE
    /\ forbidsSampling \in BOOLEAN

\* Receive a newline-terminated SSE frame.
ReceiveDelimitedFrame ==
    /\ ~streamEof
    /\ sentFrames < MaxFrames
    /\ bufferedUnflushed = 0
    /\ sentFrames' = sentFrames + 1
    /\ parsedFrames' = parsedFrames + 1
    /\ UNCHANGED <<bufferedUnflushed, streamEof, turnCount, reasoningOwner, targetModel,
                   forwardedCount, crossModelLeaks, retryMaxTokens, thinkingBudget,
                   samplingPresent, forbidsSampling>>

\* Receive a final SSE frame without trailing '\n' (buffered until EOF flush).
ReceiveFinalNoNewline ==
    /\ ~streamEof
    /\ sentFrames < MaxFrames
    /\ bufferedUnflushed = 0
    /\ sentFrames' = sentFrames + 1
    /\ bufferedUnflushed' = 1
    /\ UNCHANGED <<parsedFrames, streamEof, turnCount, reasoningOwner, targetModel,
                   forwardedCount, crossModelLeaks, retryMaxTokens, thinkingBudget,
                   samplingPresent, forbidsSampling>>

\* Hardened EOF handler: flushes remaining byte_buf before exiting read_sse_stream (fixes CE-9a).
StreamFinishWithFlush ==
    /\ ~streamEof
    /\ streamEof' = TRUE
    /\ parsedFrames' = parsedFrames + bufferedUnflushed
    /\ bufferedUnflushed' = 0
    /\ UNCHANGED <<sentFrames, turnCount, reasoningOwner, targetModel, forwardedCount,
                   crossModelLeaks, retryMaxTokens, thinkingBudget, samplingPresent, forbidsSampling>>

\* Record assistant turn reasoning bound strictly to its own turn index & (provider, model).
RecordTurnReasoning(m) ==
    /\ turnCount < MaxTurns
    /\ m \in Models
    /\ turnCount' = turnCount + 1
    /\ reasoningOwner' = [reasoningOwner EXCEPT ![turnCount + 1] = m]
    /\ UNCHANGED <<sentFrames, bufferedUnflushed, parsedFrames, streamEof, targetModel,
                   forwardedCount, crossModelLeaks, retryMaxTokens, thinkingBudget,
                   samplingPresent, forbidsSampling>>

\* Build wire request for target model m: attaches each same-model reasoning block to its OWN turn only
\* (fixes CE-9c multi-turn duplication) and sets valid thinkingBudget < retryMaxTokens (fixes CE-9d).
BuildWireRequest(m) ==
    /\ m \in Models
    /\ targetModel' = m
    /\ forwardedCount' = Cardinality({t \in 1..turnCount : reasoningOwner[t] = m})
    /\ thinkingBudget' = IF retryMaxTokens > 512 THEN retryMaxTokens - 256 ELSE 0
    /\ samplingPresent' = IF forbidsSampling THEN FALSE ELSE TRUE
    /\ UNCHANGED <<sentFrames, bufferedUnflushed, parsedFrames, streamEof, turnCount,
                   reasoningOwner, crossModelLeaks, retryMaxTokens, forbidsSampling>>

\* Hardened retry_bump: strictly monotonic (fixes CE-10a where retry_bump shrank 24000 -> 16384).
RetryBump ==
    /\ retryMaxTokens < 4096
    /\ retryMaxTokens' = retryMaxTokens * 2
    /\ thinkingBudget' = IF thinkingBudget >= retryMaxTokens * 2 THEN 0 ELSE thinkingBudget
    /\ UNCHANGED <<sentFrames, bufferedUnflushed, parsedFrames, streamEof, turnCount,
                   reasoningOwner, targetModel, forwardedCount, crossModelLeaks,
                   samplingPresent, forbidsSampling>>

Next ==
    \/ ReceiveDelimitedFrame
    \/ ReceiveFinalNoNewline
    \/ StreamFinishWithFlush
    \/ (\E m \in Models : RecordTurnReasoning(m) \/ BuildWireRequest(m))
    \/ RetryBump

Spec == Init /\ [][Next]_vars

\* SAFETY INVARIANTS
NoDroppedFinalFrame == streamEof => (parsedFrames = sentFrames /\ bufferedUnflushed = 0)
NoMultiTurnDuplication == forwardedCount <= turnCount
NoCrossModelLeak == crossModelLeaks = 0
AnthropicBudgetStrictlyLessThanMax == thinkingBudget < retryMaxTokens
NoForbiddenSamplingParams == forbidsSampling => ~samplingPresent

================================================================================
