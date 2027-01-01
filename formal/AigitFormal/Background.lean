import AigitFormal.WarmCost

/-!
# Background work without one process per wakeup

One key is a worktree in a repository, an independent check or a delivery. A higher
number must cover lower numbers of that key. Use separate keys for effects that must
all happen, including separate event deliveries. Only a verified success is an ack.

The service consumes messages in any interleaving and hands work off without waiting.
An issue is a logical job, not necessarily an OS process. See docs/plan-native/background.md.
-/
namespace Background

inductive Signal where
  | wake (target : Nat)
  | hold (blocked : Bool)
  | ack (ticket : Nat)

structure Slot where
  finished : Nat := 0
  issued : Nat := 0
  wanted : Nat := 0
  blocked : Bool := false
  deriving DecidableEq

def Valid (s : Slot) : Prop :=
  s.finished ≤ s.issued ∧ s.issued ≤ s.wanted ∧
  (s.blocked = false → s.finished = s.issued → s.issued = s.wanted)

def receive (s : Slot) : Signal → Slot
  | .wake n => {s with wanted := max s.wanted n}
  | .hold b => {s with blocked := b}
  | .ack ticket => if ticket = s.issued then {s with finished := ticket} else s

/-- Changing issued launches one job. An occupied key only remembers the latest target. -/
def step (s : Slot) (msg : Signal) : Slot :=
  let t := receive s msg
  if t.blocked = false ∧ t.finished = t.issued then {t with issued := t.wanted} else t

private theorem received (s : Slot) (msg : Signal) :
    let t := receive s msg
    (t.finished = s.finished ∨ t.finished = s.issued) ∧ t.issued = s.issued ∧ s.wanted ≤ t.wanted := by
  cases msg with
  | wake n => exact ⟨Or.inl rfl, rfl, Nat.le_max_left _ _⟩
  | hold _ => exact ⟨Or.inl rfl, rfl, Nat.le_refl _⟩
  | ack ticket => by_cases e : ticket = s.issued <;> simp [receive, e]

theorem valid_step (s : Slot) (h : Valid s) (msg : Signal) :
    Valid (step s msg) ∧ s.issued ≤ (step s msg).issued ∧
    s.wanted ≤ (step s msg).wanted ∧ s.finished ≤ (step s msg).finished := by
  obtain ⟨a,b,c⟩ := received s msg
  have old := h.1
  have earlier := h.2.1
  unfold step Valid
  dsimp only
  split <;> constructor
  · exact ⟨by dsimp; omega, Nat.le_refl _, fun _ _ => rfl⟩
  · exact ⟨by dsimp; omega, c, by dsimp; omega⟩
  · rename_i busy
    exact ⟨by omega, by omega, fun free idle => False.elim (busy ⟨free,idle⟩)⟩
  · exact ⟨by omega, c, by omega⟩

theorem stale (s : Slot) (h : Valid s) (n : Nat) :
    (n ≤ s.wanted → step s (.wake n) = s) ∧
    (n ≠ s.issued → step s (.ack n) = s) := by
  have same (msg : Signal) (e : receive s msg = s) : step s msg = s := by
    simp only [step, e]
    split
    · rename_i ready
      exact congrArg (fun ticket => {s with issued := ticket}) (h.2.2 ready.1 ready.2).symm
    · rfl
  constructor
  · intro old
    exact same _ (by simp [receive, Nat.max_eq_left old])
  · intro other
    exact same _ (by simp [receive, other])

theorem no_lost_wake (s : Slot) (h : Valid s) (n : Nat) (rest : List Signal) :
    let t := rest.foldl step (step s (.wake n))
    n ≤ t.wanted ∧ (t.blocked = false → t.finished < n → t.finished < t.issued) := by
  have target : n ≤ (step s (.wake n)).wanted := by
    by_cases free : s.blocked = false ∧ s.finished = s.issued <;>
      simp [step, receive, free, Nat.le_max_right]
  suffices ∀ u, Valid u → n ≤ u.wanted →
      let t := rest.foldl step u
      n ≤ t.wanted ∧ (t.blocked = false → t.finished < n → t.finished < t.issued) from
    this _ (valid_step s h _).1 target
  induction rest with
  | nil =>
    intro u ok want
    refine ⟨want, fun free behind => ?_⟩
    change u.finished < n at behind
    change u.finished < u.issued
    have active := ok.2.2 free
    have order := ok.1
    omega
  | cons m ms ih =>
    intro u ok want
    have next := valid_step u ok m
    exact ih _ next.1 (Nat.le_trans want next.2.2.1)

/-- Once released and stable, at most the old job and the latest job have to finish.
    An ack of the already finished ticket is a no-op. -/
