import AigitFormal.Upstream.Model

/-!
# (a) Only the server center makes "landed"; (b) local main only moves forward

* `landings_only_by_land`: the only action that adds a landing is the server center landing
  the head of its queue.
* `server_main_landings`: every landing commit in the server's main was made by the server
  center, even when local centers land by themselves (`Cfg.localLand`, `aigit.preLand` not
  set up): the server does not take a landing commit pushed with a machine's main
  (`landing_outside`, `gaps.md` 7, 8).
* `landed_by_server`: when local centers do not land by themselves, whenever a local center
  records one of its requests as landed, the server made a landing commit of that version.
* `local_main_landings`: and every landing commit in a machine's main was made by the server.
* `local_main_ff`: no action but the person's `reset` takes a commit out of a machine's main
  (git's fast-forward: the new main contains the old one). This holds for every action from
  every state, not only reachable ones.
-/

set_option linter.unusedSimpArgs false

namespace Upstream

theorem setE_apply (s : St) (m e : Nat) (x : Option Entry) (m' e' : Nat) :
    setE s m e x m' e' = if m' = m ∧ e' = e then x else s.lq m' e' := by
  simp only [setE, upd_apply]; by_cases h1 : m' = m <;> by_cases h2 : e' = e <;> simp_all [upd_apply]

theorem local_main_ff (cfg : Cfg) (s : St) (a : Act) (ha : ∀ m', a ≠ .reset m') (m : Nat) :
    ∀ c ∈ s.lmain m, c ∈ (step cfg s a).lmain m := by
  intro c hc
  cases a with
  | reset m' => exact absurd rfl (ha m')
  | gitCommit m' n =>
    simp only [step]; split
    · exact hc
    · simp only [upd_apply]; split
      · subst_vars; simp [hc]
      · exact hc
  | localLand m' e =>
    simp only [step]; split
    · split
      · simp only [upd_apply]; split
        · subst_vars; simp [hc]
        · exact hc
      · exact hc
    · exact hc
  | follow m' =>
    simp only [step]; split
    · next hsub =>
      simp only [upd_apply]; split
      · subst_vars; simp [sub] at hsub; exact hsub c hc
      · exact hc
    · exact hc
  | pushMain m' =>
    simp only [step]; split
    · exact hc
    · split <;> (repeat' split) <;> exact hc
  | _ => simp only [step]; (repeat' split) <;> exact hc

theorem landings_only_by_land (cfg : Cfg) (s : St) (a : Act)
    (h : (step cfg s a).landings ≠ s.landings) : a = .land := by
  cases a with
  | land => rfl
  | _ => exfalso; apply h; simp only [step] <;> (repeat' split) <;> rfl

theorem lands_isLand {c : Commit} {v : Nat} (h : c.lands v = true) : c.isLand = true := by
  cases c <;> simp_all [Commit.lands, Commit.isLand]

/-- The server's main and every main a machine fetched have only the server's landings. -/
structure InvS (s : St) : Prop where
  main  : ∀ c ∈ s.main, c.isLand → c ∈ s.landings
  smain : ∀ m, ∀ c ∈ s.smain m, c.isLand → c ∈ s.landings

theorem invS_step {cfg : Cfg} {s : St} (hs : InvS s) (a : Act) : InvS (step cfg s a) := by
  cases a with
  | land =>
    simp only [step]; split
    · exact hs
    · constructor
      · intro c hc hl; simp at hc; rcases hc with hc | hc
        · simp [hs.main c hc hl]
        · simp [hc]
      · intro m c hc hl; simp [hs.smain m c hc hl]
  | rewind n => exact ⟨fun c hc => hs.main c (List.mem_of_mem_take hc), hs.smain⟩
  | fetchMain m =>
    have h2 : ∀ m', ∀ c ∈ upd s.smain m s.main m', c.isLand → c ∈ s.landings := by
      intro m' c hc; simp only [upd_apply] at hc; split at hc
      · exact hs.main c hc
      · exact hs.smain m' c hc
    simp only [step]; split
    · exact ⟨hs.main, h2⟩
    · exact ⟨hs.main, h2⟩
  | pushMain m =>
    simp only [step]; split
    · exact hs
    · split
      · split
        · exact ⟨hs.1, hs.2⟩
        · next hl =>
          refine ⟨fun c hc => ?_, hs.smain⟩
          simp at hc; rcases hc with hc | ⟨_, hc⟩
          · exact hs.main c hc
          · intro h; simp_all [List.any_eq_true, List.mem_filter]
      · split
        · exact hs
        · next hl =>
          refine ⟨fun c hc => ?_, hs.smain⟩
          simp at hc; rcases hc with hc | ⟨_, hc⟩
          · exact hs.main c hc
          · intro h; simp_all [List.any_eq_true, List.mem_filter]
  | _ => simp only [step]; (repeat' split) <;> exact ⟨hs.1, hs.2⟩

theorem invS_reach {cfg : Cfg} {s : St} (h : Reach cfg s) : InvS s := by
  induction h with
  | init => constructor <;> simp [St.init]
  | step a _ ih => exact invS_step ih a

theorem server_main_landings {cfg : Cfg} {s : St} (hr : Reach cfg s) {c : Commit}
    (hc : c ∈ s.main) (hl : c.isLand = true) : c ∈ s.landings :=
  (invS_reach hr).main c hc hl

/-- Local mains and local records of "landed" come only from the server's landings. -/
structure InvL (s : St) : Prop where
  lmain  : ∀ m, ∀ c ∈ s.lmain m, c.isLand → c ∈ s.landings
  landed : ∀ m e x, s.lq m e = some x → x.st = .landed → ∃ c ∈ s.landings, c.lands x.v

theorem recon_landed {h : List Commit} {q : Nat → Option Entry} {e : Nat} {x : Entry}
    (hr : recon h q e = some x) (hx : x.st = .landed) :
    (q e = some x) ∨ ∃ c ∈ h, c.lands x.v = true := by
  unfold recon at hr
  split at hr
  · next y hy =>
    split at hr
    · next hany =>
      cases hr; right; simp [List.any_eq_true] at hany; exact hany.2
    · left; rw [hy] at hr ⊢; exact hr
  · cases hr

/-- Entries other than `(m, e)` are as before. -/
theorem InvL.setE {s s' : St} (hs : InvL s) (hL : s'.landings = s.landings)
    {m e : Nat} {y : Option Entry} (hq : s'.lq = setE s m e y)
    (hy : ∀ x, y = some x → x.st = .landed → ∃ c ∈ s.landings, c.lands x.v)
    (hl : ∀ m', ∀ c ∈ s'.lmain m', c.isLand → c ∈ s.landings) : InvL s' := by
  refine ⟨fun m' c hc hl' => hL ▸ hl m' c hc hl', fun m' e' x hx hst => ?_⟩
  rw [hq, setE_apply] at hx; rw [hL]; split at hx
  · exact hy x hx hst
  · exact hs.landed m' e' x hx hst

theorem invL_step {cfg : Cfg} (hc : cfg.localLand = false) {s : St} (hS : InvS s) (hs : InvL s)
    (a : Act) : InvL (step cfg s a) := by
  cases a with
  | land =>
    simp only [step]; split
    · exact hs
    · constructor
      · intro m c hc hl; simp [hs.lmain m c hc hl]
      · intro m e x hx hst
        obtain ⟨c, hc, hl⟩ := hs.landed m e x hx hst
        exact ⟨c, by simp [hc], hl⟩
  | gitCommit m n =>
    simp only [step]; split
    · exact hs
    · refine ⟨fun m' c hc hl => ?_, hs.landed⟩
      simp only [upd_apply] at hc; split at hc
      · simp at hc; rcases hc with hc | hc
        · exact hs.lmain _ c hc hl
        · subst hc; simp [Commit.isLand] at hl
      · exact hs.lmain _ c hc hl
  | localLand m e => simp only [step, hc]; split <;> (repeat' split) <;> simp_all
  | reset m =>
    refine ⟨fun m' c hc hl => ?_, hs.landed⟩
    simp only [step, upd_apply] at hc; split at hc
    · exact hS.smain _ c hc hl
    · exact hs.lmain _ c hc hl
  | follow m =>
    simp only [step]; split
    · constructor
      · intro m' c hc hl
        simp only [upd_apply] at hc; split at hc
        · exact hS.smain _ c hc hl
        · exact hs.lmain _ c hc hl
      · intro m' e x hx hst
        simp only [upd_apply] at hx; split at hx
        · subst_vars
          rcases recon_landed hx hst with h | ⟨c, hc, hl⟩
          · exact hs.landed _ _ _ h hst
          · exact ⟨c, hS.smain _ c hc (lands_isLand hl), hl⟩
        · exact hs.landed _ _ _ hx hst
    · exact hs
  | markSending m e =>
    simp only [step]; split
    · split
      · exact hs.setE rfl rfl (by intro x hx hst; cases hx; simp_all) hs.lmain
      · exact hs
    · exact hs
  | lose m e =>
    simp only [step]; split
    · split
      · exact hs.setE rfl rfl (by intro x hx hst; cases hx; simp_all) hs.lmain
      · exact hs
    · exact hs
  | sendEnq m e g =>
    simp only [step]; split
    · next x hx =>
      split
      · split
        · next st hst =>
          refine hs.setE rfl rfl ?_ hs.lmain
          intro y hy hl; cases hy; simp at hl; subst hl
          unfold asked at hst; split at hst
          · next hany =>
            simp [List.any_eq_true] at hany
            obtain ⟨c, hc, hl⟩ := hany
            exact ⟨c, hS.main c hc (lands_isLand hl), hl⟩
          · split at hst
            · split at hst <;> simp_all
            · simp_all
        · refine hs.setE rfl rfl ?_ hs.lmain
          intro y hy hl; cases hy; simp at hl; split at hl <;> simp_all
      · exact hs
    · exact hs
  | query m e =>
    simp only [step]; split
    · split
      · split
        · exact hs.setE rfl rfl (by intro x hx hst; cases hx; simp_all) hs.lmain
        · exact hs
      · exact hs
    · exact hs
  | request m ch v =>
    simp only [step]; split
    · exact hs.setE rfl rfl (by intro x hx hst; cases hx; simp_all) hs.lmain
    · exact hs
  | pushMain m =>
    simp only [step]; split
    · exact hs
    · split <;> (repeat' split) <;> exact ⟨hs.1, hs.2⟩
  | _ => simp only [step]; (repeat' split) <;> exact ⟨hs.1, hs.2⟩

theorem invL_reach {cfg : Cfg} (hc : cfg.localLand = false) {s : St} (h : Reach cfg s) :
    InvL s := by
  induction h with
  | init => constructor <;> simp [St.init]
  | step a hr ih => exact invL_step hc (invS_reach hr) ih a

theorem landed_by_server {cfg : Cfg} (hc : cfg.localLand = false) {s : St} (hr : Reach cfg s)
    {m e : Nat} {x : Entry} (h : s.lq m e = some x) (hl : x.st = .landed) :
    ∃ r, Commit.land r x.v ∈ s.landings := by
  obtain ⟨c, hc', hlv⟩ := (invL_reach hc hr).landed m e x h hl
  have hS := (invS_reach hr)
  cases c with
  | land r v' => simp [Commit.lands] at hlv; subst hlv; exact ⟨r, hc'⟩
  | git _ _ => simp [Commit.lands] at hlv
  | loc r v' => exact absurd hc' (no_loc_landing hr)
where
  no_loc_landing {s : St} (hr : Reach cfg s) {r : Rid} {v : Nat} : Commit.loc r v ∉ s.landings := by
    induction hr with
    | init => simp [St.init]
    | step a _ ih =>
      intro h; apply ih
      cases a with
      | land => simp only [step] at h; split at h
                · exact h
                · simp at h; exact h
      | _ => simp only [step] at h; (repeat' split at h) <;> exact h

theorem local_main_landings {cfg : Cfg} (hc : cfg.localLand = false) {s : St} (hr : Reach cfg s)
    {m : Nat} {c : Commit} (hcm : c ∈ s.lmain m) (hl : c.isLand = true) : c ∈ s.landings :=
  (invL_reach hc hr).lmain m c hcm hl

end Upstream
