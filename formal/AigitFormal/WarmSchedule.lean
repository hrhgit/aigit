import AigitFormal.WarmReuse

/-! Critical paths in a fixed build. List producers before their consumers.
Inputs not produced earlier are external, with availability supplied by the
caller. Use distinct keys for distinct stages, including an individual copy
or test run. Reusing a key orders successive writes to that key. Durations
are fixed; finite processor limits can only delay this ideal schedule. -/
namespace WarmSchedule

open WarmCost (Key)

abbrev Times := Key → Nat

structure Stage where
  output : Key
  inputs : List Key
  duration : Nat

def ready (times : Times) (s : Stage) :=
  WarmReuse.finish ((s.output :: s.inputs).map times)

theorem ready_iff (times : Times) (s : Stage) (start : Nat) :
    ready times s ≤ start ↔ ∀ k ∈ s.output :: s.inputs, times k ≤ start := by
  rw [ready, WarmReuse.parallel_least]
  constructor
  · intro all k member
    exact all _ (List.mem_map_of_mem member)
  · intro all value member
    obtain ⟨k, hk, rfl⟩ := List.mem_map.mp member
    exact all _ hk

def record (times : Times) (s : Stage) (start : Nat) : Times :=
  fun k => if k = s.output then start + s.duration else times k

/-- Independent stages may overlap. A real run can wait longer at any step. -/
inductive Run : Times → List Stage → Times → Prop where
  | done (times) : Run times [] times
  | step {times s rest result} (start : Nat)
      (available : ∀ k ∈ s.output :: s.inputs, times k ≤ start)
      (later : Run (record times s start) rest result) : Run times (s :: rest) result

def earliest (times : Times) : List Stage → Times
  | [] => times
  | s :: rest => earliest (record times s (ready times s)) rest

theorem attainable (times : Times) (jobs : List Stage) :
    Run times jobs (earliest times jobs) := by
  induction jobs generalizing times with
  | nil => exact .done times
  | cons s rest ih =>
    exact .step (ready times s) ((ready_iff ..).mp (Nat.le_refl _)) (ih _)

theorem least {times jobs result} (run : Run times jobs result) (prior : Times)
    (starts : ∀ k, prior k ≤ times k) : ∀ k, earliest prior jobs k ≤ result k := by
  induction run generalizing prior with
  | done => exact starts
  | @step times s rest result start available _ ih =>
    have bound : ready prior s ≤ start :=
      (ready_iff ..).mpr fun k member => Nat.le_trans (starts k) (available k member)
    rw [earliest]
    apply ih
    intro k
    unfold record
    split
    · exact Nat.add_le_add_right bound _
    · exact starts k

/-- On a fixed graph, this bound is exact for the whole requested set of
    outputs, including requests across language boundaries. -/
theorem deadline (times : Times) (jobs : List Stage) (outputs : List Key) (limit : Nat) :
    (∃ result, Run times jobs result ∧ ∀ k ∈ outputs, result k ≤ limit) ↔
      ∀ k ∈ outputs, earliest times jobs k ≤ limit := by
  constructor
  · rintro ⟨result, run, byLimit⟩ k hk
    exact Nat.le_trans (least run times (fun _ => Nat.le_refl _) k) (byLimit k hk)
  · exact fun h => ⟨_, attainable times jobs, h⟩

/-- A follower can wait for a shared output if the remaining wait and
    local checks together cost no more than compiling it locally. -/
theorem wait_break_even (published arrival fetch compile : Nat) :
    max published arrival + fetch ≤ arrival + compile ↔
      published - arrival + fetch ≤ compile := by omega

/-- Reducing one of two parallel branches saves only its lead over the other
    branch. This is why adding up CPU savings cannot predict elapsed time. -/
theorem shorter_path (a b saved : Nat) :
    max a b - max (a - saved) b = min saved (a - b) := by omega

end WarmSchedule
