import AigitFormal.Park.Model

namespace Park

@[simp] theorem operations_other (line : Line) : operations (none :: line) = operations line := rfl

@[simp] theorem operations_park (line : Line) (c : Candidate) :
    operations (some c :: line) = c.kind :: operations line := rfl

/-- A candidate can only come from a real tip. Once the tip moves, its phase
    need no longer agree with the current one. -/
def Issued (line : Line) (c : Candidate) : Prop :=
  c.parent ≤ line.length ∧ (c.parent = line.length → next line = some c.kind) ∧
  explicitInputs c.inputs = true

theorem Issued.older {line : Line} {c : Candidate} (h : Issued line c) (x : Option Candidate) :
    Issued (x :: line) c := by
  refine ⟨Nat.le_succ_of_le h.1, ?_, h.2.2⟩
  exact fun eq => False.elim (Nat.ne_of_lt (Nat.lt_succ_of_le h.1) eq)

theorem prepared {s : State} {token : Nat} {c : Candidate} (h : prepare s token = some c) :
    Issued s.line c := by
  unfold prepare at h
  split at h
  · contradiction
  · rename_i kind hn
    generalize (if kind = Kind.restore then s.versions else []) = versions at h
    dsimp only at h
    split at h
    · rename_i ready
      cases h
      exact ⟨Nat.le_refl _, fun _ => hn, ready.1⟩
    · contradiction

/-- Record the actual predecessors, independently of approval and delivery. -/
inductive Ordered : Line → Prop where
  | empty : Ordered []
  | other {line} : Ordered line → Ordered (none :: line)
  | park {line c} : Ordered line → c.parent = line.length → next line = some c.kind →
      Ordered (some c :: line)

structure Inv (s : State) : Prop where
  order : Ordered s.line
  testing : ∀ c, s.testing = some c → Issued s.line c
  judged : ∀ c ∈ s.judged, Issued s.line c
  journal : ∀ c, s.journal = some c → c ∈ s.judged
  sent : ∀ c ∈ s.sent, c ∈ s.judged
  landed : ∀ c, some c ∈ s.line → c ∈ s.judged

theorem initial : Inv {} := by
  constructor
  · exact .empty
  all_goals simp

theorem Inv.judge {s : State} (h : Inv s) (passed : Bool) : Inv (judge s passed) := by
  cases checked : s.testing with
  | none =>
    simp only [Park.judge, checked]
    exact h
  | some c =>
    cases passed with
    | false =>
      simp only [Park.judge, checked]
      exact { h with testing := by simp }
    | true =>
      simp only [Park.judge, checked]
      refine ⟨h.order, by simp, ?_, ?_, ?_, ?_⟩
      · intro x hx
        rcases List.mem_cons.mp hx with rfl | old
        · exact h.testing x checked
        · exact h.judged x old
      · simp only
        split <;> simp
      · exact fun x hx => List.mem_cons_of_mem _ (h.sent x hx)
      · exact fun x hx => List.mem_cons_of_mem _ (h.landed x hx)

theorem Inv.send {s : State} (h : Inv s) : Inv (send s) := by
  unfold Park.send
  split
  · exact h
  · rename_i c hc
    split
    · refine { h with sent := ?_ }
      intro x hx
      rcases List.mem_cons.mp hx with rfl | old
      · exact h.journal _ hc
      · exact h.sent x old
    · exact { h with journal := by simp }

theorem Inv.advance {s : State} (h : Inv s) (c : Candidate) (sent : c ∈ s.sent) :
    Inv (advance s c) := by
  unfold Park.advance
  split
  · rename_i parent
    have ok := h.sent c sent
    have kind := (h.judged c ok).2.1 parent
    refine ⟨.park h.order parent kind, fun x hx => (h.testing x hx).older _,
      fun x hx => (h.judged x hx).older _, h.journal, h.sent, ?_⟩
    intro x hx
    rcases List.mem_cons.mp hx with eq | old
    · exact Option.some.inj eq ▸ ok
    · exact h.landed x old
  · exact h

theorem Inv.step {s : State} (h : Inv s) (a : Act) : Inv (step s a) := by
  cases a with
  | versions vs => exact ⟨h.order, h.testing, h.judged, h.journal, h.sent, h.landed⟩
  | prepare token =>
    exact { h with testing := fun _ hx => prepared (s := s) (token := token) hx,
                   journal := by simp [Park.step] }
  | judge passed => exact h.judge passed
  | send => exact h.send
  | deliver index =>
    simp only [Park.step]
    split
    · rename_i c hc
      exact h.advance c (List.mem_of_getElem? hc)
    · exact h
  | crash => exact { h with testing := by simp [Park.step] }
  | other =>
    refine ⟨.other h.order, fun x hx => (h.testing x hx).older _,
      fun x hx => (h.judged x hx).older _, h.journal, h.sent, ?_⟩
    intro x hx
    exact h.landed x (by simpa [Park.step] using hx)

theorem Inv.run {s : State} (h : Inv s) (acts : List Act) : Inv (run s acts) := by
  induction acts generalizing s with
  | nil => exact h
  | cons a _ ih => exact ih (h.step a)

theorem Ordered.phases {line : Line} (h : Ordered line) :
    operations line = [] ∨ operations line = [.stop] ∨ operations line = [.restore, .stop] := by
  induction h with
  | empty => exact .inl rfl
  | other _ ih => exact ih
  | park _ _ phase ih =>
    rcases ih with p | p | p <;> simp [next, p] at phase <;> simp [p, ← phase]

/-- Replays after an interruption, even of requests still running in a child
    process, cannot add a second stop or restore for the episode. -/
theorem at_most_once (acts : List Act) : (operations (run {} acts).line).Nodup := by
  rcases (initial.run acts).order.phases with p | p | p <;> simp [p]

theorem Ordered.parent {line : Line} (h : Ordered line) (later earlier : Line) (c : Candidate)
    (atPos : line = later ++ some c :: earlier) :
    c.parent = earlier.length ∧ next earlier = some c.kind := by
  induction later generalizing line with
  | nil =>
    simp only [List.nil_append] at atPos
    subst line
    cases h with | park _ parent kind => exact ⟨parent, kind⟩
  | cons entry _ ih =>
    subst line
    cases h with
    | other prev | park prev _ _ => exact ih prev rfl

/-- A property of *every* entry in the resulting Git history, not just its tip. -/
theorem landing_sound (acts : List Act) (later earlier : Line) (c : Candidate)
    (atPos : (run {} acts).line = later ++ some c :: earlier) :
    c ∈ (run {} acts).judged ∧ c.parent = earlier.length ∧ next earlier = some c.kind ∧
    ∀ v ∈ c.inputs, v.backfill = false := by
  have h := initial.run acts
  have seen := h.landed c (by rw [atPos]; simp)
  obtain ⟨parent, kind⟩ := h.order.parent _ _ _ atPos
  exact ⟨seen, parent, kind, by simpa [explicitInputs] using (h.judged c seen).2.2⟩

end Park
