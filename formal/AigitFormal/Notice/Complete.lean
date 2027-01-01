/-!
One shape for every notice a directory owes its sessions. An occurrence `n`
is raised once, needed by the sessions `need n`, and may be resolved (the
conflict is gone, the file is back). `guess n` is whoever a notice without a
known recipient ends up with. Writing the queue is atomic with raising.

`ok` means the host took the reply. We assume that a session still working
reaches the end of a turn with a host that takes one reply, and that the fact
itself was observed. Reading and obeying are outside the model.
-/
namespace Notice.Complete

/-- What the delivery of one kind of notice guarantees. -/
structure Kind where
  /-- Sent to the sessions that need it, not to whoever comes first. -/
  addressed : Bool := true
  /-- Raised even when the files behind it cannot be listed. -/
  always : Bool := true
  /-- Counts as said only once the host took it. -/
  confirmed : Bool := true
  /-- A later notice never pushes out an unsaid one that still matters. -/
  carried : Bool := true
  /-- Said at the turn boundary (its end, or the start of the next turn),
      touched files or not. -/
  reaches : Bool := true
  /-- Waits for its session to come back. -/
  kept : Bool := true
  deriving DecidableEq, Repr

structure World where
  need : Nat → List Nat
  guess : Nat → Nat

structure State where
  raised : List Nat := []
  resolved : List Nat := []
  queue : List (Nat × Nat) := []
  shown : List (Nat × Nat) := []

inductive Action where
  | raise (n : Nat) (files again : Bool)
  | resolve (n : Nat)
  | touch (session : Nat) (ok : Bool)
  | turnEnd (session : Nat) (ok : Bool)
  | leave (session : Nat)

def without (q : List (Nat × Nat)) (s : Nat) := q.filter fun e => e.2 != s

def offer (k : Kind) (t : State) (s : Nat) (ok : Bool) : State :=
  if ok then
    { t with shown := t.queue.filter (fun e => e.2 == s) ++ t.shown, queue := without t.queue s }
  else if k.confirmed then t else { t with queue := without t.queue s }

def step (w : World) (k : Kind) (t : State) : Action → State
  | .raise n files again =>
      let old := if again && !k.carried then [] else t.queue
      let to := if k.addressed then w.need n else [w.guess n]
      { t with raised := n :: t.raised
               queue := old ++ if k.always || files then to.map (n, ·) else [] }
  | .resolve n =>
      { t with resolved := n :: t.resolved, queue := t.queue.filter fun e => e.1 != n }
  | .touch s ok => offer k t s ok
  | .turnEnd s ok => if k.reaches then offer k t s ok else t
  | .leave s => if k.kept then t else { t with queue := without t.queue s }

def run (w : World) (k : Kind) (xs : List Action) := xs.foldl (step w k) {}

def owed (w : World) (t : State) (n s : Nat) : Prop :=
  n ∈ t.raised ∧ n ∉ t.resolved ∧ s ∈ w.need n

/-- Whatever happened before, one finished turn has said all that is owed. -/
def Complete (k : Kind) : Prop :=
  ∀ w xs n s, owed w (run w k xs) n s →
    (n, s) ∈ (step w k (run w k xs) (.turnEnd s true)).shown

/-- The same for facts that only matter to someone using the file. -/
def CompleteOnUse (k : Kind) : Prop :=
  ∀ w xs n s, owed w (run w k xs) n s →
    (n, s) ∈ (step w k (run w k xs) (.touch s true)).shown

def holds (k : Kind) : Bool := k.addressed && k.always && k.confirmed && k.carried && k.kept
def sound (k : Kind) : Bool := holds k && k.reaches

/-- Nothing owed is ever neither said nor waiting. -/
def Safe (w : World) (t : State) : Prop :=
  ∀ n s, owed w t n s → (n, s) ∈ t.shown ∨ (n, s) ∈ t.queue

theorem offer_safe (w : World) (k : Kind) (t : State) (r : Nat) (ok : Bool)
    (c : k.confirmed = true) (h : Safe w t) : Safe w (offer k t r ok) := by
  cases ok
  · simpa [offer, c] using h
  · intro n s o
    rcases h n s o with l | l
    · left; simp [offer, l]
    · by_cases e : s = r
      · left; simp [offer, e] at *; exact .inl l
      · right; simp [offer, without, l, e]

