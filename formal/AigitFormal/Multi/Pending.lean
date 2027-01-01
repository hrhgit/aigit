import AigitFormal.Multi.Coalesce
import AigitFormal.Multi.Ready
import AigitFormal.Background

/-!
Proposed replacement for a queue of frames from a single journal. Only the
target index is volatile. The applied cursor is durable together with its
effects. This is NOT valid for a mutable ref without an exact, recoverable
record of all obligations. The verified payloads are not stored in the slot.
-/
namespace Multi.Pending
open Coalesce

structure Slot (S : Type) where
  saved : Receiver S
  target : Nat

variable {E S : Type} (apply : S → E → S) (initial : S) (journal : List E) (owner : Nat)

def Valid (s : Slot S) :=
  Expected apply initial journal s.saved ∧
  s.saved.cursor ≤ s.target ∧ s.target ≤ journal.length

/-- Reader work: validate the link against the previous *accepted* position.
    Never run an application effect here, even for a complete frame. -/
def offer (last : Nat) (s : Slot S) (f : Frame) : Slot S :=
  if f.owner = owner ∧ f.verified ∧ f.base = s.target ∧
      s.target < f.through ∧ f.through ≤ last then {s with target := f.through}
  else s

/-- One worker grant, processing at most width consecutive obligations. -/
def grant (width : Nat) (s : Slot S) : Slot S :=
  {s with saved := advance apply journal s.saved (min s.target (s.saved.cursor + width))}

def restart (s : Slot S) := {s with target := s.saved.cursor}

/-- Only for comparing against immediate, ordered application. -/
def finish (s : Slot S) := advance apply journal s.saved s.target

theorem reader (s : Slot S) (ok : Valid apply initial journal s) (f : Frame) :
    let t := offer owner journal.length s f
    t.saved = s.saved ∧ s.target ≤ t.target ∧
    finish apply journal t = receive apply journal owner (finish apply journal s) f := by
  intro t
  obtain ⟨expected, before, bound⟩ := ok
  have prev : Expected apply initial journal (finish apply journal s) := by
    rw [finish, prefix_effects apply initial journal _ expected _ before]
    exact ⟨bound, rfl⟩
  unfold receive
  change _ ∧ _ ∧ _ = if f.verified ∧ f.owner = owner ∧ f.base = s.target ∧
      s.target < f.through ∧ f.through ≤ journal.length then _ else _
  split
  · rename_i accepted
    obtain ⟨valid, id, base, newer, enough⟩ := accepted
    have hit : t = {s with target := f.through} := by simp [t, offer, valid, id, base, newer, enough]
    refine ⟨by rw [hit], Nat.le_trans (Nat.le_of_lt newer) (by rw [hit]; exact Nat.le_refl _), ?_⟩
    rw [hit, prefix_effects apply initial journal _ prev _ (Nat.le_of_lt newer)]
    exact prefix_effects apply initial journal _ expected _ (Nat.le_trans before (Nat.le_of_lt newer))
  · have miss : t = s := by unfold t offer; split <;> grind
    rw [miss]
    exact ⟨rfl, Nat.le_refl _, rfl⟩

theorem worker (s : Slot S) (ok : Valid apply initial journal s) (width : Nat) :
    let t := grant apply journal width s
    Valid apply initial journal t ∧ finish apply journal t = finish apply journal s ∧
    t.saved.cursor - s.saved.cursor = min width (s.target - s.saved.cursor) := by
  obtain ⟨expected, before, bound⟩ := ok
  let n := min s.target (s.saved.cursor + width)
  have le : s.saved.cursor ≤ n := by unfold n; omega
  have capped : n ≤ s.target := Nat.min_le_left _ _
  have next : Expected apply initial journal (advance apply journal s.saved n) := by
    rw [prefix_effects apply initial journal _ expected n le]
    exact ⟨by dsimp; omega, rfl⟩
  refine ⟨⟨next, capped, bound⟩, ?_, ?_⟩
  · simp only [finish, grant]
    rw [prefix_effects apply initial journal _ next _ capped,
        prefix_effects apply initial journal _ expected _ before]
  · simp only [grant, advance]
    omega

inductive Action where
  | batch (f : Frame)
  | work
  | idle
  | crash
  deriving DecidableEq, Repr

variable (width : Nat)

def step (s : Slot S) : Action → Slot S
  | .batch f => offer owner journal.length s f
  | .work => grant apply journal width s
  | .idle => s
  | .crash => restart s

