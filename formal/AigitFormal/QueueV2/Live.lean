import AigitFormal.QueueV2.Alarm

/-!
# The new queue moves only on pending answers

`leaves_unless_pending`: with the fallback on, whatever the hooks answer, however main moves,
whatever arrives, is cancelled, retried or replaced, for any bound `P`, a queued request (the
target) leaves the queue within `M P c q` steps, or within that many steps some request up to
it (it included) has been answered "pending" `P` times. So the queue is held up only by
pending answers, each one for at most `R + 1` ticks, and replacing a version does not restart
anything.

"Up to it" cannot be narrowed to the target itself: a request ahead that answers "pending"
and is asked again at once (retried from outside, or a short fallback) is the first queued
entry at every step, and the target is never asked. The alarm by time (`eventually_leaves`)
is what then points at the target itself.

The measure `M` adds up a weight for every entry up to the target: pending answers left
before `P` (each worth more than the wait it causes), asks left before "main moved" gives up,
ticks left to wait, and one for being there. Retries and replacements only lower `t`, and keep
`p` and `a`. Every step lowers `M`: either the runner asks about an entry up to the target, or
nobody up to the target is queued and the fallback brings each one a tick nearer.
-/

set_option linter.unusedSimpArgs false

namespace QueueV2

def w (P : Nat) (c : Cfg) (e : E) : Nat := (P - e.p) * (c.R + 2) + (c.MAX - e.a) + e.t + 1

def M (P : Nat) (c : Cfg) : List E → Nat
  | [] => 0
  | e :: es => w P c e + (if e.target then 0 else M P c es)

/-- Some entry up to the target is queued. -/
def pq : List E → Bool
  | [] => false
  | e :: es => decide (e.t = 0) || (!e.target && pq es)

/-- Some entry up to the target (the target included) has been answered "pending" `P`
times. -/
def hp (P : Nat) : List E → Bool
  | [] => false
  | e :: es => decide (P ≤ e.p) || (!e.target && hp P es)

/-- The target has left the queue, or some entry up to it has had `P` pending answers. -/
def Done (P : Nat) (q : List E) : Prop := tb q = false ∨ hp P q = true

/-! ## Cancels, retries, replacements, arrivals -/

theorem filter_ok (P : Nat) (c : Cfg) (f : E → Bool) (hf : ∀ e, f e = false → e.target = false) :
    ∀ q : List E, tb (q.filter f) = tb q ∧ M P c (q.filter f) ≤ M P c q ∧
      (hp P (q.filter f) = true → hp P q = true) ∧ nt (q.filter f) = nt q
  | [] => by simp
  | e :: es => by
    obtain ⟨h1, h2, h3, h4⟩ := filter_ok P c f hf es
    cases hfe : f e
    · have ht := hf e hfe
      simp only [List.filter_cons, hfe, tb, List.any_cons, ht, Bool.false_or, M, hp, nt] at *
      refine ⟨h1, by simp; omega, fun h => by simp [h3 h], by simp [h4]⟩
    · simp only [List.filter_cons, hfe, ite_true, tb, List.any_cons, M, hp, nt] at *
      refine ⟨by rw [h1], ?_, fun h => ?_, by rw [h4]⟩
      · split <;> omega
      · by_cases hP : P ≤ e.p <;> cases ht : e.target <;> simp_all

theorem adj_ok (P : Nat) (c : Cfg) (g : E → E)
    (hg : ∀ e, (g e).target = e.target ∧ (g e).p = e.p ∧ w P c (g e) ≤ w P c e) :
    ∀ q : List E, tb (q.map g) = tb q ∧ M P c (q.map g) ≤ M P c q ∧
      hp P (q.map g) = hp P q ∧ nt (q.map g) = nt q
  | [] => by simp
  | e :: es => by
    obtain ⟨h1, h2, h3, h4⟩ := adj_ok P c g hg es
    obtain ⟨ht, hpe, hw⟩ := hg e
    simp only [List.map_cons, tb, List.any_cons, M, hp, nt, ht, hpe] at *
    refine ⟨by rw [h1], ?_, by rw [h3], by rw [h4]⟩
    split <;> omega

