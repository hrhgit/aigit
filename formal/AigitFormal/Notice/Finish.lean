/-!
What a dispatched session is asked to do when it is started again, and when a
report may be dropped. Plans are numbered by revision. Edits fall between two
attempts (an edit during one is delivered on its own). An attempt may be cut
after any of its steps, and an uncut one does exactly what it was asked.
-/
namespace Notice.Finish

structure Card where
  plan : Nat := 0
  /-- The plan revision the written result answers. -/
  result : Option Nat := none
  landed : Bool := false
  /-- The plan revision this session was given in full. -/
  knows : Option Nat := none
  deriving DecidableEq, Repr

/-- What starting an attempt does with a result already written. -/
inductive Rule where
  | clear | keep | checked
  deriving DecidableEq, Repr

def start (c : Card) : Rule → Card
  | .clear => { c with result := none }
  | .keep => c
  | .checked => if c.result = some c.plan then c else { c with result := none }

inductive Ask where
  | everything | landOnly
  deriving DecidableEq, Repr

/-- The short text is for a session that knows this plan and has answered it. -/
def askChecked (c : Card) : Ask :=
  if c.result = some c.plan ∧ c.knows = some c.plan then .landOnly else .everything

/-- The first proposal: short whenever some result had been written. -/
def askNaive (c : Card) : Ask := if c.result.isSome then .landOnly else .everything

/-- How far an attempt got. -/
inductive Cut where
  | before | told | wrote | done
  deriving DecidableEq, Repr

def work (c : Card) : Ask → Cut → Card
  | _, .before => c
  | .landOnly, .told | .landOnly, .wrote => c
  | .landOnly, .done => { c with landed := true }
  | .everything, .told => { c with knows := some c.plan }
  | .everything, .wrote => { c with knows := some c.plan, result := some c.plan }
  | .everything, .done =>
      { c with knows := some c.plan, result := some c.plan, landed := true }

def attempt (c : Card) (cut : Cut) : Card :=
  let s := start c .checked
  work s (askChecked s) cut

def good (c : Card) : Prop := c.result = some c.plan ∧ c.landed = true

instance (c : Card) : Decidable (good c) := inferInstanceAs (Decidable (_ ∧ _))

inductive Event where
  | edit | newSession | attempt (cut : Cut)

/-- New requirements are new work, so the card has to land again. -/
def step (c : Card) : Event → Card
  | .edit => { c with plan := c.plan + 1, landed := false }
  | .newSession => { c with knows := none }
  | .attempt cut => attempt c cut

def run (c : Card) (es : List Event) := es.foldl step c

/-- After any edits, cuts and changes of session, one uncut attempt finishes
    the card with a result for the current plan. -/
theorem recovers (c : Card) (es : List Event) : good (step (run c es) (.attempt .done)) := by
  generalize run c es = d
  by_cases r : d.result = some d.plan
  · by_cases k : d.knows = some d.plan <;>
      simp [step, attempt, start, askChecked, work, good, r, k]
  · simp [step, attempt, start, askChecked, work, good, r]

/-- The short text never goes to a session missing the plan or the result. -/
theorem short_is_enough (c : Card) (h : askChecked (start c .checked) = .landOnly) :
    c.result = some c.plan ∧ c.knows = some c.plan := by
  by_cases r : c.result = some c.plan
  · refine ⟨r, ?_⟩
    simp only [start, r, ite_true, askChecked] at h
    by_cases k : c.knows = some c.plan
    · exact k
    · simp [k] at h
  · simp [start, askChecked, r] at h

/-- A written result is asked for again only if the plan changed or the
    session is new to it. -/
theorem no_repeat (c : Card) (r : c.result = some c.plan) (k : c.knows = some c.plan) :
    askChecked (start c .checked) = .landOnly := by simp [start, askChecked, r, k]

def written : Card := { result := some 0, knows := some 0 }

/-- Starting clears the result today. A session that does only what the short
    text says then ends without one, and the card fails. -/
theorem naive_loses_result :
    let after := work (start written .clear) (askNaive written) .done
    after.landed = true ∧ after.result = none := by decide

/-- Keeping it blindly passes an old result off as the answer to a new plan. -/
theorem naive_keeps_old_result :
    let edited := step written .edit
    let after := work (start edited .keep) (askNaive edited) .done
    after.landed = true ∧ after.result = some 0 ∧ after.plan = 1 := by decide

/-! ## Dropping a report -/

/-- Revision `waiting` still has to be reported. `seen` is the revision the
    sender says it has read. -/
def ack (waiting seen : Option Nat) : Option Nat := if waiting = seen then none else waiting

theorem late_ack (new old : Nat) (h : new ≠ old) : ack (some new) (some old) = some new := by
  simp [ack, h]

/-- `aigit card show` cannot tell whether a filter hid the result. Dropping
    the report because the command ran either loses an unseen result or
    repeats a seen one. -/
theorem no_automatic_ack (drop : (ran : Bool) → Bool) :
    ¬ ∀ visible : Bool, drop true = visible := by
  intro h
  have a := h true
  have b := h false
  simp_all

end Notice.Finish
