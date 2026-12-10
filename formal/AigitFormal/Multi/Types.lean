/-!
# Multi-machine protocol (`docs/multi/`): core data types and content model

Models the git-based multi-machine sync design (`docs/multi/README.md`, `trunk.md`,
`remote.md`, `versions.md`, `facts.md`, `testing.md`, `docs/plugins/multi-machine.md`):

* **Commit DAG** (`Dag`): append-only list of `CommitNode`s indexed by `CommitId := Nat`,
  where `0` is `init` and every newly created commit has parents strictly smaller than its id.
  Commit kinds cover the five git commit roles (`land`, `revert` with optional sync marker
  carrying the creating machine id, 2-parent `merge`, plain `git` commit on `main` with
  optional forged trailer for Question 2, and 1-parent `version` commit), plus root `init`.
* **Content & 3-way merge**: each commit carries a deterministic per-file `Tree`
  (`List (FileId × Val)`, absent files default to `0`). Standard per-file 3-way merge
  `merge3Tree` is pure and deterministic: same inputs yield the same result, reverting a
  landing restores prior file values so merges succeed, and landing the same version twice
  merges cleanly with one copy of the content.
* **Machines**: each machine has its local center (`main`, `changes`, `knownVersions`,
  `cachedLandings`, `reqLog`, `sheetSeq`, `online`, `forgotten`) and its ephemeral sync
  daemon state (`sync : SyncTmp`), which holds ONLY copies/scratch (`lastShared`,
  `pulledSheets`, `pendingMerge`, `mainConflict`) and is wiped completely by `killSync`.
* **Remote**: `shared : Option CommitId` (append-only unless force-pushed/reset), per-machine
  `sheets` (`active` status sheet with `seq` and `syncedShared`, or `forgotten`), and
  `versionRefs`.
* **`Cfg`**: all switches default to `false` (the fixed protocol); individual switches restore
  faulty variants or the original draft rules for `Counter.lean` and `CounterQuestions.lean`.
-/

namespace Multi

abbrev MachineId := Nat
abbrev ChangeId  := Nat
abbrev CommitId  := Nat
abbrev FileId    := Nat
abbrev Val       := Nat

/-! ## Per-file content model and deterministic 3-way merge -/

/-- Finite canonical file map `FileId ↦ Val`; absent files implicitly hold `0`. -/
abbrev Tree := List (FileId × Val)

def treeGet (t : Tree) (f : FileId) : Val :=
  match t.find? (fun p => p.1 == f) with
  | some p => p.2
  | none   => 0

/-- Insert `(f, v)` into a sorted-by-`FileId`, duplicate-free tree (omitting `0`). -/
def treeSet (t : Tree) (f : FileId) (v : Val) : Tree :=
  let rec go : Tree → Tree
    | [] => if v == 0 then [] else [(f, v)]
    | (k, val) :: rest =>
      if f < k then
        if v == 0 then (k, val) :: rest else (f, v) :: (k, val) :: rest
      else if f == k then
        if v == 0 then rest else (f, v) :: rest
      else
        (k, val) :: go rest
  go t

def applyEdits (t : Tree) (edits : List (FileId × Val)) : Tree :=
  edits.foldl (fun acc (f, v) => treeSet acc f v) t

/-- Collect sorted unique file ids from a list of trees. -/
def insertSortedNat (x : Nat) : List Nat → List Nat
  | [] => [x]
  | y :: ys =>
    if x < y then x :: y :: ys
    else if x == y then y :: ys
    else y :: insertSortedNat x ys

def treeKeys (t : Tree) : List FileId :=
  t.foldl (fun acc (f, _) => insertSortedNat f acc) []

def allKeys (t1 t2 t3 : Tree) : List FileId :=
  let k1 := treeKeys t1
  let k2 := t2.foldl (fun acc (f, _) => insertSortedNat f acc) k1
  t3.foldl (fun acc (f, _) => insertSortedNat f acc) k2

/-- Per-file 3-way merge: `none` = conflict, `some v` = clean merged value. -/
def merge3Val (b o t : Val) : Option Val :=
  if o == b then some t
  else if t == b then some o
  else if o == t then some o
  else none

/-- Result of 3-way merging whole trees: either clean merged tree or non-empty conflict files. -/
inductive MergeTreeRes where
  | ok (tree : Tree)
  | conflict (files : List FileId)
deriving Repr, DecidableEq

/-- Deterministic whole-tree 3-way merge (`base`, `ours`, `theirs`). -/
def merge3Tree (base ours theirs : Tree) : MergeTreeRes :=
  let keys := allKeys base ours theirs
  let rec go (ks : List FileId) (acc : Tree) (confs : List FileId) : MergeTreeRes :=
    match ks with
    | [] => if confs.isEmpty then .ok acc else .conflict confs
    | f :: rest =>
      match merge3Val (treeGet base f) (treeGet ours f) (treeGet theirs f) with
      | some v => go rest (treeSet acc f v) confs
      | none   => go rest acc (confs ++ [f])
  go keys [] []

