import Lean.Data.Json

/-! One regular, unfiltered file during rollback. The index entry before the
    checkout equals the original file in the replay. The file on disk can be
    a strict prefix (including zero bytes) in *either* write direction. The
    checked backup is a prerequisite to touching ambiguous bytes. -/
namespace Workdir.Partial
open Lean (Json toJson)

structure Plan where
  original : String
  incoming : String
  indexRecorded : Bool

structure State where
  disk : String
  staged : String
  expected : String    -- entry a rollback may replace, if still present
  restoring : Bool := false
  pending : Bool := true
  backups : List String := []
  deriving DecidableEq, Repr

inductive Cut where
  | before                  -- persisted rollback, Git has not started
  | prefix (bytes : String) -- interrupted Git write
  | finish
  deriving DecidableEq, Repr, Lean.ToJson

def shorter (bytes target : String) :=
  bytes != target && bytes.toUTF8.data.toList.isPrefixOf target.toUTF8.data.toList

def restore (p : Plan) (s : State) : Bool :=
  s.pending && s.disk != p.original &&
    (s.disk == s.expected ||
      if s.restoring then shorter s.disk p.original
      else !p.indexRecorded && shorter s.disk p.incoming)

/-- Without recording the direction a restart still checks the incoming
    bytes even when the interrupted writer was restoring the original. -/
def attempt (record : Bool) (p : Plan) (s : State) (cut : Cut) : State :=
  if !s.pending then s else
  let write := restore p s
  let saved := if write && s.disk != s.expected then s.disk :: s.backups else s.backups
  let ready := if record && write then
      {s with backups := saved, restoring := true, expected := s.disk}
    else {s with backups := saved}
  match cut with
  | .before => ready
  | .prefix bytes =>
    if write && shorter bytes p.original then {ready with disk := bytes} else ready
  | .finish =>
    { ready with
      pending := false
      disk := if write then p.original else s.disk
      staged := if p.indexRecorded && s.staged == p.incoming then p.original else s.staged }

def recoverable (p : Plan) (s : State) : Prop :=
  s.disk = p.original ∨ restore p s = true

private theorem step (p : Plan) (s : State) (cut : Cut) (h : recoverable p s) :
    recoverable p (attempt true p s cut) := by
  by_cases w : restore p s = true
  · have pending : s.pending = true := by simp [restore] at w; exact w.1.1
    cases cut <;> simp [attempt, pending, w, recoverable] <;>
      repeat' split <;> simp [restore] <;> grind
  · have done := h.resolve_right w
    cases cut <;> simp [attempt, w, recoverable, done] <;> split <;> simp [done]

/-- The final file is the original for arbitrarily many prefix cuts,
    assuming no external edits after the initial recoverable state. -/
theorem retry_restores (p : Plan) (s : State) (h : recoverable p s) (cuts : List Cut) :
    (attempt true p (cuts.foldl (attempt true p) s) .finish).disk = p.original := by
  induction cuts generalizing s with
  | nil =>
    simp only [List.foldl_nil, attempt]
    unfold recoverable restore at h
    simp [restore] at *
    grind
  | cons cut rest ih => exact ih _ (step p s cut h)

/-- A local edit which is neither the expected bytes nor a possible prefix
    survives. Ambiguous bytes must be backed up before they are replaced. -/
theorem edit_or_backup (p : Plan) (s : State) (cut : Cut) (h : s.disk ≠ s.expected) :
    let next := attempt true p s cut
    next.disk = s.disk ∨ s.disk ∈ next.backups := by
  cases cut <;> cases hw : restore p s <;> cases hp : s.pending <;> simp [attempt, h, hp, hw]
  split <;> simp

-- ASCII fixtures, so each split is also a byte boundary. The initial blob
-- matches Lab::new's f.txt, and the incoming blob is disjoint from it.
def original := "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n"
def incoming := "peer\n"
def staged : Plan := ⟨original, incoming, true⟩

def initial (p : Plan) (disk : String) : State :=
  { disk, staged := if p.indexRecorded then p.incoming else p.original, expected := p.incoming }

def allCuts : List Cut :=
  .before :: (List.range original.length).map (fun n => .prefix (original.take n).toString)

def firstLeak (record : Bool) : Option Cut :=
  let start := initial staged incoming
  allCuts.find? fun cut =>
    let stopped := attempt record staged start cut
    (attempt record staged stopped .finish).disk != original

theorem rollback_counterexample :
    (attempt false staged (initial staged incoming) .finish).disk = original ∧
    firstLeak false = some (.prefix "") := by decide

theorem no_prefix_leak : firstLeak true = none := by
  have h : recoverable staged (initial staged incoming) := by
    right
    decide
  have safe (cut : Cut) := retry_restores staged _ h [cut]
  simp only [List.foldl_cons, List.foldl_nil] at safe
  simp [firstLeak, List.find?_eq_none, safe, show staged.original = original from rfl]

/-- Select the counterexample found by Lean for real-program replay. -/
def trace (name : String) (p : Plan) (disk : String) (cuts : List Cut) : Json :=
  let start := initial p disk
  let (_, rows) := (cuts ++ [Cut.finish]).foldl (fun (s, rows) cut =>
    let next := attempt true p s cut
    (next, rows.push (Json.mkObj [ ("cut", toJson cut), ("disk", toJson next.disk),
      ("staged", toJson next.staged), ("pending", toJson next.pending),
      ("backups", toJson next.backups) ]))) (start, #[])
  Json.mkObj [("name", toJson name), ("phase", toJson "partial"),
    ("index", toJson p.indexRecorded), ("disk", toJson disk),
    ("incoming", toJson p.incoming), ("steps", .arr rows)]

def traces : Array Json :=
  let early := {staged with indexRecorded := false}
  #[trace "partial-forward" early "pe" [],
    trace "partial-user-edit" early "mine" [],
    trace "partial-after-index" staged "1" [],
    trace "partial-rollback" staged incoming (firstLeak false).toList,
    trace "partial-restart" early incoming [.prefix "1", .before, .prefix "1\n2"]]

end Workdir.Partial
