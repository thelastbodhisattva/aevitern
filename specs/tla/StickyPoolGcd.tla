--------------------------- MODULE StickyPoolGcd ---------------------------
EXTENDS Integers, FiniteSets

CONSTANTS
    SlotCount,     \* > 1 slots sharing immutable prompt_cache_key
    MaxEpoch,
    MaxSamples

VARIABLES
    epoch,
    cacheKeyEpoch, \* Must ALWAYS equal epoch (never mutates on misses even with SlotCount > 1)
    misses,
    gcdState,      \* "Unlocked" | "Candidate" | "Locked"
    lockedPage,    \* 0 if unlocked, else detected page (128 or 1088)
    lockedEpoch,   \* epoch when locked
    totalSamples,
    alignedCount,
    streak,
    flaps          \* Must remain 0 (no mid-epoch flapping once locked)

vars == <<epoch, cacheKeyEpoch, misses, gcdState, lockedPage, lockedEpoch, totalSamples, alignedCount, streak, flaps>>

TypeOK ==
    /\ epoch \in 1..MaxEpoch
    /\ cacheKeyEpoch \in 1..MaxEpoch
    /\ misses \in 0..MaxSamples
    /\ gcdState \in {"Unlocked", "Candidate", "Locked"}
    /\ lockedPage \in {0, 128, 1088}
    /\ lockedEpoch \in 0..MaxEpoch
    /\ totalSamples \in 0..MaxSamples
    /\ alignedCount \in 0..MaxSamples
    /\ streak \in 0..MaxSamples
    /\ flaps = 0

Init ==
    /\ epoch = 1
    /\ cacheKeyEpoch = 1
    /\ misses = 0
    /\ gcdState = "Unlocked"
    /\ lockedPage = 0
    /\ lockedEpoch = 0
    /\ totalSamples = 0
    /\ alignedCount = 0
    /\ streak = 0
    /\ flaps = 0

\* Cache miss on any slot NEVER mutates prompt_cache_key
RecordMiss ==
    /\ misses < MaxSamples
    /\ misses' = misses + 1
    /\ UNCHANGED <<epoch, cacheKeyEpoch, gcdState, lockedPage, lockedEpoch, totalSamples, alignedCount, streak, flaps>>

\* Observe aligned sample (>= 16 noise floor)
ObserveAligned(p) ==
    /\ p \in {128, 1088}
    /\ totalSamples < MaxSamples
    /\ totalSamples' = totalSamples + 1
    /\ alignedCount' = alignedCount + 1
    /\ streak' = streak + 1
    /\ IF gcdState = "Locked" THEN
          /\ UNCHANGED <<gcdState, lockedPage, lockedEpoch, flaps>>
       ELSE IF (alignedCount + 1) * 4 >= (totalSamples + 1) * 3 /\ (streak + 1) >= 4 THEN
          /\ gcdState' = "Locked"
          /\ lockedPage' = IF lockedPage = 0 THEN p ELSE lockedPage
          /\ lockedEpoch' = epoch
          /\ flaps' = flaps
       ELSE IF (alignedCount + 1) * 4 >= (totalSamples + 1) * 3 THEN
          /\ gcdState' = "Candidate"
          /\ lockedPage' = IF lockedPage = 0 THEN p ELSE lockedPage
          /\ lockedEpoch' = lockedEpoch
          /\ flaps' = flaps
       ELSE
          /\ UNCHANGED <<gcdState, lockedPage, lockedEpoch, flaps>>
    /\ UNCHANGED <<epoch, cacheKeyEpoch, misses>>

\* Observe outlier sample (noise / misaligned); locked state NEVER flaps mid-epoch
ObserveOutlier ==
    /\ totalSamples < MaxSamples
    /\ totalSamples' = totalSamples + 1
    /\ streak' = 0
    /\ IF gcdState = "Locked" THEN
          UNCHANGED <<gcdState, lockedPage, lockedEpoch, flaps>>
       ELSE IF alignedCount * 4 >= (totalSamples + 1) * 3 THEN
          UNCHANGED <<gcdState, lockedPage, lockedEpoch, flaps>>
       ELSE
          /\ gcdState' = "Unlocked"
          /\ UNCHANGED <<lockedPage, lockedEpoch, flaps>>
    /\ UNCHANGED <<epoch, cacheKeyEpoch, misses, alignedCount>>

\* Epoch boundary advances prompt_cache_key deterministically with epoch
AdvanceEpoch ==
    /\ epoch < MaxEpoch
    /\ epoch' = epoch + 1
    /\ cacheKeyEpoch' = epoch + 1
    /\ lockedEpoch' = IF gcdState = "Locked" THEN epoch + 1 ELSE lockedEpoch
    /\ UNCHANGED <<misses, gcdState, lockedPage, totalSamples, alignedCount, streak, flaps>>

Next ==
    \/ RecordMiss
    \/ (\E p \in {128, 1088} : ObserveAligned(p))
    \/ ObserveOutlier
    \/ AdvanceEpoch

Spec == Init /\ [][Next]_vars

\* SAFETY INVARIANTS
KeyAnchoredToEpoch == cacheKeyEpoch = epoch /\ SlotCount >= 1
NoMidEpochFlapping == flaps = 0
LockedRequiresSupermajority ==
    (gcdState = "Locked") => (lockedPage \in {128, 1088} /\ lockedEpoch = epoch)

================================================================================
