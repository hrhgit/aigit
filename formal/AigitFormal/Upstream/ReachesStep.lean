import AigitFormal.Upstream.Reaches

/-!
# (d) `InvW` holds in every reachable state; the results

Each action keeps `InvW` (`Reaches.lean`), without `Cfg.firstOnly`: `rejected_by_server` and
`request_reaches` follow.
-/

set_option linter.unusedSimpArgs false

namespace Upstream

theorem InvW.keep {s s' : St} (hs : InvW s) (hq : KeepQ s s') (h1 : s'.tab = s.tab)
    (h2 : s'.answers = s.answers) (h3 : s'.fly = s.fly) (h4 : s'.den = s.den) : InvW s' :=
  hs.same h1 hq (by rw [h2]; exact fun _ hp => hp) (flyFrom_same h3) (denFrom_same h4)

/-- Entries change state only, never into or out of `rejected` by this map. -/
theorem InvW.mapSt {s s' : St} (hs : InvW s) (P : SEnt → Prop) [DecidablePred P] (st : SSt)
    (hP : ∀ y, P y → y.st ≠ .rejected)
    (htab : s'.tab = s.tab.map fun y => if P y then { y with st := st } else y)
    (hq : KeepQ s s') (h2 : s'.answers = s.answers) (h3 : s'.fly = s.fly)
    (h4 : s'.den = s.den) : InvW s' :=
  hs.map (fun y => if P y then { y with st := st } else y)
    (fun y => by by_cases h : P y <;> simp [h])
    (fun y => by by_cases h : P y <;> simp [h])
    (fun y hy r h => hs.wd y hy r (by by_cases h' : P y <;> simp [h'] at h <;> exact h))
    (fun y hy => by
      by_cases h : P y
      · exact absurd hy (hP y h)
      · simp [h, hy])
    htab hq (by rw [h2]; exact fun _ hp => hp) (flyFrom_same h3) (denFrom_same h4)

theorem InvW.withdrawDone {s s' : St} (hs : InvW s) {r : Rid} {y : SEnt} (hym : y ∈ s.tab)
    (hry : r ∈ y.who) {t : List SEnt} (ht : withdraw s.tab y r = .done t) (htab : s'.tab = t)
    (hq : KeepQ s s') (h2 : s'.answers = s.answers) (h3 : s'.fly = s.fly)
    (h4 : s'.den = s.den) : InvW s' := by
  rcases withdraw_spec s.tab y r with ⟨h, -⟩ | ⟨h, -⟩ | ⟨h, -⟩ <;> rw [h] at ht
  · cases ht
  · cases ht; exact hs.keep hq htab h2 h3 h4
  · cases ht
    exact hs.wdraw hym hry _ htab hq (by rw [h2]; exact fun _ hp => hp) (flyFrom_same h3)
      (denFrom_same h4)

theorem InvW.cancelNet {cfg : Cfg} (hf : cfg.firstOnly = false) {s s' : St} (hs : InvW s)
    {r : Rid} (htab : s'.tab = s.tab ∨ s'.tab = (Upstream.cancelNet cfg s r).1)
    (hq : KeepQ s s') (h2 : s'.answers = s.answers) (h3 : s'.fly = s.fly)
    (h4 : s'.den = s.den) : InvW s' := by
  rcases htab with htab | htab
  · exact hs.keep hq htab h2 h3 h4
  rcases cancelNet_tab cfg s r with h | ⟨y, hy, -, -, h⟩ <;> rw [h] at htab
  · exact hs.keep hq htab h2 h3 h4
  · obtain ⟨hym, hry⟩ := entryOf_who hf hs hy
    exact hs.wdraw hym hry _ htab hq (by rw [h2]; exact fun _ hp => hp) (flyFrom_same h3)
      (denFrom_same h4)

theorem InvW.cancelA {s : St} (hs : InvW s) {m e : Nat} {y : SEnt} (hym : y ∈ s.tab)
    (hry : (⟨m, e⟩ : Rid) ∈ y.who) (got : Bool) : InvW (cancelA s m e y got) := by
  have hq := cancelA_keepQ s m e y got
  obtain ⟨tab, lq, want, late, h, htab, -, -⟩ := cancelA_shape s m e y got
  rw [h] at hq ⊢
  rcases htab with rfl | ⟨t, ht, rfl⟩
  · exact hs.keep hq rfl rfl rfl rfl
  · exact hs.withdrawDone hym hry ht rfl hq rfl rfl rfl

theorem flyFrom_add {s s' : St} (f : Fly)
    (hf : ∀ r ch v, f.w = .enq r ch v → ∃ l, s.lq r.m r.e = some l ∧ l.ch = ch ∧ l.v = v)
    (h : s'.fly = s.fly ++ [f]) : FlyFrom s s' := by
  intro g hg r ch v he
  rw [h] at hg; simp only [List.mem_append, List.mem_singleton] at hg
  rcases hg with hg | rfl
  · exact Or.inl ⟨g, hg, he⟩
  · exact Or.inr (hf r ch v he)

theorem fly_mem {l : List Fly} {k : Nat} {f : Fly} (h : l[k]? = some f) : f ∈ l :=
  List.mem_of_getElem? h

theorem invW_step {cfg : Cfg} (hf : cfg.firstOnly = false) {s : St} (hb : InvB s) (hs : InvW s)
    (a : Act) : InvW (step cfg s a) := by
  cases a with
  | start r =>
    simp only [step]; split
    · split
      · exact hs.mapSt (fun y => y.rid = r ∧ y.st = .queued) .landing
          (fun y h => by rw [h.2]; simp) rfl (keepQ_same rfl rfl) rfl rfl rfl
      · exact hs
    · exact hs
  | land r =>
    simp only [step]; split
    · split
      · exact hs.mapSt (fun y => y.rid = r ∧ y.st.inLine) .landed
          (fun y h h' => by rw [h'] at h; simp [SSt.inLine] at h) rfl (keepQ_same rfl rfl)
          rfl rfl rfl
      · exact hs
    · exact hs
  | reject r =>
    exact hs.mapSt (fun y => y.rid = r ∧ y.st.inLine) .rejected
      (fun y h h' => by rw [h'] at h; simp [SSt.inLine] at h) rfl (keepQ_same rfl rfl) rfl rfl rfl
  | noop r =>
    exact hs.mapSt (fun y => y.rid = r ∧ y.st.inLine) .noop
      (fun y h h' => by rw [h'] at h; simp [SSt.inLine] at h) rfl (keepQ_same rfl rfl) rfl rfl rfl
  | expire r =>
    simp only [step]; split
    · exact hs
    · exact hs.same rfl (keepQ_same rfl rfl) (fun p hp => (List.mem_filter.1 hp).1)
        (flyFrom_same rfl) (denFrom_same rfl)
  | checkFly k =>
    simp only [step]; split
    · split
      · exact hs
      · split
        · exact hs.same rfl (keepQ_same rfl rfl) (fun _ hp => hp) (flyFrom_erase k rfl)
            (denFrom_same rfl)
        · next f hf' _ _ =>
          refine hs.same rfl (keepQ_same rfl rfl) (fun _ hp => hp) (fun g hg r ch v he => ?_)
            (denFrom_same rfl)
          rcases List.mem_or_eq_of_mem_set hg with hg | rfl
          · exact Or.inl ⟨g, hg, he⟩
          · exact Or.inl ⟨f, fly_mem hf', he⟩
    · exact hs
  | commitFly k =>
    simp only [step]; split
    · next f hf' =>
      split
      · split
        · next r ch v hw =>
          exact hs.enqR hf (hs.fly f (fly_mem hf') r ch v hw) rfl rfl (keepQ_same rfl rfl)
            (flyFrom_erase k rfl) (denFrom_same rfl)
        · split
          · exact hs.same rfl (keepQ_same rfl rfl) (fun _ hp => hp) (flyFrom_erase k rfl)
              (denFrom_same rfl)
          · exact hs.same rfl (keepQ_same rfl rfl) (fun _ hp => hp) (flyFrom_erase k rfl)
              (denFrom_same rfl)
      · exact hs
    · exact hs
  | request m ch v =>
    simp only [step]; split
    · exact hs.keep (keepQ_new hb.bound (q := s.lq) ⟨ch, v, .waiting⟩ rfl rfl
        (keepQ_same rfl rfl)) rfl rfl rfl rfl
    · exact hs
  | replace m e v reach got =>
    have hq := keepQ_step (cfg := cfg) hb.bound (.replace m e v reach got)
    obtain ⟨ep, tab, lq, want, late, hs1, htab, -, -⟩ := cancelAsk_shape cfg s m e reach got
    simp only [step] at hq ⊢; split
    · next l hl =>
      simp only [hl] at hq
      split
      · next hc =>
        simp only [hc, ite_true] at hq
        split
        · next s1 h =>
          simp only [h] at hq
          rw [h] at hs1; cases hs1
          exact hs.cancelNet hf htab hq rfl rfl rfl
        · next s1 h =>
          simp only [h] at hq
          rw [h] at hs1; cases hs1
          exact hs.cancelNet hf htab hq rfl rfl rfl
      · exact hs
    · exact hs
  | askCancel m e reach got =>
    have hq := keepQ_step (cfg := cfg) hb.bound (.askCancel m e reach got)
    obtain ⟨ep, tab, lq, want, late, hs1, htab, -, -⟩ := cancelAsk_shape cfg s m e reach got
    simp only [step] at hq ⊢; rw [hs1] at hq ⊢
    exact hs.cancelNet hf htab hq rfl rfl rfl
  | forge m n v =>
    simp only [step]; split
    · exact hs.keep (keepQ_recon _ rfl rfl) rfl rfl rfl rfl
    · exact hs
  | reset m => exact hs.keep (keepQ_recon _ rfl rfl) rfl rfl rfl rfl
  | gitReset m => exact hs.keep (keepQ_recon _ rfl rfl) rfl rfl rfl rfl
  | follow m =>
    simp only [step]; split
    · exact hs.keep (keepQ_recon _ rfl rfl) rfl rfl rfl rfl
    · exact hs
  | phA m e got =>
    simp only [step]; split
    · next l hl =>
      split
      · next y hy =>
        obtain ⟨hym, hry, -, -⟩ := active_who hf hy
        split
        · exact hs.cancelA hym hry got
        · exact hs
      · split
        · split
          · exact hs.keep (keepQ_same rfl rfl) rfl rfl rfl rfl
          · split
            · split
              · exact hs.keep (keepQ_cancelL rfl rfl) rfl rfl rfl rfl
              · exact hs
            · next y hy =>
              obtain ⟨hym, hry⟩ := entryOf_who hf hs hy
              exact hs.cancelA hym hry got
        · exact hs
    · exact hs
  | phB m e got =>
    simp only [step]; split
    · next l hl =>
      split
      · split
        · exact hs.keep (keepQ_cancelL rfl rfl) rfl rfl rfl rfl
        · refine hs.enqR hf (r := ⟨m, e⟩) ⟨l, hl, rfl, rfl⟩ rfl rfl (keepQ_same rfl rfl)
            (flyFrom_same rfl) (fun m' e' hd => ?_)
          revert hd; dsimp only
          cases (enqR cfg s.answers s.tab ⟨m, e⟩ l.ch l.v).2.1 <;> cases got <;> intro hd
          all_goals
            simp only [ite_true, ite_false, Bool.false_eq_true] at hd
            first
            | exact Or.inl hd
            | (rw [setN_apply] at hd; split at hd
               · simp at hd
               · exact Or.inl hd)
      · exact hs
    · exact hs
  | phC m e =>
    simp only [step]; split
    · next l hl =>
      split
      · exact hs.same rfl (keepQ_same rfl rfl) (fun _ hp => hp) (flyFrom_same rfl)
          (denFrom_setN (by simp) rfl)
      · split
        · exact hs
        · next y hy =>
          obtain ⟨hym, hry⟩ := entryOf_who hf hs hy
          split
          · exact hs.keep (keepQ_cancelL rfl rfl) rfl rfl rfl rfl
          · split
            · next hrej =>
              refine hs.same rfl (keepQ_same rfl rfl) (fun _ hp => hp) (flyFrom_same rfl)
                (fun m' e' hd => ?_)
              dsimp only at hd; rw [setN_apply] at hd; split at hd
              · next he => obtain ⟨rfl, rfl⟩ := he; exact Or.inr ⟨y, hym, hry, hrej⟩
              · exact Or.inl hd
            · split
              · exact hs.same rfl (keepQ_same rfl rfl) (fun _ hp => hp) (flyFrom_same rfl)
                  (denFrom_setN (by simp) rfl)
              · split
                · exact hs.same rfl (keepQ_same rfl rfl) (fun _ hp => hp) (flyFrom_same rfl)
                    (denFrom_setN (by simp) rfl)
                · exact hs
    · exact hs
  | sendLate m e =>
    simp only [step]; split
    · next l hl =>
      split
      · exact hs.same rfl (keepQ_same rfl rfl) (fun _ hp => hp)
          (flyFrom_add _ (fun r ch v he => by cases he; exact ⟨l, hl, rfl, rfl⟩) rfl)
          (denFrom_same rfl)
      · exact hs
    · exact hs
  | reportAlarms m =>
    exact hs.same rfl (keepQ_same rfl rfl) (fun _ hp => hp)
      (flyFrom_add _ (fun r ch v he => by cases he) rfl) (denFrom_same rfl)
  | localLand m e =>
    simp only [step]; split
    · split
      · exact hs.keep (keepQ_setL (by assumption) _ rfl rfl) rfl rfl rfl rfl
      · exact hs
    · exact hs
  | preLand m e =>
    simp only [step]; split
    · split
      · exact hs.keep (keepQ_setL (by assumption) _ rfl rfl) rfl rfl rfl rfl
      · exact hs
    · exact hs
  | lose m e w d =>
    simp only [step]; (repeat' split) <;>
      first
      | exact hs
      | exact hs.keep (keepQ_same rfl rfl) rfl rfl rfl rfl
      | exact hs.same rfl (keepQ_same rfl rfl) (fun _ hp => hp) (flyFrom_same rfl)
          (denFrom_setN (o := none) (by simp) rfl)
  | _ =>
    simp only [step]; (repeat' split) <;>
      first
      | exact hs
      | exact hs.keep (keepQ_same rfl rfl) rfl rfl rfl rfl

theorem invW_reach {cfg : Cfg} (hf : cfg.firstOnly = false) {s : St} (h : Reach cfg s) :
    InvW s := by
  induction h with
  | init => constructor <;> simp [St.init]
  | step a hr ih => exact invW_step hf (invB_reach hr) ih a

/-- A denial `rejected` that `pre-land` says is for a request the server rejected, for the
local entry's change and version. -/
theorem rejected_by_server {cfg : Cfg} (hf : cfg.firstOnly = false) {s : St} (hr : Reach cfg s)
    {m e : Nat} (h : s.den m e = some .rejected) :
    ∃ y ∈ s.tab, (⟨m, e⟩ : Rid) ∈ y.who ∧ y.st = .rejected ∧
      ∃ l, s.lq m e = some l ∧ l.ch = y.ch ∧ l.v = y.v := by
  have hs := invW_reach hf hr
  obtain ⟨y, hy, h1, h2⟩ := hs.rej m e h
  exact ⟨y, hy, h1, h2, hs.idx y hy _ h1⟩

/-- Phase B reaches the server: a waiting local entry the server does not know (not active,
not found by its id), whose version is not on the server main and with no cancel wanted, is
sent; with the answer received, afterwards the server finds an entry for it, in line, for its
change and version, or the server refused it as older than one in line and the denial says so.
-/
theorem request_reaches {cfg : Cfg} (hf : cfg.firstOnly = false) {s : St} (hr : Reach cfg s)
    {m e : Nat} {l : LEnt} (hl : s.lq m e = some l) (hw : l.st = .waiting)
    (ha : active cfg s.tab ⟨m, e⟩ = none) (hn : entryOf cfg s.tab s.answers ⟨m, e⟩ = none)
    (hm : landedIn s.main l.v = false) (hwant : s.want m e = false) :
    let s' := step cfg s (.phB m e true)
    (∃ y, entryOf cfg s'.tab s'.answers ⟨m, e⟩ = some y ∧ y.ch = l.ch ∧ y.v = l.v ∧
        y.st.inLine) ∨
      (s'.den m e = some .older ∧ ∃ z ∈ s.tab, z.ch = l.ch ∧ z.st.inLine ∧ l.v < z.v) := by
  intro s'
  have hs' : InvW s' := invW_reach hf (Reach.step _ hr)
  have ht : s'.tab = (enqR cfg s.answers s.tab ⟨m, e⟩ l.ch l.v).1 := by
    simp [s', step, hl, hw, ha, hn, hm, hwant]
  have hd : (enqR cfg s.answers s.tab ⟨m, e⟩ l.ch l.v).2.1 = .older →
      s'.den m e = some .older := by
    intro h; simp [s', step, hl, hw, ha, hn, hm, hwant, h, setN_apply]
  -- an entry of the new table holding the request, in line, for its change and version, is
  -- what the core finds by the request's id
  have found : ∀ y ∈ s'.tab, (⟨m, e⟩ : Rid) ∈ y.who → y.ch = l.ch → y.v = l.v →
      y.st.inLine = true → (∃ y, entryOf cfg s'.tab s'.answers ⟨m, e⟩ = some y ∧ y.ch = l.ch ∧
        y.v = l.v ∧ y.st.inLine) := by
    intro y hy h1 h2 h3 h4
    obtain ⟨z, hz⟩ := entryOf_of_who hf (rec := s'.answers) hy h1
    obtain ⟨hzm, hzr⟩ := entryOf_who hf hs' hz
    have := nodup_rid hs'.nd hzm hy (hs'.one z hzm y hy _ hzr h1)
    subst this
    exact ⟨z, hz, h2, h3, h4⟩
  rcases enqR_spec cfg s.answers s.tab ⟨m, e⟩ l.ch l.v with ⟨y, hy, -⟩ | ⟨-, he1, he2, -⟩
  · rw [hy] at hn; cases hn
  rcases enq_spec s.tab ⟨m, e⟩ l.ch l.v with
    ⟨y, hy, hc, hil, hv, hq⟩ | ⟨y, hy, hc, hil, hv, hq⟩ | hq
  · left
    refine found (whoF y.rid ⟨m, e⟩ y) ?_ ?_ ?_ ?_ ?_
    · rw [ht, he1, hq]; exact List.mem_map_of_mem hy
    · simp [whoF]
    · simp [whoF, hc]
    · simp [whoF, hv]
    · simp [whoF, hil]
  · right
    refine ⟨?_, y, hy, hc, hil, hv⟩
    exact hd (by rw [he2, hq])
  · left
    refine found ⟨⟨m, e⟩, l.ch, l.v, .queued, [⟨m, e⟩], []⟩ ?_ (by simp) rfl rfl rfl
    rw [ht, he1, hq]; simp

end Upstream
