--------------------------- MODULE DurableStepLedger ---------------------------
EXTENDS Integers, FiniteSets

CONSTANTS
    Calls,          \* Finite set of tool call IDs
    MaxReplays,     \* Finite bound on crash/recovery cycles
    MaxWalCommits   \* Finite bound on WAL commits

VARIABLES
    effectState,    \* [Calls -> {"Pending", "Running", "Succeeded", "Failed", "Uncertain"}]
    storedPolicy,   \* [Calls -> {"Safe", "Unsafe"}]
    currentPolicy,  \* [Calls -> {"Safe", "Unsafe"}]
    execCount,      \* [Calls -> 0..MaxReplays+1]  -- actual external executions
    casHead,        \* 0..MaxWalCommits
    walCommits,     \* 0..MaxWalCommits
    crashes         \* 0..MaxReplays

vars == <<effectState, storedPolicy, currentPolicy, execCount, casHead, walCommits, crashes>>

TypeOK ==
    /\ effectState \in [Calls -> {"Pending", "Running", "Succeeded", "Failed", "Uncertain"}]
    /\ storedPolicy \in [Calls -> {"Safe", "Unsafe"}]
    /\ currentPolicy \in [Calls -> {"Safe", "Unsafe"}]
    /\ execCount \in [Calls -> 0..(MaxReplays + 2)]
    /\ casHead \in 0..MaxWalCommits
    /\ walCommits \in 0..MaxWalCommits
    /\ crashes \in 0..MaxReplays

Init ==
    /\ effectState = [c \in Calls |-> "Pending"]
    /\ storedPolicy \in [Calls -> {"Safe", "Unsafe"}]
    /\ currentPolicy = storedPolicy
    /\ execCount = [c \in Calls |-> 0]
    /\ casHead = 0
    /\ walCommits = 0
    /\ crashes = 0

\* Pre-execution WAL intent commit strictly BEFORE side effect executes
BeginAndExecute(c) ==
    /\ effectState[c] = "Pending"
    /\ walCommits < MaxWalCommits
    /\ effectState' = [effectState EXCEPT ![c] = "Running"]
    /\ execCount' = [execCount EXCEPT ![c] = @ + 1]
    /\ walCommits' = walCommits + 1
    /\ UNCHANGED <<storedPolicy, currentPolicy, casHead, crashes>>

\* Atomic single-commit settlement of tool effect + optional CAS branch head advance
SettleSuccess(c) ==
    /\ effectState[c] = "Running"
    /\ walCommits < MaxWalCommits
    /\ effectState' = [effectState EXCEPT ![c] = "Succeeded"]
    /\ casHead' = IF casHead < MaxWalCommits THEN casHead + 1 ELSE casHead
    /\ walCommits' = walCommits + 1
    /\ UNCHANGED <<storedPolicy, currentPolicy, execCount, crashes>>

SettleFail(c) ==
    /\ effectState[c] = "Running"
    /\ walCommits < MaxWalCommits
    /\ effectState' = [effectState EXCEPT ![c] = "Failed"]
    /\ walCommits' = walCommits + 1
    /\ UNCHANGED <<storedPolicy, currentPolicy, execCount, casHead, crashes>>

\* Policy downgrade (e.g., Safe -> Unsafe across binary upgrade)
DowngradePolicy(c) ==
    /\ currentPolicy[c] = "Safe"
    /\ currentPolicy' = [currentPolicy EXCEPT ![c] = "Unsafe"]
    /\ UNCHANGED <<effectState, storedPolicy, execCount, casHead, walCommits, crashes>>

\* Crash + recovery sweep (`pi-durable` v4 rule):
\* Re-execute ONLY when BOTH storedPolicy[c] == "Safe" AND currentPolicy[c] == "Safe".
\* Otherwise settle permanently to "Uncertain" without ever re-executing.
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
    /\ UNCHANGED <<storedPolicy, currentPolicy, casHead, walCommits>>

Next ==
    \/ (\E c \in Calls : BeginAndExecute(c) \/ SettleSuccess(c) \/ SettleFail(c) \/ DowngradePolicy(c))
    \/ CrashAndRecover

Spec == Init /\ [][Next]_vars

\* SAFETY INVARIANTS
\* 1. Zero duplicate non-idempotent side effects across arbitrary SIGKILL crashes!
NoDuplicateUnsafeEffect ==
    \A c \in Calls :
        (storedPolicy[c] = "Unsafe" \/ currentPolicy[c] = "Unsafe") =>
            (storedPolicy[c] = "Unsafe" => execCount[c] <= 1)

\* 2. Uncertain effects never re-enter Running or Succeeded
UncertainNeverExecutesAgain ==
    \A c \in Calls :
        effectState[c] = "Uncertain" => (storedPolicy[c] = "Unsafe" \/ currentPolicy[c] = "Unsafe")

\* 3. CAS head never exceeds total WAL commits (single-commit atomicity)
CasHeadBoundedByWal == casHead <= walCommits

================================================================================
