/-!
# Multi-machine protocol (`docs/multi/`): core data types and content model (Round 2)

Models the git-based multi-machine sync design (`docs/multi/README.md`, `trunk.md`,
`remote.md`, `versions.md`, `facts.md`, `testing.md`, `docs/plugins/multi-machine.md`)
faithfully against the real kernel (`crates/aigit-core`) and sync program (`aigit-multi`):

* **Commit DAG** (`Dag`): append-only list of `CommitNode`s indexed by `CommitId := Nat`,
  where `0` is `init` and every newly created commit has parents strictly smaller than its id.
  Commit kinds cover `init`, `version`, `land`, `revert` (single target), `rollback` (restores
  target tree and reverts a list of landings in one commit, with optional sync marker carrying
  the creating machine id), 2-parent `merge`, and plain `git` commit (optional forged trailer).
* **Content & 3-way merge**: deterministic per-file `Tree` (`List (FileId × Val)`, absent files
  default to `0`) and pure `merge3Tree`.
* **Machines**: local center (`main`, `changes`, `knownVersions`, `cachedLandings`, `reqLog`,
  `online`, `forgotten`, `preLandBlocksRollback`) + persistent sync refs (`site`, `sheetSeq`,
  `selfSheetCopy`, `selfSheetSeen`, `seenSheets`, `acceptedSheets`, `dupMachine`) + ephemeral
  in-memory sync scratch (`sync : SyncTmp`, wiped completely by `killSync`).
* **Remote**: `shared : Option CommitId`, per-machine `sheets` (`active` with `seq`/`site`/
  `syncedShared`/`changes`/`landed`, or `forgotten` with `seq`), and `versionRefs`.
* **`Cfg`**: all switches default to `false` (fixed protocol); individual switches restore faulty
  or unfixed variants for `Counter*.lean`.
-/

namespace Multi

abbrev MachineId := Nat
abbrev SiteId    := Nat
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
  /-- Single-landing revert commit (`none` = human `aigit revert`; `some m` = legacy sync). -/
  | revert (target : CommitId) (syncBy : Option MachineId)
  /-- Rollback commit restoring `target`'s tree and reverting `reverts` in one commit
  (`none` = human `aigit revert --to`; `some m` = sync lost-race rollback). -/
  | rollback (target : CommitId) (reverts : List CommitId) (syncBy : Option MachineId)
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

/-! ## Per-machine center, status sheet, remote, and sync state -/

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

/-- One entry in `StatusSheet.landed`: landing commit `landCommit` of `(change, ver)`. -/
structure LandedSheetEntry where
  landCommit : CommitId
  change     : ChangeId
  ver        : CommitId
deriving Repr, DecidableEq

/-- Status sheet written by one machine to `refs/aigit/machines/<machine>` (`docs/multi/remote.md`). -/
structure StatusSheet where
  seq          : Nat
  /-- Identifies host + repo path (`<hostname>:<path>`) for `duplicate_machine` detection (F-06). -/
  site         : SiteId := 0
  /-- Latest shared trunk commit synced when writing this sheet (`mergeBase main lastShared`). -/
  syncedShared : CommitId
  /-- This machine's local trunk tip (informational). -/
  main         : CommitId
  /-- Open changes owned by this machine: `(change, latestVer)`. -/
  changes      : List (ChangeId × CommitId) := []
  /-- Own landings whose version refs remain on remote, indexed by landing commit. -/
  landed       : List LandedSheetEntry := []
deriving Repr, DecidableEq

/-- Value of a machine's status-sheet ref on the remote (`active` or `forgotten`, both with `seq`). -/
inductive RemoteSheet where
  | active (sheet : StatusSheet)
  | forgotten (seq : Nat)
deriving Repr, DecidableEq

def RemoteSheet.seq : RemoteSheet → Nat
  | .active sh    => sh.seq
  | .forgotten sq => sq

def RemoteSheet.isForgotten : RemoteSheet → Bool
  | .forgotten _ => true
  | .active _    => false

/-- Ephemeral state held ONLY by the sync program in memory; wiped completely by `killSync`. -/
structure SyncTmp where
  lastShared     : Option CommitId := none
  pendingMerge   : Option CommitId := none
  mainConflict   : Bool := false
  preLandBlocked : Bool := false
  rolledBackOnce : Bool := false
deriving Repr, DecidableEq

def SyncTmp.empty : SyncTmp := {}

