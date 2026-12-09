import AigitFormal.Upstream.Request

/-!
# Facts the liveness proof needs about one local entry and its row

* `lq_ended_step`: a local entry that has ended (`landed`, `denied`, `canceled`) stays ended:
  every write to an entry that waits ends it, and the only new entries are at `next`.
* `InvC`: a `canceled` row is for an entry that has ended (the plugin cancels a row together
  with its entry, or after it).
-/

set_option linter.unusedSimpArgs false

namespace Upstream

theorem recon_ended {h : List Commit} {q : Nat → Option LEnt} {e : Nat} {l : LEnt}
    (hl : q e = some l) (hw : l.st ≠ .waiting) : recon h q e = some l := by
  unfold recon; simp only [hl]; split
  · next hx => simp at hx; exact absurd hx.1 hw
  · rfl

theorem recon_waits {h : List Commit} {q : Nat → Option LEnt} {e : Nat} {l : LEnt}
    (hl : recon h q e = some l) (hw : l.st = .waiting) : landedIn h l.v = false := by
  unfold recon at hl; split at hl
  · next x hx =>
    split at hl
    · cases hl; simp at hw
    · next hn => rw [hx] at hl; cases hl; simp_all
  · cases hl

theorem lq_ended_step {cfg : Cfg} {s : St} (hb : ∀ m e x, s.lq m e = some x → e < s.next m)
    (a : Act) {m e : Nat} {l : LEnt} (hl : s.lq m e = some l) (hw : l.st ≠ .waiting) :
    ∃ l', (step cfg s a).lq m e = some l' ∧ l'.st ≠ .waiting := by
  have he := hb m e l hl
  have ok : ∀ q : Nat → Nat → Option LEnt, q m e = some l →
      ∀ m' n w, n = s.next m' → ∃ l', upd q m' (upd (q m') n w) m e = some l' ∧ l'.st ≠ .waiting := by
    intro q hq m' n w hn; rw [put_apply]; split
    · next h => obtain ⟨rfl, rfl⟩ := h; omega
    · exact ⟨l, hq, hw⟩
  have rc : ∀ (h : List Commit) (m' : Nat),
      ∃ l', upd s.lq m' (recon h (s.lq m')) m e = some l' ∧ l'.st ≠ .waiting := by
    intro h m'; rw [upd_apply]; split
    · subst_vars; exact ⟨l, recon_ended hl hw, hw⟩
    · exact ⟨l, hl, hw⟩
  cases a with
  | request m' ch v => simp only [step]; split
                       · exact ok s.lq hl m' _ _ rfl
                       · exact ⟨l, hl, hw⟩
  | replace m' e' v =>
    simp only [step]; split
    · next l0 hl0 =>
      split
      · refine ok _ ?_ m' _ _ rfl
        rw [setL_apply]; split
        · next h => obtain ⟨rfl, rfl⟩ := h; rw [hl] at hl0; cases hl0; simp_all
        · exact hl
      · exact ⟨l, hl, hw⟩
    · exact ⟨l, hl, hw⟩
  | forge => simp only [step]; split; exact rc _ _; exact ⟨l, hl, hw⟩
  | reset => exact rc _ _
  | gitReset => exact rc _ _
  | follow => simp only [step]; split; exact rc _ _; exact ⟨l, hl, hw⟩
  | _ =>
    simp only [step]; (repeat' split) <;>
      first
      | exact ⟨l, hl, hw⟩
      | (dsimp only; rw [setL_apply]; split
         · exact ⟨_, rfl, by simp⟩
         · exact ⟨l, hl, hw⟩)

theorem asked_not_canceled {cfg : Cfg} {s : St} {m e : Nat} {x : Row}
    (h : asked cfg s m e x = some .canceled) : False := by
  unfold asked at h; split at h
  · cases h
  · split at h
    · cases h
    · repeat' split at h
      all_goals cases h

@[simp] theorem ansSt_ne_canceled (got : Bool) (a : Ans) : ansSt got a ≠ .canceled := by
  cases a <;> cases got <;> simp [ansSt]

theorem lateSt_canceled {tab : List SEnt} {l : LEnt} {me : Rid} {io : Option Rid}
    (h : lateSt tab l me io = .canceled) : l.st ≠ .waiting := by
  unfold lateSt at h; split at h
  · assumption
  · split at h
    · split at h <;> cases h
    · cases h

/-- A row the step made `canceled` is for an entry that has ended after the step. -/
theorem canceled_new {cfg : Cfg} {s : St} (a : Act) {m e : Nat} {x : Row}
    (hx : (step cfg s a).db m e = some x) (hc : x.st = .canceled) :
    s.db m e = some x ∨ ∃ l, (step cfg s a).lq m e = some l ∧ l.st ≠ .waiting := by
  cases a <;> simp only [step] at hx ⊢ <;> (repeat' split at hx) <;>
    (try (left; assumption)) <;> (repeat' split) <;> simp only [setD_apply, setL_apply] at hx ⊢ <;>
    (repeat' split at hx) <;> (try (left; assumption)) <;> (repeat' split) <;> (try (cases hx; simp at hc)) <;>
    first
    | (exfalso; subst_vars; exact asked_not_canceled (by assumption))
    | (have := lateSt_canceled hc; simp_all)
    | simp_all

def InvC (s : St) : Prop :=
  ∀ m e x, s.db m e = some x → x.st = .canceled → ∃ l, s.lq m e = some l ∧ l.st ≠ .waiting

theorem invC_reach {cfg : Cfg} {s : St} (h : Reach cfg s) : InvC s := by
  induction h with
  | init => intro m e x hx; simp [St.init] at hx
  | @step s a hr ih =>
    intro m e x hx hc
    rcases canceled_new a hx hc with h | h
    · obtain ⟨l, hl, hw⟩ := ih m e x h hc
      exact lq_ended_step (invB_reach hr).bound a hl hw
    · exact h

end Upstream