theorem w_adj (P : Nat) (c : Cfg) (env : Env) (i : Nat) (e : E) :
    (adj env i e).target = e.target ∧ (adj env i e).p = e.p ∧ w P c (adj env i e) ≤ w P c e := by
  obtain ⟨k1, k2, k3, -, -, k6⟩ := adj_keeps env i e
  refine ⟨k1, k2, ?_⟩
  simp only [w, k2, k3]; omega

theorem append_ok (P : Nat) (c : Cfg) (xs : List E) (hx : ∀ e ∈ xs, e.target = false) :
    ∀ q : List E, tb q = true →
      tb (q ++ xs) = true ∧ M P c (q ++ xs) = M P c q ∧ hp P (q ++ xs) = hp P q ∧
        nt (q ++ xs) = nt q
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
      obtain ⟨h1, h2, h3, h4⟩ := append_ok P c xs hx es hes
      simp only [List.cons_append, tb, List.any_cons, M, hp, nt, ht] at *
      simp_all
    · simp only [List.cons_append, tb, List.any_cons, M, hp, nt, ht]
      have : ∀ l : List E, nt (l ++ xs) = nt l := by
        intro l; induction l with
        | nil => simp only [List.nil_append, nt]; exact hnx
        | cons y ys ih => simp [nt, ih]
      simp [this]

/-! ## A tick -/

theorem tk_keeps (c : Cfg) (e : E) :
    (tk c e).target = e.target ∧ (tk c e).p = e.p ∧ (tk c e).a = e.a ∧ (tk c e).t ≤ e.t ∧
      (e.t = 0 → (tk c e).t = 0) ∧ (c.reask = true → e.t ≠ 0 → (tk c e).t < e.t) := by
  refine ⟨rfl, rfl, rfl, ?_, ?_, ?_⟩
  · simp only [tk]; split <;> omega
  · intro h; simp [tk, h]
  · intro hr h
    have : 0 < e.t := by omega
    simp only [tk, hr, this, decide_true, Bool.and_self, ite_true]; omega

theorem tick_ok (P : Nat) (c : Cfg) :
    ∀ q : List E, tb (tick c q) = tb q ∧ hp P (tick c q) = hp P q ∧ nt (tick c q) = nt q ∧
      M P c (tick c q) ≤ M P c q ∧ (pq q = true → pq (tick c q) = true) ∧
      (c.reask = true → tb q = true → pq q = false → M P c (tick c q) < M P c q)
  | [] => by simp [tick, tb]
  | e :: es => by
    obtain ⟨h1, h2, h3, h4, h5, h6⟩ := tick_ok P c es
    have hcons : tick c (e :: es) = tk c e :: tick c es := rfl
    rw [hcons]
    obtain ⟨ht, hpe, ha, htle, h0, hlt⟩ := tk_keeps c e
    generalize tk c e = e' at ht hpe ha htle h0 hlt
    have hw : w P c e' ≤ w P c e := by simp only [w, hpe, ha]; omega
    have hwlt : c.reask = true → e.t ≠ 0 → w P c e' < w P c e := by
      intro hr h; have := hlt hr h; simp only [w, hpe, ha]; omega
    simp only [tb, List.any_cons, hp, nt, M, pq, ht, hpe] at *
    refine ⟨by rw [h1], by rw [h2], by rw [h3], ?_, ?_, ?_⟩
    · split <;> omega
    · intro h
      cases hz : decide (e.t = 0)
      · cases htg : e.target <;> simp_all
      · simp at hz; simp [h0 hz]
    · intro hr htb hpq
      have hne : e.t ≠ 0 := by intro h; simp [h] at hpq
      have := hwlt hr hne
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

/-- A pending answer lowers the weight by more than the wait it causes. -/
theorem w_pending (P : Nat) (c : Cfg) (e : E) (hp0 : ¬ P ≤ e.p + 1) (ht : e.t = 0) :
    w P c { e with p := e.p + 1, a := e.a + 1, t := c.R + 1 } + 1 ≤ w P c e := by
  simp only [w, ht]
  have : P - (e.p + 1) + 1 ≤ P - e.p := by omega
  have : (P - (e.p + 1)) * (c.R + 2) + (c.R + 2) ≤ (P - e.p) * (c.R + 2) := by
    rw [← Nat.succ_mul]; exact Nat.mul_le_mul_right _ this
  omega

