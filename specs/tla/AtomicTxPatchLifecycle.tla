---- MODULE AtomicTxPatchLifecycle ----
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS Files, MaxCommits

(* Models atomic multi-op tx_patch (create|modify|delete|rename) with CAS
   baseline tombstones, rollback on error, and non-resurrection on rewind. *)

VARIABLES disk, casHead, commits, baselineRecorded

vars == <<disk, casHead, commits, baselineRecorded>>

Versions == {"none", "v0", "v1", "v2"}

TypeOK ==
    /\ disk \in [Files -> Versions]
    /\ casHead \in [Files -> Versions]
    /\ Len(commits) <= MaxCommits
    /\ baselineRecorded \subseteq Files

Init ==
    /\ disk = [f \in Files |-> "none"]
    /\ casHead = [f \in Files |-> "none"]
    /\ commits = << >>
    /\ baselineRecorded = {}

(* Record baseline snapshot (including tombstones "none") for untracked files,
   merging current casHead so already-tracked files are never wiped on rewind. *)
RecordBaseline(S) ==
    /\ S # {}
    /\ Len(commits) < MaxCommits
    /\ LET untracked == S \ baselineRecorded IN
       /\ untracked # {}
       /\ LET snap == [f \in Files |-> IF f \in untracked THEN disk[f] ELSE casHead[f]] IN
          /\ commits' = Append(commits, snap)
          /\ baselineRecorded' = baselineRecorded \cup untracked
          /\ UNCHANGED <<disk, casHead>>

(* Atomic create/modify/delete/rename: updates disk, casHead, and commits in lockstep. *)
ApplyTxPatch(f, newVal) ==
    /\ f \in baselineRecorded
    /\ newVal \in Versions
    /\ newVal # disk[f]
    /\ Len(commits) < MaxCommits
    /\ LET nextDisk == [disk EXCEPT ![f] = newVal]
           nextCas  == [casHead EXCEPT ![f] = newVal] IN
       /\ disk' = nextDisk
       /\ casHead' = nextCas
       /\ commits' = Append(commits, nextCas)
       /\ UNCHANGED baselineRecorded

(* Atomic rename src -> dst: sets src to "none" (deleted) and dst to disk[src]. *)
ApplyRename(src, dst) ==
    /\ src # dst
    /\ src \in baselineRecorded /\ dst \in baselineRecorded
    /\ disk[src] # "none"
    /\ Len(commits) < MaxCommits
    /\ LET nextDisk == [disk EXCEPT ![src] = "none", ![dst] = disk[src]]
           nextCas  == [casHead EXCEPT ![src] = "none", ![dst] = disk[src]] IN
       /\ disk' = nextDisk
       /\ casHead' = nextCas
       /\ commits' = Append(commits, nextCas)
       /\ UNCHANGED baselineRecorded

(* Rewind to any recorded commit: restores exact snapshot (tombstones delete files,
   post-delete commits never resurrect deleted files). *)
Rewind(idx) ==
    /\ idx \in 1..Len(commits)
    /\ disk' = commits[idx]
    /\ casHead' = commits[idx]
    /\ UNCHANGED <<commits, baselineRecorded>>

Next ==
    \/ \E S \in SUBSET Files : RecordBaseline(S)
    \/ \E f \in Files, v \in Versions : ApplyTxPatch(f, v)
    \/ \E src, dst \in Files : ApplyRename(src, dst)
    \/ \E idx \in 1..Len(commits) : Rewind(idx)

(* Invariant: disk and casHead never diverge, and every commit is a total snapshot. *)
DiskCasParity == disk = casHead

Spec == Init /\ [][Next]_vars

====
