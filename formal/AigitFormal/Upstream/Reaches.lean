import AigitFormal.Upstream.Request

/-!
# (d) Who asked for each server entry: the invariant `InvW`

The core keeps, for good, every request that got an entry (`asked`), so a request is found by
its id however late it is sent or looked up again. `InvW` (without `Cfg.firstOnly`, which puts
back keeping only the first request id):

* every entry lists the request that created it among its requesters; every requester is a
  local entry of the entry's change and version; requests that withdrew are requesters;
* entries are named by different requests, and a request is a requester of at most one entry
  (`one`: what `db_loss_queued_once` reads off);
* the 7-day answer record gives a request an entry it is a requester of;
* a write on its way is for the change and version of its local entry;
* a denial `rejected` in `state.db` is for a request of an entry the server rejected.

`ReachesStep.lean` shows every step keeps it.
-/

set_option linter.unusedSimpArgs false

namespace Upstream

structure InvW (s : St) : Prop where
  own  : ∀ y ∈ s.tab, y.rid ∈ y.who
  idx  : ∀ y ∈ s.tab, ∀ r ∈ y.who, ∃ l, s.lq r.m r.e = some l ∧ l.ch = y.ch ∧ l.v = y.v
  nd   : (s.tab.map (·.rid)).Nodup
  one  : ∀ y ∈ s.tab, ∀ z ∈ s.tab, ∀ r, r ∈ y.who → r ∈ z.who → y.rid = z.rid
  wd   : ∀ y ∈ s.tab, ∀ r ∈ y.wd, r ∈ y.who
  ans  : ∀ r i, (r, i) ∈ s.answers → ∃ y, findR s.tab i = some y ∧ r ∈ y.who
  fly  : ∀ f ∈ s.fly, ∀ r ch v, f.w = .enq r ch v →
           ∃ l, s.lq r.m r.e = some l ∧ l.ch = ch ∧ l.v = v
  rej  : ∀ m e, s.den m e = some .rejected →
           ∃ y ∈ s.tab, (⟨m, e⟩ : Rid) ∈ y.who ∧ y.st = .rejected

/-- What the core finds by a request's id is an entry it is a requester of. -/
theorem entryOf_who {cfg : Cfg} (hf : cfg.firstOnly = false) {s : St} (hw : InvW s) {r : Rid}
    {y : SEnt} (h : entryOf cfg s.tab s.answers r = some y) : y ∈ s.tab ∧ r ∈ y.who := by
  obtain ⟨hy, h1 | h1⟩ := entryOf_some h
  · simp [holds, hf] at h1; exact ⟨hy, h1⟩
  · obtain ⟨z, hz, hrz⟩ := hw.ans _ _ h1
    obtain ⟨hzm, hzr⟩ := findR_mem hz
    exact ⟨hy, nodup_rid hw.nd hzm hy hzr ▸ hrz⟩

theorem entryOf_none_who {cfg : Cfg} (hf : cfg.firstOnly = false) {tab : List SEnt}
    {rec : List (Rid × Rid)} {r : Rid} (h : entryOf cfg tab rec r = none) :
    ∀ y ∈ tab, r ∉ y.who := by
  intro y hy hr
  have := entryOf_none h y hy
  simp [holds, hf, hr] at this

/-- Active: found among the requesters, in line, not withdrawn. -/
theorem active_who {cfg : Cfg} (hf : cfg.firstOnly = false) {tab : List SEnt} {r : Rid} {y : SEnt}
    (h : active cfg tab r = some y) : y ∈ tab ∧ r ∈ y.who ∧ y.st.inLine = true ∧ r ∉ y.wd := by
  obtain ⟨h1, h2, h3, h4⟩ := active_some h
  simp [holds, hf] at h2; exact ⟨h1, h2, h3, h4⟩

