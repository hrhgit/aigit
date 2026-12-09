import AigitFormal.Upstream.Model

/-!
# (a) Only the server center makes "landed"; (b) local main only moves forward

* `landings_only_by_server`: the only actions that add a commit with landing trailers to
  `landings` are the server center landing a queued entry (`land`) and taking a landing back
  (`revert`); a landing commit is always for the entry it lands, at most once per entry.
* `server_main_landings`: every commit with landing trailers in the server's main was made by
  the server center, even when local centers land by themselves (`Cfg.localLand`) or a person
  writes landing trailers by hand (`Cfg.forge`): the server does not take such a commit pushed
  with a machine's main (`landing_outside`, `gaps.md` 7, 8).
* `landed_by_server`: when local centers do not land by themselves and nobody writes landing
  trailers of a version the local center has, whenever a local center records one of its
  requests as landed, the server made a landing commit of that version. (A hand-written
  trailer of a version the center does not have is not a landing for the core, kiface-b; in
  the model a plain `git` commit stands for it.)
* `local_main_landings`: and every commit with landing trailers in a machine's main was made
  by the server.
* `local_main_ff`: no action but a reset (`aigit upstream reset`, or a plain `git reset`) takes
  a commit out of a machine's main. This holds for every action from every state.
-/

set_option linter.unusedSimpArgs false

namespace Upstream

theorem setL_apply (s : St) (m e : Nat) (x : Option LEnt) (m' e' : Nat) :
    setL s m e x m' e' = if m' = m ∧ e' = e then x else s.lq m' e' := by
  simp only [setL, upd_apply]; by_cases h1 : m' = m <;> by_cases h2 : e' = e <;> simp_all [upd_apply]

theorem setD_apply (s : St) (m e : Nat) (x : Option Row) (m' e' : Nat) :
    setD s m e x m' e' = if m' = m ∧ e' = e then x else s.db m' e' := by
  simp only [setD, upd_apply]; by_cases h1 : m' = m <;> by_cases h2 : e' = e <;> simp_all [upd_apply]

/-- The local queue after `replace`: the old entry set to `c`, the new one at `n`. -/
theorem replace_apply (s : St) (m e n : Nat) (c w : Option LEnt) (m' e' : Nat) :
    upd (setL s m e c) m (upd (setL s m e c m) n w) m' e' =
      if m' = m ∧ e' = n then w else if m' = m ∧ e' = e then c else s.lq m' e' := by
  simp only [setL, upd_apply]
  by_cases h1 : m' = m <;> by_cases h2 : e' = n <;> by_cases h3 : e' = e <;> simp_all [upd_apply]

