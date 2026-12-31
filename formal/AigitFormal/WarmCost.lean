import AigitFormal.WarmCopy

/-! One key represents all inputs, assuming the language adapter identifies them faithfully. -/
namespace WarmCost

structure Key where
  language : String
  tool : String
  settings : String
  inputs : String
  location : Option String
  deriving DecidableEq

theorem separate {a b : Key} (h : a.language ≠ b.language) : a ≠ b := by
  intro eq
  exact h (congrArg Key.language eq)

/-- Failed builds leave the key absent. Requests recheck after acquiring their turn. -/
structure Request where
  id : Key
  success : Bool

def advance (ready : List Key) (r : Request) : List Key :=
  if r.success then r.id :: ready else ready

def attempts (k : Key) (ready : List Key) : List Request → Nat
  | [] => 0
  | r :: rs => (if r.id = k ∧ k ∉ ready then 1 else 0) + attempts k (advance ready r) rs

theorem no_repeat {k : Key} {ready : List Key} (h : k ∈ ready) (rs : List Request) :
    attempts k ready rs = 0 := by
  induction rs generalizing ready with
  | nil => rfl
  | cons r rs ih =>
    have keep : k ∈ advance ready r := by unfold advance; split <;> simp [h]
    simp [attempts, h, ih keep]

/-- Other languages may be interleaved arbitrarily. -/
theorem once {k : Key} {ready : List Key} (h : k ∉ ready) (rs : List Request)
    (ok : ∀ r ∈ rs, r.id = k → r.success = true) :
    attempts k ready rs = if k ∈ rs.map Request.id then 1 else 0 := by
  induction rs generalizing ready with
  | nil => simp [attempts]
  | cons r rs ih =>
    by_cases same : r.id = k
    · have done : k ∈ advance ready r := by simp [advance, ok r (by simp) same, same]
      simp [attempts, same, h, no_repeat done]
    · have absent : k ∉ advance ready r := by
        unfold advance
        split <;> simp [h, Ne.symm same]
      have tail := ih absent (fun s hs => ok s (List.mem_cons_of_mem _ hs))
      simp [attempts, same, Ne.symm same, tail]

theorem retry {k : Key} {ready : List Key} (h : k ∉ ready) :
    attempts k ready [⟨k, false⟩, ⟨k, true⟩] = 2 := by simp [attempts, advance, h]

/-- Any successful competing schedule has to obtain every absent key at least once.
    With a stable cache and successful publications, rechecking attains this lower bound
    for any mix of languages and nonnegative per-key compilation weights. -/
theorem least_build_work (keys ready : List Key) (rs : List Request) (weight other : Key → Nat)
    (ok : ∀ r ∈ rs, r.success = true)
    (covers : ∀ k ∈ rs.map Request.id, k ∉ ready → 1 ≤ other k) :
    (keys.map fun k => attempts k ready rs * weight k).sum ≤
      (keys.map fun k => other k * weight k).sum := by
  induction keys with
  | nil => exact Nat.le_refl _
  | cons k ks ih =>
    simp only [List.map_cons, List.sum_cons]
    apply Nat.add_le_add _ ih
    apply Nat.mul_le_mul_right
    by_cases h : k ∈ ready
    · simp [no_repeat h]
    · rw [once h rs (fun r hr _ => ok r hr)]
      split
      · rename_i requested
        exact covers k requested h
      · exact Nat.zero_le _

/-- CPU work for simultaneous misses. Startup and verification are extra over a direct build. -/
structure Batch where
  id : Key
  followers : Nat
  startup : Nat
  verify : Nat
  build : Nat
  publish : Nat
  restore : Nat
  coordination : Nat

def separateWork (b : Batch) := (b.followers + 1) * b.build

def sharedWork (b : Batch) := b.build + b.publish + b.followers * b.restore +
  (b.followers + 1) * (b.startup + b.verify + b.coordination)

theorem break_even (b : Batch) : sharedWork b ≤ separateWork b ↔
    b.publish + b.followers * b.restore + (b.followers + 1) *
      (b.startup + b.verify + b.coordination) ≤ b.followers * b.build := by
  unfold sharedWork separateWork
  rw [Nat.add_mul b.followers 1 b.build, Nat.one_mul]
  omega

theorem mixed (bs : List Batch) (h : ∀ b ∈ bs, sharedWork b ≤ separateWork b) :
    (bs.map sharedWork).sum ≤ (bs.map separateWork).sum := by
  induction bs with
  | nil => exact Nat.le_refl _
  | cons b bs ih =>
    simp only [List.map_cons, List.sum_cons]
    exact Nat.add_le_add (h b (by simp)) (ih fun c hc => h c (List.mem_cons_of_mem _ hc))

/-- A parallel schedule has to fit all CPU work into the available processors.
    This lower bound also applies to schedules with idle time and contention. -/
theorem capacity (work : Nat) (loads : List Nat) (elapsed : Nat)
    (accounted : work ≤ loads.sum) (fits : ∀ t ∈ loads, t ≤ elapsed) :
    work ≤ loads.length * elapsed := by
  apply Nat.le_trans accounted
  clear accounted
  induction loads with
  | nil => simp
  | cons t ts ih =>
    rw [List.length_cons, Nat.succ_mul, Nat.add_comm, List.sum_cons]
    exact Nat.add_le_add (fits t (by simp)) (ih fun d hd => fits d (List.mem_cons_of_mem _ hd))

/-- Time until all clients finish, relative to a common start. -/
def finish (leader : Nat) (clients : List (Nat × Nat)) : Nat :=
  clients.foldr (fun c rest => max (c.1 + c.2) rest) leader

theorem deadline (leader limit : Nat) (clients : List (Nat × Nat)) :
    finish leader clients ≤ limit ↔
      leader ≤ limit ∧ ∀ c ∈ clients, c.1 + c.2 ≤ limit := by
  induction clients with
  | nil => simp [finish]
  | cons c cs ih =>
    change max (c.1 + c.2) (finish leader cs) ≤ limit ↔ _
    rw [Nat.max_le, ih]
    simp [and_left_comm]

theorem cheaper_but_later (id : Key) :
    let b : Batch := ⟨id, 2, 1, 1, 20, 1, 2, 1⟩
    sharedWork b < separateWork b ∧ 20 < finish 24 [(24, 2), (24, 2)] := by
  simp [sharedWork, separateWork, finish]

/-- Include time spent choosing and both directions of prediction error. -/
theorem prediction (estimate actual : WarmCopy.Start → Nat) (own : WarmCopy.Start)
    (options : List WarmCopy.Start) (other : WarmCopy.Start) (member : other ∈ own :: options)
    (err selectTime : Nat)
    (low : ∀ s, actual s ≤ estimate s + err) (high : ∀ s, estimate s ≤ actual s + err) :
    selectTime + actual (WarmCopy.pick estimate own options) ≤ actual other + 2 * err + selectTime := by
  obtain ⟨base, candidates⟩ := WarmCopy.pick_le estimate own options
  have better : estimate (WarmCopy.pick estimate own options) ≤ estimate other := by
    rcases List.mem_cons.mp member with rfl | hm
    · exact base
    · exact candidates other hm
  have lower := low (WarmCopy.pick estimate own options)
  have upper := high other
  omega

end WarmCost
