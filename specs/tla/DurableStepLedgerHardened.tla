--------------------------- MODULE DurableStepLedgerHardened ---------------------------
EXTENDS Integers, FiniteSets

CONSTANTS
    Calls,          \* Finite set of tool call IDs
    MaxReplays,     \* Finite bound on crash/recovery cycles
    MaxWalCommits   \* Finite bound on WAL commits

VARIABLES
    effectState,    \* [Calls -> {"Pending", "Running", "Succeeded", "Failed", "Uncertain"}]
    storedPolicy,   \* [Calls -> {"Safe", "Unsafe"}]
    currentPolicy,  \* [Calls -> {"Safe", "Unsafe"}]
    execCount,      \* [Calls -> 0..(MaxReplays + 2)]
    dupBlocked,     \* Count of duplicate begin_tool_effect calls safely blocked while Running/Uncertain
    casHead,        \* 0..MaxWalCommits
    walCommits,     \* 0..MaxWalCommits
    crashes         \* 0..MaxReplays

vars == <<effectState, storedPolicy, currentPolicy, execCount, dupBlocked, casHead, walCommits, crashes>>

TypeOK ==
    /\ effectState \in [Calls -> {"Pending", "Running", "Succeeded", "Failed", "Uncertain"}]
    /\ storedPolicy \in [Calls -> {"Safe", "Unsafe"}]
    /\ currentPolicy \in [Calls -> {"Safe", "Unsafe"}]
    /\ execCount \in [Calls -> 0..(MaxReplays + 2)]
    /\ dupBlocked \in 0..(MaxWalCommits + 4)
    /\ casHead \in 0..MaxWalCommits
    /\ walCommits \in 0..MaxWalCommits
    /\ crashes \in 0..MaxReplays

Init ==
    /\ effectState = [c \in Calls |-> "Pending"]
    /\ storedPolicy \in [Calls -> {"Safe", "Unsafe"}]
    /\ currentPolicy = storedPolicy
    /\ execCount = [c \in Calls |-> 0]
    /\ dupBlocked = 0
    /\ casHead = 0
    /\ walCommits = 0
    /\ crashes = 0

\* Fresh pre-execution WAL intent commit: ONLY transitions Pending -> Running and authorizes 1 execution.
BeginFresh(c) ==
    /\ effectState[c] = "Pending"
    /\ walCommits < MaxWalCommits
    /\ effectState' = [effectState EXCEPT ![c] = "Running"]
    /\ execCount' = [execCount EXCEPT ![c] = @ + 1]
    /\ walCommits' = walCommits + 1
    /\ UNCHANGED <<storedPolicy, currentPolicy, dupBlocked, casHead, crashes>>

\* Hardened duplicate begin_tool_effect guard: if already Running or Uncertain, refuse re-execution!
\* (Fixes CE-02 in crates/evitern-core/src/ledger.rs:638-647 where Running returned Ok(existing).)
DuplicateBeginRefused(c) ==
    /\ effectState[c] \in {"Running", "Uncertain", "Succeeded", "Failed"}
    /\ dupBlocked < MaxWalCommits + 4
    /\ dupBlocked' = dupBlocked + 1
    /\ UNCHANGED <<effectState, storedPolicy, currentPolicy, execCount, casHead, walCommits, crashes>>

\* Atomic single-commit settlement of tool effect + optional CAS branch head advance.
SettleSuccess(c) ==
    /\ effectState[c] = "Running"
    /\ walCommits < MaxWalCommits
    /\ effectState' = [effectState EXCEPT ![c] = "Succeeded"]
    /\ casHead' = IF casHead < MaxWalCommits THEN casHead + 1 ELSE casHead
    /\ walCommits' = walCommits + 1
    /\ UNCHANGED <<storedPolicy, currentPolicy, execCount, dupBlocked, crashes>>

SettleFail(c) ==
    /\ effectState[c] = "Running"
    /\ walCommits < MaxWalCommits
    /\ effectState' = [effectState EXCEPT ![c] = "Failed"]
    /\ walCommits' = walCommits + 1
    /\ UNCHANGED <<storedPolicy, currentPolicy, execCount, dupBlocked, casHead, crashes>>

\* Policy downgrade (Safe -> Unsafe across binary upgrade).
DowngradePolicy(c) ==
    /\ currentPolicy[c] = "Safe"
    /\ currentPolicy' = [currentPolicy EXCEPT ![c] = "Unsafe"]
    /\ UNCHANGED <<effectState, storedPolicy, execCount, dupBlocked, casHead, walCommits, crashes>>

\* Crash + recovery sweep (pi-durable v4 rule):
\* Re-execute ONLY when BOTH storedPolicy[c] = "Safe" AND currentPolicy[c] = "Safe".
CrashAndRecover ==
    /\ crashes < MaxReplays
    /\ \E c \in Calls : effectState[c] = "Running"
    /\ crashes' = crashes + 1
    /\ effectState' = [c \in Calls |->
          IF effectState[c] = "Running" THEN
              IF storedPolicy[c] = "Safe" /\ currentPolicy[c] = "Safe"
              THEN "Running"
              ELSE "Uncertain"
          ELSE effectState[c]]
    /\ execCount' = [c \in Calls |->
          IF effectState[c] = "Running" /\ storedPolicy[c] = "Safe" /\ currentPolicy[c] = "Safe"
          THEN execCount[c] + 1
          ELSE execCount[c]]
    /\ UNCHANGED <<storedPolicy, currentPolicy, dupBlocked, casHead, walCommits>>

Next ==
    \/ (\E c \in Calls :
          BeginFresh(c)
          \/ DuplicateBeginRefused(c)
          \/ SettleSuccess(c)
          \/ SettleFail(c)
          \/ DowngradePolicy(c))
    \/ CrashAndRecover

Spec == Init /\ [][Next]_vars

\* SAFETY INVARIANTS
NoDuplicateUnsafeEffect ==
    \A c \in Calls :
        storedPolicy[c] = "Unsafe" => execCount[c] <= 1

UncertainOnlyForUnsafe ==
    \A c \in Calls :
        effectState[c] = "Uncertain" => (storedPolicy[c] = "Unsafe" \/ currentPolicy[c] = "Unsafe")

PendingHasZeroExecutions ==
    \A c \in Calls :
        effectState[c] = "Pending" => execCount[c] = 0

CasHeadBoundedByWal == casHead <= walCommits

================================================================================
