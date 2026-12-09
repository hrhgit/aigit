import AigitFormal.Upstream.Unwanted

/-!
# (g) A new `apart` alarm outlives every clear already on its way

`push_alarm_stales_writes`: a push the server turns down raises `apart:<m>` in its own session
(every sync phase follows a `hello`, `pushMain` bumps it); with the write lock nothing passed the
check and waits to be written, so every write of machine `m` on its way, a `client_alarms`
clearing the alarms among them, is of an older session and refused at its check
(`stale_alarm_clear_refused`). `CounterCancel.alarm_clear_wipes_new_alarm` needs `noLock`.
-/

namespace Upstream

theorem pushMain_shape (cfg : Cfg) (s : St) (m : Nat) (got : Bool) :
    (step cfg s (.pushMain m got)).fly = s.fly ∧
      ((step cfg s (.pushMain m got)).ep = bump s m ∨
        (step cfg s (.pushMain m got)).apart = s.apart) := by
  simp only [step]; (repeat' split) <;> first | exact ⟨rfl, Or.inl rfl⟩ | exact ⟨rfl, Or.inr rfl⟩

theorem push_alarm_stales_writes {cfg : Cfg} (hc : Fenced cfg) {s : St} (hr : Reach cfg s)
    {m : Nat} {got : Bool} (hold : s.apart m = false)
    (ha : (step cfg s (.pushMain m got)).apart m = true) :
    ∀ f ∈ (step cfg s (.pushMain m got)).fly, f.m = m →
      f.ep < (step cfg s (.pushMain m got)).ep m := by
  have hf := (invU_reach hc hr).fly
  obtain ⟨hfly, hb | hsame⟩ := pushMain_shape cfg s m got
  · intro f hf' hm
    rw [hfly] at hf'
    have := hf.le f hf'
    rw [hm] at this
    rw [hb]; unfold bump; rw [upd_apply]; simp; omega
  · rw [hsame, hold] at ha; cases ha

end Upstream
