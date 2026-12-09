import AigitFormal.Upstream.Unwanted

/-!
# (h) `withdrawn_requests` is final; upreq2's denial `canceled`

* `withdrawn_never_requester`: a request in `withdrawn_requests` is never among an entry's
  requesters, under every `Cfg` but `firstOnly`: `serve` killed past the check (`kill`), no
  write lock (`noLock`), `server.db` lost (`srvLoss`). The core refuses its `enqueue`
  (`asked::lookup`), so an orphan write of it is refused too; only a request canceled without
  reaching the server is not covered (`CounterCancel.orphan_lands_after_*`, README 24).
* `Ended s r`: the server ended request `r` for good: it is in `withdrawn_requests` or among an
  entry's requesters, and on every entry in line or landed it has withdrawn. `ended_keep`: every
  step keeps it, under every `Cfg` but `firstOnly`.
* `canceled_denial_ended` (upreq2; `Cfg.envCancel` puts back the process that canceled at
  once): the sync writes the denial `canceled` for a request the server `Ended`, or for one the
  server never got (`Unseen`: phase B's local cancel of a wanted cancel), every send of it on
  its way stale. The denial never holds back a request that could land (`no_unwanted_landing`).
  When `dbLoss` drops it, an `Ended` request stays so: `cancel_redone`, the next phase C (it has
  an entry) or phase B (it has none, the version not landed on the server) ends the local entry
  or writes a denial again. An `Unseen` one is sent again (`deny_cancel_lost_unseen`, README 26).
-/

set_option linter.unusedSimpArgs false

namespace Upstream

/-! ## `withdrawn_requests` -/

theorem cancelW_new {cfg : Cfg} {s : St} {r x : Rid} (h : x ∈ cancelW cfg s r) :
    x ∈ s.wdn ∨ (x = r ∧ entryOf cfg s.tab s.answers r = none) := by
  unfold cancelW at h; split at h
  · next hc =>
    rcases List.mem_append.1 h with h | h
    · exact Or.inl h
    · simp only [List.mem_singleton] at h; subst h
      simp only [Bool.and_eq_true, Bool.not_eq_true', Option.isNone_iff_eq_none] at hc
      exact Or.inr ⟨rfl, hc.2⟩
  · exact Or.inl h

/-- What a step adds to `withdrawn_requests`: a request the core does not find, the table left
as it was. -/
def WdnNew (cfg : Cfg) (s s' : St) : Prop :=
  ∀ x ∈ s'.wdn, x ∈ s.wdn ∨ (entryOf cfg s.tab s.answers x = none ∧ s'.tab = s.tab)

theorem wdnNew_same {cfg : Cfg} {s s' : St} (h : s'.wdn = s.wdn) : WdnNew cfg s s' :=
  fun _ hx => Or.inl (h ▸ hx)

theorem wdnNew_cancelW {cfg : Cfg} {s s' : St} {r : Rid} (h : s'.wdn = cancelW cfg s r)
    (ht : entryOf cfg s.tab s.answers r = none → s'.tab = s.tab) : WdnNew cfg s s' := fun x hx => by
  rw [h] at hx
  rcases cancelW_new hx with hx | ⟨rfl, hn⟩
  · exact Or.inl hx
  · exact Or.inr ⟨hn, ht hn⟩

theorem cancelNet_none {cfg : Cfg} {s : St} {r : Rid} (hn : entryOf cfg s.tab s.answers r = none) :
    (cancelNet cfg s r).1 = s.tab := by unfold cancelNet; rw [hn]

theorem cancelSrv_wdnNew (cfg : Cfg) (s : St) (m e : Nat) (reach got : Bool) :
    WdnNew cfg s (cancelSrv cfg s m e reach got).1 := by
  unfold cancelSrv; split
  · exact wdnNew_same rfl
  · split
    · exact wdnNew_cancelW rfl cancelNet_none
    · split
      · exact wdnNew_same rfl
      · exact wdnNew_cancelW rfl cancelNet_none

theorem cancelAsk_wdnNew (cfg : Cfg) (s : St) (m e : Nat) (reach got : Bool) :
    WdnNew cfg s (cancelAsk cfg s m e reach got).1 := by
  unfold cancelAsk; split
  · split
    · split
      · exact wdnNew_same rfl
      · exact cancelSrv_wdnNew cfg s m e reach got
    · exact wdnNew_same rfl
  · exact wdnNew_same rfl

theorem wdnNew_step (cfg : Cfg) (s : St) (a : Act) : WdnNew cfg s (step cfg s a) := by
  cases a with
  | askCancel m e reach got => exact cancelAsk_wdnNew cfg s m e reach got
  | askRace m e got =>
    simp only [step]; split
    · split
      · exact cancelSrv_wdnNew cfg s m e true got
      · exact wdnNew_same rfl
    · exact wdnNew_same rfl
  | replace m e v reach got =>
    simp only [step]; split
    · split
      · have h1 := cancelAsk_wdnNew cfg s m e reach got
        split
        · next s1 hs1 => rw [hs1] at h1; exact h1
        · next s1 hs1 => rw [hs1] at h1; exact h1
      · exact wdnNew_same rfl
    · exact wdnNew_same rfl
  | phA m e got =>
    simp only [step]; (repeat' split) <;>
      first
      | exact wdnNew_same rfl
      | exact wdnNew_same (cancelA_wdn ..)
      | exact wdnNew_cancelW (endL_wdn ..) fun _ => endL_tab ..
      | exact wdnNew_cancelW rfl fun _ => rfl
  | _ =>
    simp only [step]; (repeat' split) <;>
      first
      | exact wdnNew_same rfl
      | exact wdnNew_same (endL_wdn ..)
      | exact wdnNew_same (commitF_wdn ..)

/-- A request in `withdrawn_requests` is never among an entry's requesters. -/
theorem withdrawn_never_requester {cfg : Cfg} (hf : cfg.firstOnly = false) {s : St}
    (hr : Reach cfg s) : ∀ x ∈ s.wdn, ∀ y ∈ s.tab, x ∉ y.who := by
  induction hr with
  | init => simp [St.init]
  | @step s a _ ih =>
    intro x hx z hz hxz
    rcases wdnNew_step cfg s a x hx with hx | ⟨hn, ht⟩
    · rcases track_step cfg s a hz hxz with ⟨y, hy, hxy, -⟩ | ⟨hw, -⟩
      · exact ih x hx y hy hxy
      · exact hw hx
    · rw [ht] at hz; exact entryOf_none_who hf hn z hz hxz

/-! ## Ended on the server -/

def Ended (s : St) (r : Rid) : Prop :=
  (∀ y ∈ s.tab, r ∈ y.who → (y.st.inLine = true ∨ y.st = .landed) → r ∈ y.wd) ∧
    (r ∈ s.wdn ∨ ∃ y ∈ s.tab, r ∈ y.who)

theorem Ended.out {s : St} {r : Rid} (h : Ended s r) : Out s.tab r :=
  fun y hy hr hl => h.1 y hy hr (Or.inl hl)

theorem Ended.congr {s s' : St} {r : Rid} (h : Ended s r) (h1 : s'.tab = s.tab)
    (h2 : s'.wdn = s.wdn) : Ended s' r := by
  unfold Ended; rw [h1, h2]; exact h

theorem ended_keep {cfg : Cfg} (hf : cfg.firstOnly = false) (s : St) (a : Act) {r : Rid}
    (h : Ended s r) : Ended (step cfg s a) r := by
  have hns : ¬ Src cfg s a r := by
    rintro ⟨hw, hn, -⟩
    rcases h.2 with h' | ⟨y, hy, hry⟩
    · exact hw h'
    · exact entryOf_none_who hf hn y hy hry
  refine ⟨fun z hz hr hl => ?_, ?_⟩
  · rcases track_step cfg s a hz hr with ⟨y, hy, hry, hyl, hwd, hst⟩ | hsrc
    · apply hwd r; apply h.1 y hy hry
      rcases hl with hl | hl
      · exact Or.inl (hyl hl)
      · cases hy' : y.st.inLine
        · rw [hst hy'] at hl; exact Or.inr hl
        · exact Or.inl rfl
    · exact absurd hsrc hns
  · rcases h.2 with hw | ⟨y, hy, hry⟩
    · exact Or.inl (wdn_step cfg s a hw)
    · obtain ⟨z, hz, -, hrz⟩ := who_step (cfg := cfg) hy hry a
      exact Or.inr ⟨z, hz, hrz⟩

/-- A request no entry has, in `withdrawn_requests`. -/
theorem ended_wdn {s : St} {r : Rid} (hn : ∀ y ∈ s.tab, r ∉ y.who) (hw : r ∈ s.wdn) : Ended s r :=
  ⟨fun y hy hr => absurd hr (hn y hy), Or.inl hw⟩

/-- A request with an entry it withdrew from, or that is out of line and not landed. -/
theorem ended_entry {s : St} (hs : InvW s) {r : Rid} {y : SEnt} (hy : y ∈ s.tab) (hr : r ∈ y.who)
    (hl : (y.st.inLine = true ∨ y.st = .landed) → r ∈ y.wd) : Ended s r := by
  refine ⟨fun z hz hrz hzl => ?_, Or.inr ⟨y, hy, hr⟩⟩
  have e : z = y := nodup_rid hs.nd hz hy (hs.one z hz y hy r hrz hr)
  subst e; exact hl hzl

theorem withdraw_ended {s : St} (hs : InvW s) {y : SEnt} (hy : y ∈ s.tab) {r : Rid}
    (hr : r ∈ y.who) {t : List SEnt} (ht : withdraw s.tab y r = .done t) (s' : St)
    (h1 : s'.tab = t) (h2 : s'.wdn = s.wdn) : Ended s' r := by
  rcases withdraw_spec s.tab y r with ⟨h, -⟩ | ⟨h, ha, hb, hc⟩ | ⟨h, hq, -⟩ <;> rw [h] at ht <;>
    cases ht
  · refine (ended_entry hs hy hr fun hl => ?_).congr h1 h2
    rcases hc with hc | hc
    · cases hst : y.st <;> simp_all [SSt.inLine]
    · exact hc
  · refine ⟨fun z hz hrz _ => ?_, Or.inr ⟨wdrawF y.rid r (!others y r) y, ?_, ?_⟩⟩
    · rw [h1] at hz
      obtain ⟨z0, hz0, rfl⟩ := List.mem_map.1 hz
      have hr0 : r ∈ z0.who := by split at hrz <;> exact hrz
      have e : z0 = y := nodup_rid hs.nd hz0 hy (hs.one z0 hz0 y hy r hr0 hr)
      subst e; simp [hq]
    · rw [h1]; exact List.mem_map_of_mem hy
    · rw [(moves_wdraw y.rid r _).2.2.2.1]; exact hr

/-! ## The denial `canceled` -/

/-- No entry has request `r`: the server never got it. -/
def Unseen (s : St) (r : Rid) : Prop := ∀ y ∈ s.tab, r ∉ y.who

/-- What a step adds as a denial `canceled` is `Ended` after it, or `Unseen` (phase B's local
cancel of a wanted cancel). -/
def NewEnd (s s' : St) : Prop :=
  ∀ r : Rid, s'.den r.m r.e = some .canceled → s.den r.m r.e = some .canceled ∨
    Ended s' r ∨ Unseen s' r

theorem newEnd_frame {s s' : St} (h : s'.den = s.den) : NewEnd s s' := fun _ hd => Or.inl (h ▸ hd)

theorem newEnd_setN {s s' : St} {m e : Nat} {o : Option Why} (h : s'.den = setN s m e o)
    (ho : o ≠ some .canceled) : NewEnd s s' := fun r hd => by
  rw [h, setN_apply] at hd; split at hd
  · exact absurd hd ho
  · exact Or.inl hd

theorem newEnd_endL {cfg : Cfg} {s s1 : St} {m e : Nat} (h1 : s1.den = s.den)
    (he : Ended s1 ⟨m, e⟩ ∨ Unseen s1 ⟨m, e⟩) : NewEnd s (endL cfg s1 m e) := fun r hd => by
  obtain ⟨lq, den, hl, -, hden⟩ := endL_shape cfg s1 m e
  have he' : Ended (endL cfg s1 m e) ⟨m, e⟩ ∨ Unseen (endL cfg s1 m e) ⟨m, e⟩ := by
    rcases he with he | he
    · exact Or.inl (he.congr (endL_tab ..) (endL_wdn ..))
    · right; unfold Unseen; rw [endL_tab]; exact he
  rw [hl] at hd he'; dsimp only at hd
  rw [hl]
  rcases hden with rfl | rfl
  · exact Or.inl (h1 ▸ hd)
  · rw [setN_apply] at hd; split at hd
    · next hme => cases r; simp only at hme; obtain ⟨rfl, rfl⟩ := hme; exact Or.inr he'
    · exact Or.inl (h1 ▸ hd)

theorem cancelA_newEnd {cfg : Cfg} {s : St} (hs : InvW s) {m e : Nat} {y : SEnt}
    (hy : y ∈ s.tab) (hr : (⟨m, e⟩ : Rid) ∈ y.who) (got : Bool) :
    NewEnd s (cancelA cfg s m e y got) := by
  unfold cancelA; split
  · next t ht =>
    split
    · unfold cancelDone; simp only [Bool.false_eq_true, ite_false]
      split
      · split
        · exact newEnd_endL rfl (Or.inl (withdraw_ended hs hy hr ht _ rfl rfl))
        · exact newEnd_frame rfl
      · exact newEnd_frame rfl
    · exact newEnd_frame rfl
  · split
    · unfold cancelDone; simp only [ite_true]; exact newEnd_frame rfl
    · exact newEnd_frame rfl

theorem newEnd_step {cfg : Cfg} (hf : cfg.firstOnly = false) (hfe : cfg.noFence = false) {s : St}
    (hs : InvW s) (a : Act) : NewEnd s (step cfg s a) := by
  cases a with
  | askCancel m e reach got =>
    obtain ⟨_, _, _, _, _, _, h, -⟩ := cancelAsk_shape cfg s m e reach got
    exact newEnd_frame (by simp only [step, h])
  | askRace m e got =>
    obtain ⟨_, _, _, _, _, _, h, -⟩ := askRace_shape cfg s m e got
    exact newEnd_frame (by rw [h])
  | replace m e v reach got =>
    obtain ⟨_, _, _, _, _, _, h, -⟩ := cancelAsk_shape cfg s m e reach got
    simp only [step]; split
    · split
      · split
        · next s1 hs1 => rw [hs1] at h; exact newEnd_frame (by have h' : s1 = _ := h; rw [h'])
        · next s1 hs1 => rw [hs1] at h; exact newEnd_frame (by have h' : s1 = _ := h; rw [h'])
      · exact newEnd_frame rfl
    · exact newEnd_frame rfl
  | phA m e got =>
    simp only [step]; split
    · split
      · next y hy =>
        obtain ⟨hym, hry, -, -⟩ := active_who hf hy
        split
        · exact cancelA_newEnd hs hym hry got
        · exact newEnd_frame rfl
      · split
        · split
          · exact newEnd_frame rfl
          · split
            · next hn =>
              split
              · refine newEnd_endL rfl (Or.inl (ended_wdn (entryOf_none_who hf hn) ?_))
                show _ ∈ cancelW cfg s _
                unfold cancelW; simp [hfe, hn]
              · exact newEnd_frame rfl
            · next y hy =>
              obtain ⟨hym, hry⟩ := entryOf_who hf hs hy
              exact cancelA_newEnd hs hym hry got
        · exact newEnd_frame rfl
    · exact newEnd_frame rfl
  | phB m e got =>
    simp only [step]; split
    · split
      · next hg =>
        have hno := entryOf_none_who hf hg.2.2.1
        split
        · exact newEnd_endL rfl (Or.inr hno)
        · split
          · exact newEnd_frame rfl
          · split
            · exact newEnd_setN rfl (by simp)
            · exact newEnd_frame rfl
          · next heq =>
            split
            · exact newEnd_endL rfl (Or.inl (ended_wdn hno (enqR_withdrawn (by rw [heq]))))
            · exact newEnd_frame rfl
      · exact newEnd_frame rfl
    · exact newEnd_frame rfl
  | phC m e =>
    simp only [step]; split
    · split
      · exact newEnd_setN rfl (by simp)
      · split
        · exact newEnd_frame rfl
        · next y hy =>
          obtain ⟨hym, hry⟩ := entryOf_who hf hs hy
          split
          · next hc =>
            refine newEnd_endL rfl (Or.inl (ended_entry hs hym hry fun hl => ?_))
            rcases hc with h | h | h
            · exact h
            · rw [h] at hl; simp [SSt.inLine] at hl
            · rw [h] at hl; simp [SSt.inLine] at hl
          · split
            · exact newEnd_setN rfl (by simp)
            · split
              · exact newEnd_setN rfl (by simp)
              · split
                · exact newEnd_setN rfl (by simp)
                · exact newEnd_frame rfl
    · exact newEnd_frame rfl
  | lose m e w d =>
    simp only [step]; split
    · intro r hd; dsimp only at hd; split at hd
      · rw [setN_apply] at hd; split at hd
        · cases hd
        · exact Or.inl hd
      · exact Or.inl hd
    · exact newEnd_frame rfl
  | _ =>
    simp only [step]; (repeat' split) <;>
      first
      | exact newEnd_frame rfl
      | exact newEnd_frame (commitF_den ..)

/-- A request with the denial `canceled` stays `Unseen`: nothing puts it in line. -/
theorem unseen_keep {cfg : Cfg} (hc : Fenced cfg) {s : St} (hu : InvU s) (a : Act) {r : Rid}
    (hm : Marked s r) (h : Unseen s r) : Unseen (step cfg s a) r := by
  intro z hz hr
  rcases track_step cfg s a hz hr with ⟨y, hy, hry, -⟩ | hsrc
  · exact h y hy hry
  · exact not_src hc hu.fly a hm (hu.safe r hm) hsrc

/-- The sync writes the denial `canceled` for a request the server ended, or one the server
never got (phase B's local cancel of a wanted cancel); then every send of it on its way is of an
older session. -/
theorem canceled_denial_ended {cfg : Cfg} (hc : Fenced cfg) {s : St} (hr : Reach cfg s) {r : Rid}
    (hd : s.den r.m r.e = some .canceled) :
    Ended s r ∨ (Unseen s r ∧ r ∉ s.wdn ∧ Stale s r) := by
  have key : ∀ {s : St}, Reach cfg s → ∀ {r : Rid}, s.den r.m r.e = some .canceled →
      Ended s r ∨ Unseen s r := by
    intro s hr
    induction hr with
    | init => intro r hd; simp [St.init] at hd
    | @step s a hr ih =>
      intro r hd
      rcases newEnd_step hc.first hc.fence (invW_reach hc.first hr) a r hd with hd | h
      · have hm : Marked s r := Or.inr (by simp [hd])
        rcases ih hd with h | h
        · exact Or.inl (ended_keep hc.first s a h)
        · exact Or.inr (unseen_keep hc (invU_reach hc hr) a hm h)
      · exact h
  rcases key hr hd with h | h
  · exact Or.inl h
  · by_cases hw : r ∈ s.wdn
    · exact Or.inl (ended_wdn h hw)
    · right; refine ⟨h, hw, ?_⟩
      rcases ((invU_reach hc hr).safe r (Or.inr (by simp [hd]))).2 with h' | ⟨y, hy, hry⟩ | h'
      · exact absurd h' hw
      · exact absurd hry (h y hy)
      · exact h'

/-- After the denial `canceled` is lost, the request stays ended, and the next phase C (it has
an entry) or phase B (it has none, the version not landed on the server) marks it again. -/
theorem cancel_redone {cfg : Cfg} (hf : cfg.firstOnly = false) {s : St} (hs : InvW s) {m e : Nat}
    (h : Ended s ⟨m, e⟩) {l : LEnt} (hl : s.lq m e = some l) (hw : l.st = .waiting)
    (hd : s.den m e = none) :
    (entryOf cfg s.tab s.answers ⟨m, e⟩ ≠ none ∧ Marked (step cfg s (.phC m e)) ⟨m, e⟩) ∨
    (entryOf cfg s.tab s.answers ⟨m, e⟩ = none ∧ landedIn s.main l.v = false →
      Marked (step cfg s (.phB m e true)) ⟨m, e⟩) := by
  have endM : ∀ s1 : St, s1.lq m e = some l → Marked (endL cfg s1 m e) ⟨m, e⟩ := by
    intro s1 h1
    unfold endL; split
    · left; refine ⟨{ l with st := .canceled }, ?_, Or.inl rfl⟩
      show cancelL s1 m e m e = _
      rw [cancelL_apply]; simp [h1]
    · right; simp [setN_apply]
  cases hn : entryOf cfg s.tab s.answers ⟨m, e⟩ with
  | some y =>
    left; refine ⟨by simp, ?_⟩
    obtain ⟨hym, hry⟩ := entryOf_who hf hs hn
    have hwd := h.1 y hym hry
    simp only [step, hl, hw, hn]
    by_cases h1 : (⟨m, e⟩ : Rid) ∈ y.wd ∨ y.st = .gone ∨ y.st = .canceled
    · simp only [ne_eq, not_true_eq_false, ite_false, h1, ite_true]; exact endM s hl
    · simp only [ne_eq, not_true_eq_false, ite_false, h1]
      have hy : y.st = .rejected ∨ y.st = .noop := by
        cases hst : y.st <;> simp_all [SSt.inLine]
      rcases hy with hy | hy <;> simp [hy] <;> right <;> simp [setN_apply]
  | none =>
    right; intro ⟨_, hland⟩
    have hwd : (⟨m, e⟩ : Rid) ∈ s.wdn := by
      rcases h.2 with h' | ⟨y, hy, hry⟩
      · exact h'
      · exact absurd hry (entryOf_none_who hf hn y hy)
    have ha : active cfg s.tab ⟨m, e⟩ = none := by
      cases ha : active cfg s.tab ⟨m, e⟩ with
      | none => rfl
      | some y =>
        obtain ⟨hym, hry, -, -⟩ := active_who hf ha
        exact absurd hry (entryOf_none_who hf hn y hym)
    have hq : (enqR cfg s.wdn s.answers s.tab ⟨m, e⟩ l.ch l.v) = (s.tab, .withdrawn, s.answers) := by
      unfold enqR; simp [hn, hwd]
    simp only [step, hl, hw, ha, hn, hland, hd, hq]
    cases hwant : s.want m e
    · simp only [Bool.false_eq_true, ite_false]
      simp; exact endM _ hl
    · simp; exact endM _ hl

end Upstream
