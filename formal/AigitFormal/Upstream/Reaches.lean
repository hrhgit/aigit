import AigitFormal.Upstream.Request

/-!
# (d) A request reaches the server entry it was put into; a rejection is the server's

`request_reaches` and `rejected_by_server` (see `Request.lean`), from one invariant `InvW`:
every server entry lists its own request id among the requests put into it, is for the change
and version of the local entry its id names, and a row that is `sent` (or turned down as
rejected) names an entry, of its change and version, that its request was put into.
-/

set_option linter.unusedSimpArgs false

namespace Upstream

structure InvW (s : St) : Prop where
  own  : ∀ y ∈ s.tab, y.rid ∈ y.who
  idx  : ∀ y ∈ s.tab, ∃ l, s.lq y.rid.m y.rid.e = some l ∧ l.ch = y.ch ∧ l.v = y.v
  sent : ∀ m e x i, s.db m e = some x → x.st = .sent i →
           ∃ y, findR s.tab i = some y ∧ (⟨m, e⟩ : Rid) ∈ y.who ∧ y.ch = x.ch ∧ y.v = x.v
  rej  : ∀ m e x, s.db m e = some x → (x.st = .denied .rejected ∨ x.st = .told .rejected) →
           ∃ y ∈ s.tab, (⟨m, e⟩ : Rid) ∈ y.who ∧ y.ch = x.ch ∧ y.v = x.v ∧ y.st = .rejected