/-- Files whose value differs between `tBefore` and `tAfter`. -/
def diffFiles (tBefore tAfter : Tree) : List FileId :=
  let keys := allKeys tBefore tAfter []
  keys.filter fun f => treeGet tBefore f != treeGet tAfter f

/-! ## Commit DAG types -/

/-- Optional forged aigit trailer placed on a non-aigit git commit (Question 2). -/
inductive ForgedTrailer where
  | land (change : ChangeId) (ver : CommitId)
  | revert (target : CommitId)
deriving Repr, DecidableEq

/-- Kind of a git commit in the append-only DAG (`docs/multi/trunk.md`, `versions.md`). -/
inductive CommitKind where
  | init
  /-- Version commit: single parent is its base commit on trunk. -/
  | version (change : ChangeId) (verSeq : Nat) (owner : MachineId)
  /-- Landing commit created by a center for `(change, ver)`. -/
  | land (change : ChangeId) (ver : CommitId) (byMachine : MachineId)
  /-- Revert commit targeting a landing commit `target`; `syncBy = some m` marks an automatic
  lost-race revert created by machine `m`'s sync program (`none` = human `aigit revert`). -/
  | revert (target : CommitId) (syncBy : Option MachineId)
  /-- Two-parent merge commit joining shared trunk (`p1`) and a machine's trunk (`p2`). -/
  | merge (byMachine : MachineId)
  /-- Plain git commit on `main` (optionally carrying forged trailers for Question 2). -/
  | git (byMachine : MachineId) (tag : Nat) (forged : Option ForgedTrailer := none)
deriving Repr, DecidableEq

/-- One node in the append-only commit DAG. -/
structure CommitNode where
  parents : List CommitId
  kind    : CommitKind
  tree    : Tree
deriving Repr, DecidableEq

/-- Append-only commit DAG: `dag[0]` is always `init`; every node's parents have smaller ids. -/
abbrev Dag := List CommitNode

def initNode : CommitNode := { parents := [], kind := .init, tree := [] }
def initDag : Dag := [initNode]

/-! ## Per-machine center, status sheet, remote, and sync daemon state -/

/-- Why a change was closed (`docs/multi/versions.md`: `landed` reopens on revert, `closed` does not). -/
inductive CloseReason where
  | landed
  | closed
deriving Repr, DecidableEq

