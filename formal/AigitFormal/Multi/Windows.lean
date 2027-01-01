import AigitFormal.Background

/-!
One destination and one class of independent, jointly encodable obligations.
A transmission costs one start, has unlimited capacity and takes zero time.
Each closed interval includes its release time and latest permissible start.
-/
namespace Multi.Windows

structure Window where
  ready : Nat
  due : Nat
  feasible : ready ≤ due
  deriving DecidableEq, Repr

def Covers (jobs : List Window) (times : List Nat) : Prop :=
  ∀ w ∈ jobs, ∃ t ∈ times, w.ready ≤ t ∧ t ≤ w.due

def first (w : Window) : List Window → Window
  | [] => w
  | b :: tail =>
    let earlier := first b tail
    if w.due ≤ earlier.due then w else earlier

theorem earliest (w : Window) (ws : List Window) :
    first w ws ∈ w :: ws ∧ ∀ x ∈ w :: ws, (first w ws).due ≤ x.due := by
  induction ws generalizing w with
  | nil => simp [first]
  | cons b rest ih =>
    obtain ⟨member, least⟩ := ih b
    simp only [first, List.mem_cons] at *
    split <;> grind

def later (t : Nat) (ws : List Window) := ws.filter fun w => decide (t < w.ready)

theorem deferred (t : Nat) (ws : List Window) (w : Window) :
    w ∈ later t ws ↔ w ∈ ws ∧ t < w.ready := by simp [later]

theorem shorter (w : Window) (ws : List Window) :
    (later (first w ws).due (w :: ws)).length < (w :: ws).length := by
  apply List.length_filter_lt_length_iff_exists.mpr
  exact ⟨first w ws, (earliest w ws).1, by simp [(first w ws).feasible]⟩

/-- Return the obligation forcing each send. All other work ready by this
    deadline travels in that same transmission. -/
def witnesses : List Window → List Window
  | [] => []
  | w :: ws =>
    let urgent := first w ws
    urgent :: witnesses (later urgent.due (w :: ws))
termination_by jobs => jobs.length
decreasing_by exact shorter w ws

def plan (ws : List Window) := (witnesses ws).map Window.due

theorem feasible (ws : List Window) : Covers ws (plan ws) := by
  induction ws using witnesses.induct with
  | case1 => simp [Covers]
  | case2 w tail urgent ih =>
    intro x hx
    simp only [plan, witnesses, List.map_cons, List.mem_cons]
    by_cases ready : x.ready ≤ (first w tail).due
    · exact ⟨_, .inl rfl, ready, (earliest w tail).2 x hx⟩
    · obtain ⟨t, ht, bounds⟩ := ih x ((deferred _ _ _).mpr ⟨hx, Nat.lt_of_not_ge ready⟩)
      exact ⟨t, .inr ht, bounds⟩

/-- Every feasible alternative spends one distinct send on each witness,
    including offline schedules that know all future releases. -/
theorem optimal (ws : List Window) (times : List Nat) (ok : Covers ws times) :
    (plan ws).length ≤ times.length := by
  induction ws using witnesses.induct generalizing times with
  | case1 => simp [plan, witnesses]
  | case2 w tail urgent ih =>
    obtain ⟨t, mem, _, ht⟩ := ok urgent (earliest w tail).1
    have rest : Covers (later urgent.due (w :: tail)) (times.erase t) := by
      intro x hx
      obtain ⟨member, after⟩ := (deferred _ _ _).mp hx
      obtain ⟨u, hu, ready, due⟩ := ok x member
      have ne : u ≠ t := by omega
      exact ⟨u, (List.mem_erase_of_ne ne).mpr hu, ready, due⟩
    have le := ih _ rest
    rw [List.length_erase_of_mem mem] at le
    have pos := List.length_pos_of_mem mem
    simp only [plan, List.length_map] at le ⊢
    dsimp [urgent] at le
    rw [witnesses, List.length_cons]
    omega

/-- Online implementability. Anything still unreleased at the earliest
    deadline can neither advance it nor join this batch. -/
