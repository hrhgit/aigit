import AigitFormal.QueueV2.Model

/-!
# The new queue's liveness

`eventually_leaves`: whatever the hooks answer, however main moves, whatever arrives, is
cancelled or retried, a queued request (the target) leaves the queue within `M c q` steps, or
within that many steps an alarm is up on it or on a request ahead of it.

The measure `M` adds up a weight for every entry up to the target: pending answers left before
the alarm (each worth more than the wait it causes), asks left before "main moved" gives up,
ticks left to wait, and one for being there. Every step lowers it: either the runner asks
about an entry up to the target, or nobody up to the target is queued and a tick passes for
all of them.
-/

set_option linter.unusedSimpArgs false

namespace QueueV2

def w (c : Cfg) (e : E) : Nat := (c.A - e.p) * (c.R + 2) + (c.MAX - e.a) + e.t + 1

def M (c : Cfg) : List E → Nat
  | [] => 0
  | e :: es => w c e + (if e.target then 0 else M c es)

/-- Some entry up to the target is queued. -/
def pq : List E → Bool
  | [] => false
  | e :: es => decide (e.t = 0) || (!e.target && pq es)

/-! ## Cancels, retries, arrivals -/

theorem filter_ok (c : Cfg) (f : E → Bool) (hf : ∀ e, f e = false → e.target = false) :
    ∀ q : List E, tb (q.filter f) = tb q ∧ M c (q.filter f) ≤ M c q ∧
      (aa (q.filter f) = true → aa q = true) ∧ nt (q.filter f) = nt q
  | [] => by simp
  | e :: es => by
    obtain ⟨h1, h2, h3, h4⟩ := filter_ok c f hf es
    cases hfe : f e
    · have ht := hf e hfe
      simp only [List.filter_cons, hfe, tb, List.any_cons, ht, Bool.false_or, M, aa, nt] at *
      refine ⟨h1, by simp; omega, fun h => by simp [h3 h], by simp [h4]⟩
    · simp only [List.filter_cons, hfe, ite_true, tb, List.any_cons, M, aa, nt] at *
      refine ⟨by rw [h1], ?_, fun h => ?_, by rw [h4]⟩
      · split <;> omega
      · cases ht : e.target <;> cases hal : e.alarm <;> simp_all

theorem w_retried (c : Cfg) (b : Bool) (e : E) : w c (retried b e) ≤ w c e := by
  cases b <;> simp [retried, w]

theorem retry_ok (c : Cfg) (g : E → Bool) :
    ∀ q : List E, tb (q.map fun e => retried (g e) e) = tb q ∧
      M c (q.map fun e => retried (g e) e) ≤ M c q ∧
      aa (q.map fun e => retried (g e) e) = aa q ∧ nt (q.map fun e => retried (g e) e) = nt q
  | [] => by simp
  | e :: es => by
    obtain ⟨h1, h2, h3, h4⟩ := retry_ok c g es
    have hw := w_retried c (g e) e
    have ht : (retried (g e) e).target = e.target := by cases g e <;> rfl
    have ha : (retried (g e) e).alarm = e.alarm := by cases g e <;> rfl
    simp only [List.map_cons, tb, List.any_cons, M, aa, nt, ht, ha] at *
    refine ⟨by rw [h1], ?_, by rw [h3], by rw [h4]⟩
    split <;> omega

