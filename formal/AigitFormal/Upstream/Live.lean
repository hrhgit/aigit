import AigitFormal.Upstream.ReachesStep
import AigitFormal.Upstream.TabStep

/-!
# (h) Every request comes to an end

Liveness under explicit premises, as one statement about runs that exist: from any reachable
state, a waiting local entry `e` of machine `m` ends after one full reconcile round of the
service (`round`), or its request is in a server entry still in line that it has not withdrawn
from; then whatever the server decides for that entry (`Decides`), one more round ends it.
"Ended" (`Final`) is: the local entry is no longer waiting (landed, denied or canceled). The
client keeps no row per request, so this is all there is to end (upreq). The premises are
definitions:

* `round m e`: one sync of the service for the entry, every answer received (`got = true`):
  phase A, phase B, fetch, follow, phase C, then `pre-land` (the core asks again).
* `Synced s m`: the machine's local main has only commits the server's main has (its own
  commits were pushed; a push the server refuses leaves the machine needing
  `aigit upstream reset`, and a request landed on the server waits until then:
  `unsynced_stuck`, `unsynced_reset_ends`).
* `Decides i a`: the server lands, rejects or finds nothing to do for entry `i` (the fairness
  premise: the server's queue does not stop).
* without `Cfg.firstOnly`. A crash, a lost answer, lost `state.db` writes or anything else may
  come before the round: the statement is about every reachable state.

What the final state says agrees with the server: `final_agrees`.
-/

set_option linter.unusedSimpArgs false

namespace Upstream

def Final (s : St) (m e : Nat) : Prop := ∃ l, s.lq m e = some l ∧ l.st ≠ .waiting

def Synced (s : St) (m : Nat) : Prop := sub (s.lmain m) s.main = true

/-- The request is in a server entry still in line, and has not withdrawn from it. -/
def InLine (cfg : Cfg) (s : St) (m e : Nat) : Prop :=
  ∃ y, entryOf cfg s.tab s.answers ⟨m, e⟩ = some y ∧ y.st.inLine = true ∧ (⟨m, e⟩ : Rid) ∉ y.wd

/-- One sync for entry `e` of machine `m`, every answer received. -/
def round (m e : Nat) : List Act :=
  [.phA m e true, .phB m e true, .fetchMain m false, .follow m, .phC m e, .preLand m e]

/-- The server decides entry `i`: lands it, rejects it, or finds nothing to land. -/
def Decides (i : Rid) (a : Act) : Prop := a = .land i ∨ a = .reject i ∨ a = .noop i

theorem run_append (cfg : Cfg) (s : St) (as bs : List Act) :
    run cfg s (as ++ bs) = run cfg (run cfg s as) bs := by
  simp [run, List.foldl_append]

theorem sub_self (a : List Commit) : sub a a = true := by simp [sub]

theorem sub_append {a b : List Commit} (c : List Commit) (h : sub a b = true) :
    sub a (b ++ c) = true := by
  simp only [sub, List.all_eq_true, decide_eq_true_eq] at h ⊢
  intro x hx; exact List.mem_append_left c (h x hx)

/-! ## An ended local entry stays ended -/

theorem recon_ended {h : List Commit} {q : Nat → Option LEnt} {e : Nat} {l : LEnt}
    (hl : q e = some l) (hw : l.st ≠ .waiting) : recon h q e = some l := by
  unfold recon; simp only [hl]; split
  · next hx => simp at hx; exact absurd hx.1 hw
  · rfl

theorem final_setL {s : St} {m e m' e' : Nat} {q : Nat → Nat → Option LEnt}
    (h : ∃ l, s.lq m e = some l ∧ l.st ≠ .waiting) {x : LEnt} {st : LSt} (hst : st ≠ .waiting)
    (hq : q = setL s m' e' (some { x with st := st })) : ∃ l, q m e = some l ∧ l.st ≠ .waiting := by
  obtain ⟨l, hl, hw⟩ := h
  rw [hq, setL_apply]; split
  · exact ⟨_, rfl, hst⟩
  · exact ⟨l, hl, hw⟩

theorem final_cancelL {s : St} {m e m' e' : Nat} (h : Final s m e) :
    ∃ l, cancelL s m' e' m e = some l ∧ l.st ≠ .waiting := by
  unfold cancelL
  cases s.lq m' e' with
  | some x => exact final_setL h (by simp) rfl
  | none => exact h

theorem final_cancelA {cfg : Cfg} {s : St} {m e : Nat} (h : Final s m e) (m' e' : Nat) (y : SEnt)
    (got : Bool) : Final (cancelA cfg s m' e' y got) m e := by
  obtain ⟨_, lq, _, _, _, hc, -, hlq, -⟩ := cancelA_shape cfg s m' e' y got
  rw [hc]; rcases hlq with rfl | rfl
  · exact h
  · exact final_cancelL h

theorem final_cancelAsk {cfg : Cfg} {s : St} {m e : Nat} (h : Final s m e) (m' e' : Nat)
    (reach got : Bool) : Final (cancelAsk cfg s m' e' reach got).1 m e := by
  obtain ⟨_, _, lq, _, _, _, hc, -, hlq, -⟩ := cancelAsk_shape cfg s m' e' reach got
  rw [hc]; rcases hlq with rfl | rfl
  · exact h
  · exact final_cancelL h

theorem final_endL {cfg : Cfg} {s s' : St} {m e : Nat} (h : Final s m e) (m' e' : Nat)
    (hq : s'.lq = s.lq) : Final (endL cfg s' m' e') m e := by
  obtain ⟨lq, _, hc, hlq, -⟩ := endL_shape cfg s' m' e'
  rw [hc]; rcases hlq with rfl | rfl
  · show Final s' m e; unfold Final; rw [hq]; exact h
  · show ∃ l, cancelL s' m' e' m e = some l ∧ _
    have h' : Final s' m e := by unfold Final; rw [hq]; exact h
    exact final_cancelL h'

/-- An ended local entry stays ended: every write to an entry that waits ends it, and the only
new entries are at `next`. -/
theorem final_step {cfg : Cfg} {s : St} (hb : InvB s) (a : Act) {m e : Nat}
    (h : Final s m e) : Final (step cfg s a) m e := by
  obtain ⟨l, hl, hw⟩ := h
  have he := hb.bound m e l hl
  have nw : ∀ q : Nat → Nat → Option LEnt, (∃ l, q m e = some l ∧ l.st ≠ .waiting) →
      ∀ m' w, ∃ l, upd q m' (upd (q m') (s.next m') w) m e = some l ∧ l.st ≠ .waiting := by
    intro q ⟨l', hq, hw'⟩ m' w; rw [put_apply]; split
    · next h => obtain ⟨rfl, rfl⟩ := h; omega
    · exact ⟨l', hq, hw'⟩
  have rc : ∀ (h : List Commit) (m' : Nat),
      ∃ l', upd s.lq m' (recon h (s.lq m')) m e = some l' ∧ l'.st ≠ .waiting := by
    intro h m'; rw [upd_apply]; split
    · subst_vars; exact ⟨l, recon_ended hl hw, hw⟩
    · exact ⟨l, hl, hw⟩
  have h0 : Final s m e := ⟨l, hl, hw⟩
  cases a with
  | request m' ch v =>
    simp only [step]; split
    · exact nw _ h0 m' _
    · exact h0
  | replace m' e' v reach got =>
    have hc := final_cancelAsk (cfg := cfg) h0 m' e' reach got
    simp only [step]; split
    · split
      · split
        · next s1 hs1 =>
          rw [hs1] at hc
          have hn : s1.next = s.next := by
            obtain ⟨_, _, _, _, _, _, h', -⟩ := cancelAsk_shape cfg s m' e' reach got
            rw [hs1] at h'; cases h'; rfl
          show ∃ l, upd s1.lq m' (upd (s1.lq m') (s1.next m') _) m e = some l ∧ _
          rw [hn]; exact nw _ hc m' _
        · next s1 hs1 => rw [hs1] at hc; exact hc
      · exact h0
    · exact h0
  | askCancel m' e' reach got => exact final_cancelAsk h0 m' e' reach got
  | askRace m' e' got =>
    obtain ⟨_, _, lq, _, _, _, hc, -, hlq, -⟩ := askRace_shape cfg s m' e' got
    rw [hc]; rcases hlq with rfl | rfl
    · exact h0
    · exact final_cancelL h0
  | forge => simp only [step]; split; exact rc _ _; exact h0
  | reset => exact rc _ _
  | gitReset => exact rc _ _
  | follow => simp only [step]; split; exact rc _ _; exact h0
  | _ =>
    simp only [step]; (repeat' split) <;>
      first
      | exact h0
      | exact final_cancelL h0
      | exact final_cancelA h0 _ _ _ _
      | exact final_setL h0 (by simp) rfl
      | exact final_endL h0 _ _ rfl
      | (unfold Final; rw [commitF_lq]; exact h0)

theorem final_run {cfg : Cfg} {s : St} (hr : Reach cfg s) {m e : Nat} (hf : Final s m e) :
    ∀ as : List Act, Final (run cfg s as) m e
  | [] => hf
  | a :: as => final_run (hr.step a) (final_step (invB_reach hr) a hf) as

end Upstream