theorem future (w : Window) (ws futureJobs : List Window)
    (unseen : ∀ x ∈ futureJobs, (first w ws).due < x.ready) :
    (first w (ws ++ futureJobs)).due = (first w ws).due ∧
    later (first w ws).due (w :: ws ++ futureJobs) =
      later (first w ws).due (w :: ws) ++ futureJobs := by
  obtain ⟨mem, least⟩ := earliest w ws
  obtain ⟨mem', least'⟩ := earliest w (ws ++ futureJobs)
  have le := least' _ (show first w ws ∈ w :: (ws ++ futureJobs) from
    List.mem_append_left futureJobs mem)
  have back : (first w ws).due ≤ (first w (ws ++ futureJobs)).due := by
    change first w (ws ++ futureJobs) ∈ (w :: ws) ++ futureJobs at mem'
    rcases List.mem_append.mp mem' with old | new
    · exact least _ old
    · exact Nat.le_trans (Nat.le_of_lt (unseen _ new)) (first w (ws ++ futureJobs)).feasible
  refine ⟨Nat.le_antisymm le back, ?_⟩
  unfold later
  rw [List.filter_append, List.filter_eq_self.mpr (show ∀ x ∈ futureJobs,
    decide ((first w ws).due < x.ready) = true from fun x hx => by simp [unseen x hx])]

/-- With a nonpreemptive transfer already running, the earliest completion
    of an urgent item includes exactly the residual service time. -/
def finish (busyUntil ready service : Nat) := max busyUntil ready + service

theorem blocking (busyUntil ready service : Nat) :
    finish busyUntil ready service - ready = busyUntil - ready + service ∧
      ∀ start, busyUntil ≤ start → ready ≤ start →
        finish busyUntil ready service ≤ start + service := by
  unfold finish
  constructor
  · omega
  · intro start busy readyAt
    omega

theorem arbitrary_block (limit : Nat) : ∃ busy, limit < finish busy 0 1 := by
  exact ⟨limit, by simp [finish]⟩

/-- One large transfer split into chunks. After each chunk one urgent
    request, if present, has priority. Time 0 can mean immediately after
    a chunk starts. There is no competing urgent traffic in this bound. -/
def Timely (size overhead urgent deadline : Nat) : Prop :=
  ∀ arrival ≤ overhead + size, finish (overhead + size) arrival urgent ≤ arrival + deadline

theorem timely_iff (size overhead urgent deadline : Nat) :
    Timely size overhead urgent deadline ↔ overhead + size + urgent ≤ deadline := by
  constructor
  · intro h
    simpa [finish] using h 0 (Nat.zero_le _)
  · intro budget arrival later
    unfold finish
    omega

/-- Jobs in Background.Fits are now payload ticks. Empty slots are
    allowed so the bound is on the number of available chunk starts. -/
def CanSplit (payload starts overhead urgent deadline : Nat) : Prop :=
  ∃ sizes : List Nat, sizes.length = starts ∧ sizes.sum = payload ∧
    ∀ size ∈ sizes, Timely size overhead urgent deadline

theorem capacity (payload starts overhead urgent deadline : Nat)
    (budget : overhead + urgent ≤ deadline) :
    CanSplit payload starts overhead urgent deadline ↔
      Background.Fits payload starts (deadline - (overhead + urgent)) := by
  unfold CanSplit Background.Fits
  have eq (size : Nat) : overhead + size + urgent ≤ deadline ↔
      size ≤ deadline - (overhead + urgent) := by omega
  simp only [timely_iff, eq]

theorem minimum_starts (payload starts overhead urgent deadline : Nat)
    (room : overhead + urgent < deadline) :
    let width := deadline - (overhead + urgent)
    CanSplit payload starts overhead urgent deadline ↔
      (payload + width - 1) / width ≤ starts := by
  rw [capacity _ _ _ _ _ (Nat.le_of_lt room)]
  exact Background.required_processes _ _ _ (by omega)

theorem no_room (payload starts overhead urgent deadline : Nat) (work : 0 < payload)
    (full : deadline ≤ overhead + urgent) :
    ¬ CanSplit payload starts overhead urgent deadline := by
  rintro ⟨sizes, len, total, timely⟩
  have empty : sizes.sum = 0 := by
    clear total len
    induction sizes with
    | nil => rfl
    | cons x xs ih =>
      have le := (timely_iff _ _ _ _).mp (timely x (by simp))
      have rest := ih (fun y hy => timely y (List.mem_cons_of_mem _ hy))
      rw [List.sum_cons, rest]
      omega
  omega

end Multi.Windows
