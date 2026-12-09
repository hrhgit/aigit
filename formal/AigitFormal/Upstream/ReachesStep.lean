import AigitFormal.Upstream.Reaches

/-!
# (d) `InvW` holds in every reachable state; the results

Each action keeps `InvW` (`Reaches.lean`): `rejected_by_server` and `request_reaches` follow.
-/

set_option linter.unusedSimpArgs false

namespace Upstream

theorem InvW.flyAdd {s s' : St} (hs : InvW s) {f : Fly}
    (hf : ∃ l, s.lq f.r.m f.r.e = some l ∧ l.ch = f.ch ∧ l.v = f.v)
    (h1 : s'.tab = s.tab) (h2 : s'.db = s.db) (h3 : s'.lq = s.lq) (h4 : s'.answers = s.answers)
    (h5 : s'.fly = s.fly ++ [f]) : InvW s' := by
  have h0 : InvW { s' with fly := s.fly } := hs.keep h1 h2 h3 (by rw [h4]; exact fun p hp => hp)
    (flyFrom_same rfl)
  refine ⟨h0.own, h0.idx, h0.sent, h0.cp, h0.rej, h0.ans, fun g hg => ?_⟩
  rw [h5] at hg; simp only [List.mem_append, List.mem_singleton] at hg
  rcases hg with hg | rfl
  · rw [h3]; exact hs.fly g hg
  · rw [h3]; exact hf

/-- A row set to a state that is neither `sent` nor turned down as rejected. -/
macro "nosr" : tactic =>
  `(tactic| first
    | (intro y i hy hi; cases hy; (repeat' split at hi) <;> simp at hi)
    | (intro y hy hi; cases hy; (repeat' split at hi) <;> simp at hi))

theorem fly_mem {l : List Fly} {k : Nat} {f : Fly} (h : l[k]? = some f) : f ∈ l :=
  List.mem_of_getElem? h

theorem invW_step {cfg : Cfg} (ho : cfg.oldAsk = false) {s : St} (hb : InvB s) (hs : InvW s)
    (a : Act) : InvW (step cfg s a) := by
  have hq := keepQ_step (cfg := cfg) hb.bound a
  have keepAll : ∀ s' : St, s'.tab = s.tab → s'.db = s.db → s'.lq = s.lq →
      s'.answers = s.answers → s'.fly = s.fly → InvW s' := fun s' h1 h2 h3 h4 h5 =>
    hs.keep h1 h2 h3 (by rw [h4]; exact fun p hp => hp) (flyFrom_same h5)
  cases a with
  | start r =>
    simp only [step]; split
    · split
      · exact hs.mapSt (fun y => y.rid = r ∧ y.st = .queued) .landing
          (fun y h => by rw [h.2]; simp) rfl rfl rfl rfl rfl
      · exact hs
    · exact hs
  | land r =>
    simp only [step]; split
    · split
      · exact hs.mapSt (fun y => y.rid = r ∧ y.st.inLine) .landed
          (fun y h => by intro h'; rw [h'] at h; simp [SSt.inLine] at h) rfl rfl rfl rfl rfl
      · exact hs
    · exact hs
  | reject r =>
    exact hs.mapSt (fun y => y.rid = r ∧ y.st.inLine) .rejected
      (fun y h => by intro h'; rw [h'] at h; simp [SSt.inLine] at h) rfl rfl rfl rfl rfl
  | noop r =>
    exact hs.mapSt (fun y => y.rid = r ∧ y.st.inLine) .noop
      (fun y h => by intro h'; rw [h'] at h; simp [SSt.inLine] at h) rfl rfl rfl rfl rfl
  | expire r =>
    simp only [step]; split
    · exact hs
    · exact hs.keep rfl rfl rfl (fun p hp => (List.mem_filter.1 hp).1) (flyFrom_same rfl)
  | checkFly k =>
    simp only [step]; split
    · split
      · exact hs
      · split
        · exact hs.keep rfl rfl rfl (fun p hp => hp) (flyFrom_erase k rfl)
        · next f hf _ _ =>
          refine hs.keep rfl rfl rfl (fun p hp => hp) (fun g hg => ?_)
          rcases List.mem_or_eq_of_mem_set hg with hg | rfl
          · exact ⟨g, hg, rfl, rfl, rfl⟩
          · exact ⟨f, fly_mem hf, rfl, rfl, rfl⟩
    · exact hs
  | commitFly k =>
    simp only [step]; split
    · next f hf =>
      split
      · obtain ⟨l, hl, h1, h2⟩ := hs.fly f (fly_mem hf)
        have := (enqR_result hs hl).1
        rw [h1, h2] at this
        exact this _ rfl rfl rfl rfl (flyFrom_erase k rfl)
      · exact hs
    · exact hs
  | sendEnq m e got =>
    simp only [step]; split
    · next x l hx hl =>
      split
      · split
        · next st hst =>
          refine hs.setD (keepQ_same rfl rfl) rfl rfl (fun y i hy hi => ?_) (fun y hy hi => ?_) rfl rfl
          · cases hy
            rcases asked_some ho hst with ⟨rfl, _⟩ | ⟨rfl, z, hz, hzr⟩
            · simp at hi
            · rcases hi with hi | hi
              · cases hi
                obtain ⟨l', hl', h1, h2⟩ := hb.row m e x hx
                obtain ⟨y, hy, h3, h4, h5⟩ := own_entry hs hl' hz hzr
                exact ⟨y, hy, h3, h4.trans h1, h5.trans h2⟩
              · cases hi
          · cases hy
            rcases asked_some ho hst with ⟨rfl, _⟩ | ⟨rfl, _⟩ <;> simp at hi
        · obtain ⟨l', hl', h1, h2⟩ := hb.row m e x hx
          have hl'' : s.lq (⟨m, e⟩ : Rid).m (⟨m, e⟩ : Rid).e = some l' := hl'
          obtain ⟨hmk, hent, -⟩ := enqR_result hs hl''
          rw [h1, h2] at hmk hent
          have h0 : InvW
              { s with answers := (enqR s.answers s.tab ⟨m, e⟩ x.ch x.v).2.2,
                       tab := (enqR s.answers s.tab ⟨m, e⟩ x.ch x.v).1 } :=
            hmk _ rfl rfl rfl rfl (flyFrom_same rfl)
          refine h0.setD (keepQ_same rfl rfl) rfl (m := m) (e := e) rfl
            (fun y i hy hi => ?_) (fun y hy hi => ?_) rfl rfl
          · cases hy
            simp only [ansSt] at hi
            split at hi
            · next j hj =>
              split at hi
              · rcases hi with hi | hi
                · cases hi; exact hent i hj
                · cases hi
              · simp at hi
            · split at hi <;> simp at hi
          · cases hy
            simp only [ansSt] at hi
            split at hi <;> (split at hi <;> simp at hi)
      · exact hs
    all_goals exact hs
  | sendLate m e =>
    simp only [step]; split
    · next x l hx hl =>
      split
      · obtain ⟨l', hl', h1, h2⟩ := hb.row m e x hx
        have h0 : InvW { s with fly := s.fly ++ [⟨⟨m, e⟩, x.ch, x.v, s.ep m, false⟩] } :=
          hs.flyAdd ⟨l', hl', h1, h2⟩ rfl rfl rfl rfl rfl
        exact h0.setD (keepQ_same rfl rfl) rfl (m := m) (e := e) rfl (by nosr) (by nosr) rfl rfl
      · exact hs
    all_goals exact hs
  | preLand m e =>
    simp only [step]; split
    · next l hl =>
      split
      · split
        · exact hs.setD (keepQ_same rfl rfl) rfl rfl (by nosr) (by nosr) rfl rfl
        · next x hx =>
          split
          · next w hw =>
            refine hs.setD (keepQ_setL hl _ rfl rfl) rfl rfl
              (fun y i hy hi => by cases hy; simp at hi) (fun y hy hi => ?_) rfl rfl
            cases hy; simp at hi; subst hi
            exact hs.rej _ _ x hx (Or.inl hw)
          · exact hs.lq (keepQ_setL hl _ rfl rfl) rfl rfl rfl rfl
          · exact hs.setD (keepQ_setL hl _ rfl rfl) rfl rfl (by nosr) (by nosr) rfl rfl
          · split
            · exact hs
            · exact hs.setD (keepQ_setL hl _ rfl rfl) rfl rfl (by nosr) (by nosr) rfl rfl
          · exact hs
      · exact hs
    · exact hs
  | askCancel m e =>
    simp only [step]; split
    · next l hl =>
      split
      · split
        · exact hs.setD (keepQ_same rfl rfl) rfl rfl (by nosr) (by nosr) rfl rfl
        · next x hx =>
          split
          case h_3 j hj =>
            refine hs.setD (keepQ_same rfl rfl) rfl rfl (fun y i hy hi => ?_) (by nosr) rfl rfl
            cases hy; rcases hi with hi | hi
            · cases hi
            · cases hi; exact hs.sent m e x j hx hj
          all_goals first
            | exact hs.setD (keepQ_setL hl _ rfl rfl) rfl rfl (by nosr) (by nosr) rfl rfl
            | exact hs.setD (keepQ_same rfl rfl) rfl rfl (by nosr) (by nosr) rfl rfl
            | exact hs
            | exact keepAll _ rfl rfl rfl rfl rfl
            | exact hs.lq (keepQ_setL hl _ rfl rfl) rfl rfl rfl rfl
      · exact hs
    · exact hs
  | markSending m e =>
    simp only [step]; split
    · split
      · exact hs.setD (keepQ_same rfl rfl) rfl rfl (by nosr) (by nosr) rfl rfl
      · exact hs
    · exact hs
  | query m e =>
    simp only [step]; split
    · next x hx =>
      split
      · next i hi =>
        split
        · next y hy =>
          split
          · exact hs.setD (keepQ_same rfl rfl) rfl rfl (by nosr) (by nosr) rfl rfl
          · split
            · exact hs.setD (keepQ_same rfl rfl) rfl rfl (by nosr) (by nosr) rfl rfl
            · split
              · next hn hl hrej =>
                refine hs.setD (keepQ_same rfl rfl) rfl rfl (fun z j hz hj => by cases hz; simp at hj)
                  (fun z hz _ => ?_) rfl rfl
                cases hz
                obtain ⟨y', hy', h1, h2, h3⟩ := hs.sent _ _ _ i hx hi
                rw [hy] at hy'; cases hy'
                exact ⟨y, (findR_mem hy).1, h1, h2, h3, hrej⟩
              · split
                · exact hs.setD (keepQ_same rfl rfl) rfl rfl (by nosr) (by nosr) rfl rfl
                · exact hs
        · exact hs
      all_goals exact hs
    · exact hs
  | settle m e =>
    simp only [step]; split
    · next x l hx hl =>
      split
      · split
        · exact hs.setD (keepQ_same rfl rfl) rfl rfl (by nosr) (by nosr) rfl rfl
        · split
          · exact hs.setD (keepQ_same rfl rfl) rfl rfl (by nosr) (by nosr) rfl rfl
          · exact hs
      · split
        · exact hs.setD (keepQ_setL hl _ rfl rfl) rfl rfl (by nosr) (by nosr) rfl rfl
        · exact hs.setD (keepQ_same rfl rfl) rfl rfl (by nosr) (by nosr) rfl rfl
      · exact hs
    all_goals exact hs
  | cancelSrv m e got =>
    simp only [step]; split
    · next x l hx hl =>
      split
      · next io hio =>
        split
        · next t sp hc =>
          have h0 : InvW { s with tab := t } := by
            rcases cancelOn_tab _ _ _ _ _ _ hc with rfl | rfl
            · exact hs
            · exact hs.mapSt (fun y => y.rid = ⟨m, e⟩ ∧ y.st = .queued) .canceled
                (fun y h => by rw [h.2]; simp) rfl rfl rfl rfl rfl
          split
          · exact h0.setD (keepQ_same rfl rfl) rfl (m := m) (e := e) rfl (by nosr) (by nosr) rfl rfl
          · exact h0.keep rfl rfl rfl (fun p hp => hp) (flyFrom_same rfl)
        · split
          · refine hs.setD (keepQ_same rfl rfl) rfl rfl (fun y i hy hi => ?_)
              (fun y hy hi => by cases hy; simp only [lateSt] at hi; (repeat' split at hi) <;> simp at hi)
              rfl rfl
            cases hy
            simp only [lateSt] at hi
            split at hi
            · simp at hi
            · split at hi
              · next z hz =>
                split at hi
                · simp at hi
                · rcases hi with hi | hi
                  · cases hi
                    cases io with
                    | none =>
                      obtain ⟨l', hl', h1, h2⟩ := hb.row m e x hx
                      obtain ⟨y, hy, h3, h4, h5⟩ := own_entry hs hl' (findR_mem hz).1 (findR_mem hz).2
                      exact ⟨y, hy, h3, h4.trans h1, h5.trans h2⟩
                    | some j =>
                      exact hs.cp m e x j hx hio
                  · cases hi
              · simp at hi
          · exact keepAll _ rfl rfl rfl rfl rfl
      · exact hs
    all_goals exact hs
  | fwdCancel m e =>
    simp only [step]; split
    · next x l hx hl =>
      split
      · have hc : InvW { s with tab := cancelE s.tab ⟨m, e⟩ } :=
          hs.mapSt (fun y => y.rid = ⟨m, e⟩ ∧ y.st = .queued) .canceled
            (fun y h => by rw [h.2]; simp) rfl rfl rfl rfl rfl
        split
        all_goals first
          | exact hs.setD (keepQ_same rfl rfl) rfl rfl (by nosr) (by nosr) rfl rfl
          | exact hs
          | (split
             · split
               · exact hc.setD (keepQ_same rfl rfl) rfl (m := m) (e := e) rfl (by nosr) (by nosr) rfl rfl
               · split
                 · exact hs.setD (keepQ_same rfl rfl) rfl rfl (by nosr) (by nosr) rfl rfl
                 · exact hs.setD (keepQ_same rfl rfl) rfl rfl (by nosr) (by nosr) rfl rfl
             · exact hs.setD (keepQ_same rfl rfl) rfl rfl (by nosr) (by nosr) rfl rfl)
      · exact hs
    all_goals exact hs
  | cancelSup m e =>
    simp only [step]; split
    · split
      · split
        · exact hs.mapSt (fun y => y.rid = ⟨m, e⟩ ∧ y.st = .queued) .canceled
            (fun y h => by rw [h.2]; simp) rfl rfl rfl rfl rfl
        · split <;> exact keepAll _ rfl rfl rfl rfl rfl
      · split <;> exact keepAll _ rfl rfl rfl rfl rfl
    · exact hs
  | lose m e all =>
    simp only [step]; split
    · split
      · split
        · exact hs.setD (keepQ_same rfl rfl) rfl rfl (fun y i hy _ => by cases hy)
            (fun y hy _ => by cases hy) rfl rfl
        · split
          · exact hs.setD (keepQ_same rfl rfl) rfl rfl (by nosr) (by nosr) rfl rfl
          · exact hs.setD (keepQ_same rfl rfl) rfl rfl (by nosr) (by nosr) rfl rfl
          · exact hs
      · exact hs
    · exact hs
  | recover m e =>
    simp only [step]; split
    · split
      · exact hs.setD (keepQ_same rfl rfl) rfl rfl (by nosr) (by nosr) rfl rfl
      · exact hs
    all_goals exact hs
  | _ =>
    exact hs.lq hq (by simp only [step]; try ((repeat' split) <;> rfl))
      (by simp only [step]; try ((repeat' split) <;> rfl))
      (by simp only [step]; try ((repeat' split) <;> rfl))
      (by simp only [step]; try ((repeat' split) <;> rfl))

theorem invW_reach {cfg : Cfg} (ho : cfg.oldAsk = false) {s : St} (h : Reach cfg s) : InvW s := by
  induction h with
  | init => constructor <;> simp [St.init]
  | step a hr ih => exact invW_step ho (invB_reach hr) ih a

theorem rejected_by_server {cfg : Cfg} (ho : cfg.oldAsk = false) {s : St} (hr : Reach cfg s)
    {m e : Nat} {x : Row} (h : s.db m e = some x)
    (hx : x.st = .denied .rejected ∨ x.st = .told .rejected) :
    ∃ y ∈ s.tab, (⟨m, e⟩ : Rid) ∈ y.who ∧ y.ch = x.ch ∧ y.v = x.v ∧ y.st = .rejected :=
  (invW_reach ho hr).rej m e x h hx

theorem request_reaches {cfg : Cfg} (ho : cfg.oldAsk = false) {s : St} (hr : Reach cfg s)
    {m e : Nat} {x : Row} {l : LEnt} (hx : s.db m e = some x)
    (hst : x.st = .new ∨ x.st = .sending) (hl : s.lq m e = some l) (hw : l.st = .waiting) :
    let s' := step cfg s (.sendEnq m e true)
    ∃ y, s'.db m e = some y ∧ y.ch = x.ch ∧ y.v = x.v ∧
      ((∃ i z, y.st = .sent i ∧ findR s'.tab i = some z ∧ (⟨m, e⟩ : Rid) ∈ z.who ∧
          z.ch = x.ch ∧ z.v = x.v) ∨
       (y.st = .settling ∧ landedIn s.main x.v) ∨
       (y.st = .denied .older ∧ ∃ z ∈ s.tab, z.ch = x.ch ∧ z.st.inLine ∧ x.v < z.v)) := by
  intro s'
  have hw' := invW_reach ho (hr.step (.sendEnq m e true))
  have sent : ∀ y i, s'.db m e = some y → y.st = .sent i → y.ch = x.ch → y.v = x.v →
      ∃ z, findR s'.tab i = some z ∧ (⟨m, e⟩ : Rid) ∈ z.who ∧ z.ch = x.ch ∧ z.v = x.v := by
    intro y i hy hi h1 h2
    obtain ⟨z, hz, h3, h4, h5⟩ := hw'.sent m e y i hy hi
    exact ⟨z, hz, h3, h4.trans h1, h5.trans h2⟩
  have hc : (x.st = .new ∨ x.st = .sending) ∧ l.st = .waiting := ⟨hst, hw⟩
  have he : s' = match asked cfg s m e x with
      | some st => { s with db := setD s m e (some { x with st := st }) }
      | none => { s with tab := (enqR s.answers s.tab ⟨m, e⟩ x.ch x.v).1,
                         answers := (enqR s.answers s.tab ⟨m, e⟩ x.ch x.v).2.2,
                         db := setD s m e (some { x with st := ansSt true (enqR s.answers s.tab ⟨m, e⟩ x.ch x.v).2.1 }) } := by
    simp only [s', step, hx, hl]; rw [ite_eq_left_of_eq_true _ _ (eq_true hc)]; rfl
  split at he
  · next st hst' =>
    have hy : s'.db m e = some { x with st := st } := by rw [he]; simp [setD_apply]
    refine ⟨_, hy, rfl, rfl, ?_⟩
    rcases asked_some ho hst' with ⟨rfl, hl'⟩ | ⟨rfl, _⟩
    · exact Or.inr (Or.inl ⟨rfl, hl'⟩)
    · exact Or.inl ⟨_, (sent _ _ hy rfl rfl rfl).choose, rfl, (sent _ _ hy rfl rfl rfl).choose_spec⟩
  · have hy : s'.db m e = some { x with st := ansSt true (enqR s.answers s.tab ⟨m, e⟩ x.ch x.v).2.1 } := by
      rw [he]; simp [setD_apply]
    refine ⟨_, hy, rfl, rfl, ?_⟩
    cases ha : (enqR s.answers s.tab ⟨m, e⟩ x.ch x.v).2.1 with
    | entry i =>
      have hy' : s'.db m e = some { x with st := .sent i } := by rw [hy, ha]; rfl
      obtain ⟨z, hz⟩ := sent _ i hy' rfl rfl rfl
      exact Or.inl ⟨i, z, by simp [ansSt], hz⟩
    | older =>
      obtain ⟨l', hl', h1, h2⟩ := (invB_reach hr).row m e x hx
      have hl'' : s.lq (⟨m, e⟩ : Rid).m (⟨m, e⟩ : Rid).e = some l' := hl'
      have := (enqR_result (invW_reach ho hr) hl'').2.2
      rw [h1, h2] at this
      exact Or.inr (Or.inr ⟨by simp [ansSt], this ha⟩)

end Upstream
