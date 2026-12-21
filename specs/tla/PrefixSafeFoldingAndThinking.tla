---- MODULE PrefixSafeFoldingAndThinking ----
EXTENDS Naturals, Sequences

CONSTANTS MaxTurns, MaxEpoch

(* Models immutable frozen prefix 0..N within an epoch across Tier-1 folding
   (epoch bump), Tier-2 branch_and_fold (isolated subagent with 0 parent prefix
   mutation), and multi-turn reasoning signature preservation. *)

VARIABLES epoch, frozenPrefixHash, activePrefixHash, assistantTurns, reasoningPreserved

vars == <<epoch, frozenPrefixHash, activePrefixHash, assistantTurns, reasoningPreserved>>

TypeOK ==
    /\ epoch \in 1..MaxEpoch
    /\ frozenPrefixHash \in 1..MaxEpoch
    /\ activePrefixHash \in 1..MaxEpoch
    /\ assistantTurns \in 0..MaxTurns
    /\ reasoningPreserved \in 0..MaxTurns

Init ==
    /\ epoch = 1
    /\ frozenPrefixHash = 1
    /\ activePrefixHash = 1
    /\ assistantTurns = 0
    /\ reasoningPreserved = 0

(* Normal turn: appends assistant turn preserving its reasoning block/signature;
   prefix hash stays strictly equal to frozenPrefixHash. *)
AppendAssistantTurn ==
    /\ assistantTurns < MaxTurns
    /\ assistantTurns' = assistantTurns + 1
    /\ reasoningPreserved' = reasoningPreserved + 1
    /\ UNCHANGED <<epoch, frozenPrefixHash, activePrefixHash>>

(* Tier-2 branch_and_fold: subagent runs in isolated context and returns digest;
   parent prefix hash and epoch are untouched. *)
BranchAndFold ==
    /\ UNCHANGED vars

(* Tier-1 deterministic folding: advances epoch cleanly and freezes new prefix. *)
Tier1FoldEpoch ==
    /\ epoch < MaxEpoch
    /\ epoch' = epoch + 1
    /\ frozenPrefixHash' = epoch + 1
    /\ activePrefixHash' = epoch + 1
    /\ UNCHANGED <<assistantTurns, reasoningPreserved>>

Next ==
    \/ AppendAssistantTurn
    \/ BranchAndFold
    \/ Tier1FoldEpoch

(* Mid-epoch prefix invariance: activePrefixHash always equals frozenPrefixHash. *)
PrefixInvarianceInv == activePrefixHash = frozenPrefixHash

(* Every prior assistant turn retains its reasoning block/signature verbatim. *)
AllReasoningPreservedInv == reasoningPreserved = assistantTurns

Spec == Init /\ [][Next]_vars

====