/-- The server's table changes entry by entry (`mark`, the `who` of `enqueue`, `gone`), keeping
ids, changes, versions, `who` and rejections, and may get new entries at the end. -/
theorem InvW.tab {s s' : St} (hs : InvW s) (f : SEnt → SEnt) (hk : Keeps f)
    (hw : ∀ y, ∀ r ∈ y.who, r ∈ (f y).who) (hr : ∀ y, y.st = .rejected → (f y).st = .rejected)
    (t : List SEnt) (ht1 : ∀ y ∈ t, y.rid ∈ y.who)
    (ht2 : ∀ y ∈ t, ∃ l, s.lq y.rid.m y.rid.e = some l ∧ l.ch = y.ch ∧ l.v = y.v)
    (htab : s'.tab = s.tab.map f ++ t) (hdb : s'.db = s.db) (hlq : s'.lq = s.lq) : InvW s' := by
  have mem : ∀ y ∈ s.tab, f y ∈ s'.tab := fun y hy => by rw [htab]; simp; exact Or.inl ⟨y, hy, rfl⟩
  refine ⟨fun y hy => ?_, fun y hy => ?_, fun m e x i hx hi => ?_, fun m e x hx hi => ?_⟩
  · rw [htab] at hy; simp only [List.mem_append] at hy
    rcases hy with hy | hy
    · obtain ⟨z, hz, rfl, h1, -⟩ := mem_map_keeps hk hy
      exact h1 ▸ hw z _ (hs.own z hz)
    · exact ht1 y hy
  · rw [htab] at hy; simp only [List.mem_append] at hy; rw [hlq]
    rcases hy with hy | hy
    · obtain ⟨z, hz, rfl, h1, h2, h3⟩ := mem_map_keeps hk hy
      rw [h1, h2, h3]; exact hs.idx z hz
    · exact ht2 y hy
  · rw [hdb] at hx
    obtain ⟨y, hy, h1, h2, h3⟩ := hs.sent m e x i hx hi
    refine ⟨f y, ?_, hw y _ h1, (hk y).2.1.trans h2, (hk y).2.2.trans h3⟩
    rw [htab]; exact findR_append (by rw [findR_map f (fun y => (hk y).1), hy]; rfl)
  · rw [hdb] at hx
    obtain ⟨y, hy, h1, h2, h3, h4⟩ := hs.rej m e x hx hi
    exact ⟨f y, mem y hy, hw y _ h1, (hk y).2.1.trans h2, (hk y).2.2.trans h3, hr y h4⟩

/-- The local queue changes as `KeepQ` allows; the table and the rows stay. -/
theorem InvW.lq {s s' : St} (hs : InvW s) (hq : KeepQ s s') (htab : s'.tab = s.tab)
    (hdb : s'.db = s.db) : InvW s' := by
  refine ⟨fun y hy => ?_, fun y hy => ?_, fun m e x i hx hi => ?_, fun m e x hx hi => ?_⟩
  · rw [htab] at hy; exact hs.own y hy
  · rw [htab] at hy
    obtain ⟨l, hl, h1, h2⟩ := hs.idx y hy
    obtain ⟨l', hl', h3, h4⟩ := hq.1 _ _ _ hl
    exact ⟨l', hl', h3.trans h1, h4.trans h2⟩
  · rw [hdb] at hx; rw [htab]; exact hs.sent m e x i hx hi
  · rw [hdb] at hx; rw [htab]; exact hs.rej m e x hx hi

/-- One row is set; the local queue changes as `KeepQ` allows; the table stays. -/
theorem InvW.setD {s s' : St} (hs : InvW s) (hq : KeepQ s s') (htab : s'.tab = s.tab)
    {m e : Nat} {o : Option Row} (hdb : s'.db = setD s m e o)
    (hsent : ∀ x i, o = some x → x.st = .sent i →
      ∃ y, findR s.tab i = some y ∧ (⟨m, e⟩ : Rid) ∈ y.who ∧ y.ch = x.ch ∧ y.v = x.v)
    (hrej : ∀ x, o = some x → (x.st = .denied .rejected ∨ x.st = .told .rejected) →
      ∃ y ∈ s.tab, (⟨m, e⟩ : Rid) ∈ y.who ∧ y.ch = x.ch ∧ y.v = x.v ∧ y.st = .rejected) :
    InvW s' := by
  refine ⟨fun y hy => by rw [htab] at hy; exact hs.own y hy, fun y hy => ?_,
    fun m' e' x i hx hi => ?_, fun m' e' x hx hi => ?_⟩
  · rw [htab] at hy
    obtain ⟨l, hl, h1, h2⟩ := hs.idx y hy
    obtain ⟨l', hl', h3, h4⟩ := hq.1 _ _ _ hl
    exact ⟨l', hl', h3.trans h1, h4.trans h2⟩
  · rw [hdb, setD_apply] at hx; rw [htab]; split at hx
    · next he => obtain ⟨rfl, rfl⟩ := he; exact hsent x i hx hi
    · exact hs.sent m' e' x i hx hi
  · rw [hdb, setD_apply] at hx; rw [htab]; split at hx
    · next he => obtain ⟨rfl, rfl⟩ := he; exact hrej x hx hi
    · exact hs.rej m' e' x hx hi

/-- What `asked` finds, when it finds something. -/
theorem asked_some {cfg : Cfg} (ho : cfg.oldAsk = false) {s : St} {m e : Nat} {x : Row}
    {st : DSt} (h : asked cfg s m e x = some st) :
    (st = .settling ∧ landedIn s.main x.v) ∨ (st = .sent ⟨m, e⟩ ∧ ∃ z ∈ s.tab, z.rid = ⟨m, e⟩) := by
  unfold asked at h; simp only [ho] at h
  split at h
  · next hl => cases h; exact Or.inl ⟨rfl, hl⟩
  · split at h
    · cases h
    · next y hy =>
      simp only [Bool.false_eq_true, ite_false] at h
      split at h
      · next hr => cases h; exact Or.inr ⟨by rw [hr], y, lastOf_mem hy, hr⟩
      · split at h
        · next hc =>
          cases h
          simp only [List.any_eq_true, beq_iff_eq] at hc
          exact Or.inr ⟨rfl, hc.2⟩
        · cases h

/-- The entry a request is found under by its own id lists it, for its change and version. -/
theorem own_entry {s : St} (hw : InvW s) (hb : InvB s) {m e : Nat} {x : Row}
    (hx : s.db m e = some x) {z : SEnt} (hz : z ∈ s.tab) (hr : z.rid = ⟨m, e⟩) :
    ∃ y, findR s.tab ⟨m, e⟩ = some y ∧ (⟨m, e⟩ : Rid) ∈ y.who ∧ y.ch = x.ch ∧ y.v = x.v := by
  obtain ⟨y, hy⟩ := findR_of_mem hz hr
  obtain ⟨hym, hyr⟩ := findR_mem hy
  obtain ⟨l, hl, h1, h2⟩ := hw.idx y hym
  obtain ⟨l', hl', h3, h4⟩ := hb.row m e x hx
  rw [hyr] at hl; rw [hl] at hl'; cases hl'
  exact ⟨y, hy, hyr ▸ hw.own y hym, h1.symm.trans h3, h2.symm.trans h4⟩

/-- `sendEnq` without an `asked` answer: the server's table after `enqueue`, and where the row
points. -/
theorem enq_result {s : St} (hw : InvW s) (hb : InvB s) {m e : Nat} {x : Row}
    (hx : s.db m e = some x) :
    let p := enq s.tab ⟨m, e⟩ x.ch x.v
    InvW { s with tab := p.1 } ∧
    (∀ i, p.2 = .entry i →
      ∃ y, findR p.1 i = some y ∧ (⟨m, e⟩ : Rid) ∈ y.who ∧ y.ch = x.ch ∧ y.v = x.v) ∧
    (p.2 = .older → ∃ z ∈ s.tab, z.ch = x.ch ∧ z.st = .queued ∧ x.v < z.v) := by
  obtain ⟨l, hl, hlc, hlv⟩ := hb.row m e x hx
  rcases enq_spec s.tab ⟨m, e⟩ x.ch x.v with ⟨y, hy, h1, h2, h3, he⟩ | ⟨y, hy, h1, h2, h3, he⟩ | he
  · simp only [he]
    have hk := who_keeps y.rid ⟨m, e⟩
    have htab : InvW { s with tab := s.tab.map fun z => if z.rid = y.rid then
        { z with who := z.who ++ [⟨m, e⟩] } else z } :=
      hw.tab _ hk (fun z r h => by split <;> simp [h]) (fun z h => by split <;> simp [h])
        [] (by simp) (by simp) (by simp) rfl rfl
    refine ⟨htab, fun i hi => ?_, fun h => by cases h⟩
    cases hi
    obtain ⟨z, hz⟩ := findR_of_mem hy rfl
    obtain ⟨hzm, hzr⟩ := findR_mem hz
    obtain ⟨ly, hly, hy1, hy2⟩ := hw.idx y hy
    obtain ⟨lz, hlz, hz1, hz2⟩ := hw.idx z hzm
    rw [hzr] at hlz; rw [hly] at hlz; cases hlz
    refine ⟨_, by rw [findR_map _ (fun y => (hk y).1), hz]; rfl, ?_, ?_, ?_⟩
    · simp [hzr]
    · exact (hk z).2.1.trans (hz1.symm.trans (hy1.trans h1))
    · exact (hk z).2.2.trans (hz2.symm.trans (hy2.trans h3))
  · simp only [he]
    refine ⟨?_, ?_, ?_⟩
    · exact ⟨hw.own, hw.idx, hw.sent, hw.rej⟩
    · intro i hi; cases hi
    · intro _; exact ⟨y, hy, h1, h2, h3⟩
  · simp only [he]
    have hk := gone_keeps x.ch
    refine ⟨?_, fun i hi => ?_, fun h => by cases h⟩
    · exact hw.tab _ hk (fun y r h => by split <;> exact h)
        (fun y h => by split <;> simp_all) _ (by simp)
        (by simp; exact ⟨l, hl, hlc, hlv⟩) rfl rfl rfl
    · cases hi
      by_cases hin : ∃ z ∈ s.tab, z.rid = ⟨m, e⟩
      · obtain ⟨z, hz, hzr⟩ := hin
        obtain ⟨y, hy, hy1, hy2, hy3⟩ := own_entry hw hb hx hz hzr
        refine ⟨_, findR_append (by rw [findR_map _ (fun y => (hk y).1), hy]; rfl), ?_, ?_, ?_⟩
        · show _ ∈ (if _ then _ else _ : SEnt).who
          split <;> exact hy1
        · exact (hk y).2.1.trans hy2
        · exact (hk y).2.2.trans hy3
      · have hnone : findR (s.tab.map fun y => if y.ch = x.ch ∧ y.st = .queued then
            { y with st := .gone } else y) ⟨m, e⟩ = none := by
          rw [findR_map _ (fun y => (hk y).1)]
          cases h : findR s.tab ⟨m, e⟩ with
          | none => rfl
          | some z => exact absurd ⟨z, (findR_mem h).1, (findR_mem h).2⟩ hin
        refine ⟨⟨⟨m, e⟩, x.ch, x.v, .queued, [⟨m, e⟩]⟩, ?_, by simp, rfl, rfl⟩
        unfold findR at hnone ⊢; rw [List.find?_append, hnone]; simp

theorem mark_eq (tab : List SEnt) (r : Rid) (st : SSt) :
    mark tab r st = tab.map (fun y => if y.rid = r ∧ y.st = .queued then { y with st := st } else y)
      ++ [] := by
  simp [mark]

theorem invW_step {cfg : Cfg} (ho : cfg.oldAsk = false) {s : St} (hb : InvB s) (hs : InvW s)
    (a : Act) : InvW (step cfg s a) := by
  have rowOf : ∀ {m e : Nat} {x : Row} (st : DSt), s.db m e = some x →
      (∀ i, st ≠ .sent i) → st ≠ .denied .rejected → st ≠ .told .rejected →
      (∀ y i, some ({ x with st := st } : Row) = some y → y.st = .sent i →
        ∃ z, findR s.tab i = some z ∧ (⟨m, e⟩ : Rid) ∈ z.who ∧ z.ch = y.ch ∧ z.v = y.v) ∧
      (∀ y, some ({ x with st := st } : Row) = some y →
        (y.st = .denied .rejected ∨ y.st = .told .rejected) →
        ∃ z ∈ s.tab, (⟨m, e⟩ : Rid) ∈ z.who ∧ z.ch = y.ch ∧ z.v = y.v ∧ z.st = .rejected) := by
    intro m e x st _ h1 h2 h3
    refine ⟨fun y i hy hi => ?_, fun y hy hi => ?_⟩
    · cases hy; exact absurd hi (h1 i)
    · cases hy; rcases hi with hi | hi
      · exact absurd hi h2
      · exact absurd hi h3
  have same := keepQ_same (s := s) (s' := s) rfl rfl
  cases a with
  | land r =>
    simp only [step]; split
    · split
      · exact hs.tab _ (mark_keeps r .landed) (fun y r h => by split <;> exact h)
          (fun y h => by split <;> simp_all) [] (by simp) (by simp) (mark_eq _ _ _) rfl rfl
      · exact hs
    · exact hs
  | reject r =>
    exact hs.tab _ (mark_keeps r .rejected) (fun y r h => by split <;> exact h)
      (fun y h => by split <;> simp_all) [] (by simp) (by simp) (mark_eq _ _ _) rfl rfl
  | sendEnq m e got =>
    simp only [step]; split
    · next x l hx hl =>
      split
      · split
        · next st hst =>
          refine hs.setD (keepQ_same rfl rfl) rfl rfl (fun y i hy hi => ?_) (fun y hy hi => ?_)
          · cases hy
            rcases asked_some ho hst with ⟨rfl, _⟩ | ⟨rfl, z, hz, hzr⟩
            · cases hi
            · cases hi; exact own_entry (x := x) hs hb hx hz hzr
          · cases hy
            rcases asked_some ho hst with ⟨rfl, _⟩ | ⟨rfl, _⟩ <;> simp at hi
        · obtain ⟨h1, h2, _⟩ := enq_result hs hb hx
          refine h1.setD (keepQ_same rfl rfl) rfl rfl (fun y i hy hi => ?_) (fun y hy hi => ?_)
          · cases hy
            simp only [ansSt] at hi
            split at hi
            · next j hj => split at hi
                           · cases hi; exact h2 i hj
                           · cases hi
            · split at hi <;> cases hi
          · cases hy
            simp only [ansSt] at hi
            split at hi <;> (split at hi <;> simp at hi)
      · exact hs
    all_goals exact hs
  | preLand m e =>
    simp only [step]; split
    · next l hl =>
      split
      · split
        · exact hs.setD (keepQ_same rfl rfl) rfl rfl (fun y i hy hi => by cases hy; cases hi)
            (fun y hy hi => by cases hy; simp at hi)
        · next x hx =>
          split
          · next w hw =>
            refine hs.setD (keepQ_setL hl _ rfl rfl) rfl rfl
              (fun y i hy hi => by cases hy; cases hi) (fun y hy hi => ?_)
            cases hy; simp at hi; subst hi
            exact hs.rej _ _ x hx (Or.inl hw)
          · exact hs.lq (keepQ_setL hl _ rfl rfl) rfl rfl
          · split
            · exact hs
            · exact hs.setD (keepQ_setL hl _ rfl rfl) rfl rfl
                (fun y i hy hi => by cases hy; cases hi) (fun y hy hi => by cases hy; simp at hi)
          · exact hs
      · exact hs
    · exact hs
  | markSending m e =>
    simp only [step]; split
    · next x hx => split
                   · exact hs.setD (keepQ_same rfl rfl) rfl rfl
                       (rowOf _ hx (by simp) (by simp) (by simp)).1
                       (rowOf _ hx (by simp) (by simp) (by simp)).2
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
          · exact hs.setD (keepQ_same rfl rfl) rfl rfl
              (rowOf _ hx (by simp) (by simp) (by simp)).1
              (rowOf _ hx (by simp) (by simp) (by simp)).2
          · split
            · exact hs.setD (keepQ_same rfl rfl) rfl rfl
                (fun z j hz hj => by cases hz; split at hj <;> cases hj)
                (fun z hz hj => by cases hz; split at hj <;> simp at hj)
            · split
              · next hn hl hrej =>
                refine hs.setD (keepQ_same rfl rfl) rfl rfl (fun z j hz hj => by cases hz; cases hj)
                  (fun z hz _ => ?_)
                cases hz
                obtain ⟨y', hy', h1, h2, h3⟩ := hs.sent _ _ _ i hx hi
                rw [hy] at hy'; cases hy'
                exact ⟨y, (findR_mem hy).1, h1, h2, h3, hrej⟩
              · exact hs
        · exact hs
      all_goals exact hs
    · exact hs
  | settle m e =>
    simp only [step]; split
    · next x l hx hl =>
      split
      · split
        · exact hs.setD (keepQ_same rfl rfl) rfl rfl
            (rowOf _ hx (by simp) (by simp) (by simp)).1
            (rowOf _ hx (by simp) (by simp) (by simp)).2
        · split
          · exact hs.setD (keepQ_same rfl rfl) rfl rfl
              (rowOf _ hx (by simp) (by simp) (by simp)).1
              (rowOf _ hx (by simp) (by simp) (by simp)).2
          · exact hs
      · split
        · exact hs.setD (keepQ_setL hl _ rfl rfl) rfl rfl
            (rowOf _ hx (by simp) (by simp) (by simp)).1
            (rowOf _ hx (by simp) (by simp) (by simp)).2
        · exact hs.setD (keepQ_same rfl rfl) rfl rfl
            (rowOf _ hx (by simp) (by simp) (by simp)).1
            (rowOf _ hx (by simp) (by simp) (by simp)).2
      · exact hs
    all_goals exact hs
  | lose m e all =>
    simp only [step]; split
    · split
      · next x hx =>
        split
        · exact hs.setD (keepQ_same rfl rfl) rfl rfl (fun y i hy _ => by cases hy)
            (fun y hy _ => by cases hy)
        · split
          · exact hs.setD (keepQ_same rfl rfl) rfl rfl
              (rowOf _ hx (by simp) (by simp) (by simp)).1
              (rowOf _ hx (by simp) (by simp) (by simp)).2
          · exact hs.setD (keepQ_same rfl rfl) rfl rfl
              (rowOf _ hx (by simp) (by simp) (by simp)).1
              (rowOf _ hx (by simp) (by simp) (by simp)).2
          · exact hs
      · exact hs
    · exact hs
  | recover m e =>
    simp only [step]; split
    · split
      · exact hs.setD (keepQ_same rfl rfl) rfl rfl (fun y i hy hi => by cases hy; cases hi)
          (fun y hy hi => by cases hy; simp at hi)
      · exact hs
    all_goals exact hs
  | _ =>
    exact hs.lq (keepQ_step hb.bound _) (by simp only [step]; try ((repeat' split) <;> rfl))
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
       (y.st = .denied .older ∧ ∃ z ∈ s.tab, z.ch = x.ch ∧ z.st = .queued ∧ x.v < z.v)) := by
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
      | none => { s with tab := (enq s.tab ⟨m, e⟩ x.ch x.v).1,
                         db := setD s m e (some { x with st := ansSt true (enq s.tab ⟨m, e⟩ x.ch x.v).2 }) } := by
    simp only [s', step, hx, hl]; rw [ite_eq_left_of_eq_true _ _ (eq_true hc)]; rfl
  split at he
  · next st hst' =>
    have hy : s'.db m e = some { x with st := st } := by rw [he]; simp [setD_apply]
    refine ⟨_, hy, rfl, rfl, ?_⟩
    rcases asked_some ho hst' with ⟨rfl, hl'⟩ | ⟨rfl, _⟩
    · exact Or.inr (Or.inl ⟨rfl, hl'⟩)
    · exact Or.inl ⟨_, (sent _ _ hy rfl rfl rfl).choose, rfl, (sent _ _ hy rfl rfl rfl).choose_spec⟩
  · have hy : s'.db m e = some { x with st := ansSt true (enq s.tab ⟨m, e⟩ x.ch x.v).2 } := by
      rw [he]; simp [setD_apply]
    refine ⟨_, hy, rfl, rfl, ?_⟩
    cases ha : (enq s.tab ⟨m, e⟩ x.ch x.v).2 with
    | entry i =>
      have hy' : s'.db m e = some { x with st := .sent i } := by rw [hy, ha]; rfl
      obtain ⟨z, hz⟩ := sent _ i hy' rfl rfl rfl
      exact Or.inl ⟨i, z, by simp [ansSt], hz⟩
    | older =>
      have := (enq_result (invW_reach ho hr) (invB_reach hr) hx).2.2 ha
      exact Or.inr (Or.inr ⟨by simp [ansSt], this⟩)

end Upstream