/-- The writes on their way after a step: `enqueue`s that were on their way before, or new ones
for a local entry's change and version. -/
def FlyFrom (s s' : St) : Prop :=
  ∀ f ∈ s'.fly, ∀ r ch v, f.w = .enq r ch v →
    (∃ g ∈ s.fly, g.w = .enq r ch v) ∨ ∃ l, s.lq r.m r.e = some l ∧ l.ch = ch ∧ l.v = v

/-- The `rejected` denials after a step: old ones, or new ones for a requester of an entry the
server rejected. -/
def DenFrom (s s' : St) : Prop :=
  ∀ m e, s'.den m e = some .rejected →
    s.den m e = some .rejected ∨ ∃ y ∈ s.tab, (⟨m, e⟩ : Rid) ∈ y.who ∧ y.st = .rejected

theorem denFrom_same {s s' : St} (h : s'.den = s.den) : DenFrom s s' :=
  fun _ _ hd => Or.inl (h ▸ hd)

theorem denFrom_setN {s s' : St} {m e : Nat} {o : Option Why} (ho : o ≠ some .rejected)
    (h : s'.den = setN s m e o) : DenFrom s s' := by
  intro m' e' hd; rw [h, setN_apply] at hd; split at hd
  · exact absurd hd ho
  · exact Or.inl hd

/-- A table change entry by entry that keeps what an entry is for and who asked for it, adds
withdrawals only of requesters, and leaves rejected entries rejected; with the local queue kept,
answers only forgotten, no new writes and no new `rejected` denial, `InvW` stays. -/
theorem InvW.map {s s' : St} (hs : InvW s) (f : SEnt → SEnt) (hk : Keeps f)
    (hw : ∀ y, (f y).who = y.who) (hd : ∀ y ∈ s.tab, ∀ r ∈ (f y).wd, r ∈ y.who)
    (hr : ∀ y, y.st = .rejected → (f y).st = .rejected)
    (htab : s'.tab = s.tab.map f) (hq : KeepQ s s') (hans : ∀ p ∈ s'.answers, p ∈ s.answers)
    (hfly : FlyFrom s s') (hden : DenFrom s s') :
    InvW s' := by
  have kq : ∀ (r : Rid) (ch v : Nat), (∃ l, s.lq r.m r.e = some l ∧ l.ch = ch ∧ l.v = v) →
      ∃ l, s'.lq r.m r.e = some l ∧ l.ch = ch ∧ l.v = v := by
    intro r ch v ⟨l, hl, h1, h2⟩
    obtain ⟨l', hl', h3, h4⟩ := hq.1 _ _ _ hl
    exact ⟨l', hl', h3.trans h1, h4.trans h2⟩
  refine ⟨fun y hy => ?_, fun y hy r hr' => ?_, ?_, fun y hy z hz r h1 h2 => ?_,
    fun y hy r h => ?_, fun r i h => ?_, fun g hg r ch v he => ?_, fun m e h => ?_⟩
  · rw [htab] at hy; obtain ⟨z, hz, rfl⟩ := List.mem_map.1 hy
    rw [hw, (hk z).1]; exact hs.own z hz
  · rw [htab] at hy; obtain ⟨z, hz, rfl⟩ := List.mem_map.1 hy
    rw [hw] at hr'; rw [(hk z).2.1, (hk z).2.2]; exact kq _ _ _ (hs.idx z hz r hr')
  · rw [htab, List.map_map]
    have : ((·.rid) ∘ f) = (·.rid : SEnt → Rid) := funext fun y => (hk y).1
    rw [this]; exact hs.nd
  · rw [htab] at hy hz
    obtain ⟨y', hy', rfl⟩ := List.mem_map.1 hy
    obtain ⟨z', hz', rfl⟩ := List.mem_map.1 hz
    rw [hw] at h1 h2; rw [(hk y').1, (hk z').1]; exact hs.one y' hy' z' hz' r h1 h2
  · rw [htab] at hy; obtain ⟨z, hz, rfl⟩ := List.mem_map.1 hy
    rw [hw]; exact hd z hz r h
  · obtain ⟨y, hy, hry⟩ := hs.ans r i (hans _ h)
    refine ⟨f y, ?_, by rw [hw]; exact hry⟩
    rw [htab, findR_map f (fun y => (hk y).1), hy]; rfl
  · rcases hfly g hg r ch v he with ⟨g', hg', he'⟩ | hl
    · exact kq _ _ _ (hs.fly g' hg' r ch v he')
    · exact kq _ _ _ hl
  · obtain ⟨y, hy, h1, h2⟩ := (hden m e h).elim (hs.rej m e) id
    exact ⟨f y, by rw [htab]; exact List.mem_map_of_mem hy, by rw [hw]; exact h1, hr y h2⟩

theorem InvW.same {s s' : St} (hs : InvW s) (htab : s'.tab = s.tab) (hq : KeepQ s s')
    (hans : ∀ p ∈ s'.answers, p ∈ s.answers) (hfly : FlyFrom s s')
    (hden : DenFrom s s') : InvW s' :=
  hs.map id (fun _ => ⟨rfl, rfl, rfl⟩) (fun _ => rfl) (fun y hy r h => hs.wd y hy r h)
    (fun _ h => h) (by simp [htab]) hq hans hfly hden

theorem flyFrom_same {s s' : St} (h : s'.fly = s.fly) : FlyFrom s s' :=
  fun f hf _ _ _ he => Or.inl ⟨f, h ▸ hf, he⟩

theorem flyFrom_erase {s s' : St} (k : Nat) (h : s'.fly = s.fly.eraseIdx k) : FlyFrom s s' :=
  fun f hf _ _ _ he => Or.inl ⟨f, by rw [h] at hf; exact List.mem_of_mem_eraseIdx hf, he⟩

theorem markF_spec (r : Rid) (st : SSt) :
    let f := fun y : SEnt => if y.rid = r ∧ y.st.inLine then { y with st := st } else y
    Keeps f ∧ (∀ y, (f y).who = y.who) ∧ (∀ y, (f y).wd = y.wd) ∧
      (∀ y, y.st = .rejected → (f y).st = .rejected) := by
  refine ⟨mark_keeps r st, fun y => by dsimp only; split <;> rfl,
    fun y => by dsimp only; split <;> rfl, fun y hy => ?_⟩
  dsimp only; split
  · next h => rw [hy] at h; simp [SSt.inLine] at h
  · exact hy

/-- Withdrawing a requester (`wdraw`). -/
theorem wdrawF_spec (i r : Rid) (c : Bool) :
    Keeps (wdrawF i r c) ∧ (∀ y, (wdrawF i r c y).who = y.who) ∧
      (∀ y, ∀ r' ∈ (wdrawF i r c y).wd, r' ∈ y.wd ∨ (y.rid = i ∧ r' = r)) ∧
      (∀ y, y.st = .rejected → (wdrawF i r c y).st = .rejected) := by
  refine ⟨wdraw_keeps i r c, fun y => by unfold wdrawF; split <;> rfl, fun y r' h => ?_,
    fun y hy => ?_⟩
  · unfold wdrawF at h; split at h
    · next hc => simp only [List.mem_append, List.mem_singleton] at h
                 rcases h with h | h
                 · exact Or.inl h
                 · exact Or.inr ⟨hc.1, h⟩
    · exact Or.inl h
  · unfold wdrawF; split
    · next hc => rw [hy] at hc; simp at hc
    · exact hy

/-- `InvW` after request `r` withdraws from the entry the core finds for it. -/
theorem InvW.wdraw {s s' : St} (hs : InvW s) {r : Rid}
    {y : SEnt} (hym : y ∈ s.tab) (hry : r ∈ y.who) (c : Bool)
    (htab : s'.tab = wdraw s.tab y.rid r c) (hq : KeepQ s s')
    (hans : ∀ p ∈ s'.answers, p ∈ s.answers) (hfly : FlyFrom s s')
    (hden : DenFrom s s') : InvW s' := by
  obtain ⟨hk, hw, hd, hr⟩ := wdrawF_spec y.rid r c
  refine hs.map _ hk hw (fun z hz r' h => ?_) hr htab hq hans hfly hden
  rcases hd z r' h with h | ⟨h1, rfl⟩
  · exact hs.wd z hz r' h
  · rw [nodup_rid hs.nd hz hym h1]; exact hry

/-- `InvW` after `enqueue` of request `r` for its local entry's change and version. -/
theorem InvW.enqR {cfg : Cfg} (hf : cfg.firstOnly = false) {s s' : St} (hs : InvW s) {r : Rid}
    {w : List Rid} {ch v : Nat} (hl : ∃ l, s.lq r.m r.e = some l ∧ l.ch = ch ∧ l.v = v)
    (htab : s'.tab = (Upstream.enqR cfg w s.answers s.tab r ch v).1)
    (hans : s'.answers = (Upstream.enqR cfg w s.answers s.tab r ch v).2.2) (hq : KeepQ s s')
    (hfly : FlyFrom s s') (hden : DenFrom s s') :
    InvW s' := by
  have kq : ∀ (r : Rid) (ch v : Nat), (∃ l, s.lq r.m r.e = some l ∧ l.ch = ch ∧ l.v = v) →
      ∃ l, s'.lq r.m r.e = some l ∧ l.ch = ch ∧ l.v = v := by
    intro r ch v ⟨l, hl, h1, h2⟩
    obtain ⟨l', hl', h3, h4⟩ := hq.1 _ _ _ hl
    exact ⟨l', hl', h3.trans h1, h4.trans h2⟩
  rcases enqR_spec cfg w s.answers s.tab r ch v with ⟨y, -, he⟩ | ⟨-, -, he⟩ | ⟨hn, -, he1, he2, he3⟩
  · rw [he] at htab hans
    exact hs.same htab hq (fun p h => by rw [hans] at h; exact h) hfly hden
  · rw [he] at htab hans
    exact hs.same htab hq (fun p h => by rw [hans] at h; exact h) hfly hden
  have nw := entryOf_none_who hf hn
  -- the new answer, if any, names an entry `r` is a requester of in the new table
  have ansOK : (∀ i, (enq s.tab r ch v).2 = .entry i → ∃ y, findR s'.tab i = some y ∧ r ∈ y.who) →
      ∀ r' i, (r', i) ∈ s'.answers → (∀ y, findR s.tab i = some y → r' ∈ y.who →
        ∃ y', findR s'.tab i = some y' ∧ r' ∈ y'.who) → ∃ y, findR s'.tab i = some y ∧ r' ∈ y.who := by
    intro hnew r' i hm hold
    rw [hans] at hm
    rcases he3 with h | ⟨i', hi', h⟩ <;> rw [h] at hm
    · obtain ⟨y, hy, hr⟩ := hs.ans r' i hm; exact hold y hy hr
    · simp only [List.mem_append, List.mem_singleton, Prod.mk.injEq] at hm
      rcases hm with hm | ⟨rfl, rfl⟩
      · obtain ⟨y, hy, hr⟩ := hs.ans r' i hm; exact hold y hy hr
      · exact hnew i hi'
  rw [he1] at htab
  rcases enq_spec s.tab r ch v with ⟨y, hy, hc, hil, hv, hq'⟩ | ⟨y, -, -, -, -, hq'⟩ | hq'
  · -- merged: `r` joins the requesters of `y`
    rw [hq'] at htab
    change s'.tab = s.tab.map (whoF y.rid r) at htab
    let f := whoF y.rid r
    have hfd : f = whoF y.rid r := rfl
    have frid : ∀ z, (f z).rid = z.rid := fun z => by simp only [hfd, whoF]; split <;> rfl
    have fwho : ∀ z r', r' ∈ (f z).who → r' ∈ z.who ∨ (z.rid = y.rid ∧ r' = r) := by
      intro z r' h; simp only [hfd, whoF] at h; split at h
      · next hz => simp only [List.mem_append, List.mem_singleton] at h
                   rcases h with h | h
                   · exact Or.inl h
                   · exact Or.inr ⟨hz, h⟩
      · exact Or.inl h
    have fsub : ∀ z, ∀ r' ∈ z.who, r' ∈ (f z).who := fun z r' h => by
      simp only [hfd, whoF]; split
      · simp [h]
      · exact h
    have fk : Keeps f := who_keeps y.rid r
    refine ⟨fun z hz => ?_, fun z hz r' hr' => ?_, ?_, fun z hz w hw r' h1 h2 => ?_,
      fun z hz r' h => ?_, fun r' i h => ?_, fun g hg r'' ch' v' he => ?_, fun m e h => ?_⟩
    · rw [htab] at hz; obtain ⟨z', hz', rfl⟩ := List.mem_map.1 hz
      rw [frid]; exact fsub z' _ (hs.own z' hz')
    · rw [htab] at hz; obtain ⟨z', hz', rfl⟩ := List.mem_map.1 hz
      rw [(fk z').2.1, (fk z').2.2]
      rcases fwho z' r' hr' with h | ⟨h1, rfl⟩
      · exact kq _ _ _ (hs.idx z' hz' r' h)
      · rw [nodup_rid hs.nd hz' hy h1, hc, hv]; exact kq _ _ _ hl
    · rw [htab, List.map_map]
      have : ((·.rid) ∘ f) = (·.rid : SEnt → Rid) := funext frid
      rw [this]; exact hs.nd
    · rw [htab] at hz hw
      obtain ⟨z', hz', rfl⟩ := List.mem_map.1 hz
      obtain ⟨w', hw', rfl⟩ := List.mem_map.1 hw
      rw [frid, frid]
      rcases fwho z' r' h1 with a1 | ⟨e1, a1⟩ <;> rcases fwho w' r' h2 with a2 | ⟨e2, a2⟩
      · exact hs.one z' hz' w' hw' r' a1 a2
      · subst a2; exact absurd a1 (nw z' hz')
      · subst a1; exact absurd a2 (nw w' hw')
      · rw [e1, e2]
    · rw [htab] at hz; obtain ⟨z', hz', rfl⟩ := List.mem_map.1 hz
      have hw' : (f z').wd = z'.wd := by simp only [hfd, whoF]; split <;> rfl
      rw [hw'] at h; exact fsub z' _ (hs.wd z' hz' r' h)
    · refine ansOK (fun i hi => ?_) r' i h (fun z hz hr => ⟨f z, ?_, fsub z _ hr⟩)
      · rw [hq'] at hi; cases hi
        refine ⟨f y, ?_, ?_⟩
        · rw [htab, findR_map f frid]
          obtain ⟨z, hz⟩ := findR_of_mem hy rfl
          rw [hz, nodup_rid hs.nd (findR_mem hz).1 hy (findR_mem hz).2]; rfl
        · simp [hfd, whoF]
      · rw [htab, findR_map f frid, hz]; rfl
    · rcases hfly g hg r'' ch' v' he with ⟨g', hg', he'⟩ | hl
      · exact kq _ _ _ (hs.fly g' hg' r'' ch' v' he')
      · exact kq _ _ _ hl
    · obtain ⟨z, hz, h1, h2⟩ := (hden m e h).elim (hs.rej m e) id
      refine ⟨f z, by rw [htab]; exact List.mem_map_of_mem hz, fsub z _ h1, ?_⟩
      simp only [hfd, whoF]; split <;> exact h2
  · -- refused: nothing changes
    rw [hq'] at htab
    have ha : s'.answers = s.answers := by
      rw [hans]; rcases he3 with h | ⟨i, hi, _⟩
      · exact h
      · rw [hq'] at hi; cases hi
    exact hs.same htab hq (fun p h => ha ▸ h) hfly hden
  · -- a new entry of `r`; the change's queued entries are `gone`
    rw [hq'] at htab
    change s'.tab = s.tab.map (goneF ch) ++ _ at htab
    let g := goneF ch
    have hk : Keeps g := gone_keeps ch
    have gw : ∀ y, (g y).who = y.who := fun y => by simp only [g, goneF]; split <;> rfl
    have hwd : ∀ y, (g y).wd = y.wd := fun y => by simp only [g, goneF]; split <;> rfl
    have hrj : ∀ y : SEnt, y.st = .rejected → (g y).st = .rejected := fun y hy => by
      simp only [g, goneF]; split
      · next h => rw [hy] at h; simp at h
      · exact hy
    have nr : ∀ z ∈ s.tab, z.rid ≠ r := fun z hz he => nw z hz (he ▸ hs.own z hz)
    refine ⟨fun z hz => ?_, fun z hz r' hr' => ?_, ?_, fun z hz w hw r' h1 h2 => ?_,
      fun z hz r' h => ?_, fun r' i h => ?_, fun f hfm r'' ch' v' he => ?_, fun m e h => ?_⟩
    · rw [htab] at hz; simp only [List.mem_append, List.mem_singleton] at hz
      rcases hz with hz | rfl
      · obtain ⟨z0, hz0, rfl⟩ := List.mem_map.1 hz; rw [gw, (hk z0).1]; exact hs.own z0 hz0
      · simp
    · rw [htab] at hz; simp only [List.mem_append, List.mem_singleton] at hz
      rcases hz with hz | rfl
      · obtain ⟨z0, hz0, rfl⟩ := List.mem_map.1 hz
        rw [gw] at hr'; rw [(hk z0).2.1, (hk z0).2.2]; exact kq _ _ _ (hs.idx z0 hz0 r' hr')
      · simp at hr'; subst hr'; exact kq _ _ _ hl
    · rw [htab, List.map_append, List.map_map]
      have : ((·.rid) ∘ g) = (·.rid : SEnt → Rid) := funext fun y => (hk y).1
      rw [this, List.nodup_append]
      refine ⟨hs.nd, by simp, fun a ha b hb => ?_⟩
      simp at hb; subst hb
      obtain ⟨z, hz, rfl⟩ := List.mem_map.1 ha
      exact nr z hz
    · rw [htab] at hz hw; simp only [List.mem_append, List.mem_singleton] at hz hw
      rcases hz with hz | rfl <;> rcases hw with hw | rfl
      · obtain ⟨z', hz', rfl⟩ := List.mem_map.1 hz
        obtain ⟨w', hw', rfl⟩ := List.mem_map.1 hw
        rw [gw] at h1 h2; rw [(hk z').1, (hk w').1]; exact hs.one z' hz' w' hw' r' h1 h2
      · obtain ⟨z', hz', rfl⟩ := List.mem_map.1 hz
        simp at h2; subst h2; rw [gw] at h1; exact absurd h1 (nw z' hz')
      · obtain ⟨w', hw', rfl⟩ := List.mem_map.1 hw
        simp at h1; subst h1; rw [gw] at h2; exact absurd h2 (nw w' hw')
      · rfl
    · rw [htab] at hz; simp only [List.mem_append, List.mem_singleton] at hz
      rcases hz with hz | rfl
      · obtain ⟨z0, hz0, rfl⟩ := List.mem_map.1 hz; rw [gw]; rw [hwd] at h; exact hs.wd z0 hz0 r' h
      · simp at h
    · have fnew : findR s'.tab r = some ⟨r, ch, v, .queued, [r], []⟩ := by
        rw [htab]; unfold findR
        rw [List.find?_append, List.find?_eq_none.2 (fun z hz => by
          obtain ⟨z', hz', rfl⟩ := List.mem_map.1 hz
          have := nr z' hz'; have e := (hk z').1; simp only [g] at e; simp [e, this])]
        simp
      refine ansOK (fun i hi => ?_) r' i h (fun z hz hr => ⟨g z, ?_, by rw [gw]; exact hr⟩)
      · rw [hq'] at hi; cases hi; exact ⟨_, fnew, by simp⟩
      · rw [htab]; apply findR_append; rw [findR_map g (fun y => (hk y).1), hz]; rfl
    · rcases hfly f hfm r'' ch' v' he with ⟨g', hg', he'⟩ | hl
      · exact kq _ _ _ (hs.fly g' hg' r'' ch' v' he')
      · exact kq _ _ _ hl
    · obtain ⟨z, hz, h1, h2⟩ := (hden m e h).elim (hs.rej m e) id
      refine ⟨g z, by rw [htab]; exact List.mem_append_left _ (List.mem_map_of_mem hz),
        by rw [gw]; exact h1, hrj z h2⟩

end Upstream