theorem drain (s : Slot) :
    let t := step s (.hold false)
    let u := step t (.ack t.issued)
    let v := step u (.ack u.issued)
    v.finished = s.wanted ∧ v.issued = s.wanted ∧ v.wanted = s.wanted := by
  simp [step, receive]
  split <;> simp

private def inc (a b : Nat) : Nat := if a < b then 1 else 0

def active (s : Slot) := inc s.finished s.issued
def pending (s : Slot) := inc s.issued s.wanted

def changes (field : Slot → Nat) (s : Slot) : List Signal → Nat
  | [] => 0
  | msg :: rest =>
    let t := step s msg
    inc (field s) (field t) + changes field t rest

private theorem balance (s : Slot) (h : Valid s) (msg : Signal) :
    let t := step s msg
    active s + inc s.issued t.issued = inc s.finished t.finished + active t ∧
    inc s.issued t.issued + pending t ≤ pending s + inc s.wanted t.wanted := by
  obtain ⟨a,b,c⟩ := received s msg
  have old := h.1
  have earlier := h.2.1
  simp only [step]
  split <;> simp only [active, pending, inc] <;> constructor <;> (repeat' split) <;> omega

/-- Count actual starts and completions in arbitrary prefixes, including completions that
    immediately launch the next job. A pending wake is credit for one future start. -/
theorem accounting (s : Slot) (h : Valid s) (history : List Signal) :
    let t := history.foldl step s
    active s + changes Slot.issued s history = changes Slot.finished s history + active t ∧
    changes Slot.issued s history + pending t ≤ pending s + changes Slot.wanted s history := by
  induction history generalizing s with
  | nil => simp [changes]
  | cons msg rest ih =>
    have one := balance s h msg
    have tail := ih _ (valid_step s h msg).1
    simp only [List.foldl_cons, changes]
    omega

theorem bounds (history : List Signal) :
    let launches := changes Slot.issued {} history
    let completions := changes Slot.finished {} history
    completions ≤ launches ∧ launches ≤ completions + 1 ∧
      launches ≤ changes Slot.wanted {} history := by
  have counts := accounting {} (by unfold Valid; decide) history
  have one (s : Slot) : active s ≤ 1 := by unfold active inc; split <;> decide
  have now := one (history.foldl step {})
  have start : active {} = 0 := rfl
  have waiting : pending {} = 0 := rfl
  dsimp only
  omega

/- A single process multiplexes independent keys. Dispatch never waits for a job to finish. -/
section Service
variable {Key : Type} [DecidableEq Key]

def route (table : Key → Slot) (msg : Key × Signal) : Key → Slot :=
  fun key => if key = msg.1 then step (table key) msg.2 else table key

def forKey (key : Key) (history : List (Key × Signal)) : List Signal :=
  history.filterMap fun msg => if key = msg.1 then some msg.2 else none

/-- The shared table at every prefix agrees with running each key alone, even if
    some other key never receives an ack. This also identifies every issued ticket. -/
theorem one_service (table : Key → Slot) (history : List (Key × Signal)) (key : Key) :
    history.foldl route table key = (forKey key history).foldl step (table key) := by
  induction history generalizing table with
  | nil => rfl
  | cons msg rest ih =>
    rw [List.foldl_cons, ih]
    by_cases same : key = msg.1 <;> simp [route, forKey, same]

/-- Every key has a live owner. An owner handles its own subsequence in input order. -/
def Serves (Key : Type) [DecidableEq Key] (processes : Nat) : Prop :=
  ∃ owner : Key → Fin processes, ∀ (history : List (Key × Signal)) (key : Key),
    let inbox := history.filter fun m => decide (owner m.1 = owner key)
    inbox.foldl route (fun _ => {}) key = (forKey key history).foldl step {}

theorem service_count (Key : Type) [DecidableEq Key] [Nonempty Key] (processes : Nat) :
    Serves Key processes ↔ 1 ≤ processes := by
  constructor
  · rintro ⟨owner, _⟩
    obtain ⟨key⟩ := ‹Nonempty Key›
    exact Nat.zero_lt_of_lt (owner key).isLt
  · intro pos
    refine ⟨fun _ => ⟨0, pos⟩, ?_⟩
    intro history key
    have allEvents : history.filter (fun _ => true) = history := List.filter_eq_self.mpr (by simp)
    simpa [allEvents] using one_service (fun _ => {}) history key
end Service

/-- All n distinct jobs can be outstanding before the first completion. -/
def burst (n : Nat) := (List.range n).map (fun k => (k, Signal.wake 1))

theorem parallel (n key : Nat) :
    (burst n).foldl route (fun _ => {}) key =
      if key < n then {issued := 1, wanted := 1} else {} := by
  induction n with
  | zero => simp [burst]
  | succ n ih =>
    rw [burst, List.range_succ, List.map_append, List.foldl_append]
    change route ((burst n).foldl route (fun _ => {})) (n, .wake 1) key = _
    by_cases same : key = n
    · subst key
      simp [route, ih, step, receive]
    · simp [route, same, ih, show key < n + 1 ↔ key < n by omega]

/-- If each live callback needs its own process, assigning different PIDs is necessary
    and sufficient. Other descendants are accounted for separately. -/
def Isolated (jobs processes : Nat) : Prop :=
  ∃ pids : List Nat, pids.length = jobs ∧ pids.Nodup ∧ pids ⊆ List.range processes

theorem isolated_count (jobs processes : Nat) : Isolated jobs processes ↔ jobs ≤ processes := by
  constructor
  · rintro ⟨pids, len, unique, subset⟩
    simpa [len] using unique.length_le_of_subset subset
  · intro fits
    refine ⟨List.range jobs, List.length_range, List.nodup_range, ?_⟩
    intro pid member
    exact List.mem_range.mpr (Nat.lt_of_lt_of_le (List.mem_range.mp member) fits)

theorem no_fixed_cap (cap : Nat) :
    ∃ history : List (Nat × Signal),
      (∀ key < cap + 1, active (history.foldl route (fun _ => {}) key) = 1) ∧
      ¬ Isolated (cap + 1) cap := by
  refine ⟨burst (cap + 1), ?_, by rw [isolated_count]; omega⟩
  intro key lt
  rw [parallel, ite_eq_left lt]
  rfl

/-- Independent equal-size jobs, all ready. Share up to width jobs in one process,
    or allow a single-task process to finish width successive rounds by a deadline.
    Counts partition the jobs in order. No process is assumed to help another. -/
def Fits (jobs processes width : Nat) : Prop :=
  ∃ counts : List Nat, counts.length = processes ∧ counts.sum = jobs ∧
    ∀ n ∈ counts, n ≤ width

theorem fits_iff (jobs processes width : Nat) :
    Fits jobs processes width ↔ jobs ≤ processes * width := by
  constructor
  · rintro ⟨counts, len, sum, cap⟩
    exact len ▸ WarmCost.capacity jobs counts width (Nat.le_of_eq sum.symm) cap
  · induction processes generalizing jobs with
    | zero =>
      intro h
      rw [Nat.zero_mul] at h
      exact ⟨[], rfl, by simp; omega, by simp⟩
    | succ n ih =>
      intro h
      rw [Nat.succ_mul] at h
      let first := min jobs width
      obtain ⟨rest, len, sum, cap⟩ := ih (jobs - first) (by unfold first; omega)
      refine ⟨first :: rest, by simp [len], ?_, ?_⟩
      · rw [List.sum_cons, sum]
        exact Nat.add_sub_of_le (Nat.min_le_left _ _)
      · intro k member
        rcases List.mem_cons.mp member with rfl | later
        · exact Nat.min_le_right _ _
        · exact cap k later

theorem required_processes (jobs processes width : Nat) (positive : 0 < width) :
    Fits jobs processes width ↔ (jobs + width - 1) / width ≤ processes := by
  have upto (n : Nat) : n ≤ processes ↔ n < processes.succ := Nat.lt_succ_iff.symm
  rw [fits_iff, upto, Nat.div_lt_iff_lt_mul positive, Nat.succ_mul]
  omega

/-- One runner per positive probe, before any runner updates the common observation.
    This models the unclaimed follow path, with all probes finishing before any work. -/
def forks (observed : Nat) (wakes : List Nat) :=
  (wakes.filter fun target => decide (observed < target)).length

theorem duplicate_wakes (extra : Nat) :
    let targets := List.replicate (extra + 1) 1
    forks 0 targets = extra + 1 ∧ changes Slot.issued {} (targets.map Signal.wake) = 1 := by
  have tail (n : Nat) : changes Slot.issued {issued := 1, wanted := 1}
      (List.replicate n (.wake 1)) = 0 := by
    induction n with
    | zero => rfl
    | succ n ih =>
      rw [List.replicate_succ, changes]
      change 0 + changes Slot.issued {issued := 1, wanted := 1} _ = 0
      rw [Nat.zero_add, ih]
  constructor
  · simp [forks]
  · rw [List.map_replicate, List.replicate_succ, changes]
    change 1 + changes Slot.issued {issued := 1, wanted := 1} _ = 1
    rw [tail]

/-- Each real change follows completion of the preceding one. -/
def successive (base : Nat) : Nat → List Signal
  | 0 => []
  | n + 1 => .wake (base + 1) :: .ack (base + 1) :: successive (base + 1) n

/-- The cumulative launch bound is tight even for one key and one owner. -/
theorem tight (base count : Nat) :
    let s : Slot := {finished := base, issued := base, wanted := base}
    changes Slot.issued s (successive base count) = count ∧
      changes Slot.wanted s (successive base count) = count := by
  induction count generalizing base with
  | zero => exact ⟨rfl, rfl⟩
  | succ n ih =>
    have next := ih (base + 1)
    dsimp only at next
    simp [successive, changes, step, receive, inc, Nat.max_eq_right (Nat.le_succ base),
      next.1, next.2, Nat.add_comm]

/-- Coalescing is wrong for three obligations requiring distinct effects. -/
theorem separate_effects :
    changes Slot.issued {} [.wake 1, .wake 2, .wake 3, .ack 1, .ack 3] = 2 := by decide

/-- One history for each independent key. Every prefix of the shared service has such
    a decomposition by one_service. Include all required checks and deliveries. -/
abbrev Histories := List (List Signal)

def total (field : Slot → Nat) (hs : Histories) :=
  (hs.map fun events => changes field {} events).sum

def live (hs : Histories) := (hs.map fun events => active (events.foldl step {})).sum

theorem totals (hs : Histories) :
    live hs ≤ hs.length ∧ total Slot.issued hs ≤ total Slot.wanted hs := by
  induction hs with
  | nil => simp [live, total]
  | cons events rest ih =>
    have one : active (events.foldl step {}) ≤ 1 := by unfold active inc; split <;> decide
    have jobs := (bounds events).2.2
    simp only [live, total, List.map_cons, List.sum_cons, List.length_cons] at *
    omega

/-- Sum actual contributions, allowing a job to use fewer than its budget (including
    zero). Examples: simultaneous descendants per active job, bytes per record, CPU
    per launch including exited children, or the number of Git starts per launch. -/
private theorem budget {costs : List Nat} {count unit : Nat}
    (len : costs.length ≤ count) (limit : ∀ c ∈ costs, c ≤ unit) :
    costs.sum ≤ count * unit := by
  exact Nat.le_trans (WarmCost.capacity _ costs unit (Nat.le_refl _) limit)
    (Nat.mul_le_mul_right unit len)

/-- Instantaneous bound. For process counts use base = 1 for the multiplexer alone,
    perKey = 0. For memory also charge for idle entries retained in the table. -/
theorem peak (hs : Histories) (base perKey perLive : Nat) (entries jobs : List Nat)
    (stateCount : entries.length ≤ hs.length) (jobCount : jobs.length ≤ live hs)
    (stateLimit : ∀ c ∈ entries, c ≤ perKey) (jobLimit : ∀ c ∈ jobs, c ≤ perLive) :
    base + entries.sum + jobs.sum ≤ base + hs.length * perKey + live hs * perLive ∧
    base + hs.length * perKey + live hs * perLive ≤ base + hs.length * (perKey + perLive) := by
  constructor
  · exact Nat.add_le_add (Nat.add_le_add_left (budget stateCount stateLimit) _)
      (budget jobCount jobLimit)
  · rw [Nat.mul_add, ← Nat.add_assoc]
    exact Nat.add_le_add_left (Nat.mul_le_mul_right _ (totals hs).1) _

/-- Cumulative bound from empty. Charge each signal, including duplicate wakeups,
    and each launch separately. Fixed costs include any work outside that accounting. -/
theorem work (hs : Histories) (base perMessage perJob : Nat) (messages jobs : List Nat)
    (msgCount : messages.length ≤ (hs.map List.length).sum)
    (jobCount : jobs.length ≤ total Slot.issued hs)
    (msgLimit : ∀ c ∈ messages, c ≤ perMessage) (jobLimit : ∀ c ∈ jobs, c ≤ perJob) :
    base + messages.sum + jobs.sum ≤
      base + (hs.map List.length).sum * perMessage + total Slot.wanted hs * perJob := by
  exact Nat.add_le_add (Nat.add_le_add_left (budget msgCount msgLimit) _)
    (budget (Nat.le_trans jobCount (totals hs).2) jobLimit)

/-- Even without new launches, a positive per-message cost admits no fixed total. -/
theorem no_fixed_work (limit perMessage : Nat) (pos : 0 < perMessage) :
    ∃ history : List Signal,
      changes Slot.issued {} history = 1 ∧ limit < history.length * perMessage := by
  refine ⟨(List.replicate (limit + 1) 1).map Signal.wake, (duplicate_wakes limit).2, ?_⟩
  simp only [List.length_map, List.length_replicate]
  exact Nat.lt_of_lt_of_le (Nat.lt_succ_self _) (Nat.le_mul_of_pos_right _ pos)

/-- Paying the service overhead is worthwhile exactly when it fits inside the work
    saved by eliminating the extra identical passes. Costs use the same units. -/
theorem break_even (extra pass overhead : Nat) :
    pass + overhead ≤ (extra + 1) * pass ↔ overhead ≤ extra * pass := by
  rw [Nat.succ_mul]
  omega

end Background
