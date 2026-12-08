import AigitFormal.QueueV2.Model

/-!
# The alarm by time in the queue

* `eventually_leaves`: with the alarm on (`0 < T`), whatever the hooks answer, however main
  moves, whatever arrives, is cancelled, retried or replaced, and with or without the
  fallback, a queued request leaves the queue within `T` steps or raises an alarm on itself.
* `no_early_alarm`: an alarm is only ever on an entry that has been in the queue `T` steps;
  `no_early_alarm_target`: the target raises no alarm in its first `T` steps in the queue, so
  a request that leaves before that never raises one.
* `alarm_once`: no entry raises more than one alarm.

All of them rest on `mem_world`: every entry after a step comes from one entry before it, or
from an arrival, with the same target flag, one tick older, and its alarm checked.
-/

namespace QueueV2

theorem adj_keeps (env : Env) (i : Nat) (e : E) :
    (adj env i e).target = e.target ∧ (adj env i e).p = e.p ∧ (adj env i e).a = e.a ∧
      (adj env i e).age = e.age ∧ (adj env i e).al = e.al ∧ (adj env i e).t ≤ e.t := by
  unfold adj replaced retried
  cases env.replace i e <;> cases env.retry i e <;> simp

theorem mem_ask (c : Cfg) (ans : Ans) (mv : Bool) :
    ∀ (q : List E) (e' : E), e' ∈ ask c ans mv q →
      ∃ e ∈ q, e'.target = e.target ∧ e'.age = e.age ∧ e'.al = e.al
  | [], _, h => by simp [ask] at h
  | e :: es, e', h => by
    simp only [ask] at h
    split at h
    · rcases List.mem_append.1 h with h | h
      · refine ⟨e, by simp, ?_⟩
        cases ans <;> simp only [outcome] at h <;> (repeat' split at h) <;> simp_all
      · exact ⟨e', by simp [h], rfl, rfl, rfl⟩
    · rcases List.mem_cons.1 h with h | h
      · exact ⟨e, by simp, by subst h; simp⟩
      · obtain ⟨x, hx, h1⟩ := mem_ask c ans mv es e' h
        exact ⟨x, by simp [hx], h1⟩

theorem mem_world (c : Cfg) (env : Env) (i : Nat) (q : List E) (e' : E)
    (h : e' ∈ world c env i q) :
    ∃ e, (e ∈ q ∨ e ∈ env.arrivals i) ∧ e'.target = e.target ∧ e'.age = e.age + 1 ∧
      e'.al = raise c e.al (e.age + 1) := by
  obtain ⟨x, hx, h1, h2, h3⟩ := mem_ask c _ _ _ e' h
  obtain ⟨y, hy, rfl⟩ := List.mem_map.1 hx
  rcases List.mem_append.1 hy with hy | hy
  · obtain ⟨z, hz, rfl⟩ := List.mem_map.1 hy
    obtain ⟨k1, -, -, k4, k5, -⟩ := adj_keeps env i z
    refine ⟨z, Or.inl (List.mem_filter.1 hz).1, ?_, ?_, ?_⟩
    · rw [h1, ← k1]; rfl
    · rw [h2, ← k4]; rfl
    · rw [h3, ← k4, ← k5]; rfl
  · exact ⟨y, Or.inr hy, h1, h2, h3⟩

/-! ## Within `T` steps: gone, or its own alarm -/

/-- After a step, every entry that has been in the queue `T` ticks has an alarm. -/
theorem hot_world (c : Cfg) (env : Env) (i : Nat) (q : List E) :
    ∀ e ∈ world c env i q, 0 < c.T → c.T ≤ e.age → 0 < e.al := by
  intro e' h hT hage
  obtain ⟨e, -, -, h2, h3⟩ := mem_world c env i q e' h
  rw [h3]; rw [h2] at hage
  unfold raise
  by_cases hc : e.al = 0 ∧ 0 < c.T ∧ c.T ≤ e.age + 1
  · simp [hc]
  · simp only [hc, ite_false]; omega

theorem hot_run (c : Cfg) (env : Env) :
    ∀ (n i : Nat) (q : List E), ∀ e ∈ run c env i (n + 1) q, 0 < c.T → c.T ≤ e.age → 0 < e.al
  | 0, i, q => hot_world c env i q
  | n + 1, i, q => hot_run c env n (i + 1) (world c env i q)

/-- The target's age counts the steps: arrivals are never the target. -/
theorem target_age (c : Cfg) (env : Env) (hE : EnvOk env) :
    ∀ (n i : Nat) (q : List E) (a0 : Nat), (∀ e ∈ q, e.target = true → e.age = a0) →
      ∀ e ∈ run c env i n q, e.target = true → e.age = a0 + n
  | 0, _, _, _, hq => hq
  | n + 1, i, q, a0, hq => by
    have h1 : ∀ e ∈ world c env i q, e.target = true → e.age = a0 + 1 := by
      intro e' h ht
      obtain ⟨e, he, h1, h2, -⟩ := mem_world c env i q e' h
      rcases he with he | he
      · rw [h2, hq e he (h1 ▸ ht)]
      · rw [(hE.1 i e he).1] at h1; rw [h1] at ht; cases ht
    have := target_age c env hE n (i + 1) (world c env i q) (a0 + 1) h1
    intro e he ht; rw [this e he ht]; omega

/-- Main theorem: with the alarm on, within `T` steps the target has left the queue or raised
an alarm on itself. No premise on the answers, the fallback, retries or replacements. -/
theorem eventually_leaves (c : Cfg) (hT : 0 < c.T) (env : Env) (hE : EnvOk env) (i : Nat)
    (q : List E) (a0 : Nat) (hq : ∀ e ∈ q, e.target = true → e.age = a0) :
    ∃ n, n ≤ c.T ∧ Settled (run c env i n q) := by
  refine ⟨(c.T - a0 - 1) + 1, by omega, ?_⟩
  cases htb : tb (run c env i (c.T - a0 - 1 + 1) q)
  · exact Or.inl htb
  · right
    obtain ⟨e, he, ht⟩ := List.any_eq_true.1 htb
    have hage := target_age c env hE _ i q a0 hq e he ht
    have hal := hot_run c env (c.T - a0 - 1) i q e he hT (by omega)
    exact List.any_eq_true.2 ⟨e, he, by simp [ht, hal]⟩

/-! ## No early alarm, and only one -/

/-- An entry with an alarm has been in the queue `T` steps. -/
def Ok (c : Cfg) (e : E) : Prop := 0 < e.al → 0 < c.T ∧ c.T ≤ e.age

theorem no_early_alarm (c : Cfg) (env : Env) (hE : EnvOk env) :
    ∀ (n i : Nat) (q : List E), (∀ e ∈ q, Ok c e) → ∀ e ∈ run c env i n q, Ok c e
  | 0, _, _, hq => hq
  | n + 1, i, q, hq => by
    refine no_early_alarm c env hE n (i + 1) (world c env i q) ?_
    intro e' h hal
    obtain ⟨e, he, -, h2, h3⟩ := mem_world c env i q e' h
    have hok : Ok c e := by
      rcases he with he | he
      · exact hq e he
      · intro h0; rw [(hE.1 i e he).2.2] at h0; cases h0
    rw [h2]; rw [h3] at hal
    unfold raise at hal
    by_cases hc : e.al = 0 ∧ 0 < c.T ∧ c.T ≤ e.age + 1
    · exact ⟨hc.2.1, hc.2.2⟩
    · simp only [hc, ite_false] at hal
      have := hok hal; omega

/-- The target, queued `a0` steps ago with no alarm, raises none in its first `T` steps in
the queue; once it has left it never comes back. So a request that leaves the queue before
`T` never raises an alarm. -/
theorem no_early_alarm_target (c : Cfg) (env : Env) (hE : EnvOk env) (i : Nat) (q : List E)
    (a0 : Nat) (hq : ∀ e ∈ q, Ok c e) (hage : ∀ e ∈ q, e.target = true → e.age = a0) (n : Nat)
    (hn : a0 + n < c.T) : ta (run c env i n q) = false := by
  cases h : ta (run c env i n q)
  · rfl
  · obtain ⟨e, he, hx⟩ := List.any_eq_true.1 h
    simp only [Bool.and_eq_true, decide_eq_true_eq] at hx
    have h1 := target_age c env hE n i q a0 hage e he hx.1
    have h2 := no_early_alarm c env hE n i q hq e he hx.2
    omega

theorem alarm_once (c : Cfg) (env : Env) (hE : EnvOk env) :
    ∀ (n i : Nat) (q : List E), (∀ e ∈ q, e.al ≤ 1) → ∀ e ∈ run c env i n q, e.al ≤ 1
  | 0, _, _, hq => hq
  | n + 1, i, q, hq => by
    refine alarm_once c env hE n (i + 1) (world c env i q) ?_
    intro e' h
    obtain ⟨e, he, -, -, h3⟩ := mem_world c env i q e' h
    have : e.al ≤ 1 := by
      rcases he with he | he
      · exact hq e he
      · rw [(hE.1 i e he).2.2]; omega
    rw [h3]; unfold raise; split <;> omega

end QueueV2