theorem ask_ok (P : Nat) (c : Cfg) (ans : Ans) (mv : Bool) :
    ∀ q : List E, nt q ≤ 1 → tb q = true → hp P q = false →
      Done P (ask c ans mv q) ∨
        (nt (ask c ans mv q) ≤ 1 ∧ M P c (ask c ans mv q) + (if pq q then 1 else 0) ≤ M P c q)
  | [], _, h, _ => by simp [tb] at h
  | e :: es, hnt, htb, hhp => by
    have hnt' := nt_ask_le c ans mv (e :: es)
    have hpe : ¬ P ≤ e.p := by simp [hp] at hhp; omega
    by_cases hz : e.t = 0
    · have hask : ask c ans mv (e :: es) = outcome c ans mv e ++ es := by simp [ask, hz]
      rw [hask] at hnt' ⊢
      have hpq : pq (e :: es) = true := by simp [pq, hz]
      simp only [hpq, ite_true]
      cases htg : e.target
      · -- someone ahead of the target
        have hMq : M P c (e :: es) = w P c e + M P c es := by simp [M, htg]
        rw [hMq]
        cases ans with
        | deny =>
          right; simp [outcome] at hnt' ⊢
          exact ⟨by simp [nt, htg] at hnt; omega, by simp [w]; omega⟩
        | drop =>
          right; simp [outcome] at hnt' ⊢
          exact ⟨by simp [nt, htg] at hnt; omega, by simp [w]; omega⟩
        | allow =>
          simp only [outcome]
          by_cases hm : mv = true
          · simp only [hm, ite_true]; split
            · right; simp at hnt' ⊢
              exact ⟨by simp [nt, htg] at hnt; omega, by simp [w]; omega⟩
            · right; refine ⟨by simp [nt] at hnt ⊢; omega, ?_⟩
              simp [M, htg, w]; omega
          · simp only [show mv = false by simpa using hm]
            right; simp at hnt' ⊢
            exact ⟨by simp [nt, htg] at hnt; omega, by simp [w]; omega⟩
        | pending =>
          simp only [outcome]
          by_cases hA : P ≤ e.p + 1
          · left; right; simp [hp, hA]
          · right; refine ⟨by simp [nt] at hnt ⊢; omega, ?_⟩
            have := w_pending P c e hA hz
            simp only [List.singleton_append, M, htg]; simp; simp only [htg] at this; omega
      · -- the target itself
        have hnes : nt es = 0 := by simp [nt, htg] at hnt; omega
        have htes : tb es = false := by
          clear hask hnt' htb hhp hpq
          induction es with
          | nil => rfl
          | cons x xs ih =>
            cases hx : x.target <;> simp_all [nt, tb]
        have hMq : M P c (e :: es) = w P c e := by simp [M, htg]
        rw [hMq]
        cases ans with
        | deny => left; left; simpa [outcome] using htes
        | drop => left; left; simpa [outcome] using htes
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
          by_cases hA : P ≤ e.p + 1
          · left; right; simp [hp, hA]
          · right; refine ⟨by simp [nt] at hnt ⊢; omega, ?_⟩
            have := w_pending P c e hA hz
            simp only [List.singleton_append, M, htg]; simp; simp only [htg] at this; omega
    · have hask : ask c ans mv (e :: es) = e :: ask c ans mv es := by simp [ask, hz]
      rw [hask] at hnt' ⊢
      cases htg : e.target
      · have hes : tb es = true := by simpa [tb, htg] using htb
        have hnes : nt es ≤ 1 := by simp [nt, htg] at hnt; omega
        have hhes : hp P es = false := by simpa [hp, hpe, htg] using hhp
        have hpq : pq (e :: es) = pq es := by simp [pq, hz, htg]
        rw [hpq]
        rcases ask_ok P c ans mv es hnes hes hhes with hs | ⟨h1, h2⟩
        · left
          rcases hs with hs | hs
          · left; simp only [tb, List.any_cons, htg, Bool.false_or]; exact hs
          · right; simp [hp, htg, hs]
        · right
          refine ⟨by simp [nt, htg]; exact h1, ?_⟩
          simp [M, htg]; omega
      · right
        have hpq : pq (e :: es) = false := by simp [pq, hz, htg]
        simp only [hpq]
        refine ⟨Nat.le_trans hnt' hnt, ?_⟩
        simp [M, htg]

