---- MODULE CompressedCasRoundTrip ----
EXTENDS Naturals

CONSTANTS Blobs, MaxDecompressedSize

VARIABLES
    store,
    storedSize,
    lastReadOutcome

vars == <<store, storedSize, lastReadOutcome>>

States == {"Absent", "StoredValid", "Corrupted", "Bomb"}
Outcomes == {"None", "OkLossless", "ErrCorrupt", "ErrBomb", "ErrMissing"}

Init ==
    /\ store = [b \in Blobs |-> "Absent"]
    /\ storedSize = [b \in Blobs |-> 0]
    /\ lastReadOutcome = "None"

PutBlob(b, sz) ==
    /\ sz \in 1..MaxDecompressedSize
    /\ store' = [store EXCEPT ![b] = "StoredValid"]
    /\ storedSize' = [storedSize EXCEPT ![b] = sz]
    /\ lastReadOutcome' = "None"

InjectCorruption(b) ==
    /\ store[b] = "StoredValid"
    /\ store' = [store EXCEPT ![b] = "Corrupted"]
    /\ storedSize' = storedSize
    /\ lastReadOutcome' = "None"

InjectBomb(b) ==
    /\ store' = [store EXCEPT ![b] = "Bomb"]
    /\ storedSize' = [storedSize EXCEPT ![b] = MaxDecompressedSize + 1]
    /\ lastReadOutcome' = "None"

ReadBlob(b) ==
    /\ lastReadOutcome' =
        IF store[b] = "Absent" THEN "ErrMissing"
        ELSE IF store[b] = "Corrupted" THEN "ErrCorrupt"
        ELSE IF store[b] = "Bomb" \/ storedSize[b] > MaxDecompressedSize THEN "ErrBomb"
        ELSE "OkLossless"
    /\ UNCHANGED <<store, storedSize>>

Next ==
    \/ \E b \in Blobs, sz \in 1..MaxDecompressedSize : PutBlob(b, sz)
    \/ \E b \in Blobs : InjectCorruption(b)
    \/ \E b \in Blobs : InjectBomb(b)
    \/ \E b \in Blobs : ReadBlob(b)

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ store \in [Blobs -> States]
    /\ storedSize \in [Blobs -> 0..(MaxDecompressedSize + 1)]
    /\ lastReadOutcome \in Outcomes

ValidBlobWithinCap ==
    \A b \in Blobs : store[b] = "StoredValid" => storedSize[b] <= MaxDecompressedSize

NoSilentCorruption ==
    lastReadOutcome = "OkLossless" =>
        \E b \in Blobs : store[b] = "StoredValid" /\ storedSize[b] <= MaxDecompressedSize

BombNeverAccepted ==
    \A b \in Blobs : store[b] = "Bomb" => storedSize[b] > MaxDecompressedSize

====
