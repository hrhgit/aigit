import AigitFormal.QueueV2.Model

/-!
# Without asking again, a pending request waits for ever with no alarm

The core today asks a pending request again only when someone runs `aigit queue retry`. With
no retry from outside (`reask = false`), a hook that answers "pending" once leaves the request
in the queue for ever, and with `A = 2` the alarm never comes.
-/

namespace QueueV2

def cStuck : Cfg := ⟨0, 2, 20, false⟩

def envStuck : Env := ⟨fun _ => .pending, fun _ => false, fun _ _ => false, fun _ _ => false,
  fun _ => []⟩

def qStart : List E := [⟨true, 0, 0, 0, false⟩]

def qWaiting : List E := [⟨true, 1, 1, 1, false⟩]

theorem stuck_fixed : ∀ i n, run cStuck envStuck i n qWaiting = qWaiting
  | _, 0 => rfl
  | i, n + 1 => by
    have : world cStuck envStuck i qWaiting = qWaiting := by
      simp [world, cStuck, envStuck, qWaiting, tick, tk, ask, retried]
    simp only [run, this]; exact stuck_fixed (i + 1) n

theorem stuck_without_reask (n : Nat) :
    run cStuck envStuck 0 (n + 1) qStart = qWaiting ∧ ¬ Settled qWaiting := by
  have h0 : world cStuck envStuck 0 qStart = qWaiting := by decide
  refine ⟨by simp only [run, h0]; exact stuck_fixed 1 n, ?_⟩
  simp [Settled, qWaiting, tb, aa]

end QueueV2
