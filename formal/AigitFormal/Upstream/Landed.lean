import AigitFormal.Upstream.Tab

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

theorem setW_apply (s : St) (m e : Nat) (b : Bool) (m' e' : Nat) :
    setW s m e b m' e' = if m' = m ∧ e' = e then b else s.want m' e' := by
  simp only [setW, upd_apply]; by_cases h1 : m' = m <;> by_cases h2 : e' = e <;> simp_all [upd_apply]

theorem setN_apply (s : St) (m e : Nat) (o : Option Why) (m' e' : Nat) :
    setN s m e o m' e' = if m' = m ∧ e' = e then o else s.den m' e' := by
  simp only [setN, upd_apply]; by_cases h1 : m' = m <;> by_cases h2 : e' = e <;> simp_all [upd_apply]

/-- A step of the client's requests (`pre-land`, the sync's reconciling, sessions, late writes,
`state.db` losing writes) leaves both mains, the ref, the landings, what rewinds dropped, the
mail and the commits made alone. -/
def SameMains (s s' : St) : Prop :=
  s'.main = s.main ∧ s'.lmain = s.lmain ∧ s'.landings = s.landings ∧ s'.dropped = s.dropped ∧
    s'.smain = s.smain ∧ s'.mail = s.mail ∧ s'.made = s.made

/-- The actions `SameMains` is about. -/
def Act.req : Act → Bool
  | .preLand .. | .askCancel .. | .replace .. | .hello .. | .phA .. | .phB .. | .phC ..
  | .sendLate .. | .reportAlarms .. | .lose .. | .request .. | .checkFly .. | .commitFly ..
  | .expire .. | .start .. | .reject .. | .noop .. | .askRace .. | .killServe .. | .srvLoss => true
  | _ => false

theorem sameMains_cancelAsk (cfg : Cfg) (s : St) (m e : Nat) (reach got : Bool) :
    SameMains s (cancelAsk cfg s m e reach got).1 := by
  obtain ⟨_, _, _, _, _, _, h, -⟩ := cancelAsk_shape cfg s m e reach got
  rw [h]; exact ⟨rfl, rfl, rfl, rfl, rfl, rfl, rfl⟩

theorem sameMains_cancelA (cfg : Cfg) (s : St) (m e : Nat) (y : SEnt) (got : Bool) :
    SameMains s (cancelA cfg s m e y got) := by
  obtain ⟨_, _, _, _, _, h, -⟩ := cancelA_shape cfg s m e y got
  rw [h]; exact ⟨rfl, rfl, rfl, rfl, rfl, rfl, rfl⟩

theorem sameMains_step (cfg : Cfg) (s : St) (a : Act) (ha : a.req = true) :
    SameMains s (step cfg s a) := by
  have rfl7 : SameMains s s := ⟨rfl, rfl, rfl, rfl, rfl, rfl, rfl⟩
  cases a with
  | askCancel m e reach got => exact sameMains_cancelAsk cfg s m e reach got
  | replace m e v reach got =>
    simp only [step]; split
    · split
      · split
        · next s1 h =>
          have := sameMains_cancelAsk cfg s m e reach got; rw [h] at this
          exact ⟨this.1, this.2.1, this.2.2.1, this.2.2.2.1, this.2.2.2.2.1, this.2.2.2.2.2.1,
            this.2.2.2.2.2.2⟩
        · next s1 h => have := sameMains_cancelAsk cfg s m e reach got; rw [h] at this; exact this
      · exact rfl7
    · exact rfl7
  | phA m e got =>
    simp only [step, endL]
    repeat' split
    all_goals first
      | exact rfl7
      | exact sameMains_cancelA cfg s _ _ _ _
      | exact ⟨rfl, rfl, rfl, rfl, rfl, rfl, rfl⟩
  | askRace m e got =>
    obtain ⟨_, _, _, _, _, _, h, -⟩ := askRace_shape cfg s m e got
    rw [h]; exact ⟨rfl, rfl, rfl, rfl, rfl, rfl, rfl⟩
  | _ =>
    first
      | (simp only [step, commitF, endL]; (repeat' split) <;> exact ⟨rfl, rfl, rfl, rfl, rfl, rfl, rfl⟩)
      | simp [Act.req] at ha

/-- Local entries only become `landed` where the step says so: the client's steps never. -/
def NoNewLanded (s s' : St) : Prop :=
  ∀ m e x, s'.lq m e = some x → x.st = .landed → s.lq m e = some x

theorem noNewLanded_cancelL (s : St) (m e : Nat) : ∀ m' e' x, cancelL s m e m' e' = some x →
    x.st = .landed → s.lq m' e' = some x := by
  intro m' e' x hx hl
  rw [cancelL_apply] at hx; split at hx
  · next h => obtain ⟨rfl, rfl⟩ := h
              cases h' : s.lq m' e' <;> rw [h'] at hx <;> simp at hx; subst hx; simp at hl
  · exact hx

theorem noNewLanded_cancelAsk (cfg : Cfg) (s : St) (m e : Nat) (reach got : Bool) :
    NoNewLanded s (cancelAsk cfg s m e reach got).1 := by
  obtain ⟨_, _, lq, _, _, _, h, -, hlq, -⟩ := cancelAsk_shape cfg s m e reach got
  rw [h]; rcases hlq with rfl | rfl
  · exact fun _ _ _ hx _ => hx
  · exact noNewLanded_cancelL s m e

theorem noNewLanded_cancelA (cfg : Cfg) (s : St) (m e : Nat) (y : SEnt) (got : Bool) :
    NoNewLanded s (cancelA cfg s m e y got) := by
  obtain ⟨_, lq, _, _, _, h, -, hlq, -⟩ := cancelA_shape cfg s m e y got
  rw [h]; rcases hlq with rfl | rfl
  · exact fun _ _ _ hx _ => hx
  · exact noNewLanded_cancelL s m e

/-- The local queue after `replace`: the queue after the cancel, with the new entry at `n`. -/
theorem replace_apply (q : Nat → Nat → Option LEnt) (m n : Nat) (w : Option LEnt) (m' e' : Nat) :
    upd q m (upd (q m) n w) m' e' = if m' = m ∧ e' = n then w else q m' e' := by
  simp only [upd_apply]; by_cases h1 : m' = m <;> by_cases h2 : e' = n <;> simp_all [upd_apply]

theorem noNewLanded_step (cfg : Cfg) (s : St) (a : Act) (ha : a.req = true) :
    NoNewLanded s (step cfg s a) := by
  have none : NoNewLanded s s := fun _ _ _ hx _ => hx
  have setl : ∀ m e (x : LEnt), x.st ≠ .landed → NoNewLanded s { s with lq := setL s m e (some x) } := by
    intro m e x hx m' e' y hy hl
    simp only [setL_apply] at hy; split at hy
    · cases hy; exact absurd hl hx
    · exact hy
  have cl : ∀ (m e : Nat) (s' : St), s'.lq = cancelL s m e → NoNewLanded s s' :=
    fun m e s' h m' e' x hx hl => by rw [h] at hx; exact noNewLanded_cancelL s m e m' e' x hx hl
  cases a with
  | askCancel m e reach got => exact noNewLanded_cancelAsk cfg s m e reach got
  | replace m e v reach got =>
    simp only [step]; split
    · split
      · split
        · next s1 h =>
          have h1 := noNewLanded_cancelAsk cfg s m e reach got; rw [h] at h1
          intro m' e' x hx hl
          simp only [replace_apply] at hx; split at hx
          · cases hx; simp at hl
          · exact h1 m' e' x hx hl
        · next s1 h => have := noNewLanded_cancelAsk cfg s m e reach got; rw [h] at this; exact this
      · exact none
    · exact none
  | askRace m e got =>
    obtain ⟨_, _, lq, _, _, _, h, -, hlq, -⟩ := askRace_shape cfg s m e got
    rw [h]; rcases hlq with rfl | rfl
    · exact fun _ _ _ hx _ => hx
    · exact noNewLanded_cancelL s m e
  | phA m e got =>
    simp only [step, endL]
    repeat' split
    all_goals first
      | exact none
      | exact noNewLanded_cancelA cfg s _ _ _ _
      | exact cl _ _ _ rfl
      | exact fun _ _ _ hx _ => hx
  | preLand m e =>
    simp only [step]; split
    · split
      · exact setl _ _ _ (by simp)
      · exact none
    · exact none
  | request m ch v =>
    simp only [step]; split
    · intro m' e' y hy hl
      simp only [setL_apply] at hy; split at hy
      · cases hy; simp at hl
      · exact hy
    · exact none
  | phB m e got =>
    simp only [step, endL]
    repeat' split
    all_goals first
      | exact none
      | exact cl _ _ _ rfl
      | exact fun _ _ _ hx _ => hx
  | phC m e =>
    simp only [step, endL]
    repeat' split
    all_goals first
      | exact none
      | exact cl _ _ _ rfl
      | exact fun _ _ _ hx _ => hx
  | _ =>
    first
      | (simp only [step, commitF]; (repeat' split) <;> exact fun _ _ _ hx _ => hx)
      | simp [Act.req] at ha

theorem mem_lmain_req {cfg : Cfg} {s : St} {a : Act} (ha : a.req = true) {m : Nat} {c : Commit}
    (hc : c ∈ s.lmain m) : c ∈ (step cfg s a).lmain m := by
  rw [(sameMains_step cfg s a ha).2.1]; exact hc

theorem landings_req {cfg : Cfg} {s : St} {a : Act} (ha : a.req = true) :
    (step cfg s a).landings = s.landings := (sameMains_step cfg s a ha).2.2.1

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
  | _ =>
    first
      | exact mem_lmain_req rfl hc
      | (simp only [step]; (repeat' split) <;> exact hc)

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
  | _ =>
    exfalso; apply h
    first
      | exact landings_req rfl
      | (simp only [step] <;> (repeat' split) <;> rfl)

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

theorem InvS.req {cfg : Cfg} {s : St} (hs : InvS s) {a : Act} (ha : a.req = true) :
    InvS (step cfg s a) := by
  have h := sameMains_step cfg s a ha
  exact ⟨fun c hc hl => by rw [h.2.2.1]; exact hs.main c (h.1 ▸ hc) hl,
         fun m c hc hl => by rw [h.2.2.1]; exact hs.smain m c (h.2.2.2.2.1 ▸ hc) hl⟩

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
  | fetchMain m crash =>
    have hm : ∀ t : List Commit → List Commit, ∀ m' c, c ∈ upd s.smain m s.main m' → c.isLand →
        c ∈ s.landings := by
      intro _ m' c hc; simp only [upd_apply] at hc; split at hc
      · exact hs.main c hc
      · exact hs.smain m' c hc
    simp only [step]; (repeat' split) <;> first | exact ⟨hs.main, hm id⟩ | exact ⟨hs.1, hs.2⟩
  | pushMain m got =>
    simp only [step]; split
    · exact ⟨hs.1, hs.2⟩
    · split
      · exact ⟨hs.1, hs.2⟩
      · split
        · exact ⟨hs.1, hs.2⟩
        · next hl =>
          split
          · exact ⟨hs.1, hs.2⟩
          · next hl2 =>
            have hl' : ¬ ((s.lmain m).filter (· ∉ s.main)).any Commit.isLand = true := hl2
            have hm := push_new hs hl'
            split
            · refine ⟨hm, fun m' c hc => ?_⟩
              simp only [upd_apply] at hc; split at hc
              · exact hm c hc
              · exact hs.smain m' c hc
            · exact ⟨hm, hs.smain⟩
  | _ =>
    first
      | exact hs.req rfl
      | (simp only [step]; (repeat' split) <;> exact ⟨hs.1, hs.2⟩)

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

theorem InvL.req {cfg : Cfg} {s : St} (hs : InvL s) {a : Act} (ha : a.req = true) :
    InvL (step cfg s a) := by
  have h := sameMains_step cfg s a ha
  have hn := noNewLanded_step cfg s a ha
  exact ⟨fun m c hc hl => by rw [h.2.2.1]; exact hs.lmain m c (h.2.1 ▸ hc) hl,
         fun m e x hx hst => by rw [h.2.2.1]; exact hs.landed m e x (hn m e x hx hst) hst⟩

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
  | rollback n =>
    simp only [step]; split
    · exact hs
    · constructor
      · intro m c hc hl; simp [hs.lmain m c hc hl]
      · intro m e x hx hst
        obtain ⟨c, hc, hl⟩ := hs.landed m e x hx hst
        exact ⟨c, by simp [hc], hl⟩
  | _ =>
    first
      | exact hs.req rfl
      | (simp only [step]; (repeat' split) <;> exact ⟨hs.1, hs.2⟩)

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