theorem local_main_ff (cfg : Cfg) (s : St) (a : Act) (ha : ∀ m', a ≠ .reset m' ∧ a ≠ .gitReset m')
    (m : Nat) : ∀ c ∈ s.lmain m, c ∈ (step cfg s a).lmain m := by
  intro c hc
  have grow : ∀ m' l, c ∈ upd s.lmain m' (s.lmain m' ++ l) m := by
    intro m' l; simp only [upd_apply]; split
    · subst_vars; simp [hc]
    · exact hc
  cases a with
  | reset m' => exact absurd rfl (ha m').1
  | gitReset m' => exact absurd rfl (ha m').2
  | gitCommit m' n => simp only [step]; split
                      · exact hc
                      · exact grow _ _
  | forge m' n v => simp only [step]; split
                    · exact grow _ _
                    · exact hc
  | localLand m' e =>
    simp only [step]; split
    · split
      · exact grow _ _
      · exact hc
    · exact hc
  | follow m' =>
    simp only [step]; split
    · next hsub =>
      simp only [upd_apply]; split
      · subst_vars; simp [sub] at hsub; exact hsub c hc
      · exact hc
    · exact hc
  | _ => simp only [step]; (repeat' split) <;> exact hc

theorem landings_only_by_server (cfg : Cfg) (s : St) (a : Act)
    (h : (step cfg s a).landings ≠ s.landings) :
    (∃ r y, findR s.tab r = some y ∧
      ((a = .land r ∧ y.st.inLine ∧ (step cfg s a).landings = s.landings ++ [.land r y.v]) ∨
       (a = .revert r ∧ (step cfg s a).landings = s.landings ++ [.rev r y.v]))) ∨
    (∃ n, a = .rollback n ∧
      (step cfg s a).landings = s.landings ++ [.rb (landRids (s.main.drop n))]) := by
  cases a with
  | land r =>
    simp only [step] at h ⊢; split at h
    · next y hy => split at h
                   · next hq => exact Or.inl ⟨r, y, hy, Or.inl ⟨rfl, hq, by simp [hy, hq]⟩⟩
                   · exact absurd rfl h
    · exact absurd rfl h
  | revert r =>
    simp only [step] at h ⊢; split at h
    · next y hy => split at h
                   · next hc => exact Or.inl ⟨r, y, hy, Or.inr ⟨rfl, by simp [hy, hc]⟩⟩
                   · exact absurd rfl h
    · exact absurd rfl h
  | rollback n =>
    simp only [step] at h ⊢; split at h
    · exact absurd rfl h
    · next hn => exact Or.inr ⟨n, rfl, by simp [hn]⟩
  | _ => exfalso; apply h; simp only [step] <;> (repeat' split) <;> rfl

theorem lands_isLand {c : Commit} {v : Nat} (h : c.lands v = true) : c.isLand = true := by
  cases c <;> simp_all [Commit.lands, Commit.isLand]

theorem landedIn_lands {h : List Commit} {v : Nat} (hl : landedIn h v = true) :
    ∃ c ∈ h, c.lands v = true := by
  simp only [landedIn, List.any_eq_true, Bool.and_eq_true] at hl
  obtain ⟨c, hc, h1, _⟩ := hl; exact ⟨c, hc, h1⟩

/-- The server's main and every main a machine fetched have only the server's landings. -/
structure InvS (s : St) : Prop where
  main  : ∀ c ∈ s.main, c.isLand → c ∈ s.landings
  smain : ∀ m, ∀ c ∈ s.smain m, c.isLand → c ∈ s.landings

theorem push_new {s : St} (hs : InvS s) {l : List Commit}
    (hl : ¬ (l.filter (· ∉ s.main)).any Commit.isLand = true) :
    ∀ c ∈ s.main ++ l.filter (· ∉ s.main), c.isLand → c ∈ s.landings := by
  intro c hc hi
  simp at hc; rcases hc with hc | ⟨hc, hn⟩
  · exact hs.main c hc hi
  · exfalso; apply hl; simp only [List.any_eq_true, List.mem_filter]
    exact ⟨c, ⟨hc, by simpa using hn⟩, hi⟩

theorem invS_step {cfg : Cfg} {s : St} (hs : InvS s) (a : Act) : InvS (step cfg s a) := by
  have grow : ∀ c, (∀ m, ∀ c' ∈ s.smain m, c'.isLand → c' ∈ s.landings ++ [c]) := by
    intro c m c' h hl; simp [hs.smain m c' h hl]
  cases a with
  | land r =>
    simp only [step]; split
    · split
      · refine ⟨fun c hc hl => ?_, grow _⟩
        simp at hc; rcases hc with hc | hc
        · simp [hs.main c hc hl]
        · simp [hc]
      · exact hs
    · exact hs
  | revert r =>
    simp only [step]; split
    · split
      · refine ⟨fun c hc hl => ?_, grow _⟩
        simp at hc; rcases hc with hc | hc
        · simp [hs.main c hc hl]
        · simp [hc]
      · exact hs
    · exact hs
  | rollback n =>
    simp only [step]; split
    · exact hs
    · refine ⟨fun c hc hl => ?_, grow _⟩
      simp at hc; rcases hc with hc | hc
      · simp [hs.main c hc hl]
      · simp [hc]
  | rewind n => exact ⟨fun c hc => hs.main c (List.mem_of_mem_take hc), hs.smain⟩
  | fetchMain m =>
    refine ⟨hs.main, fun m' c hc => ?_⟩
    simp only [step, upd_apply] at hc; split at hc
    · exact hs.main c hc
    · exact hs.smain m' c hc
  | pushMain m got =>
    simp only [step]; split
    · exact hs
    · split
      · exact ⟨hs.main, hs.smain⟩
      · next hl =>
        have hl' : ¬ ((s.lmain m).filter (· ∉ s.main)).any Commit.isLand = true := by
          intro h; apply hl; rw [h, Bool.or_true]
        have hm := push_new hs hl'
        split
        · refine ⟨hm, fun m' c hc => ?_⟩
          simp only [upd_apply] at hc; split at hc
          · exact hm c hc
          · exact hs.smain m' c hc
        · exact ⟨hm, hs.smain⟩
  | _ => simp only [step]; (repeat' split) <;> exact ⟨hs.1, hs.2⟩

theorem invS_reach {cfg : Cfg} {s : St} (h : Reach cfg s) : InvS s := by
  induction h with
  | init => constructor <;> simp [St.init]
  | step a _ ih => exact invS_step ih a

theorem server_main_landings {cfg : Cfg} {s : St} (hr : Reach cfg s) {c : Commit}
    (hc : c ∈ s.main) (hl : c.isLand = true) : c ∈ s.landings :=
  (invS_reach hr).main c hc hl

/-- The server's landings are its landing, revert and rollback commits. -/
theorem landings_server {cfg : Cfg} {s : St} (hr : Reach cfg s) :
    ∀ c ∈ s.landings, (∃ r v, c = .land r v ∨ c = .rev r v) ∨ ∃ rs, c = .rb rs := by
  induction hr with
  | init => simp [St.init]
  | @step s a _ ih =>
    intro c hc
    by_cases he : (step cfg s a).landings = s.landings
    · rw [he] at hc; exact ih c hc
    · rcases landings_only_by_server cfg s a he with ⟨r, y, -, ⟨-, -, h⟩ | ⟨-, h⟩⟩ | ⟨n, -, h⟩ <;>
        rw [h] at hc <;> simp at hc <;> rcases hc with hc | rfl
      · exact ih c hc
      · exact Or.inl ⟨_, _, Or.inl rfl⟩
      · exact ih c hc
      · exact Or.inl ⟨_, _, Or.inr rfl⟩
      · exact ih c hc
      · exact Or.inr ⟨_, rfl⟩

/-- Local mains and local records of "landed" come only from the server's landings. -/
structure InvL (s : St) : Prop where
  lmain  : ∀ m, ∀ c ∈ s.lmain m, c.isLand → c ∈ s.landings
  landed : ∀ m e x, s.lq m e = some x → x.st = .landed → ∃ c ∈ s.landings, c.lands x.v

theorem recon_landed {h : List Commit} {q : Nat → Option LEnt} {e : Nat} {x : LEnt}
    (hr : recon h q e = some x) (hx : x.st = .landed) :
    (q e = some x) ∨ ∃ c ∈ h, c.lands x.v = true := by
  unfold recon at hr
  split at hr
  · next y hy =>
    split at hr
    · next hany =>
      cases hr; right; simp only [Bool.and_eq_true] at hany; exact landedIn_lands hany.2
    · left; rw [hy] at hr ⊢; exact hr
  · cases hr

/-- Machine `m`'s main becomes the fetched one and its queue is read against it. -/
theorem InvL.follow {s : St} (hS : InvS s) (hs : InvL s) (m : Nat) :
    InvL { s with lmain := upd s.lmain m (s.smain m), lq := upd s.lq m (recon (s.smain m) (s.lq m)) } := by
  constructor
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

/-- Setting one local entry to a state other than `landed`. -/
theorem InvL.setL {s s' : St} (hs : InvL s) {m e : Nat} {y : LEnt} (hy : y.st ≠ .landed)
    (h1 : s'.lmain = s.lmain) (h2 : s'.landings = s.landings) (h3 : s'.lq = setL s m e (some y)) :
    InvL s' := by
  refine ⟨fun m' => h1 ▸ h2 ▸ hs.lmain m', fun m' e' x hx hst => h2 ▸ ?_⟩
  rw [h3, setL_apply] at hx; split at hx
  · cases hx; exact absurd hst hy
  · exact hs.landed _ _ _ hx hst

theorem invL_step {cfg : Cfg} (hc : cfg.localLand = false) (hf : cfg.forge = false) {s : St}
    (hS : InvS s) (hs : InvL s) (a : Act) : InvL (step cfg s a) := by
  cases a with
  | land r =>
    simp only [step]; split
    · split
      · constructor
        · intro m c hc hl; simp [hs.lmain m c hc hl]
        · intro m e x hx hst
          obtain ⟨c, hc, hl⟩ := hs.landed m e x hx hst
          exact ⟨c, by simp [hc], hl⟩
      · exact hs
    · exact hs
  | revert r =>
    simp only [step]; split
    · split
      · constructor
        · intro m c hc hl; simp [hs.lmain m c hc hl]
        · intro m e x hx hst
          obtain ⟨c, hc, hl⟩ := hs.landed m e x hx hst
          exact ⟨c, by simp [hc], hl⟩
      · exact hs
    · exact hs
  | gitCommit m n =>
    simp only [step]; split
    · exact hs
    · refine ⟨fun m' c hc hl => ?_, hs.landed⟩
      simp only [upd_apply] at hc; split at hc
      · simp at hc; rcases hc with hc | hc
        · exact hs.lmain _ c hc hl
        · subst hc; simp [Commit.isLand] at hl
      · exact hs.lmain _ c hc hl
  | forge m n v => simp only [step, hf]; simp; exact hs
  | localLand m e => simp only [step, hc]; split <;> (repeat' split) <;> simp_all
  | reset m => exact ⟨(hs.follow hS m).1, (hs.follow hS m).2⟩
  | gitReset m => exact ⟨(hs.follow hS m).1, (hs.follow hS m).2⟩
  | follow m =>
    simp only [step]; split
    · exact hs.follow hS m
    · exact hs
  | request m ch v =>
    simp only [step]; split
    · exact hs.setL (by simp) rfl rfl rfl
    · exact hs
  | rollback n =>
    simp only [step]; split
    · exact hs
    · constructor
      · intro m c hc hl; simp [hs.lmain m c hc hl]
      · intro m e x hx hst
        obtain ⟨c, hc, hl⟩ := hs.landed m e x hx hst
        exact ⟨c, by simp [hc], hl⟩
  | replace m e v =>
    simp only [step]; split
    · next l hl =>
      split
      · refine ⟨hs.lmain, fun m' e' x hx hst => ?_⟩
        simp only [replace_apply] at hx
        split at hx
        · cases hx; simp at hst
        · split at hx
          · cases hx; simp at hst
          · exact hs.landed _ _ _ hx hst
      · exact hs
    · exact hs
  | preLand m e =>
    simp only [step]; split
    · split
      · split
        · exact ⟨hs.1, hs.2⟩
        · split
          all_goals first
            | exact hs.setL (by simp) rfl rfl rfl
            | exact hs
            | (split <;> first | exact hs | exact hs.setL (by simp) rfl rfl rfl)
      · exact hs
    · exact hs
  | askCancel m e =>
    simp only [step]; split
    · split
      · split
        · exact ⟨hs.1, hs.2⟩
        · split
          all_goals first
            | exact hs.setL (by simp) rfl rfl rfl
            | exact hs
            | exact ⟨hs.1, hs.2⟩
      · exact hs
    · exact hs
  | settle m e =>
    simp only [step]; split
    · split
      · (repeat' split) <;> exact ⟨hs.1, hs.2⟩
      · split
        · exact hs.setL (by simp) rfl rfl rfl
        · exact ⟨hs.1, hs.2⟩
      · exact hs
    · exact hs
  | _ => simp only [step]; (repeat' split) <;> exact ⟨hs.1, hs.2⟩

theorem invL_reach {cfg : Cfg} (hc : cfg.localLand = false) (hf : cfg.forge = false) {s : St}
    (h : Reach cfg s) : InvL s := by
  induction h with
  | init => constructor <;> simp [St.init]
  | step a hr ih => exact invL_step hc hf (invS_reach hr) ih a

theorem landed_by_server {cfg : Cfg} (hc : cfg.localLand = false) (hf : cfg.forge = false)
    {s : St} (hr : Reach cfg s) {m e : Nat} {x : LEnt} (h : s.lq m e = some x)
    (hl : x.st = .landed) : ∃ r, Commit.land r x.v ∈ s.landings := by
  obtain ⟨c, hc', hlv⟩ := (invL_reach hc hf hr).landed m e x h hl
  rcases landings_server hr c hc' with ⟨r, v, rfl | rfl⟩ | ⟨rs, rfl⟩
  · simp [Commit.lands] at hlv; subst hlv; exact ⟨r, hc'⟩
  · simp [Commit.lands] at hlv
  · simp [Commit.lands] at hlv

theorem local_main_landings {cfg : Cfg} (hc : cfg.localLand = false) (hf : cfg.forge = false)
    {s : St} (hr : Reach cfg s) {m : Nat} {c : Commit} (hcm : c ∈ s.lmain m)
    (hl : c.isLand = true) : c ∈ s.landings :=
  (invL_reach hc hf hr).lmain m c hcm hl

end Upstream
