/-!
# QueueV3 (`docs/core/merge.md`): core data types and helpers

Models the state-based queue design:
* `refChain` and `dbChain` are kept separate (newest-first chains of commits on main) so a crash
  between updating `refs/aigit/main` and recording the landing in SQLite is represented directly.
* `Commit` carries each candidate's parent commit, entry id and kind trailer by construction, so
  candidate parents equal the given main and distinct `(main, entry, kind)` pairs always yield
  distinct candidate commits.
* `MergeFn` is an arbitrary pure function `(main, kind) → MergeOutcome` (`ok | conflict | noop`).
* `Verdicts` is a map `(CheckName, Commit) → Option Decision`, later writes overwriting earlier
  ones; verdicts can target either a candidate commit or a version commit (or a main commit).
* Active entries are stored in `wanted` with no `asking`/`landing` states: `queued` vs `waiting`
  is computed on read from the required checks' verdicts.
-/

namespace QueueV3

abbrev ChangeId  := Nat
abbrev VerSeq    := Nat
abbrev EntryId   := Nat
abbrev ExtId     := Nat
abbrev CheckName := String

/-- A git commit in the model. Candidate constructors embed their parent main, entry id, and
trailer kind, giving injectivity and parent correctness by construction. -/
inductive Commit where
  | init
  | ver (change : ChangeId) (seq : VerSeq)
  | ext (id : ExtId) (parent : Commit)
  | candLand (parent : Commit) (entry : EntryId) (change : ChangeId) (seq : VerSeq)
  | candRevert (parent : Commit) (entry : EntryId) (landing : Commit)
  | candRollback (parent : Commit) (entry : EntryId) (to : Commit) (upto : Commit)
  /-- Any commit that does not exist in the repository (for adversarial verdicts). -/
  | bogus (id : Nat)
deriving Repr, DecidableEq

/-- The three kinds of wanted entries (`docs/core/merge.md`, `docs/plugins/kernel-interface/README.md`). -/
inductive EntryKind where
  | land (change : ChangeId) (ver : VerSeq)
  | revert (landing : Commit)
  | rollback (to : Commit) (upto : Commit)
deriving Repr, DecidableEq

/-- Build the unique candidate commit for `(main, id, kind)`. -/
def mkCand (main : Commit) (id : EntryId) : EntryKind → Commit
  | .land c v        => .candLand main id c v
  | .revert l        => .candRevert main id l
  | .rollback to up  => .candRollback main id to up

/-- First parent of a main/candidate commit, if any. -/
def commitParent : Commit → Option Commit
  | .ext _ p              => some p
  | .candLand p _ _ _     => some p
  | .candRevert p _ _     => some p
  | .candRollback p _ _ _ => some p
  | _                     => none

/-- Trailer payload carried on a candidate/landing commit. -/
def commitTrailer : Commit → Option EntryKind
  | .candLand _ _ c v       => some (.land c v)
  | .candRevert _ _ l       => some (.revert l)
  | .candRollback _ _ to up => some (.rollback to up)
  | _                       => none

/-- Entry id embedded in a candidate commit. -/
def commitEntryId : Commit → Option EntryId
  | .candLand _ id _ _     => some id
  | .candRevert _ id _     => some id
  | .candRollback _ id _ _ => some id
  | _                      => none

/-- Whether a commit is a candidate commit. -/
def Commit.isCand : Commit → Bool
  | .candLand _ _ _ _     => true
  | .candRevert _ _ _     => true
  | .candRollback _ _ _ _ => true
  | _                     => false

/-- Depth along the parent chain (strictly increases when advancing or landing on main). -/
def commitDepth : Commit → Nat
  | .init                 => 0
  | .ver _ _              => 0
  | .bogus _              => 0
  | .ext _ p              => commitDepth p + 1
  | .candLand p _ _ _     => commitDepth p + 1
  | .candRevert p _ _     => commitDepth p + 1
  | .candRollback p _ _ _ => commitDepth p + 1

