import AigitFormal.QueueV2.Model

/-!
# With no fallback and no retry, a pending request waits for ever

Why the core asks again by itself (the fallback). With the fallback off (`reask = false`) and
nobody running `aigit queue retry`, a hook that answers "pending" once leaves the request in
the queue for ever, though it would allow it at every later ask: nobody asks again. With the
alarm off too (`T = 0`), nothing says so (`stuck_without_reask`). The same answers with the
fallback on: the request is asked again and lands (`leaves_with_fallback`).
-/

namespace QueueV2

def cStuck : Cfg := ⟨0, 0, 20, false⟩

/-- "Pending" at the first ask, "allow" after that, main never moves. -/
def envStuck : Env := ⟨fun i => if i = 0 then .pending else .allow, fun _ => false,
  fun _ _ => false, fun _ _ => false, fun _ _ => false, fun _ => []⟩

def qStart : List E := [⟨0, true, 0, 0, 0, 0, 0⟩]

def qWaiting (k : Nat) : List E := [⟨0, true, 1, 1, 1, k, 0⟩]

theorem stuck_fixed : ∀ i n k, run cStuck envStuck (i + 1) n (qWaiting k) = qWaiting (k + n)
  | _, 0, _ => rfl
  | i, n + 1, k => by
    have : world cStuck envStuck (i + 1) (qWaiting k) = qWaiting (k + 1) := by
      simp [world, cStuck, envStuck, qWaiting, tick, tk, ask, adj, retried, replaced, raise]
    simp only [run, this]
    rw [stuck_fixed (i + 1) n (k + 1)]; congr 1; omega

theorem stuck_without_reask (n : Nat) :
    run cStuck envStuck 0 (n + 1) qStart = qWaiting (n + 1) ∧ ¬ Settled (qWaiting (n + 1)) := by
  have h0 : world cStuck envStuck 0 qStart = qWaiting 1 := by decide
  refine ⟨?_, by simp [Settled, qWaiting, tb, ta]⟩
  simp only [run, h0]
  rw [stuck_fixed 0 n 1]; congr 1; omega

theorem leaves_with_fallback : run { cStuck with reask := true } envStuck 0 2 qStart = [] := by
  decide

end QueueV2
