/-!
Messages in the new base (`aigit-agent-next/message`). A sender names the
session, possibly one of its subagents, so who needs a message is settled.
What is left is whether the base lets go of one it has accepted.

A reply is taken, refused, or `silent`: written, no receipt, and the session's
own record does not tell either. Recalled, replaced and expired messages are
the sender's wish and left out. `out` is everything that may have been read.
-/
namespace Notice.Base

structure Policy where
  /-- Waits for its session to come back. -/
  keep : Bool
  /-- Said again after a silent reply. -/
  again : Bool
  /-- What a finished subagent had left to do goes to its session. -/
  pass : Bool
  deriving DecidableEq, Repr

structure Msg where
  id : Nat
  session : Nat
  sub : Bool
  deriving DecidableEq, Repr

inductive Answer where
  | took | refused | silent
  deriving DecidableEq, Repr

inductive Action where
  | say (m : Msg)
  | offer (session : Nat) (sub : Bool) (a : Answer)
  | subEnd (session : Nat)
  | leave (session : Nat)
  deriving DecidableEq, Repr

structure State where
  asked : List Msg := []
  queue : List Msg := []
  shown : List Msg := []
  out : List Msg := []

def here (s : Nat) (sub : Bool) (m : Msg) : Bool := m.session == s && m.sub == sub

def up (s : Nat) (m : Msg) : Msg := if m.session = s then { m with sub := false } else m

def subEnd (p : Policy) (t : State) (s : Nat) : State :=
  { t with queue := if p.pass then t.queue.map (up s) else t.queue.filter (!here s true ·) }

def step (p : Policy) (t : State) : Action → State
  | .say m => { t with asked := m :: t.asked, queue := m :: t.queue }
  | .offer s b .took =>
      { t with queue := t.queue.filter (!here s b ·)
               shown := t.queue.filter (here s b) ++ t.shown
               out := t.queue.filter (here s b) ++ t.out }
  | .offer _ _ .refused => t
  | .offer s b .silent =>
      { t with queue := if p.again then t.queue else t.queue.filter (!here s b ·)
               out := t.queue.filter (here s b) ++ t.out }
  | .subEnd s => subEnd p t s
  | .leave s =>
      let t := subEnd p t s
      if p.keep then t else { t with queue := t.queue.filter (·.session != s) }

def run (p : Policy) (xs : List Action) : State := xs.foldl (step p) {}

def told (t : State) (m : Msg) : Prop := ∃ b, { m with sub := b } ∈ t.shown

/-- Whatever happened before, once the subagents are done one finished
    exchange with the session has said everything asked of it. -/
def Complete (p : Policy) : Prop :=
  ∀ xs m, m ∈ (run p xs).asked →
    told (step p (step p (run p xs) (.subEnd m.session)) (.offer m.session false .took)) m

def Safe (t : State) : Prop :=
  ∀ m ∈ t.asked, told t m ∨ ∃ b, { m with sub := b } ∈ t.queue

def full : Policy := ⟨true, true, true⟩

theorem subEnd_safe (t : State) (s : Nat) (h : Safe t) : Safe (subEnd full t s) := by
  intro m a
  rcases h m a with l | ⟨b, l⟩
  · exact .inl l
  · right
    by_cases e : m.session = s
    · exact ⟨false, by simp only [subEnd, full, ite_true]; exact List.mem_map.mpr ⟨_, l, by simp [up, e]⟩⟩
    · exact ⟨b, by simp only [subEnd, full, ite_true]; exact List.mem_map.mpr ⟨_, l, by simp [up, e]⟩⟩

theorem step_safe (t : State) (a : Action) (h : Safe t) : Safe (step full t a) := by
  cases a with
  | say m =>
    intro x a
    rcases List.mem_cons.mp a with rfl | a
    · exact .inr ⟨x.sub, by simp [step]⟩
    · rcases h x a with l | ⟨b, l⟩
      · exact .inl l
      · exact .inr ⟨b, by simp [step, l]⟩
  | subEnd s => exact subEnd_safe t s h
  | leave s => simpa [step, full] using subEnd_safe t s h
  | offer s b r =>
    cases r with
    | refused => exact h
    | silent => intro x a; simpa [step, full, told] using h x a
    | took =>
      intro x a
      rcases h x a with ⟨c, l⟩ | ⟨c, l⟩
      · exact .inl ⟨c, by simp [step, l]⟩
      · by_cases e : here s b { x with sub := c } = true
        · exact .inl ⟨c, by simp [step, l, e]⟩
        · exact .inr ⟨c, by simp [step, l, e]⟩