theorem preserves (s : Slot S) (ok : Valid apply initial journal s) (a : Action) :
    let t := step apply journal owner width s a
    Valid apply initial journal t ∧ s.saved.cursor ≤ t.saved.cursor := by
  obtain ⟨expected, before, bound⟩ := ok
  cases a with
  | batch f =>
    simp only [step, offer]
    split <;> refine ⟨⟨expected, ?_, ?_⟩, Nat.le_refl _⟩ <;> (try simp) <;> omega
  | work =>
    refine ⟨(worker apply initial journal s ⟨expected, before, bound⟩ width).1, ?_⟩
    simp only [step, grant, advance]
    omega
  | crash => exact ⟨⟨expected, Nat.le_refl _, expected.1⟩, Nat.le_refl _⟩
  | idle => exact ⟨⟨expected, before, bound⟩, Nat.le_refl _⟩

def run (s : Slot S) (xs : List Action) := xs.foldl (step apply journal owner width) s

theorem audit (s : Slot S) (ok : Valid apply initial journal s) (xs : List Action) :
    let t := run apply journal owner width s xs
    Valid apply initial journal t ∧ s.saved.cursor ≤ t.saved.cursor := by
  induction xs generalizing s with
  | nil => exact ⟨ok, Nat.le_refl _⟩
  | cons a _ ih =>
    obtain ⟨valid, le⟩ := preserves apply initial journal owner width s ok a
    obtain ⟨next, more⟩ := ih _ valid
    exact ⟨next, Nat.le_trans le more⟩

/-- After any partial, repeated, interrupted or stale transfers, reconnect
    from the saved position. A full reconciliation recovers every effect. -/
theorem recover (s : Slot S) (ok : Valid apply initial journal s) (xs : List Action) :
    let t := run apply journal owner width s xs
    let f : Frame := ⟨owner, t.saved.cursor, journal.length, true⟩
    let u := offer owner journal.length (restart t) f
    u.saved = t.saved ∧ u.target = journal.length ∧
      finish apply journal u = ⟨journal.length, journal.foldl apply initial⟩ := by
  intro t f u
  have good : Valid apply initial journal t := (audit apply initial journal owner width s ok xs).1
  have saved : u.saved = t.saved :=
    (reader apply initial journal owner (restart t) ⟨good.1, Nat.le_refl _, good.1.1⟩ f).1
  have bound := good.1.1
  have target : u.target = journal.length := by
    simp [u, f, offer, restart]
    split <;> simp <;> omega
  refine ⟨saved, target, ?_⟩
  rw [finish, saved, target, prefix_effects apply initial journal _ good.1 _ bound, List.take_length]

def frames (xs : List Action) :=
  xs.filterMap fun a => match a with
    | .batch f => some f
    | _ => none

/-- No crash in this segment. Insert worker grants anywhere, including
    between receiving two consecutive frames. On draining, the result agrees
    with immediately applying every frame in order (even for non-idempotent
    effects). Unverified frames and wrong bases cannot skip the checks. -/
theorem same (s : Slot S) (ok : Valid apply initial journal s) (xs : List Action)
    (up : .crash ∉ xs) :
    finish apply journal (run apply journal owner width s xs) =
      (frames xs).foldl (receive apply journal owner) (finish apply journal s) := by
  induction xs generalizing s with
  | nil => rfl
  | cons a xs ih =>
    simp only [List.mem_cons, not_or] at up
    rw [show run apply journal owner width s (a :: xs) =
      run apply journal owner width (step apply journal owner width s a) xs from rfl,
      ih _ (preserves apply initial journal owner width _ ok _).1 up.2]
    cases a with
    | crash => exact False.elim (up.1 rfl)
    | work => simp [step, (worker apply initial journal _ ok width).2.1, frames]
    | idle => simp [step, frames]
    | batch f =>
      simp [step, (reader apply initial journal owner _ ok f).2.2, frames]

/-- Later arrivals, even a never-ending series of them, cannot increase the
    number of grants needed to process a previously verified prefix. -/
theorem debt (s : Slot S) (xs : List Action) (up : .crash ∉ xs)
    (v : Nat) (ready : v ≤ s.target) :
    v - (run apply journal owner width s xs).saved.cursor =
      v - s.saved.cursor - xs.count .work * width := by
  induction xs generalizing s with
  | nil => simp [run]
  | cons a xs ih =>
    simp only [List.mem_cons, not_or] at up
    change v - (run apply journal owner width (step apply journal owner width s a) xs).saved.cursor = _
    cases a with
    | crash => exact False.elim (up.1 rfl)
    | idle => simpa [step] using ih s up.2 ready
    | work =>
      rw [ih (step apply journal owner width s .work) up.2 ready]
      simp [Nat.succ_mul, step, grant, advance]
      omega
    | batch f =>
      simp only [step, offer]
      split
      · rw [ih _ up.2 (by dsimp; omega)]
        simp
      · rw [ih _ up.2 ready]
        simp

