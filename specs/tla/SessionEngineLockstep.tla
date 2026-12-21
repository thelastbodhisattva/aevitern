---- MODULE SessionEngineLockstep ----
EXTENDS Naturals

CONSTANTS MaxEpoch, Calls

(* Models EpochCoordinator lockstep across StickyKeyPool, McpRegistry,
   OutputStyle, and MemoryEpochState, plus single-execution Unsafe tool effects. *)

VARIABLES stickyEp, mcpEp, styleEp, memEp, effectState, execCount

vars == <<stickyEp, mcpEp, styleEp, memEp, effectState, execCount>>

EffectStates == {"idle", "running", "succeeded", "uncertain"}

TypeOK ==
    /\ stickyEp \in 1..MaxEpoch
    /\ mcpEp \in 1..MaxEpoch
    /\ styleEp \in 1..MaxEpoch
    /\ memEp \in 1..MaxEpoch
    /\ effectState \in [Calls -> EffectStates]
    /\ execCount \in [Calls -> 0..1]

Init ==
    /\ stickyEp = 1
    /\ mcpEp = 1
    /\ styleEp = 1
    /\ memEp = 1
    /\ effectState = [c \in Calls |-> "idle"]
    /\ execCount = [c \in Calls |-> 0]

AdvanceEpochLockstep ==
    /\ stickyEp < MaxEpoch
    /\ stickyEp' = stickyEp + 1
    /\ mcpEp' = mcpEp + 1
    /\ styleEp' = styleEp + 1
    /\ memEp' = memEp + 1
    /\ UNCHANGED <<effectState, execCount>>

BeginUnsafeEffect(c) ==
    /\ effectState[c] = "idle"
    /\ effectState' = [effectState EXCEPT ![c] = "running"]
    /\ execCount' = [execCount EXCEPT ![c] = @ + 1]
    /\ UNCHANGED <<stickyEp, mcpEp, styleEp, memEp>>

SettleEffect(c, nextSt) ==
    /\ effectState[c] = "running"
    /\ nextSt \in {"succeeded", "uncertain"}
    /\ effectState' = [effectState EXCEPT ![c] = nextSt]
    /\ UNCHANGED <<stickyEp, mcpEp, styleEp, memEp, execCount>>

Next ==
    \/ AdvanceEpochLockstep
    \/ \E c \in Calls : BeginUnsafeEffect(c)
    \/ \E c \in Calls, st \in {"succeeded", "uncertain"} : SettleEffect(c, st)

(* INV-04: All four epoch-bound subsystems advance in strict lockstep. *)
EpochLockstepInv ==
    /\ stickyEp = mcpEp
    /\ mcpEp = styleEp
    /\ styleEp = memEp

(* INV-02: No unsafe effect executes more than once (duplicate Running/Uncertain blocked). *)
SingleExecUnsafeInv ==
    \A c \in Calls : execCount[c] <= 1

Spec == Init /\ [][Next]_vars

====