/-- Full state of one machine: local center + persistent sync refs + ephemeral sync scratch. -/
structure MachineState where
  main                  : CommitId := 0
  changes               : List ChangeEntry := []
  knownVersions         : List CommitId := []
  cachedLandings        : List LandingRec := []
  reqLog                : List ReqRecord := []
  /-- Repo identity (`<hostname>:<path>`), distinguishes clones colliding on `MachineId` (F-06). -/
  site                  : SiteId := 0
  /-- Persistent monotonic seq high-water mark (recovered from self copy or remote on pull). -/
  sheetSeq              : Nat := 0
  /-- Persistent local copy of own last pushed sheet (`refs/aigit/remote/<r>/machines/<self>`). -/
  selfSheetCopy         : Option RemoteSheet := none
  /-- Last remote value observed for own sheet ref (expected value for `--force-with-lease` CAS). -/
  selfSheetSeen         : Option RemoteSheet := none
  /-- Persistent `seen` sheets (`refs/aigit/remote/<r>/seen/machines/<peer>`): mirrors remote presence. -/
  seenSheets            : List (MachineId × RemoteSheet) := []
  /-- Persistent `accepted` sheets (`refs/aigit/remote/<r>/machines/<peer>`): seq-monotonic, survives kill/reset. -/
  acceptedSheets        : List (MachineId × RemoteSheet) := []
  online                : Bool := true
  forgotten             : Bool := false
  dupMachine            : Bool := false
  /-- Whether a configured `aigit.preLand` check currently blocks revert/rollback (F-07). -/
  preLandBlocksRollback : Bool := false
  sync                  : SyncTmp := {}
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
  advanceBeforePush                : Bool := false
  /-- Counterexample 2: keep machine's own first-parent line on `advance` (wrap shared in a merge). -/
  keepOwnFirstParent               : Bool := false
  /-- Counterexample 3: close remote changes whenever their version ref is absent from remote. -/
  closeByVersionRef                : Bool := false
  /-- Counterexample 4: ignore status-sheet `seq` when receiving a sheet (stale sheet overwrites). -/
  ignoreSheetSeq                   : Bool := false
  /-- Counterexample 5: do not re-enqueue versions reverted by lost-race (`抢输`). -/
  skipReenqueue                    : Bool := false
  /-- Question 1 (draft rule): naive revert rule without in-batch self-cancellation. -/
  naiveDoubleLandRevert            : Bool := false
  /-- Question 3 hole 1: re-enqueue sync-reverted versions before the revert is in `shared`. -/
  reenqueueBeforeShared            : Bool := false
  /-- Question 3 hole 2: sync-revert marker lacks machine id (other machines also re-enqueue it). -/
  ignoreSyncOwner                  : Bool := false
  /-- Question 3 hole 3: rely only on kernel's same-`mainAt` dedup. -/
  dedupOnlySameMain                : Bool := false
  /-- Question 4 hole 1: never close a remote change while its sheet lists it in `landed`. -/
  neverCloseOnLanding              : Bool := false
  /-- Question 4 hole 2: optimistically omit unshared landings from `sheet.landed`. -/
  optimisticOmitLanding            : Bool := false
  /-- Question 4 hole 3: close absent remote changes without checking `syncedShared` / unseen reverts. -/
  closeWithoutSharedCheck          : Bool := false
  /-- Round 2 / F-01: legacy one-by-one revert lost-race (reproduces Path 3a & 3b deadlock). -/
  oneByOneRevert                   : Bool := false
  /-- Round 2 / F-02: re-enqueue without checking `isAncestor sh ms.main`. -/
  reenqueueWithoutMainCatchup      : Bool := false
  /-- Round 2 / Rule 6 (R6-1, Review 1.7): absent-from-sheet close checks only `knownVersions`. -/
  literalCloseOnlyKnown            : Bool := false
  /-- Round 2 / Rule 6 (R6-2): if `ch` has reverted entries in `landed`, never fall through to close. -/
  literalCloseStayOnRevertedLanded : Bool := false
  /-- Round 2 / Rule 6 (R6-3): close `.landed` if ANY `landed` entry is live (even if another is unshared). -/
  literalCloseAnyLandedEntry       : Bool := false
  /-- Round 2 / F-06: disable `site` check and `--force-with-lease` CAS on status sheet push. -/
  ignoreSiteAndCas                 : Bool := false
  /-- Round 2 / `remote.md` (`keepDays = 0`): drop shared landings from `sheet.landed` once in `syncedShared`. -/
  keepDaysZero                     : Bool := false
deriving Repr, DecidableEq

/-- Whole multi-machine system state. Each machine `m` starts with distinct `site := m`. -/
structure State where
  dag      : Dag := initDag
  machines : MachineId → MachineState := fun m => { site := m }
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
  -- Local center / workdir actions
  | localPublish (m : MachineId) (ch : ChangeId) (base : CommitId) (edits : List (FileId × Val))
  | localClose (m : MachineId) (ch : ChangeId) (reason : CloseReason := .closed)
  | localLand (m : MachineId) (ver : CommitId)
  | localRevert (m : MachineId) (landCommit : CommitId)
  | localRollback (m : MachineId) (target : CommitId)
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
  -- Faults, environment toggles, and adversarial remote events
  | killSync (m : MachineId)
  | setOnline (m : MachineId) (online : Bool)
  | setPreLandBlock (m : MachineId) (blocked : Bool)
  | resetRemote
  | forcePushRemote (target : CommitId)
  | remoteDirectCommit (parent : CommitId) (tag : Nat) (edits : List (FileId × Val))
      (forged : Option ForgedTrailer := none)
  | forgetMachine (target : MachineId)
  | reinstallMachine (m : MachineId)
  | deliverStaleSheet (m : MachineId) (other : MachineId) (rs : RemoteSheet)
  | loseSelfSeq (m : MachineId)
  | dupSitePush (target : MachineId) (otherSite : SiteId)
      (changes : List (ChangeId × CommitId)) (expected : Option RemoteSheet)
deriving Repr, DecidableEq

end Multi
