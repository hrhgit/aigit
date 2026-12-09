import AigitFormal.Upstream.ReachesStep

/-!
# (g) Withdrawing a request; stale writes

The core keeps every request that got an entry (`asked`). Canceling a request withdraws only
that request (`if_request`, `mark_withdrawn`); the entry is canceled only when every requester
has withdrawn and it has not started (`check_cancel`).

* `withdraw_keeps_others`: a cancel by one request leaves every other requester that has not
  withdrawn on its entry, in the same state: the entry another machine asked for is not taken
  from it (`CounterCancel.merged_cancel_keeps_other`). `withdraw_last_cancels`: the last one
  out cancels it. `cancel_keeps_others` is the same for every client step that cancels
  (`askCancel`, `replace`, phase A).
* `cancel_ends_request`: a cancel the server answered as done leaves the request active
  nowhere (not in line, or withdrawn).
* `stale_alarm_clear_refused`: a write (a `client_alarms` among them) that waited past a newer
  `hello` of its machine is refused by the session check, and never written.

* `refused_lt_iff`, `refused_ne_iff`: what the session check lets through. With `<` (the code),
  a write whose number is not below its machine's session; after `server.db` is lost numbers
  start at 1 again, so an older connection's bigger number passes
  (`CounterCancel.stale_alarm_after_loss_lt`). With `≠` (upwire3, `Cfg.sessNe`), only the
  current number; an older connection that got the same number after the loss passes
  (`stale_alarm_after_loss_ne_equal`, README 25).

`no_unwanted_landing` (a request `pre-land` let go is never landed) holds after upfence:
`Unwanted.lean`.
-/

set_option linter.unusedSimpArgs false

namespace Upstream

