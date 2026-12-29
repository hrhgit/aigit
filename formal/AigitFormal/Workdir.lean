import AigitFormal.Workdir.Safety
import Lean.Data.Json

/-! Executable fixtures for crates/aigit/tests/workdir_golden.rs. A peer lands
    two new files in one commit. The tracked paths project away unrelated g.txt.
    The independent checkout gets the very same bytes without starting sync. -/
namespace Workdir
open Lean (Json toJson)

namespace Replay

inductive Phase where
  | merge_before_files | merge_files | merge_index | ref_recorded | merge_head | independent
  deriving DecidableEq, Lean.ToJson

inductive Action where
  | commitAll | commitX | commitY | unrelated | localCommit | localEdits
  | resetSoft | restoreBoth | checkGap | interruptJoin | publish
  deriving Lean.ToJson

def empty : Tree := fun _ => none

def peer : Tree
  | "x" => some "peer-x"
  | "y" => some "peer-y"
  | _ => none

def plan (phase : Phase) : Plan :=
  let delta := Change.mk ["x", "y"] empty peer
  let staged := phase == .merge_index || phase == .ref_recorded || phase == .merge_head
  ⟨1, delta, delta, if staged then delta else ⟨[], empty, empty⟩, staged⟩

def start : Tip := ⟨0, empty, true, true, false, []⟩

def initial : Phase → Scene
  | .merge_before_files => ⟨start, empty, empty, .writing, []⟩
  | .merge_files => ⟨start, peer, empty, .writing, []⟩
  | .merge_index => ⟨start, peer, peer, .writing, []⟩
  | .ref_recorded => ⟨start, peer, peer, .pending, []⟩
  | .merge_head => ⟨⟨1, peer, false, true, true, [⟨empty, peer⟩]⟩, peer, peer, .applied, []⟩
  | .independent => ⟨start, peer, peer, .clear, []⟩

def put (tree : Tree) (path : Path) (value : Entry) : Tree :=
  fun x => if x = path then value else tree x

def commit (s : Scene) (tree : Tree) : Scene :=
  let later := s.tip.later ++ [⟨s.tip.tree, tree⟩]
  { s with tip := { s.tip with id := s.tip.id + 2, tree, later, atStart := false } }

def step (p : Plan) (s : Scene) : Action → Scene
  | .commitAll => commit s s.index
  | .commitX => commit s (put s.tip.tree "x" (s.index "x"))
  | .commitY => commit s (put s.tip.tree "y" (s.index "y"))
  | .unrelated => commit s s.tip.tree
  | .localCommit =>
    let tree := put s.index "x" (some "committed")
    commit {s with files := tree, index := tree} tree
  | .localEdits => {s with files := put s.files "x" (some "edited"),
                           index := put s.index "x" (some "staged")}
  | .resetSoft => {s with tip := start, log := .pending}
  | .restoreBoth => {s with files := empty, index := empty}
  | .checkGap => s
  | .interruptJoin => recover p s (.interrupted [])
  | .publish => recover p s .finish

/-- Two commits eventually contain the same bytes as one full receipt.
    Accepting by the latest tree alone would join the partial commit too. -/
theorem partial_then_complete_counterexample :
    let p := plan .merge_index
    let s := initial .merge_index
    let full := step p s .commitAll
    let split := step p (step p s .commitX) .commitY
    full.tip.tree "x" = split.tip.tree "x" ∧ full.tip.tree "y" = split.tip.tree "y" ∧
    verdict p full = .received ∧ verdict p split = .unsettled := by decide

def label : Verdict → String
  | .done => "done"
  | .notStarted => "not_started"
  | .received => "received"
  | .undone => "undone"
  | .unsettled => "unsettled"

def pair (t : Tree) : Json := toJson [t "x", t "y"]

def observe (p : Plan) (s : Scene) : Json :=
  Json.mkObj [
    ("verdict", if s.log = .clear then .null else toJson (label (verdict p s))),
    ("sample", toJson (sample p s).isSome), ("joined", toJson s.joins.length),
    ("peer", toJson (containsTarget p s)), ("head", pair s.tip.tree),
    ("staged", pair s.index), ("disk", pair s.files)]

def trace (name : String) (phase : Phase) (actions : List Action) (revert := false) : Json :=
  let p := plan phase
  let startScene := initial phase
  let (last, steps) := actions.foldl (fun (s, rows) a =>
    let next := step p s a
    (next, rows.push (Json.mkObj [("op", toJson a), ("after", observe p next)])))
      (startScene, #[])
  let afterRevert := if revert then
      match revertAt p last "x", revertAt p last "y" with
      | some x, some y => toJson [x, y]
      | _, _ => toJson "conflict"
    else .null
  Json.mkObj [ ("name", toJson name), ("phase", toJson phase),
               ("initial", observe p startScene), ("steps", .arr steps),
               ("after_revert", afterRevert) ]

end Replay
open Replay

def golden : Json := .arr #[
  trace "before-files" .merge_before_files [.publish],
  trace "local-overwrite" .merge_files [.localEdits, .publish],
  trace "commit-elsewhere" .merge_index [.unrelated, .publish, .publish],
  trace "half-commit" .merge_index [.commitX, .checkGap, .publish, .commitY, .publish],
  trace "join-retry" .merge_index [.commitAll, .localCommit, .localEdits,
                                   .interruptJoin, .interruptJoin, .publish, .publish],
  trace "ref-intent" .ref_recorded [.publish],
  trace "ref-followed" .merge_head [.localCommit, .localEdits, .publish],
  trace "back-at-base" .merge_head [.resetSoft, .publish, .restoreBoth, .publish],
  trace "received-revert" .merge_index [.commitAll, .publish] true,
  trace "independent-revert" .independent [.commitAll, .publish] true ]

end Workdir
