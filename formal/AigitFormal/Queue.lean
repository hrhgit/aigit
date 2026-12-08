set_option linter.unusedSimpArgs false

/-!
# Queue liveness: a queued change leaves the queue, or the owners are told why not

The server's queue, reduced to what decides whether a change can wait forever:

* changes are verified in queue order; verification ends (it has a timeout) with
  pass, fail, or an environment timeout;
* pass starts a landing; while a landing is pending nothing else moves; a landing either
  completes or its recovery fails and is retried;
* an environment timeout puts the change at the back of the queue, at most
  `max_requeues` times (`budget`), then it is rejected;
* new changes arrive at the back at any time, as many as the callers like.

The one rule added for liveness (server: `landing_stall`, owner case "landing stalled"):
after `L` failed recoveries of the same landing the owners are told.

`eventually_leaves`: for any verdicts, any recovery outcomes and any arrivals, the target
change eventually leaves the queue (landed, rejected) or the owners have been told that a
landing is stuck. Verdicts and recovery outcomes are chosen by an adversary.
-/

namespace Queue

structure Entry where
  target : Bool
  /-- environment-timeout requeues left -/
  budget : Nat
deriving Repr, DecidableEq

structure Q where
  q       : List Entry
  /-- a pending landing and how many recoveries of it have failed -/
  landing : Option Nat
  /-- owners told about the stuck landing -/
  told    : Bool
deriving Repr

inductive Verdict where
  | pass | fail | envTimeout
deriving Repr, DecidableEq

/-- One queue step: `v` is what verifying the head says, `ok` whether the pending landing's
recovery succeeds this time. -/
def step (L : Nat) (v : Verdict) (ok : Bool) (s : Q) : Q :=
  match s.landing with
  | some k =>
    if ok then { s with landing := none, told := false }
    else { s with landing := some (k + 1), told := s.told || decide (L ≤ k + 1) }
  | none =>
    match s.q with
    | [] => s
    | h :: rest =>
      match v with
      | .pass => { s with q := rest, landing := some 0 }
      | .fail => { s with q := rest }
      | .envTimeout =>
        if h.budget = 0 then { s with q := rest }
        else { s with q := rest ++ [{ h with budget := h.budget - 1 }] }

/-- Budget of the target, if it is still queued. -/
def tb : List Entry → Option Nat
  | [] => none
  | e :: es => if e.target then some e.budget else tb es

/-- Weight of the changes queued ahead of the target. -/
def ahead : List Entry → Nat
  | [] => 0
  | e :: es => if e.target then 0 else (e.budget + 1) + ahead es

/-- How many entries are the target. -/
def nt : List Entry → Nat
  | [] => 0
  | e :: es => (if e.target then 1 else 0) + nt es

def Settled (s : Q) : Prop := tb s.q = none ∨ s.told = true

structure Env where
  verdict  : Nat → Verdict
  ok       : Nat → Bool
  arrivals : Nat → List Entry

def EnvOk (E : Env) : Prop := ∀ i, ∀ e ∈ E.arrivals i, e.target = false

/-- Step `i` of the world: arrivals join the back, then the server steps. -/
def world (L : Nat) (E : Env) (i : Nat) (s : Q) : Q :=
  step L (E.verdict i) (E.ok i) { s with q := s.q ++ E.arrivals i }

def run (L : Nat) (E : Env) : Nat → Nat → Q → Q
  | _, 0, s => s
  | i, n + 1, s => run L E (i + 1) n (world L E i s)

theorem run_add (L : Nat) (E : Env) :
    ∀ (m i n : Nat) (s : Q), run L E i (m + n) s = run L E (i + m) n (run L E i m s)
  | 0, i, n, s => by simp [run]
  | m + 1, i, n, s => by
    rw [show m + 1 + n = (m + n) + 1 by omega]
    simp only [run]
    rw [run_add L E m (i + 1) n]
    rw [show i + 1 + m = i + (m + 1) by omega]

/-! ## List facts -/

theorem tb_append_of_some {xs : List Entry} {b : Nat} (h : tb xs = some b) (ys : List Entry) :
    tb (xs ++ ys) = some b := by
  induction xs with
  | nil => simp [tb] at h
  | cons e es ih =>
    simp only [tb, List.cons_append] at *
    split <;> simp_all