/-- State of one change tracked in a machine's local center. -/
structure ChangeEntry where
  id          : ChangeId
  owner       : MachineId
  /-- `none` = open; `some r` = closed with reason `r`. -/
  closed      : Option CloseReason := none
  /-- Latest known version commit of this change. -/
  latest      : CommitId
  /-- Monotonic version sequence counter (for owner's local versions). -/
  nextVerSeq  : Nat := 1
deriving Repr, DecidableEq

/-- Derived landing record recognized from trunk history for a known version. -/
structure LandingRec where
  ver     : CommitId
  change  : ChangeId
  live    : Bool
  commits : List CommitId
deriving Repr, DecidableEq

/-- Outcome of a simplified local landing request (`docs/multi/trunk.md`). -/
inductive ReqOutcome where
  | landed (commit : CommitId)
  | rejectedConflict
  | noop
  | refusedClosed
  | refusedReplaced
deriving Repr, DecidableEq

/-- Recorded landing request in the local center (used for dedup and lost-race recovery). -/
structure ReqRecord where
  ver     : CommitId
  mainAt  : CommitId
  outcome : ReqOutcome
deriving Repr, DecidableEq

/-- Entry for one change inside a machine's status sheet (`docs/multi/remote.md`). -/
inductive SheetEntry where
  /-- Change is open on its owner machine; `ver` is its latest version commit. -/
  | latest (ver : CommitId)
  /-- Change landed locally on its owner machine as `landCommit`, not yet confirmed on shared trunk. -/
  | landing (landCommit : CommitId)
deriving Repr, DecidableEq

/-- Status sheet written by one machine to `refs/aigit/machines/<machine>`. -/
structure StatusSheet where
  seq          : Nat
  /-- Latest shared trunk commit this machine has synced (`mergeBase main lastShared`). -/
  syncedShared : CommitId
  /-- This machine's local trunk tip (informational). -/
  main         : CommitId
  entries      : List (ChangeId × SheetEntry)
deriving Repr, DecidableEq

/-- Value of a machine's status-sheet ref on the remote (`active` or `forgotten`). -/
inductive RemoteSheet where
  | active (sheet : StatusSheet)
  | forgotten
deriving Repr, DecidableEq

/-- Ephemeral state held ONLY by the sync program in memory; wiped completely by `killSync`. -/
structure SyncTmp where
  lastShared   : Option CommitId := none
  pulledSheets : List (MachineId × RemoteSheet) := []
  pendingMerge : Option CommitId := none
  mainConflict : Bool := false
deriving Repr, DecidableEq

def SyncTmp.empty : SyncTmp := {}

/-- Full state of one machine: local center + ephemeral sync program state. -/
structure MachineState where
  main           : CommitId := 0
  changes        : List ChangeEntry := []
  knownVersions  : List CommitId := []
  cachedLandings : List LandingRec := []
  reqLog         : List ReqRecord := []
  sheetSeq       : Nat := 0
  online         : Bool := true
  forgotten      : Bool := false
  sync           : SyncTmp := {}
deriving Repr, DecidableEq

/-- A version ref published on the remote: `refs/aigit/v/<change>/<ver>` (owned by `owner`). -/
structure VersionRef where
  owner  : MachineId
  change : ChangeId
  ver    : CommitId
deriving Repr, DecidableEq

/-- The dumb git remote (`docs/multi/remote.md`). -/
structure RemoteState where
  shared      : Option CommitId := some 0
  sheets      : List (MachineId × RemoteSheet) := []
  versionRefs : List VersionRef := []
deriving Repr, DecidableEq

/-- Protocol configuration toggles. All default to `false` (the verified fixed protocol);
enabling a toggle reproduces a broken design variant or an unfixed draft rule in `Counter*.lean`. -/
structure Cfg where
  /-- Counterexample 1: move local `main` to the merge commit BEFORE pushing it to remote. -/
  advanceBeforePush       : Bool := false
  /-- Counterexample 2: keep machine's own first-parent line on `advance` (wrap shared in a merge). -/
  keepOwnFirstParent      : Bool := false
  /-- Counterexample 3: close remote changes whenever their version ref is absent from remote. -/
  closeByVersionRef       : Bool := false
  /-- Counterexample 4: ignore status-sheet `seq` when receiving a sheet (stale sheet overwrites). -/
  ignoreSheetSeq          : Bool := false
  /-- Counterexample 5: do not re-enqueue versions reverted by lost-race (`抢输`). -/
  skipReenqueue           : Bool := false
  /-- Question 1 (draft rule): naive "any revert of any landing of `v` later on first-parent line
  reverts `v`" without checking whether landing & revert are a self-contained pair in `New_i`. -/
  naiveDoubleLandRevert   : Bool := false
  /-- Question 3 hole 1: re-enqueue sync-reverted versions even before the revert is in `shared`. -/
  reenqueueBeforeShared   : Bool := false
  /-- Question 3 hole 2: sync-revert marker lacks machine id (other machines also re-enqueue it). -/
  ignoreSyncOwner         : Bool := false
  /-- Question 3 hole 3: rely only on kernel's same-`mainAt` dedup instead of checking request
  history after the revert entered shared trunk. -/
  dedupOnlySameMain       : Bool := false
  /-- Question 4 hole 1: never close a remote change while its sheet entry says `landing`. -/
  neverCloseOnLanding     : Bool := false
  /-- Question 4 hole 2: optimistically omit `landing` from the status sheet before push succeeds. -/
  optimisticOmitLanding   : Bool := false
  /-- Question 4 hole 3: close absent remote changes without checking `syncedShared` / unseen reverts. -/
  closeWithoutSharedCheck : Bool := false
deriving Repr, DecidableEq

/-- Whole multi-machine system state. -/
structure State where
  dag      : Dag := initDag
  machines : MachineId → MachineState := fun _ => {}
  remote   : RemoteState := {}

def initState : State := {}

def updMachine (f : MachineId → MachineState) (m : MachineId) (ms : MachineState) :
    MachineId → MachineState :=
  fun x => if x == m then ms else f x

@[simp] theorem updMachine_same (f : MachineId → MachineState) (m : MachineId) (ms : MachineState) :
    updMachine f m ms m = ms := by
  simp [updMachine]

theorem updMachine_other {f : MachineId → MachineState} {m x : MachineId} {ms : MachineState}
    (h : x ≠ m) : updMachine f m ms x = f x := by
  have hb : (x == m) = false := beq_false_of_ne h
  simp [updMachine, hb]

/-! ## Adversary actions (local, sync micro-steps, and faults) -/

inductive Act where
  -- Local center actions
  | localPublish (m : MachineId) (ch : ChangeId) (base : CommitId) (edits : List (FileId × Val))
  | localClose (m : MachineId) (ch : ChangeId)
  | localLand (m : MachineId) (ver : CommitId)
  | localRevert (m : MachineId) (landCommit : CommitId)
  | localGitCommit (m : MachineId) (tag : Nat) (edits : List (FileId × Val))
  -- Sync program micro-steps (one round broken into individually interleavable actions)
  | syncAsk (m : MachineId)
  | syncPull (m : MachineId)
  | syncComputeMerge (m : MachineId)
  | syncPush (m : MachineId) (lostAnswer : Bool := false)
  | syncAdvanceLocal (m : MachineId)
  | syncReceiveVersions (m : MachineId)
  | syncCloseRemote (m : MachineId)
  | syncReenqueueReverted (m : MachineId)
  -- Faults and adversarial remote events
  | killSync (m : MachineId)
  | setOnline (m : MachineId) (online : Bool)
  | resetRemote
  | forcePushRemote (target : CommitId)
  | remoteDirectCommit (parent : CommitId) (tag : Nat) (edits : List (FileId × Val))
      (forged : Option ForgedTrailer := none)
  | forgetMachine (target : MachineId)
  | deliverStaleSheet (m : MachineId) (other : MachineId) (sheet : StatusSheet)
deriving Repr, DecidableEq

end Multi
