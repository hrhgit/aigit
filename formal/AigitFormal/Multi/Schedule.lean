import AigitFormal.Multi.Exchange

/-!
Concurrent attempts after the last local landing. Each fixed batch ID denotes
a Git tip. A read and the corresponding compare-and-swap may be arbitrarily
far apart. A crash clears only the outstanding read. A lost push reply leaves
the remote history intact. An idle action can represent a failed connection
or a check that has not passed. Fairness mentions only completed attempts,
never their outcome or the eventual state of the remote.
-/
namespace Exchange.Schedule

inductive Action where
  | read (key : Nat)
  | send (batch : Batch)
  | crash (key : Nat)
  | idle
  deriving DecidableEq

structure State where
  line : History
  seen : Nat → Option Nat

def step (work : List Batch) (s : State) (a : Action) : State :=
  match a with
  | .read k => { s with seen := fun i => if i = k then some s.line.length else s.seen i }
  | .send b =>
    match s.seen b.id with
    | none => s
    | some parent =>
      if b ∈ work then { s with line := push s.line parent b } else s
  | .crash k => { s with seen := fun i => if i = k then none else s.seen i }
  | .idle => s

def run (work : List Batch) (plan : Nat → Action) (initial : History) : Nat → State
  | 0 => ⟨initial, fun _ => none⟩
  | n+1 => step work (run work plan initial n) (plan n)

/-- A participant keeps getting chances to finish an attempt. It may lose
    every race up to a given point; another writer may win between read/send. -/
def Fair (work : List Batch) (plan : Nat → Action) : Prop :=
  ∀ b ∈ work, ∀ after : Nat, ∃ i j, after ≤ i ∧ i < j ∧
    plan i = .read b.id ∧ plan j = .send b ∧
    ∀ k, i < k → k < j → plan k ≠ .crash b.id

def missing (h : History) : List Batch → Nat
  | [] => 0
  | b :: rest => (if b.id ∈ h.map Batch.id then 0 else 1) + missing h rest

theorem consumes (h : History) (b : Batch) (work : List Batch)
    (fresh : b.id ∉ h.map Batch.id) :
    missing (h ++ [b]) work + (if b ∈ work then 1 else 0) ≤ missing h work := by
  induction work with
  | nil => simp [missing]
  | cons a rest ih =>
    by_cases eq : b = a
    · subst a
      simp [missing, fresh]
      split at ih <;> omega
    · by_cases present : a.id ∈ h.map Batch.id
      · simpa [missing, eq, present] using ih
      · by_cases same : a.id = b.id
        · simp [missing, eq, same, fresh]
          omega
        · simp [missing, eq, present, same]
          omega

theorem change (work : List Batch) (s : State) (a : Action) :
    (step work s a).line = s.line ∨
      missing (step work s a).line work < missing s.line work := by
  cases a with
  | send b =>
    cases obs : s.seen b.id with
    | none => simp [step, obs]
    | some n =>
      by_cases e : b ∈ work ∧ s.line.length = n ∧ b.id ∉ s.line.map Batch.id
      · obtain ⟨mem, rfl, fresh⟩ := e
        have newId : s.line.any (fun x => x.id == b.id) = false := by
          simpa [List.mem_map] using fresh
        right
        simp only [step, obs, ite_eq_left mem, published _ _ newId]
        have small := consumes s.line b work fresh
        rw [ite_eq_left mem] at small
        exact small
      · left
        by_cases mem : b ∈ work
        · by_cases len : s.line.length = n
          · have old : b.id ∈ s.line.map Batch.id := by
              exact Decidable.byContradiction (fun absent => e ⟨mem, len, absent⟩)
            have already : s.line.any (fun x => x.id == b.id) = true := by
              simpa [List.mem_map] using old
            simp [step, obs, mem, push, len, append, already]
          · simp [step, obs, mem, push, len]
        · simp [step, obs, mem]
  | _ => simp [step]

private theorem has_minimum (f : Nat → Nat) : ∃ i, ∀ j, f i ≤ f j := by
  suffices ∀ n, (∃ i, f i = n) → ∃ i, ∀ j, f i ≤ f j from this (f 0) ⟨0,rfl⟩
  intro n
  induction n using Nat.strongRecOn with
  | ind n ih =>
    rintro ⟨i, eq⟩
    by_cases lower : ∃ j, f j < n
    · obtain ⟨j, lt⟩ := lower
      exact ih (f j) lt ⟨j,rfl⟩
    · exact ⟨i, fun j => eq.symm ▸ Nat.le_of_not_gt (fun lt => lower ⟨j, lt⟩)⟩