/-- Version commit associated with an entry kind, if any. Only `land` entries match verdicts
written against a version commit; `revert` and `rollback` judge only their candidate. -/
def entryVersion : EntryKind → Option Commit
  | .land c v => some (.ver c v)
  | _         => none

/-- Change id of a `land` entry kind, if any. -/
def entryLandChange : EntryKind → Option (ChangeId × VerSeq)
  | .land c v => some (c, v)
  | _         => none

theorem mkCand_parent (main : Commit) (id : EntryId) (k : EntryKind) :
    commitParent (mkCand main id k) = some main := by
  cases k <;> rfl

theorem mkCand_trailer (main : Commit) (id : EntryId) (k : EntryKind) :
    commitTrailer (mkCand main id k) = some k := by
  cases k <;> rfl

theorem mkCand_entryId (main : Commit) (id : EntryId) (k : EntryKind) :
    commitEntryId (mkCand main id k) = some id := by
  cases k <;> rfl

theorem mkCand_isCand (main : Commit) (id : EntryId) (k : EntryKind) :
    (mkCand main id k).isCand = true := by
  cases k <;> rfl

theorem mkCand_depth (main : Commit) (id : EntryId) (k : EntryKind) :
    commitDepth (mkCand main id k) = commitDepth main + 1 := by
  cases k <;> rfl

/-- Distinct `(main, id, kind)` triples always produce distinct candidate commits. -/
theorem mkCand_inj {m1 m2 : Commit} {id1 id2 : EntryId} {k1 k2 : EntryKind}
    (h : mkCand m1 id1 k1 = mkCand m2 id2 k2) : m1 = m2 ∧ id1 = id2 ∧ k1 = k2 := by
  cases k1 <;> cases k2 <;> simp_all [mkCand]

/-- Verdict value spoken by a check about a commit. -/
inductive Decision where
  | pass | fail | pending
deriving Repr, DecidableEq

/-- Verdict table: `(checkName, commit) ↦ Option Decision`. -/
abbrev Verdicts := CheckName → Commit → Option Decision

def emptyVerdicts : Verdicts := fun _ _ => none

def setVerdict (v : Verdicts) (by_ : CheckName) (c : Commit) (d : Option Decision) : Verdicts :=
  fun b x => if b == by_ && x == c then d else v b x

def delCommitVerdicts (v : Verdicts) (c : Commit) : Verdicts :=
  fun b x => if x == c then none else v b x

def delOptCandVerdicts (v : Verdicts) : Option Commit → Verdicts
  | none   => v
  | some c => delCommitVerdicts v c

/-- Result of merging a wanted entry onto a given main commit. -/
inductive MergeOutcome where
  | ok
  | conflict
  | noop
deriving Repr, DecidableEq

/-- Abstract pure merge oracle: same `(main, kind)` always gives the same outcome. -/
abbrev MergeFn := Commit → EntryKind → MergeOutcome

/-- Candidate built for an active entry, paired with the main commit it was built on. -/
structure Candidate where
  commit : Commit
  base   : Commit
deriving Repr, DecidableEq

/-- An active (unended) wanted entry in the queue. -/
structure Entry where
  id         : EntryId
  kind       : EntryKind
  enqueuedAt : Nat
  cand       : Option Candidate
deriving Repr, DecidableEq

/-- Why a wanted entry was rejected. -/
inductive RejectReason where
  | conflict
  | hook (by_ : CheckName)
deriving Repr, DecidableEq

/-- Final outcome of an ended wanted entry. -/
inductive Outcome where
  | landed (commit : Commit)
  | rejected (reason : RejectReason)
  | noop
  | canceled
deriving Repr, DecidableEq

/-- Record of an ended wanted entry. -/
structure EndedEntry where
  id         : EntryId
  kind       : EntryKind
  enqueuedAt : Nat
  mainAt     : Commit
  cand       : Option Candidate
  outcome    : Outcome
deriving Repr, DecidableEq

/-- Record of a version landing on main. -/
structure LandingRec where
  commit : Commit
  change : ChangeId
  ver    : VerSeq