theorem optimum (s : Slot S) (xs : List Action) (up : .crash ∉ xs)
    (v : Nat) (ready : v ≤ s.target) (positive : 0 < width) :
    let n := xs.count .work
    let todo := v - s.saved.cursor
    (v ≤ (run apply journal owner width s xs).saved.cursor ↔
      (todo + width - 1) / width ≤ n) ∧
    (∀ k, Background.Fits todo k width → (todo + width - 1) / width ≤ k) := by
  intro n todo
  constructor
  · rw [← Background.required_processes _ _ _ positive, Background.fits_iff,
        ← Nat.sub_eq_zero_iff_le, debt apply journal owner width _ _ up v ready]
    exact Nat.sub_eq_zero_iff_le
  · exact fun k => (Background.required_processes _ k _ positive).mp

/-- Turn the grant count into a deadline for a shared dispatcher. The
    source requeues on becoming ready or leaving a grant with work pending.
    Later frames may arrive between any two grants. -/
theorem deadline (w : Ready.Wakes) (keys : List Nat) (bounded : ∀ i, w i ⊆ keys)
    (key start : Nat) (path : Nat → Slot S) (plan : Nat → Action)
    (valid : Valid apply initial journal (path start))
    (up : ∀ i ≥ start, plan i ≠ .crash)
    (exec : ∀ i ≥ start, path (i+1) = step apply journal owner width (path i) (plan i))
    (latched : Ready.Latches w key start (fun t => (path t).saved.cursor < (path t).target))
    (service : ∀ i ≥ start, (Ready.queue w i).head? = some key → plan i = .work)
    (t : Nat) (online : start ≤ t) (v : Nat) (ready : v ≤ (path t).target)
    (grants : Nat) (enough : v - (path t).saved.cursor ≤ grants * width) :
    v ≤ (path (t + grants * keys.length)).saved.cursor := by
  have good (i : Nat) (h : start ≤ i) : Valid apply initial journal (path i) := by
    induction h with
    | refl => exact valid
    | @step j hj ih =>
      rw [exec j hj]
      exact (preserves apply initial journal owner width _ ih _).1
  have grow (i j : Nat) (h : start ≤ i) (le : i ≤ j) :
      (path i).saved.cursor ≤ (path j).saved.cursor ∧ (path i).target ≤ (path j).target := by
    induction le with
    | refl => exact ⟨Nat.le_refl _, Nat.le_refl _⟩
    | @step k hk ih =>
      have after := Nat.le_trans h hk
      rw [exec k after]
      refine ⟨Nat.le_trans ih.1 (preserves apply initial journal owner width _ (good k after) _).2,
        Nat.le_trans ih.2 ?_⟩
      cases eq : plan k with
      | crash => exact False.elim (up k after eq)
      | work => exact Nat.le_refl _
      | idle => exact Nat.le_refl _
      | batch f => exact (reader apply initial journal owner _ (good k after) f).2.1
  induction grants generalizing t with
  | zero => simpa using (Nat.sub_eq_zero_iff_le.mp (Nat.eq_zero_of_le_zero
      (by simpa only [Nat.zero_mul] using enough)))
  | succ grants ih =>
    by_cases done : v ≤ (path t).saved.cursor
    · exact Nat.le_trans done (grow t _ online (Nat.le_add_right _ _)).1
    have mem := Ready.stays w key start _ latched online (by omega)
    obtain ⟨u, after, due, head⟩ := Ready.wait_bound w keys bounded key t mem
    have hu := Nat.le_trans online after
    have prev := grow t u online after
    have next := grow (u+1) (t + keys.length) (Nat.le.step hu) due
    rw [exec u hu, service u hu head] at next
    simp only [step, grant, advance] at next
    rw [Nat.succ_mul] at enough ⊢
    rw [show t + (grants * keys.length + keys.length) =
          t + keys.length + grants * keys.length by omega]
    apply ih (t + keys.length) (by omega) (by omega)
    omega

/-- Four receipts, two grants of two, or a crash after one grant followed
    by a fresh link from the durable cursor. The effect order is observable. -/
theorem four :
    let log := [11, 12, 13, 14]
    let append := fun (xs : List Nat) x => xs ++ [x]
    let s : Slot (List Nat) := ⟨⟨0, []⟩, 0⟩
    let full := run append log 1 2 s ((List.range 4).map fun i => .batch ⟨1,i,i+1,true⟩)
    let half := grant append log 2 full
    let resumed := offer 1 log.length (restart half) ⟨1,2,4,true⟩
    full.saved.result = [] ∧ full.target = 4 ∧ half.saved.result = [11,12] ∧
    (grant append log 2 half).saved.result = log ∧
    (grant append log 2 resumed).saved.result = log := by decide

end Multi.Pending