theorem stabilizes (work : List Batch) (plan : Nat → Action) (initial : History) :
    ∃ n, ∀ k ≥ n, (run work plan initial k).line = (run work plan initial n).line := by
  obtain ⟨n, minimum⟩ := has_minimum (fun j => missing (run work plan initial j).line work)
  refine ⟨n, ?_⟩
  intro k le
  induction le with
  | refl => rfl
  | @step k _ ih =>
    rcases change work (run work plan initial k) (plan k) with eq | smaller
    · exact eq.trans ih
    · rw [ih] at smaller
      exact False.elim (Nat.not_lt_of_ge (minimum (k+1)) smaller)

/-- A send only uses the value remembered by its own earlier read. -/
theorem observed (work : List Batch) (s : State) (a : Action) (key : Nat)
    (alive : a ≠ .crash key) (known : s.seen key = some s.line.length) :
    (step work s a).seen key = some s.line.length := by
  cases a with
  | send b =>
    cases obs : s.seen b.id <;> simp [step, obs, known]
    split <;> exact known
  | read k => simp [step, known]
  | crash k =>
    have diff : key ≠ k := fun e => alive (congrArg Action.crash e.symm)
    simp [step, diff, known]
  | idle => exact known

theorem keeps (work : List Batch) (s : State) (a : Action)
    (x : Batch) (member : x ∈ s.line) :
    x ∈ (step work s a).line := by
  cases a with
  | send b =>
    cases obs : s.seen b.id with
    | none => simpa [step, obs] using member
    | some n =>
      by_cases mem : b ∈ work
      · simpa [step, obs, mem] using stable s.line n b x member
      · simpa [step, obs, mem] using member
  | _ => exact member

theorem retains_initial (work : List Batch) (plan : Nat → Action) (initial : History)
    (x : Batch) (member : x ∈ initial) (n : Nat) :
    x ∈ (run work plan initial n).line := by
  induction n with
  | zero => exact member
  | succ n ih => exact keeps _ _ _ x ih

/-- Only missing work needs another usable attempt. The worker may already
    have read the current tip. Between reading and sending, other writers
    may win any number of races. A completed batch needs no more ticks. -/
def WhilePending (work : List Batch) (plan : Nat → Action) (initial : History) : Prop :=
  ∀ b ∈ work, ∀ n, b.id ∉ (run work plan initial n).line.map Batch.id →
    ∃ i j, n ≤ i ∧ i ≤ j ∧
      ((i = n ∧ (run work plan initial n).seen b.id =
          some (run work plan initial n).line.length) ∨
        ∃ t ≥ n, i = t+1 ∧ plan t = .read b.id) ∧
      plan j = .send b ∧ ∀ k, i ≤ k → k < j → plan k ≠ .crash b.id

theorem fair_pending (work : List Batch) (plan : Nat → Action) (initial : History)
    (fair : Fair work plan) : WhilePending work plan initial := by
  intro b mem n _
  obtain ⟨i, j, start, before, read, sent, alive⟩ := fair b mem n
  exact ⟨i+1, j, Nat.le.step start, before, .inr ⟨i, start, rfl, read⟩, sent, alive⟩

/-- On any stable suffix of a run with opportunities for unfinished work,
    every batch has to be visible. There is no bound on stale attempts. -/
theorem all_sent (work : List Batch) (plan : Nat → Action) (initial : History)
    (fair : WhilePending work plan initial) (n : Nat)
    (fixed : ∀ k ≥ n, (run work plan initial k).line = (run work plan initial n).line)
    (b : Batch) (mem : b ∈ work) :
    b.id ∈ (run work plan initial n).line.map Batch.id := by
  let r := run work plan initial
  apply Decidable.byContradiction
  intro missingId
  obtain ⟨i, j, start, before, read, sent, alive⟩ := fair b mem n missingId
  have carry : ∀ k, i ≤ k → k ≤ j → (r k).seen b.id = some (r n).line.length := by
    intro k after
    induction after with
    | refl =>
      intro _
      rcases read with ⟨rfl, known⟩ | ⟨t, ht, rfl, got⟩
      · exact known
      · simp only [r, run, got, step, ↓reduceIte, fixed t ht]
    | @step k gt ih =>
      intro le
      have eq : (r k).line = (r n).line := fixed k (Nat.le_trans start gt)
      have prev := ih (by omega)
      rw [← eq] at prev ⊢
      exact observed work (r k) (plan k) b.id (alive k gt le) prev
  have freshRead := carry j before (Nat.le_refl _)
  have current : (r j).line = (r n).line := fixed j (by omega)
  have after : (step work (r j) (plan j)).line = (r n).line := fixed (j+1) (by omega)
  rw [sent] at after
  have fresh : (r n).line.any (fun x => x.id == b.id) = false := by
    simpa [r, List.mem_map] using missingId
  simp only [step, freshRead, ite_eq_left mem, current, published _ _ fresh] at after
  have tooLong := congrArg List.length after
  simp at tooLong

