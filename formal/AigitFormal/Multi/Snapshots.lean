import AigitFormal.Multi.Exchange
import AigitFormal.Multi.Transfer

/-!
Only final draft visibility, for a given owner and change. A sheet is complete.
The base in this projection includes prerequisites for interpreting a close.
Side effects such as a reminder or a request to save an older draft belong
to the separate obligation stream and are not replaceable draft data.
-/
namespace Multi.Snapshots
open Exchange

structure View where
  latest : Sheet
  visible : Option Nat
  deriving DecidableEq, Repr

structure Offer where
  source : Nat
  verified : Bool
  sheet : Option Sheet
  deriving DecidableEq, Repr

def receive (owner known : Nat) (closed : Bool) (s : View) (o : Offer) : View :=
  if o.verified ∧ o.source = owner then
    let next := accept s.latest o.sheet
    if s.latest.seq < next.seq then ⟨next, deliver known s.visible next closed⟩ else s
  else s

theorem ignored (owner known : Nat) (closed : Bool) (s : View) (o : Offer)
    (bad : o.source ≠ owner ∨ o.verified = false ∨ o.sheet = none ∨
      ∃ x, o.sheet = some x ∧ x.seq ≤ s.latest.seq) :
    receive owner known closed s o = s := by
  unfold receive
  cases h : o.sheet <;> simp [accept, h] at * <;> grind

def offer (owner : Nat) (s : Sheet) : Offer := ⟨owner, true, some s⟩

theorem fresh (owner known : Nat) (closed : Bool) (s : View) (x : Sheet)
    (newer : s.latest.seq < x.seq) :
    receive owner known closed s (offer owner x) =
      ⟨x, deliver known s.visible x closed⟩ := by
  simp [receive, offer, newest _ _ newer, newer]

def run (owner known : Nat) (closed : Bool) (s : View) (xs : List Sheet) :=
  xs.foldl (fun v x => receive owner known closed v (offer owner x)) s

theorem below (owner known : Nat) (closed : Bool) (s : View) (xs : List Sheet)
    (n : Nat) (before : s.latest.seq < n) (bound : ∀ x ∈ xs, x.seq < n) :
    (run owner known closed s xs).latest.seq < n := by
  induction xs generalizing s with
  | nil => exact before
  | cons x xs ih =>
    apply ih _ _ (fun y hy => bound y (List.mem_cons_of_mem _ hy))
    change (receive owner known closed s (offer owner x)).latest.seq < n
    rcases Nat.lt_or_ge s.latest.seq x.seq with lt | le
    · rw [fresh _ _ _ _ _ lt]
      exact bound x (by simp)
    · rw [ignored _ _ _ _ (offer owner x) (.inr (.inr (.inr ⟨x, rfl, le⟩)))]
      exact before

theorem no_regress (owner known : Nat) (closed : Bool) (s : View) (xs : List Sheet)
    (stale : ∀ x ∈ xs, x.seq ≤ s.latest.seq) : run owner known closed s xs = s := by
  induction xs with
  | nil => rfl
  | cons x xs ih =>
    change run _ _ _ (receive _ _ _ _ _) _ = _
    rw [ignored _ _ _ _ _ (.inr (.inr (.inr ⟨x, rfl, stale x (by simp)⟩)))]
    exact ih (fun y hy => stale y (List.mem_cons_of_mem _ hy))

/-- Take the first occurrence of the maximum sequence. Prior versions may
    come in any order. Equal numbers must identify the same owner's sheet. -/
theorem latest_only (owner known : Nat) (closed : Bool) (s : View)
    (before after : List Sheet) (last : Sheet) (newer : s.latest.seq < last.seq)
    (early : ∀ x ∈ before, x.seq < last.seq) (late' : ∀ x ∈ after, x.seq ≤ last.seq)
    (ready : last.base ≤ known) (active : last.paused = false) :
    run owner known closed s (before ++ last :: after) =
      receive owner known closed s (offer owner last) := by
  have lt := below owner known closed s before last.seq newer early
  unfold run
  rw [List.foldl_append, List.foldl_cons]
  unfold run at lt
  rw [fresh _ _ _ _ _ lt, fresh _ _ _ _ _ newer]
  simp only [deliver, active, Bool.not_false, decide_eq_true ready, Bool.and_self, ↓reduceIte]
  exact no_regress _ _ _ _ after late'

/-- If the maximum cannot replace the current draft, earlier visibility
    matters. It becomes replaceable once an active sheet's base is known. -/
private def initial : View := ⟨⟨0, some 10, 0, false⟩, some 10⟩
private def edited : Sheet := ⟨1, some 11, 0, false⟩

theorem paused_gap :
    let pause : Sheet := ⟨2, none, 0, true⟩
    (run 1 0 false initial [edited, pause]).visible = some 11 ∧
    (run 1 0 false initial [pause]).visible = some 10 := by decide

theorem base_gap :
    let later : Sheet := ⟨2, some 12, 1, false⟩
    (run 1 0 false initial [edited, later]).visible = some 11 ∧
    (run 1 0 false initial [later]).visible = some 10 ∧
    (run 1 1 false initial [edited, later]) = run 1 1 false initial [later] := by decide

/-- Rechecking a pending sheet does not require a higher sequence. -/
def recheck (known : Nat) (closed : Bool) (s : View) : View :=
  { s with visible := deliver known s.visible s.latest closed }

theorem ready_later (known : Nat) (s : View)
    (ready : s.latest.base ≤ known) (active : s.latest.paused = false) :
    (recheck known false s).visible = s.latest.version ∧
    (recheck known true s).visible = none := by simp [recheck, deliver, ready, active]

/-- Pending handoffs on one source machine. A key is (card, generation),
    not the shared commit. A generation is never reused. -/
abbrev Ticket := Nat × Nat
abbrev Pins := List (Ticket × Nat)

def release (done : List Ticket) (pins : Pins) :=
  pins.filter fun p => decide (p.1 ∉ done)

def commits (pins : Pins) := pins.map Prod.snd

theorem last_pin (pins : Pins) (done : List Ticket) (id : Nat) :
    id ∈ commits (release done pins) ↔ ∃ k, (k, id) ∈ pins ∧ k ∉ done := by
  simp [commits, release, List.mem_map]

theorem late_release (pins : Pins) (done : List Ticket) (id card new : Nat)
    (pending : ((card, new), id) ∈ pins) (earlier : ∀ k ∈ done, k.1 = card → k.2 < new) :
    id ∈ commits (release done pins) := by
  refine (last_pin _ _ _).mpr ⟨(card, new), pending, ?_⟩
  exact fun mem => Nat.lt_irrefl _ (earlier _ mem rfl)

theorem still_required (pins : Pins) (done : List Ticket) (id : Nat) (known other : List Nat)
    (absent : id ∉ known) (unrelated : id ∉ other) :
    id ∈ Transfer.missing known (other ++ commits (release done pins)) ↔
      ∃ k, (k, id) ∈ pins ∧ k ∉ done := by
  simp [Transfer.required, last_pin, absent, unrelated]

theorem two_cards :
    let ps : Pins := [((4, 1), 8), ((5, 1), 8)]
    Transfer.missing [] (commits ps) = [8] ∧
    commits (release [(4, 1)] ps) = [8] ∧
    commits (release [(5, 1), (4, 1)] ps) = [] := by decide

end Multi.Snapshots