theorem ahead_append_of_some {xs : List Entry} {b : Nat} (h : tb xs = some b) (ys : List Entry) :
    ahead (xs ++ ys) = ahead xs := by
  induction xs with
  | nil => simp [tb] at h
  | cons e es ih =>
    simp only [tb, ahead, List.cons_append] at *
    split <;> simp_all

theorem nt_append (xs ys : List Entry) : nt (xs ++ ys) = nt xs + nt ys := by
  induction xs with
  | nil => simp [nt]
  | cons e es ih => simp [nt, ih]; omega

theorem nt_zero_of_nontarget : ∀ (ys : List Entry), (∀ e ∈ ys, e.target = false) → nt ys = 0
  | [], _ => rfl
  | y :: ys, h => by
    have hy := h y (List.mem_cons_self ..)
    simp [nt, hy, nt_zero_of_nontarget ys (fun e he => h e (List.mem_cons_of_mem _ he))]

theorem tb_none_of_nt_zero : ∀ (xs : List Entry), nt xs = 0 → tb xs = none
  | [], _ => rfl
  | e :: es, h => by
    cases he : e.target <;> simp [nt, he] at h
    simp [tb, he, tb_none_of_nt_zero es h]

theorem tb_append_target : ∀ (rest : List Entry) (x : Entry), nt rest = 0 → x.target = true →
    tb (rest ++ [x]) = some x.budget
  | [], x, _, hx => by simp [tb, hx]
  | r :: rs, x, h, hx => by
    have hr : r.target = false := by cases hr : r.target <;> simp_all [nt]
    have hrs : nt rs = 0 := by simp [nt, hr] at h; exact h
    simp [tb, hr, tb_append_target rs x hrs hx]

/-! ## One step -/

def R (L : Nat) (s : Q) : Nat :=
  match s.landing with
  | some k => L - k + 1
  | none => 0

def M (L : Nat) (s : Q) : Nat := ahead s.q * (L + 2) + R L s

