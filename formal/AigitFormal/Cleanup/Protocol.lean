import AigitFormal.Cleanup.Space

/-!
Reference protocol for one immutable generation. Each successful user has
an individual ticket until its matching release. Admission and detachment
are serialized with one another. A cleaner crash loses no tickets or durable
phase transitions. A new generation at the old path is a different slot.
-/
namespace Cleanup.Protocol

inductive Phase where
  | live | trash | gone
  deriving DecidableEq

structure Slot where
  phase : Phase := .live
  users : List Nat := []
  /-- Observation only. Count confirmed disposals, not renames or attempts. -/
  disposals : Nat := 0
  deriving DecidableEq

inductive Event where
  | enter (ticket : Nat)
  | leave (ticket : Nat)
  | detach (eligible : Bool)
  | collect | crash
  deriving DecidableEq

def idle (s : Slot) : Bool := s.phase == .live && s.users.isEmpty

def step (s : Slot) : Event → Slot
  | .enter t => if s.phase = .live then { s with users := t :: s.users } else s
  | .leave t => { s with users := discard s.users t }
  | .detach allowed => if allowed && idle s then { s with phase := .trash } else s
  | .collect => if s.phase = .trash then { s with phase := .gone, disposals := s.disposals + 1 }
                else s
  | .crash => s

def run (s : Slot) (events : List Event) : Slot := events.foldl step s

def Valid (s : Slot) : Prop :=
  (s.phase ≠ .live → s.users = []) ∧ s.disposals = if s.phase = .gone then 1 else 0

theorem preserved {s : Slot} (h : Valid s) (event : Event) : Valid (step s event) := by
  obtain ⟨empty, count⟩ := h
  cases event with
  | enter t =>
    simp only [step]
    split
    · next live => simp [Valid, count, live]
    · exact ⟨empty, count⟩
  | leave t =>
    exact ⟨fun closed => by simp [step, discard, empty closed], count⟩
  | detach allowed =>
    simp only [step]
    split
    · next check =>
        simp [idle] at check
        simp [Valid, count, check.2.1, check.2.2]
    · exact ⟨empty, count⟩
  | collect =>
    simp only [step]
    split
    · next staged =>
        have noUsers := empty (by simp [staged])
        simp [Valid, noUsers, count, staged]
    · exact ⟨empty, count⟩
  | crash => exact ⟨empty, count⟩

theorem invariant {s : Slot} (h : Valid s) (events : List Event) : Valid (run s events) := by
  induction events generalizing s with
  | nil => exact h
  | cons e es ih => exact ih (preserved h e)

theorem at_most_once (events : List Event) :
    let s := run {} events
    s.disposals ≤ 1 ∧ (s.disposals = 1 ↔ s.phase = .gone) := by
  have h := (invariant (s := {}) (by simp [Valid]) events).2
  dsimp only
  rw [h]
  split <;> simp_all

private theorem retains {s : Slot} {ticket : Nat} (h : ticket ∈ s.users)
    {event : Event} (other : event ≠ .leave ticket) : ticket ∈ (step s event).users := by
  cases event with
  | leave t =>
    have ne : ticket ≠ t := fun eq => other (by rw [eq])
    simp [step, discard, h, ne]
  | crash => exact h
  | _ =>
    simp only [step]
    split <;> simp [h]

/-- Any interleaving, including other users leaving, retries and crashes,
    preserves an admitted user's generation until that user releases it. -/
theorem protected_interval {s : Slot} {ticket : Nat} (valid : Valid s)
    (active : ticket ∈ s.users) (events : List Event) (held : Event.leave ticket ∉ events) :
    (run s events).phase = .live ∧ ticket ∈ (run s events).users := by
  induction events generalizing s with
  | nil =>
    by_cases live : s.phase = .live
    · exact ⟨live, active⟩
    · exact False.elim (List.ne_nil_of_mem active (valid.1 live))
  | cons e es ih =>
    simp only [List.mem_cons, not_or] at held
    exact ih (preserved valid e) (retains active (Ne.symm held.1)) held.2

theorem no_new_user {s : Slot} (h : s.phase ≠ .live) (ticket : Nat) :
    step s (.enter ticket) = s := by simp [step, h]

private theorem stays_closed {s : Slot} (h : s.phase ≠ .live) (events : List Event) :
    (run s events).phase ≠ .live := by
  induction events generalizing s with
  | nil => exact h
  | cons e es ih =>
    apply ih
    cases e <;> simp [step, idle, h]
    split <;> simp [h]

/-- A later successful collection completes any interrupted detach, even
    if another retry has already removed that generation. -/
theorem recovery {s : Slot} (valid : Valid s) (staged : s.phase = .trash) (events : List Event) :
    let last := run s (events ++ [.collect])
    last.phase = .gone ∧ last.disposals = 1 := by
  have closed := stays_closed (s := s) (by simp [staged]) events
  have last : run s (events ++ [.collect]) = step (run s events) .collect := by
    simp [run, List.foldl_append]
  have gone : (run s (events ++ [.collect])).phase = .gone := by
    rw [last]
    cases h : (run s events).phase <;> simp_all [step]
  exact ⟨gone, by rw [(invariant valid _).2, gone]; rfl⟩

/-- A final read followed by a separate rename admits this interleaving.
    The guarded transition rejects the very same attempted detach. -/
theorem check_then_move_race :
    let before : Slot := {}
    let granted := idle before
    let busy := step before (.enter 7)
    let stale := if granted then { busy with phase := .trash } else busy
    granted = true ∧ 7 ∈ stale.users ∧ stale.phase = .trash ∧
      (step busy (.detach true)).phase = .live := by decide

end Cleanup.Protocol

namespace Cleanup.Quota

/-- Outstanding allocations have to be reserved together. A write consumes
    its reservation. Only confirmed releases reduce actual usage. -/
structure Account where
  used : Nat
  reserved : Nat

inductive Step (limit : Nat) : Account → Account → Prop where
  | reserve (s : Account) (n : Nat) (fits : s.used + s.reserved + n ≤ limit) :
      Step limit s { s with reserved := s.reserved + n }
  | write (s : Account) (n : Nat) (covered : n ≤ s.reserved) :
      Step limit s ⟨s.used + n, s.reserved - n⟩
  | release (s : Account) (n : Nat) (unused : n ≤ s.reserved) :
      Step limit s { s with reserved := s.reserved - n }
  | reclaim (s : Account) (n : Nat) (freed : n ≤ s.used) :
      Step limit s { s with used := s.used - n }

inductive Reach (limit : Nat) (start : Account) : Account → Prop where
  | initial : Reach limit start start
  | next {s t} : Reach limit start s → Step limit s t → Reach limit start t

theorem hard_limit {limit : Nat} {start stop : Account}
    (fits : start.used + start.reserved ≤ limit) (path : Reach limit start stop) :
    stop.used + stop.reserved ≤ limit := by
  induction path with
  | initial => exact fits
  | next _ change ih => cases change <;> simp only <;> omega

theorem independent_checks_overbook :
    70 + 6 ≤ 80 ∧ 70 + 5 ≤ 80 ∧ 80 < 70 + 6 + 5 := by decide

end Cleanup.Quota