/-! ## One world step, and the theorem -/

theorem world_ok (P : Nat) (c : Cfg) (hr : c.reask = true) (env : Env) (hE : EnvOk env)
    (i : Nat) (q : List E) (hnt : nt q ≤ 1) (hs : ¬ Done P q) :
    Done P (world c env i q) ∨
      (nt (world c env i q) ≤ 1 ∧ M P c (world c env i q) < M P c q) := by
  have htb : tb q = true := by
    cases h : tb q
    · exact absurd (Or.inl h) hs
    · rfl
  have hhp : hp P q = false := by
    cases h : hp P q
    · rfl
    · exact absurd (Or.inr h) hs
  obtain ⟨f1, f2, f3, f4⟩ := filter_ok P c (fun e => !env.cancel i e)
    (fun e h => hE.2 i e (by simpa using h)) q
  obtain ⟨r1, r2, r3, r4⟩ := adj_ok P c (adj env i) (w_adj P c env i)
    (q.filter fun e => !env.cancel i e)
  generalize hq0 : (q.filter fun e => !env.cancel i e).map (adj env i) = q0 at r1 r2 r3 r4
  obtain ⟨a1, a2, a3, a4⟩ := append_ok P c (env.arrivals i) (fun e he => (hE.1 i e he).1) q0
    (by rw [r1, f1, htb])
  generalize hq1 : q0 ++ env.arrivals i = q1 at a1 a2 a3 a4
  obtain ⟨t1, t2, t3, t4, t5, t6⟩ := tick_ok P c q1
  have hw : world c env i q = ask c (env.ans i) (env.moved i) (tick c q1) := by
    simp only [world, ← hq0, ← hq1]
  rw [hw]
  have hhp1 : hp P q1 = false := by
    cases h : hp P q1
    · rfl
    · rw [a3, r3] at h; rw [f3 h] at hhp; cases hhp
  have hnt1 : nt q1 ≤ 1 := by omega
  rcases ask_ok P c (env.ans i) (env.moved i) (tick c q1) (by omega) (by rw [t1]; exact a1)
      (by rw [t2]; exact hhp1) with h | ⟨h1, h2⟩
  · left; exact h
  · right; refine ⟨h1, ?_⟩
    cases hpq : pq q1
    · have := t6 hr a1 hpq
      split at h2 <;> omega
    · simp [t5 hpq] at h2; omega

theorem M_pos (P : Nat) (c : Cfg) : ∀ q : List E, tb q = true → 1 ≤ M P c q
  | [], h => by simp [tb] at h
  | e :: es, _ => by simp only [M, w]; omega

/-- Within `M P c q` steps the target has left the queue, or some request up to it (it
included) has been answered "pending" `P` times. Needs the fallback (`reask`). -/
theorem leaves_unless_pending (P : Nat) (c : Cfg) (hr : c.reask = true) (env : Env)
    (hE : EnvOk env) :
    ∀ (i : Nat) (q : List E), nt q ≤ 1 → ∃ n, n ≤ M P c q ∧ Done P (run c env i n q) := by
  intro i q
  induction hm : M P c q using Nat.strongRecOn generalizing i q with
  | ind m ih =>
    intro hnt
    by_cases hs : Done P q
    · exact ⟨0, by omega, hs⟩
    · rcases world_ok P c hr env hE i q hnt hs with h | ⟨h1, h2⟩
      · have : tb q = true := by
          cases h' : tb q
          · exact absurd (Or.inl h') hs
          · rfl
        exact ⟨1, by have := M_pos P c q this; omega, h⟩
      · obtain ⟨n, hn, hs'⟩ := ih _ (hm ▸ h2) (i + 1) _ rfl h1
        exact ⟨n + 1, by omega, hs'⟩

end QueueV2