theorem step_safe (w : World) (k : Kind) (t : State) (a : Action) (good : holds k = true)
    (h : Safe w t) : Safe w (step w k t a) := by
  simp only [holds, Bool.and_eq_true] at good
  obtain ⟨⟨⟨⟨addr, always⟩, conf⟩, carr⟩, kept⟩ := good
  cases a with
  | raise m files again =>
    intro n s ⟨r, u, d⟩
    simp only [step, carr, always, addr] at r ⊢
    by_cases e : n = m
    · subst e; right; simp [d]
    · rcases h n s ⟨by simpa [e] using r, u, d⟩ with l | l
      · exact .inl l
      · right; simp [l]
  | resolve m =>
    intro n s ⟨r, u, d⟩
    simp only [step, List.mem_cons, not_or] at u
    rcases h n s ⟨r, u.2, d⟩ with l | l
    · exact .inl l
    · right; simp [step, l, u.1]
  | touch r ok => exact offer_safe w k t r ok conf h
  | turnEnd r ok =>
    by_cases e : k.reaches = true
    · simpa [step, e] using offer_safe w k t r ok conf h
    · simpa [step, e] using h
  | leave r => simpa [step, kept] using h

theorem run_safe (w : World) (k : Kind) (xs : List Action) (good : holds k = true) :
    Safe w (run w k xs) := by
  suffices ∀ t, Safe w t → Safe w (xs.foldl (step w k) t) from
    this {} (by intro _ _ o; simp [owed] at o)
  induction xs with
  | nil => exact fun _ h => h
  | cons a xs ih => exact fun t h => ih _ (step_safe w k t a good h)

theorem offer_says (w : World) (k : Kind) (t : State) (n s : Nat) (h : Safe w t)
    (o : owed w t n s) : (n, s) ∈ (offer k t s true).shown := by
  rcases h n s o with l | l <;> simp [offer, l]

/-! ## Each condition is needed -/

/-- Session 1 needs every notice. Session 0 is the one that happens by. -/
def two : World := { need := fun _ => [1], guess := fun _ => 0 }

def lostAt (k : Kind) (last : Action) (xs : List Action) (n : Nat) : Bool :=
  let t := run two k xs
  decide (n ∈ t.raised) && !decide (n ∈ t.resolved) &&
    !decide ((n, 1) ∈ (step two k t last).shown)

/-- A shortest history that loses notice 0 under a kind missing a condition. -/
def breaks (k : Kind) : List Action :=
  if !k.addressed then [.raise 0 true false]
  else if !k.always then [.raise 0 false false]
  else if !k.confirmed then [.raise 0 true false, .touch 1 false]
  else if !k.carried then [.raise 0 true false, .raise 1 true true]
  else if !k.kept then [.raise 0 true false, .leave 1]
  else [.raise 0 true false]

theorem breaks_on_use (k : Kind) (bad : holds k = false) :
    lostAt k (.touch 1 true) (breaks k) 0 = true := by
  rcases k with ⟨a, b, c, d, e, f⟩
  cases a <;> cases b <;> cases c <;> cases d <;> cases e <;> cases f <;>
    first | rfl | (simp [holds] at bad)

theorem breaks_at_end (k : Kind) (bad : sound k = false) :
    lostAt k (.turnEnd 1 true) (breaks k) 0 = true := by
  rcases k with ⟨a, b, c, d, e, f⟩
  cases a <;> cases b <;> cases c <;> cases d <;> cases e <;> cases f <;>
    first | rfl | (simp [holds, sound] at bad)

theorem lost_refutes (k : Kind) (last : Action) (xs : List Action) (n : Nat)
    (l : lostAt k last xs n = true) :
    owed two (run two k xs) n 1 ∧ (n, 1) ∉ (step two k (run two k xs) last).shown := by
  simp only [lostAt, Bool.and_eq_true, decide_eq_true_eq, Bool.not_eq_true',
    decide_eq_false_iff_not] at l
  exact ⟨⟨l.1.1, l.1.2, by simp [two]⟩, l.2⟩

/-- The six conditions are enough, and none can be left out. -/
theorem complete_iff (k : Kind) : Complete k ↔ sound k = true := by
  constructor
  · intro h
    by_cases g : sound k = true
    · exact g
    · obtain ⟨o, no⟩ := lost_refutes k _ _ 0 (breaks_at_end k (by simpa using g))
      exact absurd (h two _ 0 1 o) no
  · intro g w xs n s o
    simp only [sound, Bool.and_eq_true] at g
    simpa [step, g.2] using offer_says w k _ n s (run_safe w k xs g.1) o

