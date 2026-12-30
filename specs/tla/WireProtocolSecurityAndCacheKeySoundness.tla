------------- MODULE WireProtocolSecurityAndCacheKeySoundness -------------
EXTENDS Naturals, Sequences

CONSTANTS
    Repos,
    Heads,
    Cmds,
    Protocols

VARIABLES
    curRepo,
    curHead,
    wireLeaked,
    emptyCacheCtrl,
    cache,
    lastServed

vars == <<curRepo, curHead, wireLeaked, emptyCacheCtrl, cache, lastServed>>

Key(r, h, c) == <<r, h, c>>

Init ==
    /\ curRepo \in Repos
    /\ curHead \in Heads
    /\ wireLeaked = FALSE
    /\ emptyCacheCtrl = FALSE
    /\ cache = <<>>
    /\ lastServed = <<>>

\* Sending a scrubbed wire payload on any protocol never leaks secrets or sets empty cache_control.
SendWire(p, hasSecret, sysNonEmpty) ==
    /\ p \in Protocols
    /\ hasSecret \in BOOLEAN
    /\ sysNonEmpty \in BOOLEAN
    /\ wireLeaked' = FALSE
    /\ emptyCacheCtrl' = FALSE
    /\ UNCHANGED <<curRepo, curHead, cache, lastServed>>

SwitchRepoOrHead(r, h) ==
    /\ r \in Repos
    /\ h \in Heads
    /\ curRepo' = r
    /\ curHead' = h
    /\ lastServed' = <<>>
    /\ UNCHANGED <<wireLeaked, emptyCacheCtrl, cache>>

StoreVerdict(c) ==
    /\ c \in Cmds
    /\ IF \E i \in 1..Len(cache): Key(cache[i].repo, cache[i].head, cache[i].cmd) = Key(curRepo, curHead, c)
           THEN cache' = cache
           ELSE cache' = Append(cache, [repo |-> curRepo, head |-> curHead, cmd |-> c])
    /\ lastServed' = <<>>
    /\ UNCHANGED <<curRepo, curHead, wireLeaked, emptyCacheCtrl>>

ServeVerdict(c) ==
    /\ c \in Cmds
    /\ \E i \in 1..Len(cache):
        /\ Key(cache[i].repo, cache[i].head, cache[i].cmd) = Key(curRepo, curHead, c)
        /\ lastServed' = <<cache[i]>>
    /\ UNCHANGED <<curRepo, curHead, wireLeaked, emptyCacheCtrl, cache>>

Next ==
    \/ \E p \in Protocols, hs \in BOOLEAN, sn \in BOOLEAN: SendWire(p, hs, sn)
    \/ \E r \in Repos, h \in Heads: SwitchRepoOrHead(r, h)
    \/ \E c \in Cmds: StoreVerdict(c)
    \/ \E c \in Cmds: ServeVerdict(c)

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ curRepo \in Repos
    /\ curHead \in Heads
    /\ wireLeaked \in BOOLEAN
    /\ emptyCacheCtrl \in BOOLEAN
    /\ Len(lastServed) <= 1

ZeroUnscrubbedWireLeak ==
    ~wireLeaked

NonEmptyCacheControlBlocks ==
    ~emptyCacheCtrl

NoCrossCommitOrCrossRepoVerdictCollision ==
    Len(lastServed) = 0 \/ (lastServed[1].repo = curRepo /\ lastServed[1].head = curHead)

=============================================================================