/-- Another requester `r'` keeps its place on its entry `y` when request `r` withdraws from
entry `y0` (any entry): the entry is there with the same id and state, `r'` among its requesters
and not withdrawn. -/
theorem withdraw_keeps_others {tab : List SEnt} (hnd : (tab.map (·.rid)).Nodup) {y0 y : SEnt}
    (hy0 : y0 ∈ tab) (hy : y ∈ tab) {r r' : Rid} (h1 : r' ∈ y.who) (h2 : r' ≠ r)
    (h3 : r' ∉ y.wd) {t : List SEnt} (ht : withdraw tab y0 r = .done t) :
    ∃ z ∈ t, z.rid = y.rid ∧ z.st = y.st ∧ r' ∈ z.who ∧ r' ∉ z.wd := by
  rcases withdraw_spec tab y0 r with ⟨h, -⟩ | ⟨h, -⟩ | ⟨h, -⟩ <;> rw [h] at ht <;> cases ht
  · exact ⟨y, hy, rfl, rfl, h1, h3⟩
  · refine ⟨wdrawF y0.rid r (!others y0 r) y, List.mem_map_of_mem hy, ?_⟩
    unfold wdrawF; split
    · next hc =>
      have e : y0 = y := nodup_rid hnd hy0 hy hc.1.symm
      subst e
      have ho : others y0 r = true :=
        List.any_eq_true.2 ⟨r', h1, by simp [h2, h3]⟩
      simp only [ho, Bool.not_true, Bool.false_eq_true, ite_false]
      exact ⟨by simp, by simp, by simpa using h1, by simp [h3, h2]⟩
    · exact ⟨rfl, rfl, h1, h3⟩

/-- When no other requester is left, withdrawing cancels the queued entry. -/
theorem withdraw_last_cancels {tab : List SEnt} {y : SEnt} {r : Rid} (hq : y.st = .queued)
    (hw : r ∉ y.wd) (ho : others y r = false) :
    withdraw tab y r = .done (wdraw tab y.rid r true) := by
  unfold withdraw; simp [hq, hw, ho]

/-- A cancel the server answered as done leaves request `r` active nowhere. -/
theorem cancel_ends_request {cfg : Cfg} (hf : cfg.firstOnly = false) {s : St} (hs : InvW s)
    {r : Rid} (h : (cancelNet cfg s r).2 = false) : active cfg (cancelNet cfg s r).1 r = none := by
  unfold active; rw [List.find?_eq_none]
  intro z hz hp
  simp only [Bool.and_eq_true, Bool.not_eq_true', List.contains_eq_mem, decide_eq_false_iff_not,
    holds, hf, Bool.false_eq_true, ite_false] at hp
  obtain ⟨⟨hzr, hzl⟩, hzw⟩ := hp
  have hzr' : r ∈ z.who := by simpa using hzr
  unfold cancelNet at h hz
  split at hz
  · next hn => exact entryOf_none_who hf hn z hz hzr'
  · next y hy =>
    obtain ⟨hym, hry⟩ := entryOf_who hf hs hy
    split at hz
    · next t ht =>
      rcases withdraw_spec s.tab y r with ⟨h', -⟩ | ⟨h', ha, hb, hc⟩ | ⟨h', hq, -⟩ <;>
        rw [h'] at ht <;> cases ht
      · have e : z = y := nodup_rid hs.nd hz hym (hs.one z hz y hym r hzr' hry)
        subst e
        rcases hc with hc | hc
        · cases hst : z.st <;> simp_all [SSt.inLine]
        · exact hzw hc
      · obtain ⟨z0, hz0, rfl⟩ := List.mem_map.1 hz
        have hr0 : r ∈ z0.who := by split at hzr' <;> simpa using hzr'
        have e : z0 = y := nodup_rid hs.nd hz0 hym (hs.one z0 hz0 y hym r hr0 hry)
        subst e
        split at hzw
        · exact hzw (by simp)
        · next hn => exact hn ⟨rfl, hq⟩
    · next hl => rw [hy] at h; dsimp only at h; rw [hl] at h; cases h

/-- The table after a client step that cancels request `⟨m, e⟩`: unchanged, `cancelNet`'s, or a
`withdraw` of an entry the request got. -/
theorem cancel_tab {cfg : Cfg} (hf : cfg.firstOnly = false) {s : St} (hs : InvW s) {m e : Nat}
    {a : Act} (ha : (∃ reach got, a = .askCancel m e reach got) ∨
      (∃ v reach got, a = .replace m e v reach got) ∨ (∃ got, a = .phA m e got) ∨
      (∃ got, a = .askRace m e got)) :
    (step cfg s a).tab = s.tab ∨ (step cfg s a).tab = (cancelNet cfg s ⟨m, e⟩).1 ∨
      ∃ y ∈ s.tab, (⟨m, e⟩ : Rid) ∈ y.who ∧ withdraw s.tab y ⟨m, e⟩ = .done (step cfg s a).tab := by
  have ofAsk : ∀ reach got, (cancelAsk cfg s m e reach got).1.tab = s.tab ∨
      (cancelAsk cfg s m e reach got).1.tab = (cancelNet cfg s ⟨m, e⟩).1 := fun reach got => by
    obtain ⟨_, _, _, _, _, _, h, ht, -⟩ := cancelAsk_shape cfg s m e reach got
    rw [h]; exact ht
  have ofA : ∀ y got, y ∈ s.tab → (⟨m, e⟩ : Rid) ∈ y.who → (cancelA cfg s m e y got).tab = s.tab ∨
      (cancelA cfg s m e y got).tab = (cancelNet cfg s ⟨m, e⟩).1 ∨
      ∃ y' ∈ s.tab, (⟨m, e⟩ : Rid) ∈ y'.who ∧
        withdraw s.tab y' ⟨m, e⟩ = .done (cancelA cfg s m e y got).tab := by
    intro y got hy hr
    obtain ⟨_, _, _, _, _, h, ht, -⟩ := cancelA_shape cfg s m e y got
    rw [h]; rcases ht with ht | ⟨t, ht, rfl⟩
    · exact Or.inl ht
    · exact Or.inr (Or.inr ⟨y, hy, hr, ht⟩)
  rcases ha with ⟨reach, got, rfl⟩ | ⟨v, reach, got, rfl⟩ | ⟨got, rfl⟩ | ⟨got, rfl⟩
  · rcases ofAsk reach got with h | h
    · exact Or.inl h
    · exact Or.inr (Or.inl h)
  · simp only [step]; split
    · split
      · split
        · next s1 hs1 =>
          have := ofAsk reach got; rw [hs1] at this
          rcases this with h | h
          · exact Or.inl h
          · exact Or.inr (Or.inl h)
        · next s1 hs1 =>
          have := ofAsk reach got; rw [hs1] at this
          rcases this with h | h
          · exact Or.inl h
          · exact Or.inr (Or.inl h)
      · exact Or.inl rfl
    · exact Or.inl rfl
  · simp only [step]; split
    · split
      · next y hy =>
        obtain ⟨hym, hry, -, -⟩ := active_who hf hy
        split
        · exact ofA y got hym hry
        · exact Or.inl rfl
      · split
        · split
          · exact Or.inl rfl
          · split
            · split <;> simp
            · next y hy =>
              obtain ⟨hym, hry⟩ := entryOf_who hf hs hy
              exact ofA y got hym hry
        · exact Or.inl rfl
    · exact Or.inl rfl
  · obtain ⟨_, _, _, _, _, _, h, ht, -⟩ := askRace_shape cfg s m e got
    rw [h]; rcases ht with ht | ht
    · exact Or.inl ht
    · exact Or.inr (Or.inl ht)

/-- Every client step that cancels request `r = ⟨m, e⟩` leaves each other requester that had
not withdrawn on its entry, in the same state. -/
theorem cancel_keeps_others {cfg : Cfg} (hf : cfg.firstOnly = false) {s : St} (hr : Reach cfg s)
    {m e : Nat} {a : Act} (ha : (∃ reach got, a = .askCancel m e reach got) ∨
      (∃ v reach got, a = .replace m e v reach got) ∨ (∃ got, a = .phA m e got) ∨
      (∃ got, a = .askRace m e got))
    {y : SEnt} (hy : y ∈ s.tab) {r' : Rid} (h1 : r' ∈ y.who) (h2 : r' ≠ ⟨m, e⟩)
    (h3 : r' ∉ y.wd) :
    ∃ z ∈ (step cfg s a).tab, z.rid = y.rid ∧ z.st = y.st ∧ r' ∈ z.who ∧ r' ∉ z.wd := by
  have hs := invW_reach hf hr
  rcases cancel_tab hf hs ha with h | h | ⟨y0, hy0, -, ht⟩
  · rw [h]; exact ⟨y, hy, rfl, rfl, h1, h3⟩
  · rw [h]; unfold cancelNet; split
    · exact ⟨y, hy, rfl, rfl, h1, h3⟩
    · next y0 hy0 =>
      split
      · next t ht =>
        exact withdraw_keeps_others hs.nd (entryOf_some hy0).1 hy h1 h2 h3 ht
      · exact ⟨y, hy, rfl, rfl, h1, h3⟩
  · exact withdraw_keeps_others hs.nd hy0 hy h1 h2 h3 ht

/-- A write that waited past a newer `hello` of its machine is refused by the session check and
never written: a `client_alarms` clearing the alarms from before that `hello` does not clear
alarms raised since (`CounterCancel.alarm_clear_wipes_new_alarm`: one that passed the check
before the `hello` still can). -/
theorem stale_alarm_clear_refused {cfg : Cfg} (hn : cfg.noSession = false) (s : St) (k : Nat)
    {f : Fly} (hf : s.fly[k]? = some f) (hok : f.ok = false) (hep : f.ep < s.ep f.m) :
    (step cfg s (.checkFly k)).fly = s.fly.eraseIdx k := by
  have : refused cfg s f = true := by
    simp only [refused, hn, Bool.not_false, Bool.true_and, Bool.or_eq_true, beq_iff_eq]
    right; split
    · simp; omega
    · simpa using hep
  simp [step, hf, hok, this]

/-- The session check of the code (`<`) lets a write through exactly when its machine has a
session and the write's number is not below it. -/
theorem refused_lt_iff {cfg : Cfg} (hn : cfg.noSession = false) (hne : cfg.sessNe = false)
    (s : St) (f : Fly) : refused cfg s f = false ↔ s.ep f.m ≠ 0 ∧ s.ep f.m ≤ f.ep := by
  simp only [refused, hn, hne, Bool.not_false, Bool.true_and, Bool.false_eq_true, ite_false,
    Bool.or_eq_false_iff, beq_eq_false_iff_ne, decide_eq_false_iff_not, Nat.not_lt]

/-- With `≠` (upwire3) it lets a write through exactly when its number is the machine's session. -/
theorem refused_ne_iff {cfg : Cfg} (hn : cfg.noSession = false) (hne : cfg.sessNe = true)
    (s : St) (f : Fly) : refused cfg s f = false ↔ s.ep f.m ≠ 0 ∧ f.ep = s.ep f.m := by
  simp only [refused, hn, hne, Bool.not_false, Bool.true_and, ite_true, Bool.or_eq_false_iff,
    beq_eq_false_iff_ne, bne_eq_false_iff_eq]

end Upstream