theorem run_safe (xs : List Action) : Safe (run full xs) := by
  suffices ∀ t, Safe t → Safe (xs.foldl (step full) t) from this {} (by intro _ a; simp at a)
  induction xs with
  | nil => exact fun _ h => h
  | cons a xs ih => exact fun t h => ih _ (step_safe t a h)

/-- A shortest history that loses message 0. -/
def breaks (p : Policy) : List Action :=
  if !p.keep then [.say ⟨0, 1, false⟩, .leave 1]
  else if !p.again then [.say ⟨0, 1, false⟩, .offer 1 false .silent]
  else [.say ⟨0, 1, true⟩]

/-- All three are needed, and together they are enough. -/
theorem complete_iff (p : Policy) : Complete p ↔ p = full := by
  constructor
  · intro h
    rcases p with ⟨a, b, c⟩
    have lost := h (breaks ⟨a, b, c⟩) ⟨0, 1, !(!a || !b)⟩
    cases a <;> cases b <;> cases c <;> first
      | rfl
      | (exfalso; revert lost
         simp [breaks, run, step, subEnd, up, here, told])
  · rintro rfl xs m a
    have safe := step_safe _ (.subEnd m.session) (run_safe xs) m a
    rcases safe with ⟨b, l⟩ | ⟨b, l⟩
    · exact ⟨b, List.mem_append_right _ l⟩
    · have b0 : b = false := by
        simp only [step, subEnd, full, ite_true, List.mem_map] at l
        obtain ⟨x, _, e⟩ := l
        have hs := congrArg Msg.session e
        have hb := congrArg Msg.sub e
        by_cases c : x.session = m.session
        · simpa [up, c] using hb.symm
        · simp [up, c] at hs
      subst b0
      exact ⟨false, by simp only [step]; exact List.mem_append_left _ (List.mem_filter.mpr ⟨l, by simp [here]⟩)⟩

/-- What the third step shipped with. -/
theorem shipped_loses : ¬ Complete ⟨false, false, false⟩ := by
  rw [complete_iff]; decide

/-! ## Nothing is said twice without a silent reply -/

def ids (ms : List Msg) : List Nat := ms.map (·.id)

def fresh : List Action → List Nat
  | [] => []
  | .say m :: xs => m.id :: fresh xs
  | _ :: xs => fresh xs

theorem split (q : List Msg) (f : Msg → Bool) (out : List Msg) :
    (ids (q.filter f ++ out ++ q.filter (!f ·))).Perm (ids (out ++ q)) := by
  apply List.Perm.map
  have a : (q.filter f ++ out ++ q.filter (!f ·)).Perm (out ++ (q.filter f ++ q.filter (!f ·))) := by
    rw [← List.append_assoc]; exact List.perm_append_comm.append_right _
  exact a.trans (List.Perm.append_left _ (List.filter_append_perm f q))

theorem up_ids (s : Nat) (q : List Msg) : ids (q.map (up s)) = ids q := by
  simp only [ids, List.map_map]
  apply List.map_congr_left
  intro m _
  simp only [Function.comp, up]; split <;> rfl

/-- A message is repeated only after a reply that got no answer at all. -/
theorem once (xs : List Action) (calm : ∀ s b, .offer s b .silent ∉ xs)
    (distinct : (fresh xs).Nodup) : (ids (run full xs).out).Nodup := by
  suffices ∀ t : State, (ids (t.out ++ t.queue) ++ fresh xs).Nodup →
      (ids (xs.foldl (step full) t).out).Nodup from
    this {} (by simpa [ids] using distinct)
  clear distinct
  induction xs with
  | nil =>
    intro t h
    simp only [fresh, List.append_nil, ids, List.map_append] at h
    exact (List.nodup_append.mp h).1
  | cons a xs ih =>
    have rest : ∀ s b, .offer s b .silent ∉ xs := fun s b m => calm s b (List.mem_cons_of_mem _ m)
    intro t h
    refine ih rest _ ?_
    cases a with
    | say m =>
      refine (List.Perm.nodup_iff ?_).mp h
      simp only [step, fresh, ids, List.map_append, List.map_cons, List.append_assoc]
      exact List.Perm.append_left _ List.perm_middle
    | subEnd s | leave s =>
      have e : ids (t.out ++ t.queue.map (up s)) = ids (t.out ++ t.queue) := by
        have u := up_ids s t.queue
        simp only [ids, List.map_append] at u ⊢
        rw [u]
      simpa only [step, subEnd, full, ite_true, fresh, e] using h
    | offer s b r =>
      cases r with
      | refused => exact h
      | silent => exact absurd (List.mem_cons_self ..) (calm s b)
      | took => exact (List.Perm.nodup_iff ((split t.queue (here s b) t.out).append_right _)).mpr h

end Notice.Base