theorem converges_pending (work : List Batch) (plan : Nat → Action) (initial : History)
    (fair : WhilePending work plan initial) :
    ∃ n, ∀ k ≥ n, (run work plan initial k).line = (run work plan initial n).line ∧
      ∀ localLine : History, (∀ b ∈ localLine, b ∈ initial ∨ b ∈ work) →
        follow (run work plan initial k).line localLine = (run work plan initial n).line := by
  obtain ⟨n, fixed⟩ := stabilizes work plan initial
  refine ⟨n, ?_⟩
  intro k le
  refine ⟨fixed k le, ?_⟩
  rw [fixed k le]
  intro localLine owned
  unfold follow
  apply ite_eq_left
  apply List.all_eq_true.mpr
  intro b mem
  apply List.any_eq_true.mpr
  simp only [beq_iff_eq]
  cases owned b mem with
  | inl old => exact ⟨b, retains_initial work plan initial b old n, rfl⟩
  | inr new => exact List.mem_map.mp (all_sent work plan initial fair n fixed b new)

theorem converges (work : List Batch) (plan : Nat → Action) (initial : History)
    (fair : Fair work plan) :
    ∃ n, ∀ k ≥ n, (run work plan initial k).line = (run work plan initial n).line ∧
      ∀ localLine : History, (∀ b ∈ localLine, b ∈ initial ∨ b ∈ work) →
        follow (run work plan initial k).line localLine = (run work plan initial n).line :=
  converges_pending work plan initial (fair_pending work plan initial fair)

private def once (b : Batch) : Nat → Action
  | 0 => .read b.id
  | 1 => .send b
  | _ => .idle

/-- One read, one push, then complete silence. The weaker assumption really
    permits stopping, even for nonempty work. -/
theorem finite_service (b : Batch) :
    WhilePending [b] (once b) [] ∧ ¬ Fair [b] (once b) ∧
      ∀ n ≥ 2, (run [b] (once b) [] n).line = [b] ∧ once b n = .idle := by
  have silent (n : Nat) (h : 2 ≤ n) : once b n = .idle := by
    cases n with
    | zero => omega
    | succ n => cases n <;> first | rfl | omega
  have finished (n : Nat) (h : 2 ≤ n) : (run [b] (once b) [] n).line = [b] := by
    induction h with
    | refl => simp [run, step, once, push, append]
    | @step n h ih => simpa only [run, silent n h, step] using ih
  refine ⟨?_, ?_, fun n h => ⟨finished n h, silent n h⟩⟩
  · intro x mem n absent
    obtain rfl : x = b := by simpa using mem
    match n with
    | 0 => exact ⟨1, 1, by decide, by decide, .inr ⟨0, by decide, rfl, rfl⟩,
        rfl, by intros; omega⟩
    | 1 => exact ⟨1, 1, by decide, by decide, .inl ⟨rfl, by simp [run, once, step]⟩,
        rfl, by intros; omega⟩
    | n+2 => simp [finished (n+2) (by omega)] at absent
  · intro fair
    obtain ⟨i, _, start, _, read, _⟩ := fair b (by simp) 2
    rw [silent i start] at read
    contradiction

/-- Both machines read the same tip. B loses the race, reads the new
    tip, crashes before sending, then retries. A later retries a push
    whose reply it may have lost. -/
private def exampleA : Batch := ⟨1, [1], []⟩
private def exampleB : Batch := ⟨2, [2], [3]⟩

private def racePlan (n : Nat) : Action :=
  ([.read 1, .read 2, .send exampleA, .send exampleB, .read 2, .crash 2,
    .send exampleB, .read 2, .send exampleB, .read 1, .send exampleA] : List Action)[n]?.getD .idle

theorem race_recovery :
    let r := run [exampleA, exampleB] racePlan []
    (r 3).line = [exampleA] ∧ (r 4).line = [exampleA] ∧
    (r 7).line = [exampleA] ∧ (r 9).line = [exampleA, exampleB] ∧
    (r 11).line = [exampleA, exampleB] := by decide

private def alternating (a b : Batch) (n : Nat) : Action :=
  match n % 4 with
  | 0 => .read a.id
  | 1 => .send a
  | 2 => .read b.id
  | _ => .send b

theorem fair_pair (a b : Batch) : Fair [a, b] (alternating a b) := by
  intro x mem n
  simp only [List.mem_cons, List.not_mem_nil, or_false] at mem
  rcases mem with rfl | rfl
  · refine ⟨4*n, 4*n+1, by omega, by omega, ?_, ?_, by intros; omega⟩
    · simp [alternating, show 4*n % 4 = 0 by omega]
    · simp [alternating, show (4*n+1) % 4 = 1 by omega]
  · refine ⟨4*n+2, 4*n+3, by omega, by omega, ?_, ?_, by intros; omega⟩
    · simp [alternating, show (4*n+2) % 4 = 2 by omega]
    · simp [alternating, show (4*n+3) % 4 = 3 by omega]

end Exchange.Schedule