theorem append_ok (c : Cfg) (xs : List E) (hx : ∀ e ∈ xs, e.target = false) :
    ∀ q : List E, tb q = true →
      tb (q ++ xs) = true ∧ M c (q ++ xs) = M c q ∧ aa (q ++ xs) = aa q ∧ nt (q ++ xs) = nt q
  | [], h => by simp [tb] at h
  | e :: es, h => by
    have hnx : nt xs = 0 := by
      clear h
      induction xs with
      | nil => rfl
      | cons x xs ih =>
        simp only [nt, hx x (List.mem_cons_self ..)]
        simpa using ih (fun e he => hx e (List.mem_cons_of_mem _ he))
    cases ht : e.target
    · have hes : tb es = true := by simpa [tb, ht] using h
      obtain ⟨h1, h2, h3, h4⟩ := append_ok c xs hx es hes
      simp only [List.cons_append, tb, List.any_cons, M, aa, nt, ht] at *
      simp_all
    · simp only [List.cons_append, tb, List.any_cons, M, aa, nt, ht]
      have : ∀ l : List E, nt (l ++ xs) = nt l := by
        intro l; induction l with
        | nil => simp only [List.nil_append, nt]; exact hnx
        | cons y ys ih => simp [nt, ih]
      simp [this]

/-! ## A tick -/

theorem tick_ok (c : Cfg) :
    ∀ q : List E, tb (tick c q) = tb q ∧ aa (tick c q) = aa q ∧ nt (tick c q) = nt q ∧
      M c (tick c q) ≤ M c q ∧ (pq q = true → pq (tick c q) = true) ∧
      (c.reask = true → tb q = true → pq q = false → M c (tick c q) < M c q)
  | [] => by simp [tick, tb]
  | e :: es => by
    obtain ⟨h1, h2, h3, h4, h5, h6⟩ := tick_ok c es
    have hcons : tick c (e :: es) = tk c e :: tick c es := rfl
    rw [hcons]
    generalize hte : tk c e = e'
    have ht : e'.target = e.target := by rw [← hte]; simp only [tk]; split <;> rfl
    have ha : e'.alarm = e.alarm := by rw [← hte]; simp only [tk]; split <;> rfl
    have hw : w c e' ≤ w c e := by
      rw [← hte]; simp only [tk]; split
      · simp only [w]; omega
      · exact Nat.le_refl _
    have h0 : e.t = 0 → e'.t = 0 := by intro h; rw [← hte]; simp [tk, h]
    have hlt : c.reask = true → e.t ≠ 0 → w c e' < w c e := by
      intro hr h; rw [← hte]
      have : 0 < e.t := by omega
      simp only [tk, hr, this, decide_true, Bool.and_self, ite_true, w]; omega
    simp only [tb, List.any_cons, aa, nt, M, pq, ht, ha] at *
    refine ⟨by rw [h1], by rw [h2], by rw [h3], ?_, ?_, ?_⟩
    · split <;> omega
    · intro h
      cases hz : decide (e.t = 0)
      · cases htg : e.target <;> simp_all
      · simp at hz; simp [h0 hz]
    · intro hr htb hpq
      have hne : e.t ≠ 0 := by intro h; simp [h] at hpq
      have := hlt hr hne
      cases htg : e.target
      · simp [htg] at htb hpq; have := h4; simp [htg]; omega
      · simp [htg]; omega

/-! ## An ask -/

