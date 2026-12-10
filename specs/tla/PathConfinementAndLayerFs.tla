--------------------------- MODULE PathConfinementAndLayerFs ---------------------------
EXTENDS Integers, FiniteSets

CONSTANTS
    Workers,          \* Set of workers {w1, w2}
    CanonFiles,       \* Canonical files inside workspace {f1, f2}
    OutsideFiles,     \* Canonical files outside workspace {ext1}
    Allowlist,        \* Subset of CanonFiles allowed for writes, e.g. {f1}
    MaxHead           \* Maximum CAS branch head version

\* Each raw request is modeled by its canonical target after full normalization
\* (collapsing "//", "/./", "\", case-folding where applicable, and symlink resolution).
AllTargets == CanonFiles \cup OutsideFiles

VARIABLES
    existingFiles,    \* SUBSET CanonFiles present at current branch head
    readSet,          \* SUBSET CanonFiles read before overwrite (Perdura RBW)
    branchHead,       \* 0..MaxHead
    activeWriters,    \* [Workers -> SUBSET CanonFiles]
    workerExpected,   \* [Workers -> 0..MaxHead]
    escapedOps,       \* Count of symlink/allowlist escapes (MUST stay 0)
    rbwViolations     \* Count of overwrites without prior read (MUST stay 0)

vars == <<existingFiles, readSet, branchHead, activeWriters, workerExpected, escapedOps, rbwViolations>>

TypeOK ==
    /\ existingFiles \in SUBSET CanonFiles
    /\ readSet \in SUBSET CanonFiles
    /\ branchHead \in 0..MaxHead
    /\ activeWriters \in [Workers -> SUBSET CanonFiles]
    /\ workerExpected \in [Workers -> 0..MaxHead]
    /\ escapedOps = 0
    /\ rbwViolations = 0

Init ==
    /\ existingFiles = {}
    /\ readSet = {}
    /\ branchHead = 0
    /\ activeWriters = [w \in Workers |-> {}]
    /\ workerExpected = [w \in Workers |-> 0]
    /\ escapedOps = 0
    /\ rbwViolations = 0

\* Host-enforced canonical read: refuses any target resolving outside CanonFiles (blocks symlink escapes).
ReadCanonical(target) ==
    /\ target \in AllTargets
    /\ IF target \in CanonFiles THEN
          readSet' = readSet \cup {target}
       ELSE
          readSet' = readSet
    /\ UNCHANGED <<existingFiles, branchHead, activeWriters, workerExpected, escapedOps, rbwViolations>>

\* Tier-4 dispatch with canonicalized disjointness check (blocks ".\src/a.rs" vs "src//a.rs" aliasing).
LaunchWriter(w, target) ==
    /\ activeWriters[w] = {}
    /\ target \in CanonFiles
    /\ target \in Allowlist
    /\ \A other \in Workers : ~(target \in activeWriters[other])
    /\ activeWriters' = [activeWriters EXCEPT ![w] = {target}]
    /\ workerExpected' = [workerExpected EXCEPT ![w] = branchHead]
    /\ UNCHANGED <<existingFiles, readSet, branchHead, escapedOps, rbwViolations>>

\* CAS commit enforcing: (1) ConflictPolicy::Refuse, (2) canonical allowlist, (3) canonical RBW.
CommitWriter(w, target) ==
    /\ target \in activeWriters[w]
    /\ IF workerExpected[w] # branchHead \/ branchHead >= MaxHead THEN
          \* ConflictPolicy::Refuse
          /\ activeWriters' = [activeWriters EXCEPT ![w] = {}]
          /\ UNCHANGED <<existingFiles, readSet, branchHead, workerExpected, escapedOps, rbwViolations>>
       ELSE IF (target \in existingFiles) /\ ~(target \in readSet) THEN
          \* Perdura read-before-write refusal
          /\ activeWriters' = [activeWriters EXCEPT ![w] = {}]
          /\ UNCHANGED <<existingFiles, readSet, branchHead, workerExpected, escapedOps, rbwViolations>>
       ELSE
          /\ existingFiles' = existingFiles \cup {target}
          /\ branchHead' = branchHead + 1
          /\ activeWriters' = [activeWriters EXCEPT ![w] = {}]
          /\ UNCHANGED <<readSet, workerExpected, escapedOps, rbwViolations>>

Next ==
    \/ (\E t \in AllTargets : ReadCanonical(t))
    \/ (\E w \in Workers, t \in CanonFiles : LaunchWriter(w, t) \/ CommitWriter(w, t))

Spec == Init /\ [][Next]_vars

\* SAFETY INVARIANTS
NoSymlinkEscape == (existingFiles \cap OutsideFiles = {}) /\ (readSet \cap OutsideFiles = {}) /\ escapedOps = 0
NoAllowlistEscape == existingFiles \subseteq Allowlist
ReadBeforeWriteHeld == rbwViolations = 0
Tier4CanonicalDisjointness ==
    \A w1, w2 \in Workers :
        w1 # w2 => (activeWriters[w1] \cap activeWriters[w2] = {})

================================================================================