deriving Repr, DecidableEq

/-- Computed read-time state of an active entry (`docs/plugins/kernel-interface/README.md`). -/
inductive ActiveState where
  | queued | waiting
deriving Repr, DecidableEq

/-- Full state of the QueueV3 kernel. -/
structure State where
  /-- Commits reachable from `refs/aigit/main`, newest first (head is current `refMain`). -/
  refChain : List Commit := [.init]
  /-- Commits recorded in SQLite, newest first (head is current `dbMain`). -/
  dbChain  : List Commit := [.init]
  /-- Active wanted entries in enqueue order. -/
  wanted   : List Entry := []
  /-- Verdicts map `(checkName, commit) → Option Decision`. -/
  verdicts : Verdicts := emptyVerdicts
  /-- Configured required check names (`aigit.preLand` + `hooks/pre-land`). -/
  required : List CheckName := []
  /-- Ended entries in order of completion. -/
  outcomes : List EndedEntry := []
  /-- Landings recorded on main, oldest first. -/
  landings : List LandingRec := []
  /-- Landing commits that have been reverted, oldest first. -/
  reverted : List Commit := []
  /-- Changes that have been closed (`close`); new `land` enqueues for them are refused. -/
  closed   : List ChangeId := []
  /-- Next fresh entry id (starts at 1). -/
  nextId   : EntryId := 1

def chainHead : List Commit → Commit
  | c :: _ => c
  | []     => .init

def refMain (s : State) : Commit := chainHead s.refChain
def dbMain  (s : State) : Commit := chainHead s.dbChain

def initState (required : List CheckName := []) : State :=
  { required := required }

/-! ## Verdict evaluation helpers -/

/-- Effective verdict of check `by_` on an entry with optional candidate commit `cand` and
optional version commit `ver`. `fail` takes precedence over `pass`, which takes precedence
over `pending` (matching steps 2 and 3 of `docs/core/merge.md`). -/
def effVerdict (v : Verdicts) (by_ : CheckName) (cand : Option Commit) (ver : Option Commit) :
    Option Decision :=
  let dc := cand.bind (v by_)
  let dv := ver.bind (v by_)
  if dc == some .fail || dv == some .fail then some .fail
  else if dc == some .pass || dv == some .pass then some .pass
  else if dc == some .pending || dv == some .pending then some .pending
  else none

/-- Which commit (`"candidate"` or `"version"`) provided the effective verdict. -/
inductive VerdictAbout where
  | candidate | version
deriving Repr, DecidableEq

def effVerdictAbout (v : Verdicts) (by_ : CheckName) (cand : Option Commit) (ver : Option Commit) :
    Option (Decision × VerdictAbout) :=
  let dc := cand.bind (v by_)
  let dv := ver.bind (v by_)
  if dc == some .fail then some (.fail, .candidate)
  else if dv == some .fail then some (.fail, .version)
  else if dc == some .pass then some (.pass, .candidate)
  else if dv == some .pass then some (.pass, .version)
  else if dc == some .pending then some (.pending, .candidate)
  else if dv == some .pending then some (.pending, .version)
  else none

def entryEffVerdict (v : Verdicts) (by_ : CheckName) (e : Entry) : Option Decision :=
  effVerdict v by_ (e.cand.map (·.commit)) (entryVersion e.kind)

/-- First required check that says `fail` on the entry's candidate or version. -/
def firstFail (req : List CheckName) (v : Verdicts) (e : Entry) : Option CheckName :=
  req.find? fun by_ => entryEffVerdict v by_ e == some .fail

/-- Whether every required check says `pass` on the entry's candidate or version (and none fails). -/
def allPass (req : List CheckName) (v : Verdicts) (e : Entry) : Bool :=
  req.all fun by_ => entryEffVerdict v by_ e == some .pass

/-- Whether any required check says `fail` on the entry's version commit alone. -/
def hasVersionFail (req : List CheckName) (v : Verdicts) (k : EntryKind) : Bool :=
  match entryVersion k with
  | none    => false
  | some vc => req.any fun by_ => v by_ vc == some .fail