theorem nt_ask_le (c : Cfg) (ans : Ans) (mv : Bool) : ∀ q : List E, nt (ask c ans mv q) ≤ nt q
  | [] => by simp [ask]
  | e :: es => by
    have ih := nt_ask_le c ans mv es
    simp only [ask]; split
    · cases ans <;> simp only [outcome] <;> (repeat' split) <;> simp [nt] <;> omega
    · simp [nt]; omega

theorem ask_ok (c : Cfg) (ans : Ans) (mv : Bool) :
    ∀ q : List E, nt q ≤ 1 → tb q = true → aa q = false →
      Settled (ask c ans mv q) ∨
        (nt (ask c ans mv q) ≤ 1 ∧ M c (ask c ans mv q) + (if pq q then 1 else 0) ≤ M c q)
  | [], _, h, _ => by simp [tb] at h
  | e :: es, hnt, htb, haa => by
    have hnt' := nt_ask_le c ans mv (e :: es)
    have hal : e.alarm = false := by simp [aa] at haa; exact haa.1
    by_cases hz : e.t = 0
    · have hask : ask c ans mv (e :: es) = outcome c ans mv e ++ es := by simp [ask, hz]
      rw [hask] at hnt' ⊢
      have hpq : pq (e :: es) = true := by simp [pq, hz]
      simp only [hpq, ite_true]
      cases htg : e.target
      · -- someone ahead of the target
        have hes : tb es = true := by simpa [tb, htg] using htb
        have hMq : M c (e :: es) = w c e + M c es := by simp [M, htg]
        rw [hMq]
        cases ans with
        | deny => right; simp [outcome] at hnt' ⊢; exact ⟨by simp [nt, htg] at hnt; omega, by simp [w]; omega⟩
        | allow =>
          simp only [outcome]
          by_cases hm : mv = true
          · simp only [hm, ite_true]; split
            · right; simp at hnt' ⊢; exact ⟨by simp [nt, htg] at hnt; omega, by simp [w]; omega⟩
            · right; refine ⟨by simp [nt] at hnt ⊢; omega, ?_⟩
              simp [M, htg, w]; omega
          · simp only [show mv = false by simpa using hm]
            right; simp at hnt' ⊢; exact ⟨by simp [nt, htg] at hnt; omega, by simp [w]; omega⟩
        | pending =>
          simp only [outcome]
          by_cases hA : c.A ≤ e.p + 1
          · left; right; simp [aa, hA]
          · right; refine ⟨by simp [nt] at hnt ⊢; omega, ?_⟩
            simp [M, htg, w, hal]
            have : c.A - (e.p + 1) + 1 ≤ c.A - e.p := by omega
            have : (c.A - (e.p + 1)) * (c.R + 2) + (c.R + 2) ≤ (c.A - e.p) * (c.R + 2) := by
              rw [← Nat.succ_mul]; exact Nat.mul_le_mul_right _ this
            omega
      · -- the target itself
        have hnes : nt es = 0 := by simp [nt, htg] at hnt; omega
        have htes : tb es = false := by
          clear hask hnt' htb haa hpq
          induction es with
          | nil => rfl
          | cons x xs ih =>
            cases hx : x.target <;> simp_all [nt, tb]
        have hMq : M c (e :: es) = w c e := by simp [M, htg]
        rw [hMq]
        cases ans with
        | deny => left; left; simpa [outcome] using htes
        | allow =>
          simp only [outcome]
          by_cases hm : mv = true
          · simp only [hm, ite_true]; split
            · left; left; simpa using htes
            · right; refine ⟨by simp [nt] at hnt ⊢; omega, ?_⟩
              simp [M, htg, w]; omega
          · simp only [show mv = false by simpa using hm]
            left; left; simpa using htes
        | pending =>
          simp only [outcome]
          by_cases hA : c.A ≤ e.p + 1
          · left; right; simp [aa, hA]
          · right; refine ⟨by simp [nt] at hnt ⊢; omega, ?_⟩
            simp [M, htg, w, hal]
            have : c.A - (e.p + 1) + 1 ≤ c.A - e.p := by omega
            have : (c.A - (e.p + 1)) * (c.R + 2) + (c.R + 2) ≤ (c.A - e.p) * (c.R + 2) := by
              rw [← Nat.succ_mul]; exact Nat.mul_le_mul_right _ this
            omega
    · have hask : ask c ans mv (e :: es) = e :: ask c ans mv es := by simp [ask, hz]
      rw [hask] at hnt' ⊢
      cases htg : e.target
      · have hes : tb es = true := by simpa [tb, htg] using htb
        have hnes : nt es ≤ 1 := by simp [nt, htg] at hnt; omega
        have haes : aa es = false := by simpa [aa, hal, htg] using haa
        have hpq : pq (e :: es) = pq es := by simp [pq, hz, htg]
        rw [hpq]
        rcases ask_ok c ans mv es hnes hes haes with hs | ⟨h1, h2⟩
        · left
          rcases hs with hs | hs
          · left; simp only [tb, List.any_cons, htg, Bool.false_or]; exact hs
          · right; simp [aa, htg, hs]
        · right
          refine ⟨by simp [nt, htg]; exact h1, ?_⟩
          simp [M, htg]; omega
      · right
        have hpq : pq (e :: es) = false := by simp [pq, hz, htg]
        simp only [hpq]
        refine ⟨Nat.le_trans hnt' hnt, ?_⟩
        simp [M, htg]

/-! ## One world step, and the theorem -/

theorem world_ok (c : Cfg) (hr : c.reask = true) (env : Env) (hE : EnvOk env) (i : Nat)
    (q : List E) (hnt : nt q ≤ 1) (hs : ¬ Settled q) :
    Settled (world c env i q) ∨ (nt (world c env i q) ≤ 1 ∧ M c (world c env i q) < M c q) := by
  have htb : tb q = true := by
    cases h : tb q
    · exact absurd (Or.inl h) hs
    · rfl
  have haa : aa q = false := by
    cases h : aa q
    · rfl
    · exact absurd (Or.inr h) hs
  obtain ⟨f1, f2, f3, f4⟩ := filter_ok c (fun e => !env.cancel i e)
    (fun e h => hE.2 i e (by simpa using h)) q
  obtain ⟨r1, r2, r3, r4⟩ := retry_ok c (env.retry i) (q.filter fun e => !env.cancel i e)
  generalize hq0 : (q.filter fun e => !env.cancel i e).map (fun e => retried (env.retry i e) e)
    = q0 at r1 r2 r3 r4
  obtain ⟨a1, a2, a3, a4⟩ := append_ok c (env.arrivals i) (hE.1 i) q0 (by rw [r1, f1, htb])
  generalize hq1 : q0 ++ env.arrivals i = q1 at a1 a2 a3 a4
  obtain ⟨t1, t2, t3, t4, t5, t6⟩ := tick_ok c q1
  have hw : world c env i q = ask c (env.ans i) (env.moved i) (tick c q1) := by
    simp only [world, ← hq0, ← hq1]
  rw [hw]
  have haa1 : aa q1 = false := by
    cases h : aa q1
    · rfl
    · rw [a3, r3] at h; rw [f3 h] at haa; cases haa
  have hnt1 : nt q1 ≤ 1 := by omega
  rcases ask_ok c (env.ans i) (env.moved i) (tick c q1) (by omega) (by rw [t1]; exact a1)
      (by rw [t2]; exact haa1) with h | ⟨h1, h2⟩
  · left; exact h
  · right; refine ⟨h1, ?_⟩
    cases hp : pq q1
    · have := t6 hr a1 hp
      split at h2 <;> omega
    · simp [t5 hp] at h2; omega

theorem M_pos (c : Cfg) : ∀ q : List E, tb q = true → 1 ≤ M c q
  | [], h => by simp [tb] at h
  | e :: es, _ => by simp only [M, w]; omega

/-- Main theorem: within `M c q` steps the target has left the queue, or an alarm is up on it
or on a request ahead of it. -/
theorem eventually_leaves (c : Cfg) (hr : c.reask = true) (env : Env) (hE : EnvOk env) :
    ∀ (i : Nat) (q : List E), nt q ≤ 1 → ∃ n, n ≤ M c q ∧ Settled (run c env i n q) := by
  intro i q
  induction hm : M c q using Nat.strongRecOn generalizing i q with
  | ind m ih =>
    intro hnt
    by_cases hs : Settled q
    · exact ⟨0, by omega, hs⟩
    · rcases world_ok c hr env hE i q hnt hs with h | ⟨h1, h2⟩
      · have : tb q = true := by
          cases h' : tb q
          · exact absurd (Or.inl h') hs
          · rfl
        exact ⟨1, by have := M_pos c q this; omega, h⟩
      · obtain ⟨n, hn, hs'⟩ := ih _ (hm ▸ h2) (i + 1) _ rfl h1
        exact ⟨n + 1, by omega, hs'⟩

end QueueV2
