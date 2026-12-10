--------------------------- MODULE WindowFreezeAndEpochSync ---------------------------
EXTENDS Integers, FiniteSets

CONSTANTS
    MaxEpoch,
    MaxClock,
    Cooldown

VARIABLES
    clock,
    hudEpoch,
    mcpEpoch,
    styleEpoch,
    stickyEpoch,
    memEpoch,
    memState,          \* "Frozen" | "Dreaming" | "StagedSwap"
    lastDreamStart,    \* -1 if never dreamed, else unix timestamp of latest dream start
    cooldownUntil,     \* Next unix timestamp allowed to start /dream
    frozenPrefixVer,   \* Only advances on coordinated epoch boundary
    liveMutations,     \* Mid-window MCP/skill/style/memory mutations buffered as trailing notices
    midWindowBreaks    \* Must remain 0

vars == <<clock, hudEpoch, mcpEpoch, styleEpoch, stickyEpoch, memEpoch, memState,
          lastDreamStart, cooldownUntil, frozenPrefixVer, liveMutations, midWindowBreaks>>

TypeOK ==
    /\ clock \in 0..MaxClock
    /\ hudEpoch \in 1..MaxEpoch
    /\ mcpEpoch \in 1..MaxEpoch
    /\ styleEpoch \in 1..MaxEpoch
    /\ stickyEpoch \in 1..MaxEpoch
    /\ memEpoch \in 1..MaxEpoch
    /\ memState \in {"Frozen", "Dreaming", "StagedSwap"}
    /\ lastDreamStart \in (-1)..MaxClock
    /\ cooldownUntil \in 0..(MaxClock + Cooldown)
    /\ frozenPrefixVer \in 1..MaxEpoch
    /\ liveMutations \in 0..6
    /\ midWindowBreaks = 0

Init ==
    /\ clock = 0
    /\ hudEpoch = 1
    /\ mcpEpoch = 1
    /\ styleEpoch = 1
    /\ stickyEpoch = 1
    /\ memEpoch = 1
    /\ memState = "Frozen"
    /\ lastDreamStart = -1
    /\ cooldownUntil = 0
    /\ frozenPrefixVer = 1
    /\ liveMutations = 0
    /\ midWindowBreaks = 0

Tick ==
    /\ clock < MaxClock
    /\ clock' = clock + 1
    /\ UNCHANGED <<hudEpoch, mcpEpoch, styleEpoch, stickyEpoch, memEpoch, memState,
                   lastDreamStart, cooldownUntil, frozenPrefixVer, liveMutations, midWindowBreaks>>

\* Mid-window MCP/skill/role/style/memory mutation: buffers trailing notice, NEVER alters frozenPrefixVer.
MutateMidWindow ==
    /\ liveMutations < 6
    /\ liveMutations' = liveMutations + 1
    /\ UNCHANGED <<clock, hudEpoch, mcpEpoch, styleEpoch, stickyEpoch, memEpoch, memState,
                   lastDreamStart, cooldownUntil, frozenPrefixVer, midWindowBreaks>>

\* Cooldown-gated /dream start (fixes CE-14b where cooldown_until_unix was never checked!).
StartDream ==
    /\ memState = "Frozen"
    /\ clock >= cooldownUntil
    /\ memState' = "Dreaming"
    /\ lastDreamStart' = clock
    /\ cooldownUntil' = clock + Cooldown
    /\ UNCHANGED <<clock, hudEpoch, mcpEpoch, styleEpoch, stickyEpoch, memEpoch,
                   frozenPrefixVer, liveMutations, midWindowBreaks>>

StageDream ==
    /\ memState = "Dreaming"
    /\ memState' = "StagedSwap"
    /\ UNCHANGED <<clock, hudEpoch, mcpEpoch, styleEpoch, stickyEpoch, memEpoch,
                   lastDreamStart, cooldownUntil, frozenPrefixVer, liveMutations, midWindowBreaks>>

\* Coordinated epoch boundary (/compact): advances ALL 4 components in strict lockstep
\* (fixes CE-8a & CE-14a where McpRegistry allowed same-epoch unfreeze and MemoryEpochState desynced).
CoordinatedEpochSwap ==
    /\ hudEpoch < MaxEpoch
    /\ LET nextEp == hudEpoch + 1 IN
       /\ hudEpoch' = nextEp
       /\ mcpEpoch' = nextEp
       /\ styleEpoch' = nextEp
       /\ stickyEpoch' = nextEp
       /\ memEpoch' = nextEp
       /\ memState' = IF memState = "StagedSwap" THEN "Frozen" ELSE memState
       /\ frozenPrefixVer' = nextEp
       /\ liveMutations' = 0
       /\ UNCHANGED <<clock, lastDreamStart, cooldownUntil, midWindowBreaks>>

Next ==
    \/ Tick
    \/ MutateMidWindow
    \/ StartDream
    \/ StageDream
    \/ CoordinatedEpochSwap

Spec == Init /\ [][Next]_vars

\* SAFETY INVARIANTS
ZeroMidWindowPrefixMutation == (frozenPrefixVer = hudEpoch) /\ (midWindowBreaks = 0)
EpochLockstep ==
    /\ mcpEpoch = hudEpoch
    /\ styleEpoch = hudEpoch
    /\ stickyEpoch = hudEpoch
    /\ memEpoch = hudEpoch
DreamCooldownPreserved ==
    (lastDreamStart >= 0) => (cooldownUntil = lastDreamStart + Cooldown /\ lastDreamStart <= clock)

================================================================================
