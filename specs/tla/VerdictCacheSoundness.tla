----------------------- MODULE VerdictCacheSoundness -----------------------
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS
    TreeHashes,
    Cmds,
    MaxEntries

VARIABLES
    curTree,
    cache,
    lastServed

vars == <<curTree, cache, lastServed>>

Outcomes == {"Pass", "Fail", "Flaky", "Timeout"}
AllTrees == TreeHashes \cup {"zero"}

EntrySet == [tree: TreeHashes, cmd: Cmds, req: BOOLEAN, outcome: Outcomes]

Key(t, c, r) == <<t, c, r>>
ValidTree(t) == t # "zero"

HasKey(seq, k) ==
    \E i \in 1..Len(seq): Key(seq[i].tree, seq[i].cmd, seq[i].req) = k

AppendBounded(seq, entry) ==
    IF Len(seq) < MaxEntries
        THEN Append(seq, entry)
        ELSE Append(Tail(seq), entry)

Init ==
    /\ curTree \in AllTrees
    /\ cache = <<>>
    /\ lastServed = <<>>

MutateWorkspace(t) ==
    /\ t \in AllTrees
    /\ curTree' = t
    /\ cache' = cache
    /\ lastServed' = <<>>

RunFresh(c, r, out) ==
    /\ c \in Cmds
    /\ r \in BOOLEAN
    /\ out \in Outcomes
    /\ curTree' = curTree
    /\ lastServed' = <<>>
    /\ IF ValidTree(curTree) /\ out = "Pass" /\ ~HasKey(cache, Key(curTree, c, r))
           THEN cache' = AppendBounded(cache, [tree |-> curTree, cmd |-> c, req |-> r, outcome |-> "Pass"])
           ELSE cache' = cache

ServeCached(c, r) ==
    /\ c \in Cmds
    /\ r \in BOOLEAN
    /\ ValidTree(curTree)
    /\ \E i \in 1..Len(cache):
        /\ Key(cache[i].tree, cache[i].cmd, cache[i].req) = Key(curTree, c, r)
        /\ lastServed' = <<cache[i]>>
    /\ UNCHANGED <<curTree, cache>>

Next ==
    \/ \E t \in AllTrees: MutateWorkspace(t)
    \/ \E c \in Cmds, r \in BOOLEAN, out \in Outcomes: RunFresh(c, r, out)
    \/ \E c \in Cmds, r \in BOOLEAN: ServeCached(c, r)

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ curTree \in AllTrees
    /\ Len(cache) <= MaxEntries
    /\ \A i \in 1..Len(cache): cache[i] \in EntrySet
    /\ Len(lastServed) <= 1
    /\ \A i \in 1..Len(lastServed): lastServed[i] \in EntrySet

NeverCacheZeroDigest ==
    \A i \in 1..Len(cache): cache[i].tree # "zero"

OnlyDeterministicPassCached ==
    \A i \in 1..Len(cache): cache[i].outcome = "Pass"

NoStaleVerdictServed ==
    Len(lastServed) = 0 \/ (
        /\ lastServed[1].tree = curTree
        /\ lastServed[1].tree # "zero"
        /\ lastServed[1].outcome = "Pass"
    )

VariantTagSeparation ==
    \A i, j \in 1..Len(cache):
        (i # j) => (Key(cache[i].tree, cache[i].cmd, cache[i].req) # Key(cache[j].tree, cache[j].cmd, cache[j].req))

CacheBounded ==
    Len(cache) <= MaxEntries

=============================================================================