/-- Computed read-time state of an active entry: `waiting` if any required check's effective
verdict is `pending`, otherwise `queued`. -/
def computeActiveState (req : List CheckName) (v : Verdicts) (e : Entry) : ActiveState :=
  if req.any fun by_ => entryEffVerdict v by_ e == some .pending then .waiting else .queued

/-! ## Mainline, landing and verdict target helpers -/

/-- Commits strictly after `to` and up to `upto` on a newest-first chain (newest first). -/
def commitsBetween (to upto : Commit) (chain : List Commit) : List Commit :=
  (chain.dropWhile (· != upto)).takeWhile (· != to)

/-- Whether an external commit id is already on `chain`. -/
def hasExt (chain : List Commit) (eid : ExtId) : Bool :=
  chain.any fun
    | .ext id _ => id == eid
    | _         => false

/-- Live (unreverted) landings on main. -/
def liveLandings (s : State) : List LandingRec :=
  s.landings.filter fun l => !s.reverted.contains l.commit

/-- Whether `(c, v)` currently has a live (unreverted) landing on main. -/
def isLiveLanded (s : State) (c : ChangeId) (v : VerSeq) : Bool :=
  (liveLandings s).any fun l => l.change == c && l.ver == v

/-- Whether `c` has an active `land` entry or live landing with version strictly newer than `v`. -/
def hasNewerActiveOrLive (s : State) (c : ChangeId) (v : VerSeq) : Bool :=
  s.wanted.any (fun e => match e.kind with
    | .land c' v' => c' == c && decide (v < v')
    | _           => false) ||
  (liveLandings s).any (fun l => l.change == c && decide (v < l.ver))

/-- Whether `c` is currently an active entry's candidate commit. -/
def isActiveCand (s : State) (c : Commit) : Bool :=
  s.wanted.any fun e => e.cand.map (·.commit) == some c

/-- Whether a verdict for commit `c` should be stored in `s.verdicts`:
versions, main commits, and active candidates are kept; dead candidates and nonexistent
commits are accepted (`used = false`) without mutating `s.verdicts`. -/
def isVerdictTarget (s : State) (c : Commit) : Bool :=
  match c with
  | .ver _ _ => true
  | _        => s.dbChain.contains c || isActiveCand s c

/-- Whether commit `c` is referenced by any active entry's candidate or version (`used` flag). -/
def isUsedCommit (s : State) (c : Commit) : Bool :=
  s.wanted.any fun e =>
    e.cand.map (·.commit) == some c || entryVersion e.kind == some c

/-- Whether an ended entry already recorded an immediate non-landing end (`noop`, `conflict`,
or still-failing version `hook`) for `k` at the current `dbMain`. -/
def hasMatchingEnded (s : State) (k : EntryKind) : Bool :=
  s.outcomes.any fun o =>
    o.kind == k && o.mainAt == dbMain s &&
      match o.outcome with
      | .noop                => true
      | .rejected .conflict  => true
      | .rejected (.hook _)  => hasVersionFail s.required s.verdicts k
      | _                    => false

/-- Enqueue request payload (the three kinds of `enqueue` in `docs/plugins/kernel-interface/README.md`). -/
inductive EnqReq where
  | land (change : ChangeId) (ver : VerSeq)
  | revert (landing : Commit)
  | rollback (to : Commit) (expectMain : Commit)
deriving Repr, DecidableEq

/-- Adversary actions on QueueV3. -/
inductive Act where
  | enqueue (req : EnqReq) (at_ : Nat)
  | cancel (id : EntryId) (expectVer : Option VerSeq)
  | cancelChange (change : ChangeId)
  | verdict (by_ : CheckName) (commit : Commit) (dec : Option Decision)
  | advance (extId : ExtId) (expectMain : Option Commit)
  | setChecks (required : List CheckName)
  | reconcile
deriving Repr, DecidableEq

end QueueV3
