/-!
# Recovery of one non-conflicting sync or follow

Projection of workdir/write/{step_verdict,recover_files,finalize}.rs. A tree entry
stands for an exact (mode, object) pair, or absence. Paths are independent (no
directory/file aliases). Git supplies the branch and ancestry facts, exact diffs
and the saved install witness. A guarded write that races is retried from fresh
facts. We model cuts between durable effects, including a subset of complete
file writes. Partial.lean refines the case of a single truncated file. We
assume atomic journal, ref and index replacement, and a trustworthy binding
between the step and the saved reflog stamp for interrupted fast-forwards.
-/
namespace Workdir

abbrev Path := String
abbrev Entry := Option String
abbrev Tree := Path → Entry

structure Change where
  paths : List Path
  before : Tree
  after : Tree

structure Plan where
  target : Nat
  peer : Change          -- changed between the commit base and the peer target
  files : Change         -- checkout writes, including any local contribution
  index : Change         -- real-index records, not necessarily all peer paths
  installed : Bool       -- no install-pending witness

structure Commit where
  parent : Tree
  tree : Tree

structure Tip where
  id : Nat
  tree : Tree
  atStart : Bool
  sameBranch : Bool      -- on the recorded branch with its ref at this HEAD
  containsTarget : Bool
  later : List Commit    -- first-parent successors oldest first, [] off that line

inductive Reflog where
  | missing | changed | unchanged
  deriving DecidableEq

/-- `writing` has no ref intent. `pending` names a planned fast-forward not on
    the recorded ref's first-parent line. `joining` refines this with a verified
    catch-up commit (unchanged tree, exact ordered parents and trailer).
    `applied` includes ordinary commits on top of the exact update. -/
inductive Log where
  | clear | writing | pending (stamp : Reflog) (otherFilesMatch : Bool)
  | joining (parent target : Nat) | applied
  deriving DecidableEq

structure Scene where
  tip : Tip
  files : Tree
  index : Tree
  log : Log
  joins : List (Nat × Nat) := []  -- recovery commits on top of the original tip

inductive Verdict where
  | done | received | notStarted | resume | undone | unsettled
  deriving DecidableEq, Repr

def containsTarget (p : Plan) (s : Scene) : Bool :=
  s.tip.containsTarget || s.joins.any (·.2 == p.target)

def firstTouch (p : Plan) (t : Tip) : Option Commit :=
  t.later.find? fun c =>
    (p.files.paths ++ p.index.paths).any fun x => c.parent x != c.tree x

/-- The first touching commit must actually change every staged entry, and
    must include peer paths already staged at their destination as well. -/
def complete (p : Plan) (c : Commit) : Bool :=
  !p.index.paths.isEmpty && p.installed &&
    p.index.paths.all (fun x => c.parent x != c.tree x && c.tree x == p.index.after x) &&
    p.peer.paths.all (fun x => p.index.paths.contains x || c.tree x == p.peer.after x)

def beforeMove (p : Plan) (s : Scene) : Verdict :=
  if containsTarget p s then .unsettled
  else if s.tip.atStart then .notStarted
  else match firstTouch p s.tip with
    | none => .notStarted
    | some c => if s.tip.sameBranch && complete p c then .received else .unsettled

def undone (p : Plan) (s : Scene) : Bool :=
  s.tip.sameBranch && s.tip.atStart &&
    p.files.paths.all (fun x => s.files x == p.files.before x) &&
    (p.index.paths ++ p.files.paths).all (fun x =>
      s.index x == if p.index.paths.contains x then p.index.before x else s.tip.tree x)

/-- The file comparison is over the entire worktree. OtherFilesMatch
    summarizes paths outside the diff. The real index need only match on
    the affected entries, including paths already staged at the target. -/
def ready (p : Plan) (s : Scene) (stamp : Reflog) (otherFilesMatch : Bool) :=
  s.tip.sameBranch && s.tip.atStart && stamp == .unchanged && otherFilesMatch && p.installed &&
    p.files.paths.all (fun x => s.files x == p.files.after x) &&
    (p.index.paths ++ p.peer.paths).all (fun x =>
      s.index x == if p.index.paths.contains x then p.index.after x else p.peer.after x)

def verdict (p : Plan) (s : Scene) : Verdict :=
  match s.log with
  | .clear | .applied => .done
  | .writing => beforeMove p s
  | .joining parent target =>
    if !s.tip.atStart && s.tip.sameBranch && parent == s.tip.id && target == p.target then
      .received
    else if undone p s then .undone else .unsettled
  | .pending stamp rest =>
    if ready p s stamp rest then .resume
    else if undone p s then .undone else .unsettled

/-- Compare each entry with the intended write, not with HEAD. -/
def undo (d : Change) (now : Tree) : Tree := fun x =>
  if x ∈ d.paths ∧ now x = d.after x then d.before x else now x

def rollback (p : Plan) (s : Scene) : Scene :=
  { s with files := undo p.files s.files,
           index := if p.installed then undo p.index s.index else s.index }

inductive Cut where
  | interrupted (written : List Path)  -- some files restored or join intent persisted
  | applied                      -- effects in place, journal not cleared
  | finish                       -- includes the final journal removal

def release (s : Scene) : Cut → Scene
  | .finish => { s with log := .clear }
  | _ => s

def resumedTip (p : Plan) : Tip :=
  ⟨p.target, p.peer.after, false, true, true, [⟨p.peer.before, p.peer.after⟩]⟩

def recover (p : Plan) (s : Scene) (cut : Cut) : Scene :=
  match verdict p s with
  | .unsettled => s
  | .done | .undone => release s cut
  | .resume => match cut with
    | .interrupted _ => s
    | _ => release {s with tip := resumedTip p, log := .applied} cut
  | .notStarted => match cut with
    | .interrupted xs => { s with files := fun x => if x ∈ xs then undo p.files s.files x else s.files x }
    | _ => release (rollback p s) cut
  | .received => match cut with
    | .interrupted _ => { s with log := .joining s.tip.id p.target }
    | _ => release { s with log := .applied, joins := (s.tip.id, p.target) :: s.joins } cut

def run (p : Plan) (s : Scene) (cuts : List Cut) : Scene :=
  cuts.foldl (recover p) s

/-- Background recording skips pending writes. Normal publication first
    attempts recovery, then samples relative to the resulting merge base. -/
def baseAt (p : Plan) (s : Scene) : Tree :=
  if containsTarget p s then p.peer.after else p.peer.before

def sample (p : Plan) (s : Scene) : Option (Tree × Tree) :=
  if s.log = .clear then some (baseAt p s, s.files) else none

def publish (p : Plan) (s : Scene) := sample p (recover p s .finish)

/-- Isolated peer revert after recovery, per path. The peer trunk has advanced
    exactly from peer.before to peer.after and back. A conflict yields none. -/
def revertAt (p : Plan) (s : Scene) (x : Path) : Option Entry :=
  let base := baseAt p s x
  let ours := s.files x
  let theirs := p.peer.before x
  if ours = base then some theirs
  else if theirs = base ∨ ours = theirs then some ours
  else none

end Workdir