/-- Facts about a file need all but the end of the turn. -/
theorem complete_on_use_iff (k : Kind) : CompleteOnUse k ↔ holds k = true := by
  constructor
  · intro h
    by_cases g : holds k = true
    · exact g
    · obtain ⟨o, no⟩ := lost_refutes k _ _ 0 (breaks_on_use k (by simpa using g))
      exact absurd (h two _ 0 1 o) no
  · exact fun g w xs n s o => offer_says w k _ n s (run_safe w k xs g) o

/-- A session may never come back. What it was owed is still in the queue, so
    an alarm listing the queue for sessions that are gone shows all of it. -/
theorem gone_is_visible (w : World) (k : Kind) (xs : List Action) (n s : Nat)
    (g : holds k = true) (o : owed w (run w k xs) n s) (unsaid : (n, s) ∉ (run w k xs).shown) :
    (n, s) ∈ (run w k xs).queue := (run_safe w k xs g n s o).resolve_left unsaid

/-- Nothing reaches a session that does not need it. To say less, narrow
    `need`. The conditions above, and so completeness, stay as they are. -/
theorem only_needed (w : World) (k : Kind) (xs : List Action) (addr : k.addressed = true)
    (n s : Nat) (said : (n, s) ∈ (run w k xs).shown) : s ∈ w.need n := by
  suffices ∀ t : State, (∀ e, e ∈ t.shown ∨ e ∈ t.queue → e.2 ∈ w.need e.1) →
      ∀ e, e ∈ (xs.foldl (step w k) t).shown ∨ e ∈ (xs.foldl (step w k) t).queue →
        e.2 ∈ w.need e.1 from
    this {} (by intro e h; simp at h) (n, s) (.inl said)
  clear said
  have fine : ∀ (t : State) (r : Nat) (ok : Bool),
      (∀ e, e ∈ t.shown ∨ e ∈ t.queue → e.2 ∈ w.need e.1) →
      ∀ e, e ∈ (offer k t r ok).shown ∨ e ∈ (offer k t r ok).queue → e.2 ∈ w.need e.1 := by
    intro t r ok h e m
    apply h e
    cases ok <;> cases c : k.confirmed <;> simp [offer, without, c] at m <;> grind
  induction xs with
  | nil => exact fun _ h => h
  | cons a xs ih =>
    intro t h
    refine ih _ ?_
    intro e m
    cases a with
    | raise q files again =>
      simp only [step, addr] at m
      rcases m with m | m
      · exact h e (.inl m)
      · rw [List.mem_append] at m
        rcases m with m | m
        · split at m
          · simp at m
          · exact h e (.inr m)
        · split at m
          · simp only [ite_true, List.mem_map] at m
            obtain ⟨_, d, rfl⟩ := m; exact d
          · simp at m
    | resolve q =>
      exact h e (m.imp id fun m => (List.mem_filter.mp m).1)
    | touch r ok => exact fine t r ok h e m
    | turnEnd r ok =>
      cases c : k.reaches <;> simp only [step, c] at m
      · exact h e m
      · exact fine t r ok h e m
    | leave r =>
      cases c : k.kept <;> simp only [step, c] at m
      · exact h e (m.imp id fun m => (List.mem_filter.mp m).1)
      · exact h e m

/-! ## Replies have room for only so much -/

/-- Each finished turn says the `cap` oldest notices, whatever arrives. -/
def turns (cap : Nat) : List Nat → List (List Nat) → List Nat
  | _, [] => []
  | q, new :: rest => q.take cap ++ turns cap (q.drop cap ++ new) rest

/-- Oldest first, the notice behind `a` others is out within `a + 1` turns. -/
theorem oldest_first (cap : Nat) (room : 0 < cap) (x : Nat) (a b : List Nat)
    (arrivals : List (List Nat)) (enough : a.length < arrivals.length) :
    x ∈ turns cap (a ++ x :: b) arrivals := by
  induction arrivals generalizing a b with
  | nil => simp at enough
  | cons new rest ih =>
    simp only [turns, List.mem_append]
    by_cases fits : a.length < cap
    · left
      obtain ⟨m, e⟩ : ∃ m, cap - a.length = m + 1 := ⟨cap - a.length - 1, by omega⟩
      simp [List.take_append, e]
    · right
      have gone : cap - a.length = 0 := by omega
      have := ih (a.drop cap) (b ++ new) (by simp at enough ⊢; omega)
      simpa [List.drop_append, gone] using this

end Notice.Complete
