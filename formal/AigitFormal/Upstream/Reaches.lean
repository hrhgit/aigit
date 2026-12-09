import AigitFormal.Upstream.Request

/-!
# (d) A request reaches the server entry it was put into; a rejection is the server's

`request_reaches` and `rejected_by_server` (see `Request.lean`), from one invariant `InvW`:
every server entry lists its own request id among the requests put into it, is for the change
and version of the local entry its id names; a row that is `sent` (or turned down as
rejected) names an entry, of its change and version, that its request was put into; the core's
answer record gives a request an entry it was put into; a write on its way is for the change
and version of its local entry.
-/

set_option linter.unusedSimpArgs false

namespace Upstream

structure InvW (s : St) : Prop where
  own  : ∀ y ∈ s.tab, y.rid ∈ y.who
  idx  : ∀ y ∈ s.tab, ∃ l, s.lq y.rid.m y.rid.e = some l ∧ l.ch = y.ch ∧ l.v = y.v
  sent : ∀ m e x i, s.db m e = some x → x.st = .sent i →
           ∃ y, findR s.tab i = some y ∧ (⟨m, e⟩ : Rid) ∈ y.who ∧ y.ch = x.ch ∧ y.v = x.v
  cp   : ∀ m e x i, s.db m e = some x → x.st = .cancelPending (some i) →
           ∃ y, findR s.tab i = some y ∧ (⟨m, e⟩ : Rid) ∈ y.who ∧ y.ch = x.ch ∧ y.v = x.v
  rej  : ∀ m e x, s.db m e = some x → (x.st = .denied .rejected ∨ x.st = .told .rejected) →
           ∃ y ∈ s.tab, (⟨m, e⟩ : Rid) ∈ y.who ∧ y.ch = x.ch ∧ y.v = x.v ∧ y.st = .rejected
  ans  : ∀ r i, (r, i) ∈ s.answers → ∃ y, findR s.tab i = some y ∧ r ∈ y.who ∧
           ∃ l, s.lq r.m r.e = some l ∧ l.ch = y.ch ∧ l.v = y.v
  fly  : ∀ f ∈ s.fly, ∃ l, s.lq f.r.m f.r.e = some l ∧ l.ch = f.ch ∧ l.v = f.v