/-- What one world step does to an unsettled target with budget `b`. -/
theorem one_step (L : Nat) (E : Env) (hE : EnvOk E) (i : Nat) (s : Q) (b : Nat)
    (hb : tb s.q = some b) (hnt : nt s.q ≤ 1) (htold : s.told = false) :
    let s' := world L E i s
    nt s'.q ≤ 1 ∧
      (Settled s' ∨ (∃ b', b' < b ∧ tb s'.q = some b') ∨ (tb s'.q = some b ∧ M L s' < M L s)) := by
  intro s'
  have hA : nt (E.arrivals i) = 0 := nt_zero_of_nontarget _ (hE i)
  have htb : tb (s.q ++ E.arrivals i) = some b := tb_append_of_some hb _
  have hah : ahead (s.q ++ E.arrivals i) = ahead s.q := ahead_append_of_some hb _
  have hnt' : nt (s.q ++ E.arrivals i) ≤ 1 := by rw [nt_append]; omega
  generalize hq : s.q ++ E.arrivals i = q at htb hah hnt'
  have hs' : s' = step L (E.verdict i) (E.ok i) { s with q := q } := by
    simp [s', world, hq]
  rw [hs']
  cases hl : s.landing with
  | some k =>
    cases hok : E.ok i
    · -- recovery failed again
      simp only [step, hl, hok]
      refine ⟨by simpa using hnt', ?_⟩
      by_cases hk : L ≤ k + 1
      · left; right; simp [htold, hk]
      · right; right
        refine ⟨by simpa using htb, ?_⟩
        simp [M, R, hl, hah]; omega
    · -- landing completed
      simp only [step, hl, hok]
      refine ⟨by simpa using hnt', ?_⟩
      right; right
      refine ⟨by simpa using htb, ?_⟩
      simp [M, R, hl, hah]
  | none =>
    cases q with
    | nil => simp [tb] at htb
    | cons h rest =>
      by_cases ht : h.target = true
      · -- the target is at the head
        have hrest : nt rest = 0 := by simp [nt, ht] at hnt'; omega
        have hrb : tb rest = none := tb_none_of_nt_zero rest hrest
        have hbb : h.budget = b := by simp [tb, ht] at htb; exact htb
        cases hv : E.verdict i with
        | pass =>
          simp only [step, hl, hv]
          exact ⟨by simp [hrest], Or.inl (Or.inl hrb)⟩
        | fail =>
          simp only [step, hl, hv]
          exact ⟨by simp [hrest], Or.inl (Or.inl hrb)⟩
        | envTimeout =>
          by_cases h0 : h.budget = 0
          · simp only [step, hl, hv, h0, ite_true]
            exact ⟨by simp [hrest], Or.inl (Or.inl hrb)⟩
          · simp only [step, hl, hv, h0, ite_false]
            refine ⟨by simp [nt_append, hrest, nt, ht], ?_⟩
            right; left
            refine ⟨b - 1, by omega, ?_⟩
            have := tb_append_target rest { h with budget := h.budget - 1 } hrest ht
            simpa [hbb] using this
      · -- someone else is at the head
        have hf : h.target = false := by simpa using ht
        have hrb : tb rest = some b := by simpa [tb, hf] using htb
        have hah' : ahead (h :: rest) = h.budget + 1 + ahead rest := by simp [ahead, hf]
        have hnr : nt rest ≤ 1 := by simp [nt, hf] at hnt'; omega
        have hM0 : M L s = (h.budget + 1 + ahead rest) * (L + 2) + 0 := by
          simp [M, R, hl, ← hah, hah']
        cases hv : E.verdict i with
        | pass =>
          simp only [step, hl, hv]
          refine ⟨hnr, Or.inr (Or.inr ⟨hrb, ?_⟩)⟩
          rw [hM0]; simp [M, R]
          rw [Nat.add_mul, Nat.add_mul]; omega
        | fail =>
          simp only [step, hl, hv]
          refine ⟨hnr, Or.inr (Or.inr ⟨hrb, ?_⟩)⟩
          rw [hM0]; simp [M, R, hl] <;> (rw [Nat.add_mul, Nat.add_mul]; omega)
        | envTimeout =>
          by_cases h0 : h.budget = 0
          · simp only [step, hl, hv, h0, ite_true]
            refine ⟨hnr, Or.inr (Or.inr ⟨hrb, ?_⟩)⟩
            rw [hM0]; simp [M, R, hl] <;> (rw [Nat.add_mul, Nat.add_mul]; omega)
          · simp only [step, hl, hv, h0, ite_false]
            refine ⟨by rw [nt_append]; simp [nt, hf]; omega, Or.inr (Or.inr ⟨tb_append_of_some hrb _, ?_⟩)⟩
            rw [hM0]; simp [M, R, hl, ahead_append_of_some hrb] <;>
              (rw [Nat.add_mul, Nat.add_mul]; omega)

/-! ## Liveness -/

/-- Inner loop: within finitely many steps the target leaves, the owners are told, or the
target's budget goes down. -/
theorem inner (L : Nat) (E : Env) (hE : EnvOk E) (b : Nat) :
    ∀ (m : Nat) (i : Nat) (s : Q), M L s = m → tb s.q = some b → nt s.q ≤ 1 →
      ∃ n, let s' := run L E i n s
        nt s'.q ≤ 1 ∧ (Settled s' ∨ ∃ b', b' < b ∧ tb s'.q = some b') := by
  intro m
  induction m using Nat.strongRecOn with
  | ind m ih =>
    intro i s hm hb hnt
    cases htold : s.told
    · obtain ⟨hnt', hcase⟩ := one_step L E hE i s b hb hnt htold
      rcases hcase with hset | hdown | ⟨hb', hlt⟩
      · exact ⟨1, hnt', Or.inl hset⟩
      · exact ⟨1, hnt', Or.inr hdown⟩
      · obtain ⟨n, hn⟩ := ih (M L (world L E i s)) (hm ▸ hlt) (i + 1) _ rfl hb' hnt'
        exact ⟨n + 1, by simpa [run] using hn⟩
    · exact ⟨0, hnt, Or.inl (Or.inr htold)⟩

/-- Main theorem. -/
theorem eventually_leaves (L : Nat) (E : Env) (hE : EnvOk E) :
    ∀ (b : Nat) (i : Nat) (s : Q), tb s.q = some b → nt s.q ≤ 1 →
      ∃ n, Settled (run L E i n s) := by
  intro b
  induction b using Nat.strongRecOn with
  | ind b ih =>
    intro i s hb hnt
    obtain ⟨n, hnt', hres⟩ := inner L E hE b (M L s) i s rfl hb hnt
    rcases hres with hset | ⟨b', hlt, hb'⟩
    · exact ⟨n, hset⟩
    · obtain ⟨n2, hn2⟩ := ih b' hlt (i + n) _ hb' hnt'
      exact ⟨n + n2, by rw [run_add]; exact hn2⟩

end Queue
