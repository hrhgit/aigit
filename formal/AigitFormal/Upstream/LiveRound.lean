import AigitFormal.Upstream.Live

/-!
# (h) Every request comes to an end: the round, and the result

`round_res`: what each phase of one round does to a waiting entry of a synced machine, put
together; `request_settles` (see `Live.lean`).
-/

set_option linter.unusedSimpArgs false

namespace Upstream

theorem upd_self {α : Type} (f : Nat → α) (a : Nat) (b : α) : upd f a b a = b := by
  simp [upd_apply]

section phases
variable {cfg : Cfg} {s : St} {m e : Nat} {l : LEnt}

theorem final_cancel (hl : s.lq m e = some l) : Final { s with lq := cancelL s m e } m e := by
  refine ⟨{ l with st := .canceled }, ?_, by simp⟩
  show cancelL s m e m e = _
  unfold cancelL; rw [hl]; dsimp only; rw [setL_apply]; simp

theorem cancelA_res (hl : s.lq m e = some l) (hw : l.st = .waiting) (y : SEnt) :
    Final (cancelA s m e y true) m e ∨
      ((cancelA s m e y true).lq m e = some l ∧ (cancelA s m e y true).want m e = false) := by
  unfold cancelA; split
  · left; unfold cancelDone; simp only [Bool.false_eq_true, ite_false, hl, hw, ite_true]
    exact final_cancel hl
  · right; unfold cancelDone; simp only [ite_true]
    exact ⟨hl, by simp [setW, upd_apply]⟩

/-- Phase A ends the entry, or leaves it waiting with no cancel wanted. -/
theorem phA_res (hl : s.lq m e = some l) (hw : l.st = .waiting) :
    Final (step cfg s (.phA m e true)) m e ∨
      ((step cfg s (.phA m e true)).lq m e = some l ∧
        (step cfg s (.phA m e true)).want m e = false) := by
  simp only [step, hl]; split
  · next y hy =>
    split
    · exact cancelA_res hl hw y
    · next hc =>
      simp only [hw, ne_eq, not_true_eq_false, false_or] at hc
      exact Or.inr ⟨hl, by simpa using hc⟩
  · split
    · split
      · next hc => exact absurd hw hc
      · split
        · left; simp only [ite_true]; exact final_cancel (s := { s with want := _ }) hl
        · exact cancelA_res hl hw _
    · next hwant => exact Or.inr ⟨hl, by simpa using hwant⟩