/-- The writes on their way after a step are ones that were (`checkFly` only marks them). -/
def FlyFrom (s s' : St) : Prop := ∀ f ∈ s'.fly, ∃ g ∈ s.fly, f.r = g.r ∧ f.ch = g.ch ∧ f.v = g.v

theorem flyFrom_same {s s' : St} (h : s'.fly = s.fly) : FlyFrom s s' :=
  fun f hf => ⟨f, h ▸ hf, rfl, rfl, rfl⟩

theorem flyFrom_erase {s s' : St} (k : Nat) (h : s'.fly = s.fly.eraseIdx k) : FlyFrom s s' :=
  fun f hf => ⟨f, by rw [h] at hf; exact List.mem_of_mem_eraseIdx hf, rfl, rfl, rfl⟩

/-- The server's table changes entry by entry (`mark`, `cancelE`, the `who` of `enqueue`,
`gone`), keeping ids, changes, versions, `who` and rejections, and may get new entries at the
end; the answer record and the writes on their way only lose items. -/
theorem InvW.tab {s s' : St} (hs : InvW s) (f : SEnt → SEnt) (hk : Keeps f)
    (hw : ∀ y, ∀ r ∈ y.who, r ∈ (f y).who) (hr : ∀ y, y.st = .rejected → (f y).st = .rejected)
    (t : List SEnt) (ht1 : ∀ y ∈ t, y.rid ∈ y.who)
    (ht2 : ∀ y ∈ t, ∃ l, s.lq y.rid.m y.rid.e = some l ∧ l.ch = y.ch ∧ l.v = y.v)
    (htab : s'.tab = s.tab.map f ++ t) (hdb : s'.db = s.db) (hlq : s'.lq = s.lq)
    (hans : ∀ p ∈ s'.answers, p ∈ s.answers) (hfly : FlyFrom s s') : InvW s' := by
  have mem : ∀ y ∈ s.tab, f y ∈ s'.tab := fun y hy => by rw [htab]; simp; exact Or.inl ⟨y, hy, rfl⟩
  have find : ∀ {i y}, findR s.tab i = some y → findR s'.tab i = some (f y) := fun hy => by
    rw [htab]; exact findR_append (by rw [findR_map f (fun y => (hk y).1), hy]; rfl)
  refine ⟨fun y hy => ?_, fun y hy => ?_, fun m e x i hx hi => ?_, fun m e x i hx hi => ?_,
    fun m e x hx hi => ?_, fun r i hp => ?_, fun g hg => ?_⟩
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
    exact ⟨f y, find hy, hw y _ h1, (hk y).2.1.trans h2, (hk y).2.2.trans h3⟩
  · rw [hdb] at hx
    obtain ⟨y, hy, h1, h2, h3⟩ := hs.cp m e x i hx hi
    exact ⟨f y, find hy, hw y _ h1, (hk y).2.1.trans h2, (hk y).2.2.trans h3⟩
  · rw [hdb] at hx
    obtain ⟨y, hy, h1, h2, h3, h4⟩ := hs.rej m e x hx hi
    exact ⟨f y, mem y hy, hw y _ h1, (hk y).2.1.trans h2, (hk y).2.2.trans h3, hr y h4⟩
  · obtain ⟨y, hy, h1, l, hl, h2, h3⟩ := hs.ans r i (hans _ hp)
    exact ⟨f y, find hy, hw y _ h1, l, hlq ▸ hl, h2.trans (hk y).2.1.symm, h3.trans (hk y).2.2.symm⟩
  · obtain ⟨g', hg', h1, h2, h3⟩ := hfly g hg
    obtain ⟨l, hl, h4, h5⟩ := hs.fly g' hg'
    exact ⟨l, by rw [hlq, h1]; exact hl, h4.trans h2.symm, h5.trans h3.symm⟩

theorem InvW.keep {s s' : St} (hs : InvW s) (h1 : s'.tab = s.tab) (h2 : s'.db = s.db)
    (h3 : s'.lq = s.lq) (h4 : ∀ p ∈ s'.answers, p ∈ s.answers) (h5 : FlyFrom s s') : InvW s' :=
  hs.tab id (fun _ => ⟨rfl, rfl, rfl⟩) (fun _ _ h => h) (fun _ h => h) [] (by simp) (by simp)
    (by simp [h1]) h2 h3 h4 h5

/-- The local queue changes as `KeepQ` allows; the table, rows, record and writes stay. -/
theorem InvW.lq {s s' : St} (hs : InvW s) (hq : KeepQ s s') (htab : s'.tab = s.tab)
    (hdb : s'.db = s.db) (hans : s'.answers = s.answers) (hfly : s'.fly = s.fly) : InvW s' := by
  refine ⟨fun y hy => ?_, fun y hy => ?_, fun m e x i hx hi => ?_, fun m e x i hx hi => ?_,
    fun m e x hx hi => ?_, fun r i hp => ?_, fun g hg => ?_⟩
  · rw [htab] at hy; exact hs.own y hy
  · rw [htab] at hy
    obtain ⟨l, hl, h1, h2⟩ := hs.idx y hy
    obtain ⟨l', hl', h3, h4⟩ := hq.1 _ _ _ hl
    exact ⟨l', hl', h3.trans h1, h4.trans h2⟩
  · rw [hdb] at hx; rw [htab]; exact hs.sent m e x i hx hi
  · rw [hdb] at hx; rw [htab]; exact hs.cp m e x i hx hi
  · rw [hdb] at hx; rw [htab]; exact hs.rej m e x hx hi
  · rw [hans] at hp; rw [htab]
    obtain ⟨y, hy, h1, l, hl, h2, h3⟩ := hs.ans r i hp
    obtain ⟨l', hl', h4, h5⟩ := hq.1 _ _ _ hl
    exact ⟨y, hy, h1, l', hl', h4.trans h2, h5.trans h3⟩
  · rw [hfly] at hg
    obtain ⟨l, hl, h1, h2⟩ := hs.fly g hg
    obtain ⟨l', hl', h3, h4⟩ := hq.1 _ _ _ hl
    exact ⟨l', hl', h3.trans h1, h4.trans h2⟩

/-- One row is set; the local queue changes as `KeepQ` allows; the table, record and writes
stay. -/
theorem InvW.setD {s s' : St} (hs : InvW s) (hq : KeepQ s s') (htab : s'.tab = s.tab)
    {m e : Nat} {o : Option Row} (hdb : s'.db = setD s m e o)
    (hsent : ∀ x i, o = some x → (x.st = .sent i ∨ x.st = .cancelPending (some i)) →
      ∃ y, findR s.tab i = some y ∧ (⟨m, e⟩ : Rid) ∈ y.who ∧ y.ch = x.ch ∧ y.v = x.v)
    (hrej : ∀ x, o = some x → (x.st = .denied .rejected ∨ x.st = .told .rejected) →
      ∃ y ∈ s.tab, (⟨m, e⟩ : Rid) ∈ y.who ∧ y.ch = x.ch ∧ y.v = x.v ∧ y.st = .rejected)
    (hans : s'.answers = s.answers) (hfly : s'.fly = s.fly) : InvW s' := by
  have h0 : InvW { s' with db := s.db } := hs.lq hq htab rfl hans hfly
  refine ⟨h0.own, h0.idx, fun m' e' x i hx hi => ?_, fun m' e' x i hx hi => ?_,
    fun m' e' x hx hi => ?_, h0.ans, h0.fly⟩
  · rw [hdb, setD_apply] at hx; rw [htab]; split at hx
    · next he => obtain ⟨rfl, rfl⟩ := he; exact hsent x i hx (Or.inl hi)
    · exact hs.sent m' e' x i hx hi
  · rw [hdb, setD_apply] at hx; rw [htab]; split at hx
    · next he => obtain ⟨rfl, rfl⟩ := he; exact hsent x i hx (Or.inr hi)
    · exact hs.cp m' e' x i hx hi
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
theorem own_entry {s : St} (hw : InvW s) {m e : Nat} {l : LEnt} (hl : s.lq m e = some l)
    {z : SEnt} (hz : z ∈ s.tab) (hr : z.rid = ⟨m, e⟩) :
    ∃ y, findR s.tab ⟨m, e⟩ = some y ∧ (⟨m, e⟩ : Rid) ∈ y.who ∧ y.ch = l.ch ∧ y.v = l.v := by
  obtain ⟨y, hy⟩ := findR_of_mem hz hr
  obtain ⟨hym, hyr⟩ := findR_mem hy
  obtain ⟨l', hl', h1, h2⟩ := hw.idx y hym
  rw [hyr] at hl'; rw [hl] at hl'; cases hl'
  exact ⟨y, hy, hyr ▸ hw.own y hym, h1.symm, h2.symm⟩

/-- The core's `enqueue` (without the answer record) for request `r` of local entry `l`: the
table after it, and where its answer points. -/
theorem enq_result {s : St} (hw : InvW s) {r : Rid} {l : LEnt}
    (hl : s.lq r.m r.e = some l) :
    let p := enq s.tab r l.ch l.v
    (∃ f t, Keeps f ∧ (∀ y, ∀ r ∈ y.who, r ∈ (f y).who) ∧ (∀ y, y.st = .rejected → (f y).st = .rejected) ∧
      (∀ y ∈ t, y.rid ∈ y.who) ∧ (∀ y ∈ t, ∃ l, s.lq y.rid.m y.rid.e = some l ∧ l.ch = y.ch ∧ l.v = y.v) ∧
      p.1 = s.tab.map f ++ t) ∧
    (∀ i, p.2 = .entry i → ∃ y, findR p.1 i = some y ∧ r ∈ y.who ∧ y.ch = l.ch ∧ y.v = l.v) ∧
    (p.2 = .older → ∃ z ∈ s.tab, z.ch = l.ch ∧ z.st.inLine ∧ l.v < z.v) := by
  rcases enq_spec s.tab r l.ch l.v with ⟨y, hy, h1, h2, h3, he⟩ | ⟨y, hy, h1, h2, h3, he⟩ | he
  · simp only [he]
    have hk := who_keeps y.rid r
    refine ⟨⟨_, [], hk, fun z r h => by split <;> simp [h], fun z h => by split <;> simp [h],
      by simp, by simp, by simp⟩, fun i hi => ?_, fun h => by cases h⟩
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
    exact ⟨⟨id, [], fun _ => ⟨rfl, rfl, rfl⟩, fun _ _ h => h, fun _ h => h, by simp, by simp,
      by simp⟩, (fun i hi => by cases hi), fun _ => ⟨y, hy, h1, h2, h3⟩⟩
  · simp only [he]
    have hk := gone_keeps l.ch
    refine ⟨⟨_, _, hk, fun y r h => by split <;> exact h, fun y h => by split <;> simp_all,
      by simp, by simp; exact ⟨l, hl, rfl, rfl⟩, rfl⟩, fun i hi => ?_, fun h => by cases h⟩
    cases hi
    by_cases hin : ∃ z ∈ s.tab, z.rid = r
    · obtain ⟨z, hz, hzr⟩ := hin
      obtain ⟨y, hy, hy1, hy2, hy3⟩ := own_entry hw hl hz hzr
      refine ⟨_, findR_append (by rw [findR_map _ (fun y => (hk y).1), hy]; rfl), ?_, ?_, ?_⟩
      · show _ ∈ (if _ then _ else _ : SEnt).who
        split <;> exact hy1
      · exact (hk y).2.1.trans hy2
      · exact (hk y).2.2.trans hy3
    · have hnone : findR (s.tab.map fun y => if y.ch = l.ch ∧ y.st = .queued then
          { y with st := .gone } else y) r = none := by
        rw [findR_map _ (fun y => (hk y).1)]
        cases h : findR s.tab r with
        | none => rfl
        | some z => exact absurd ⟨z, (findR_mem h).1, (findR_mem h).2⟩ hin
      refine ⟨⟨r, l.ch, l.v, .queued, [r]⟩, ?_, by simp, rfl, rfl⟩
      unfold findR at hnone ⊢; rw [List.find?_append, hnone]; simp

/-- `enqueue` with the answer record, for request `r` of local entry `l`. -/
theorem enqR_result {s : St} (hw : InvW s) {r : Rid} {l : LEnt}
    (hl : s.lq r.m r.e = some l) :
    let p := enqR s.answers s.tab r l.ch l.v
    (∀ s' : St, s'.tab = p.1 → s'.answers = p.2.2 → s'.db = s.db → s'.lq = s.lq →
      FlyFrom s s' → InvW s') ∧
    (∀ i, p.2.1 = .entry i → ∃ y, findR p.1 i = some y ∧ r ∈ y.who ∧ y.ch = l.ch ∧ y.v = l.v) ∧
    (p.2.1 = .older → ∃ z ∈ s.tab, z.ch = l.ch ∧ z.st.inLine ∧ l.v < z.v) := by
  obtain ⟨⟨f, t, hk, hwho, hrj, ht1, ht2, hp⟩, hentry, holder⟩ := enq_result hw hl
  rcases enqR_spec s.answers s.tab r l.ch l.v with ⟨i, hi, he⟩ | ⟨hn, h1, h2, h3⟩
  · simp only [he]
    obtain ⟨y, hy, hyw, l', hl', h4, h5⟩ := hw.ans r i (recOf_some hi)
    rw [hl] at hl'; cases hl'
    refine ⟨fun s' ht ha hd hq hf => hw.keep ht hd hq (by rw [ha]; exact fun p hp => hp) hf,
      fun j hj => ?_, fun h => by cases h⟩
    cases hj; exact ⟨y, hy, hyw, h4.symm, h5.symm⟩
  · simp only [h1, h2]
    refine ⟨fun s' ht ha hd hq hf => ?_, hentry, holder⟩
    have hw1 : InvW { s' with answers := s.answers } :=
      hw.tab f hk hwho hrj t ht1 ht2 (by rw [ht, hp]) hd hq (fun p hp => hp) hf
    refine ⟨hw1.own, hw1.idx, hw1.sent, hw1.cp, hw1.rej, fun r' j hp' => ?_, hw1.fly⟩
    rw [ha] at hp'
    rcases h3 with h3 | ⟨i, hi, h3⟩
    · rw [h3] at hp'; exact hw1.ans r' j hp'
    · rw [h3] at hp'; simp only [List.mem_append, List.mem_singleton] at hp'
      rcases hp' with hp' | hp'
      · exact hw1.ans r' j hp'
      · simp only [Prod.mk.injEq] at hp'; obtain ⟨rfl, rfl⟩ := hp'
        obtain ⟨y, hy, hyw, h4, h5⟩ := hentry _ hi
        exact ⟨y, by rw [ht]; exact hy, hyw, l, by rw [hq]; exact hl, h4.symm, h5.symm⟩

theorem mark_eq (tab : List SEnt) (r : Rid) (st : SSt) :
    mark tab r st = tab.map (fun y => if y.rid = r ∧ y.st.inLine then { y with st := st } else y)
      ++ [] := by
  simp [mark]

theorem cancelE_eq (tab : List SEnt) (r : Rid) :
    cancelE tab r = tab.map (fun y => if y.rid = r ∧ y.st = .queued then
      { y with st := .canceled } else y) ++ [] := by
  simp [cancelE]

/-- The table after a server step that moves entries out of line or into `landing`. -/
theorem InvW.mapSt {s s' : St} (hs : InvW s) (g : SEnt → Prop) [DecidablePred g] (st : SSt)
    (hg : ∀ y, g y → y.st ≠ .rejected)
    (htab : s'.tab = s.tab.map fun y => if g y then { y with st := st } else y)
    (hdb : s'.db = s.db) (hlq : s'.lq = s.lq) (ha : s'.answers = s.answers) (hf : s'.fly = s.fly) :
    InvW s' :=
  hs.tab (fun y => if g y then { y with st := st } else y) (fun y => by dsimp only; split <;> simp)
    (fun y r h => by split <;> exact h)
    (fun y h => by split
                   · next hy => exact absurd h (hg y hy)
                   · exact h) [] (by simp) (by simp) (by simp [htab]) hdb hlq
    (by rw [ha]; exact fun p hp => hp) (flyFrom_same hf)

theorem cancelOn_tab (cfg : Cfg) (tab : List SEnt) (me : Rid) (ch v : Nat) (io : Option Rid)
    {t : List SEnt} {b : Bool} (h : cancelOn cfg tab me ch v io = .done t b) :
    t = tab ∨ t = cancelE tab me := by
  unfold cancelOn at h
  split at h
  · cases h; exact Or.inl rfl
  · split at h
    · split at h
      · cases h
      · cases h; exact Or.inl rfl
    · split at h <;> cases h <;> simp

end Upstream
