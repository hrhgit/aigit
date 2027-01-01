import AigitFormal.Notice.Complete

/-!
Every notice the program sends, read off the code of `8a987d3f` (`before`) and
off the repair that followed (`after`), judged by `complete_iff`. The flags are a reading of the code, not a proof about it.
`recorded` says the change's writer is on record. Commands that write files
often leave none, and the notice then went to whoever is active. Since the
repair it goes to the session whose command changed the file, else to the one
that set off the landing or check: related, but not proven to be the writer,
so `recorded` still counts it as unproven. `extends_`
says the host can keep a turn going when it is about to end.
-/
namespace Notice.Kinds
open Notice.Complete

structure Row where
  name : String
  /-- Only matters to a session that uses the file again. -/
  onUse : Bool := false
  kind : Kind
  deriving Repr

def Row.complete (r : Row) : Bool := if r.onUse then holds r.kind else sound r.kind

/-- Requests are written back as said after a receipt and handed over when the
    turn ends. Plain notes are settled before the host has written them. -/
def request : Kind := {}
def note : Kind := { confirmed := false }

def before (recorded extends_ : Bool) : List Row := [
  -- aigit-agent, requests
  ⟨"main-conflict", false, { request with addressed := recorded }⟩,
  ⟨"land-failed", false, { request with addressed := recorded }⟩,
  ⟨"publish-failed", false, request⟩,
  ⟨"overwrote", false, request⟩,
  ⟨"reverted", false, { request with addressed := false }⟩,
  -- aigit-agent, plain notes
  ⟨"land-env", false, { note with addressed := recorded, reaches := extends_, always := false }⟩,
  ⟨"queue-alarm", false, { note with addressed := recorded, reaches := false, always := false }⟩,
  ⟨"check-failed", false, { note with addressed := recorded, reaches := false, always := false, carried := false }⟩,
  ⟨"check-review", false, { confirmed := false }⟩,
  ⟨"main-checkout-write", false, { confirmed := false, kept := false }⟩,
  -- aigit-agent, about a file in use
  ⟨"caught-up", true, { confirmed := false }⟩,
  ⟨"peer", true, { addressed := recorded, confirmed := false }⟩,
  ⟨"source", true, { always := false, confirmed := false, carried := false }⟩,
  -- other plugins
  ⟨"card-report", false, { request with kept := false }⟩,
  ⟨"card-edit", false, request⟩,
  ⟨"card-say", false, request⟩,
  ⟨"message", false, request⟩,
  ⟨"repair-author", false, request⟩,
  ⟨"test-failed", false, { request with addressed := recorded }⟩,
  ⟨"tests-gone", false, { note with addressed := recorded, reaches := extends_ }⟩,
  ⟨"crosscheck", false, { request with addressed := recorded }⟩,
  ⟨"crosscheck-note", false, { note with addressed := recorded, reaches := extends_ }⟩,
  ⟨"bigfile", false, { request with addressed := recorded }⟩,
  ⟨"bigfile-note", false, { note with addressed := recorded, reaches := extends_ }⟩,
  ⟨"park", false, { request with addressed := recorded }⟩,
  ⟨"issue-candidates", false, { request with addressed := recorded }⟩]

/-- After the repair: every reply is confirmed, reports wait for an ended sender, unsaid notes come at the start
    of the next turn, none is skipped for lack of files. What is left needs a
    decision or a change elsewhere. -/
def after (recorded : Bool) : List Row := (before recorded true).map fun r =>
  match r.name with
  -- Goes to the session that landed it and waits for it there. Whoever touches
  -- the files meanwhile is told apart from that.
  | "reverted" => { r with kind := { addressed := recorded } }
  | "source" => { r with kind := { always := false } }
  | _ => { r with kind := { addressed := r.kind.addressed } }

def names (rows : List Row) (complete : Bool) : List String :=
  (rows.filter fun r => r.complete == complete).map (·.name)

/-- Even with every writer on record and a host that extends turns these lost
    notices. -/
theorem lossy_before : names (before true true) false =
    ["reverted", "land-env", "queue-alarm", "check-failed", "check-review",
     "main-checkout-write", "caught-up", "peer", "source", "card-report", "tests-gone",
     "crosscheck-note", "bigfile-note"] := by
  decide

/-- What the repair leaves open. -/
theorem lossy_after : names (after true) false = ["source"] := by
  decide

/-- Without a recorded writer only the ones sent to a named session hold. -/
theorem safe_unrecorded : names (before false true) true =
    ["publish-failed", "overwrote", "card-edit", "card-say", "message", "repair-author"] := by
  decide

theorem safe_unrecorded_after : names (after false) true =
    ["publish-failed", "overwrote", "check-review", "main-checkout-write", "caught-up",
     "card-report", "card-edit", "card-say", "message", "repair-author"] := by
  decide

/-- What each kind has to gain. Facts about a file need not reach the turn end. -/
def repaired (r : Row) : Row :=
  { r with kind := { addressed := true, always := true, confirmed := true, carried := true,
                     kept := true, reaches := !r.onUse || r.kind.reaches } }

/-- With that, no kind in the list loses anything, whatever the history. -/
theorem all_repaired (recorded extends_ : Bool) (r : Row) (_ : r ∈ before recorded extends_) :
    if r.onUse then CompleteOnUse (repaired r).kind else Complete (repaired r).kind := by
  by_cases u : r.onUse = true
  · rw [ite_eq_left u]; exact (complete_on_use_iff _).mpr (by simp [holds, repaired])
  · rw [ite_eq_right u]; exact (complete_iff _).mpr (by simp [holds, sound, repaired, u])

/-- For every lossy kind there is a history that loses a notice. -/
theorem lossy_has_history (r : Row) (bad : r.complete = false) :
    ∃ xs, owed two (run two r.kind xs) 0 1 ∧
      (0, 1) ∉ (step two r.kind (run two r.kind xs)
        (if r.onUse then .touch 1 true else .turnEnd 1 true)).shown := by
  refine ⟨breaks r.kind, ?_⟩
  by_cases u : r.onUse = true
  · simp only [Row.complete, u, ite_true] at bad
    rw [ite_eq_left u]; exact lost_refutes _ _ _ 0 (breaks_on_use _ bad)
  · simp only [Row.complete, u] at bad
    rw [ite_eq_right u]; exact lost_refutes _ _ _ 0 (breaks_at_end _ (by simpa using bad))

end Notice.Kinds