/-- Phase B sends the request unless the server knows it or has its version: afterwards the
version is on the server main, or the server finds an entry for the request, or a denial
`older` is written. -/
theorem phB_res (hf : cfg.firstOnly = false) (hr : Reach cfg s) (hl : s.lq m e = some l)
    (hw : l.st = .waiting) (hwant : s.want m e = false) :
    (step cfg s (.phB m e true)).lq = s.lq ∧ (step cfg s (.phB m e true)).want = s.want ∧
      SameMains s (step cfg s (.phB m e true)) ∧
      (landedIn s.main l.v = true ∨
        (∃ y, entryOf cfg (step cfg s (.phB m e true)).tab (step cfg s (.phB m e true)).answers
          ⟨m, e⟩ = some y) ∨
        (step cfg s (.phB m e true)).den m e = some .older) := by
  have hsm : SameMains s (step cfg s (.phB m e true)) := sameMains_step cfg s _ rfl
  have hq : (step cfg s (.phB m e true)).lq = s.lq ∧ (step cfg s (.phB m e true)).want = s.want := by
    simp only [step, hl]; (repeat' split) <;> simp_all
  refine ⟨hq.1, hq.2, hsm, ?_⟩
  by_cases hc : active cfg s.tab ⟨m, e⟩ = none ∧ entryOf cfg s.tab s.answers ⟨m, e⟩ = none ∧
      landedIn s.main l.v = false
  · obtain ⟨ha, hn, hm⟩ := hc
    rcases request_reaches hf hr hl hw ha hn hm hwant with ⟨y, hy, -⟩ | ⟨hd, -⟩
    · exact Or.inr (Or.inl ⟨y, hy⟩)
    · exact Or.inr (Or.inr hd)
  · have same : step cfg s (.phB m e true) = s := by
      simp only [step, hl]; split
      · next h => exact absurd ⟨h.2.1, h.2.2.1, by simpa using h.2.2.2⟩ hc
      · rfl
    rw [same]
    by_cases hm : landedIn s.main l.v = true
    · exact Or.inl hm
    · right; left
      cases hn : entryOf cfg s.tab s.answers ⟨m, e⟩ with
      | some y => exact ⟨y, rfl⟩
      | none =>
        cases ha : active cfg s.tab ⟨m, e⟩ with
        | some y =>
          obtain ⟨hy, hry, -⟩ := active_who hf ha
          obtain ⟨z, hz⟩ := entryOf_of_who hf (rec := s.answers) hy hry
          rw [hn] at hz; cases hz
        | none => exact absurd ⟨ha, hn, by simpa using hm⟩ hc

/-- Fetch and follow on a synced machine: the local main and the ref are the server main, the
local queue reconciled with it; the rest as it was. -/
theorem fetch_follow (hsync : Synced s m) :
    let s' := run cfg s [.fetchMain m false, .follow m]
    s'.lmain m = s.main ∧ s'.smain m = s.main ∧ s'.main = s.main ∧
      s'.lq = upd s.lq m (recon s.main (s.lq m)) ∧ s'.tab = s.tab ∧ s'.answers = s.answers ∧
      s'.den = s.den ∧ s'.want = s.want := by
  intro s'
  have hs : sub (s.lmain m) (upd s.smain m s.main m) = true := by
    rw [upd_self]; exact hsync
  have h1 : ∃ rew, step cfg s (.fetchMain m false) =
      { s with smain := upd s.smain m s.main, rew := rew } := by
    simp only [step]; split
    · exact ⟨_, rfl⟩
    · exact ⟨_, rfl⟩
  obtain ⟨rew, h1⟩ := h1
  have : s' = step cfg (step cfg s (.fetchMain m false)) (.follow m) := rfl
  rw [this, h1]
  have hs' : sub (s.lmain m) s.main = true := hsync
  simp only [step, upd_self, hs', ite_true]
  exact ⟨trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial⟩

/-- Phase C on a machine whose ref is in its local main, for a waiting entry whose version is
not on the server main: ends it, writes a denial, or leaves the state as it was with the
request found nowhere, or in an entry in line it has not withdrawn from. -/
theorem phC_res (hf : cfg.firstOnly = false) (hs : InvW s) (hl : s.lq m e = some l)
    (hw : l.st = .waiting) (hsm : sub (s.smain m) (s.lmain m) = true)
    (hnl : landedIn s.main l.v = false) :
    Final (step cfg s (.phC m e)) m e ∨
      ((step cfg s (.phC m e)).lq m e = some l ∧
        (((step cfg s (.phC m e)).den m e).isSome = true ∨
          (step cfg s (.phC m e) = s ∧
            (entryOf cfg s.tab s.answers ⟨m, e⟩ = none ∨ InLine cfg s m e)))) := by
  have dn : ∀ w : Why, ({ s with den := setN s m e (some w) } : St).lq m e = some l ∧
      ((({ s with den := setN s m e (some w) } : St).den m e).isSome = true ∨ False) :=
    fun w => ⟨hl, Or.inl (by simp [setN_apply])⟩
  simp only [step, hl, hw, ne_eq, not_true_eq_false, ite_false]
  split
  · next hn => exact Or.inr ⟨hl, Or.inr ⟨rfl, Or.inl hn⟩⟩
  · next y hy =>
    obtain ⟨hym, hry⟩ := entryOf_who hf hs hy
    obtain ⟨l', hl', -, hv⟩ := hs.idx y hym _ hry
    rw [hl] at hl'; cases hl'
    split
    · exact Or.inl (final_cancel hl)
    · split
      · exact Or.inr ⟨hl, Or.inl (by simp [setN_apply])⟩
      · split
        · exact Or.inr ⟨hl, Or.inl (by simp [setN_apply])⟩
        · next h1 h2 h3 =>
          split
          · exact Or.inr ⟨hl, Or.inl (by simp [setN_apply])⟩
          · next h4 =>
            refine Or.inr ⟨hl, Or.inr ⟨rfl, Or.inr ⟨y, hy, ?_, fun h => h1 (Or.inl h)⟩⟩⟩
            have hl1 : landedIn s.main y.v = false := hv ▸ hnl
            simp only [not_or] at h1
            cases hst : y.st <;> simp_all [SSt.inLine]

theorem preLand_res (hl : s.lq m e = some l) (hw : l.st = .waiting)
    (hd : (s.den m e).isSome = true) : Final (step cfg s (.preLand m e)) m e := by
  simp only [step, hl, hw, hd, and_self, ite_true]
  refine ⟨{ l with st := .denied }, ?_, by simp⟩
  show setL s m e _ m e = _; rw [setL_apply]; simp

theorem preLand_id (hl : s.lq m e = some l) (hd : s.den m e = none) :
    step cfg s (.preLand m e) = s := by
  simp [step, hl, hd]

end phases

/-! ## A round -/

theorem synced_req {cfg : Cfg} {t : St} {m : Nat} (a : Act) (ha : a.req = true) (h : Synced t m) :
    Synced (step cfg t a) m := by
  have := sameMains_step cfg t a ha
  simp only [Synced, this.1, this.2.1]; exact h

/-- One round ends a waiting entry of a synced machine, or leaves its request in an entry in
line that it has not withdrawn from; the machine is still synced. -/
theorem round_res {cfg : Cfg} (hf : cfg.firstOnly = false) {s : St} (hr : Reach cfg s)
    {m e : Nat} {l : LEnt} (hl : s.lq m e = some l) (hw : l.st = .waiting)
    (hsync : Synced s m) :
    Synced (run cfg s (round m e)) m ∧ (Final (run cfg s (round m e)) m e ∨
      (InLine cfg (run cfg s (round m e)) m e ∧ (run cfg s (round m e)).lq m e = some l)) := by
  have r1 := hr.step (.phA m e true)
  have hA := phA_res (cfg := cfg) hl hw
  have sy1 := synced_req (cfg := cfg) (.phA m e true) rfl hsync
  generalize hs1 : step cfg s (.phA m e true) = s1 at r1 hA sy1
  have r2 := r1.step (.phB m e true)
  have sy2 := synced_req (cfg := cfg) (.phB m e true) rfl sy1
  generalize hs2 : step cfg s1 (.phB m e true) = s2 at r2 sy2
  have r4 := r2.run [.fetchMain m false, .follow m]
  have hF := fetch_follow (cfg := cfg) sy2
  generalize hs4 : run cfg s2 [.fetchMain m false, .follow m] = s4 at r4 hF
  obtain ⟨f1, f2, f3, f4, f5, f6, f7, -⟩ := hF
  have sy4 : Synced s4 m := by unfold Synced; rw [f1, f3]; exact sub_self _
  have r5 := r4.step (.phC m e)
  have sy5 := synced_req (cfg := cfg) (.phC m e) rfl sy4
  generalize hs5 : step cfg s4 (.phC m e) = s5 at r5 sy5
  have sy6 := synced_req (cfg := cfg) (.preLand m e) rfl sy5
  generalize hs6 : step cfg s5 (.preLand m e) = s6 at sy6
  have he : run cfg s (round m e) = s6 := by
    rw [← hs6, ← hs5, ← hs4, ← hs2, ← hs1]; rfl
  rw [he]
  refine ⟨sy6, ?_⟩
  -- ended at some point: it stays ended
  have fin1 : Final s1 m e → Final s6 m e := fun h => by
    have := final_run r1 h [.phB m e true, .fetchMain m false, .follow m, .phC m e, .preLand m e]
    rw [← hs6, ← hs5, ← hs4, ← hs2]; exact this
  have fin4 : Final s4 m e → Final s6 m e := fun h => by
    have := final_run r4 h [.phC m e, .preLand m e]
    rw [← hs6, ← hs5]; exact this
  have fin5 : Final s5 m e → Final s6 m e := fun h => by
    have := final_run r5 h [.preLand m e]
    rw [← hs6]; exact this
  rcases hA with h | ⟨hl1, hw1⟩
  · exact Or.inl (fin1 h)
  have hB := phB_res hf r1 hl1 hw hw1
  rw [hs2] at hB
  obtain ⟨q2, -, sm2, hb⟩ := hB
  have hl2 : s2.lq m e = some l := by rw [q2]; exact hl1
  -- following lands it locally when its version is on the server main
  by_cases hm : landedIn s2.main l.v = true
  · left; apply fin4
    refine ⟨{ l with st := .landed }, ?_, by simp⟩
    rw [f4, upd_self]; unfold recon; rw [hl2]; simp [hw, hm]
  have hm' : landedIn s2.main l.v = false := by simpa using hm
  have hl4 : s4.lq m e = some l := by
    rw [f4, upd_self]; unfold recon; rw [hl2]; simp [hw, hm']
  have hsm4 : sub (s4.smain m) (s4.lmain m) = true := by rw [f1, f2]; exact sub_self _
  have hnl4 : landedIn s4.main l.v = false := by rw [f3]; exact hm'
  have hC := phC_res hf (invW_reach hf r4) hl4 hw hsm4 hnl4
  rw [hs5] at hC
  rcases hC with h | ⟨hl5, hc⟩
  · exact Or.inl (fin5 h)
  rcases hc with hd | ⟨e5, hc⟩
  · exact Or.inl (hs6 ▸ preLand_res hl5 hw hd)
  -- phase C left everything as it was
  rw [e5] at hl5 hs6
  rcases hc with hn | hin
  · -- found nowhere: phase B wrote the denial `older` (it found no entry, nor the version)
    rcases hb with h | h | h
    · exact absurd h (by rw [← sm2.1]; exact hm)
    · obtain ⟨y, hy⟩ := h; rw [← f5, ← f6, hn] at hy; cases hy
    · left; refine hs6 ▸ preLand_res hl5 hw ?_
      rw [f7, h]; rfl
  · cases hd : s4.den m e with
    | some w => exact Or.inl (hs6 ▸ preLand_res hl5 hw (by simp [hd]))
    | none =>
      rw [← hs6, preLand_id hl5 hd]
      exact Or.inr ⟨hin, hl5⟩

/-! ## Liveness -/

theorem findR_entry {tab : List SEnt} (hnd : (tab.map (·.rid)).Nodup) {y : SEnt} (hy : y ∈ tab) :
    findR tab y.rid = some y := by
  obtain ⟨z, hz⟩ := findR_of_mem hy rfl
  obtain ⟨hzm, hzr⟩ := findR_mem hz
  rw [hz, nodup_rid hnd hzm hy hzr]

/-- **Liveness.** From any reachable state, a waiting local entry whose machine is synced ends
after one round of the service; or its request is in a server entry still in line, and
whatever the server decides for that entry, one more round ends it. -/
theorem request_settles {cfg : Cfg} (hf : cfg.firstOnly = false) {s : St} (hr : Reach cfg s)
    {m e : Nat} {l : LEnt} (hl : s.lq m e = some l) (hw : l.st = .waiting) (hsync : Synced s m) :
    let s1 := run cfg s (round m e)
    Final s1 m e ∨
      (∃ y, entryOf cfg s1.tab s1.answers ⟨m, e⟩ = some y ∧ y.st.inLine = true ∧
        ∀ a, Decides y.rid a → Final (run cfg (step cfg s1 a) (round m e)) m e) := by
  intro s1
  have r1 : Reach cfg s1 := hr.run _
  obtain ⟨sy1, h1⟩ := round_res hf hr hl hw hsync
  rcases h1 with hfin | ⟨⟨y, hy, hyl, -⟩, hl1⟩
  · exact Or.inl hfin
  refine Or.inr ⟨y, hy, hyl, fun a ha => ?_⟩
  have hs1 := invW_reach hf r1
  obtain ⟨hym, hry⟩ := entryOf_who hf hs1 hy
  have hfy := findR_entry hs1.nd hym
  -- the decision: the entry is out of line, the machine's side as it was, still synced
  have hd : Settled (step cfg s1 a).tab y.rid ∧ (step cfg s1 a).lq = s1.lq ∧
      Synced (step cfg s1 a) m := by
    rcases ha with rfl | rfl | rfl
    · refine ⟨⟨{ y with st := .landed }, ?_, rfl⟩, by simp [step, hfy, hyl], ?_⟩
      · simp only [step, hfy, hyl, ite_true]; exact findR_mark hfy hyl _
      · simp only [Synced, step, hfy, hyl, ite_true]; exact sub_append _ sy1
    · exact ⟨⟨_, findR_mark hfy hyl _, rfl⟩, rfl, sy1⟩
    · exact ⟨⟨_, findR_mark hfy hyl _, rfl⟩, rfl, sy1⟩
  obtain ⟨hset, hlq, hsy⟩ := hd
  have r2 := r1.step a
  have hl2 : (step cfg s1 a).lq m e = some l := by rw [hlq]; exact hl1
  obtain ⟨-, h2⟩ := round_res hf r2 hl2 hw hsy
  rcases h2 with hfin | ⟨⟨y', hy', hyl', -⟩, -⟩
  · exact hfin
  -- in line again: impossible, the request's only entry is `y`, out of line for good
  exfalso
  have r3 := r2.run (round m e)
  have hs3 := invW_reach hf r3
  obtain ⟨hym', hry'⟩ := entryOf_who hf hs3 hy'
  obtain ⟨z, hz, hzr, hrz⟩ := who_run (cfg := cfg) (a :: round m e) hym hry
  have e1 : y'.rid = z.rid := hs3.one y' hym' z hz _ hry' hrz
  obtain ⟨w, hw', hwl⟩ := settled_run (cfg := cfg) (round m e) hset
  obtain ⟨hwm, hwr⟩ := findR_mem hw'
  have e2 : w = y' := nodup_rid hs3.nd hwm hym' (by rw [hwr, e1, hzr])
  subst e2
  rw [hwl] at hyl'; cases hyl'

/-- What a final state says agrees with the server: a landed entry's version was landed by the
server; a denial `rejected` is for a request of an entry the server rejected, of this version. -/
theorem final_agrees {cfg : Cfg} (hf : cfg.firstOnly = false) (hc : cfg.localLand = false)
    (hg : cfg.forge = false) {s : St} (hr : Reach cfg s) {m e : Nat} :
    (∀ l, s.lq m e = some l → l.st = .landed → ∃ r, Commit.land r l.v ∈ s.landings) ∧
    (s.den m e = some .rejected → ∃ y ∈ s.tab, (⟨m, e⟩ : Rid) ∈ y.who ∧ y.st = .rejected ∧
      ∃ l, s.lq m e = some l ∧ l.ch = y.ch ∧ l.v = y.v) :=
  ⟨fun _ hl h => landed_by_server hc hg hr hl h, fun h => rejected_by_server hf hr h⟩

/-- Without `Synced` the entry can wait for good: machine 0's pushed commit was rewound away on
the server, so the machine's push is refused (`rewound_tips`) and it can no longer follow; the
request landed, but every round leaves it waiting. `aigit upstream reset` ends it. -/
def unsyncedRun : List Act :=
  [.gitCommit 0 0, .pushMain 0 true, .rewind 0, .request 0 0 5, .phB 0 0 true, .land ⟨0, 0⟩]

theorem unsynced_stuck :
    let s := run {} St.init (unsyncedRun ++ round 0 0 ++ [.pushMain 0 true] ++ round 0 0 ++
      round 0 0)
    s.lq 0 0 = some ⟨0, 5, .waiting⟩ ∧ landedIn s.main 5 = true := by
  decide

theorem unsynced_reset_ends :
    let s := run {} St.init (unsyncedRun ++ round 0 0 ++ [.reset 0] ++ round 0 0)
    s.lq 0 0 = some ⟨0, 5, .landed⟩ := by
  decide

end Upstream
