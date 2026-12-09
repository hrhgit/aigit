import AigitFormal.Upstream.Tab

/-!
# How one step changes the server's queue table

`tab_step`: a step leaves the table alone, moves some entries out of line or into `landing`
(with a request withdrawing, `wdraw`, among them), or is an `enqueue`. Every result about the
table that does not care who asked reads this instead of the step: an entry out of line never
comes back (`settled_step`, used by `lands_once` and the rewind invariant), and the change's
entries in line stay at most one (`one_queued`).
-/

set_option linter.unusedSimpArgs false

namespace Upstream

/-- The entry request `r` created is out of line for good. -/
def Settled (tab : List SEnt) (r : Rid) : Prop := ∃ y, findR tab r = some y ∧ y.st.inLine = false

theorem Settled.tab {tab : List SEnt} {r : Rid} (h : Settled tab r) (f : SEnt → SEnt)
    (hf : ∀ y, (f y).rid = y.rid) (hq : ∀ y, y.st.inLine = false → (f y).st.inLine = false)
    (t : List SEnt) : Settled (tab.map f ++ t) r := by
  obtain ⟨y, hy, hn⟩ := h
  refine ⟨f y, ?_, hq y hn⟩
  apply findR_append; rw [findR_map f hf, hy]; rfl

/-- A server step that moves some entries in line to another state; withdrawals only grow. -/
def Moves (f : SEnt → SEnt) : Prop :=
  (∀ y, (f y).rid = y.rid ∧ (f y).ch = y.ch) ∧ (∀ y, (f y).st = .queued → y.st = .queued) ∧
  (∀ y, y.st.inLine = false → (f y).st = y.st) ∧ (∀ y, (f y).who = y.who) ∧
  (∀ y, ∀ x ∈ y.wd, x ∈ (f y).wd)

theorem moves_if (g : SEnt → Prop) [DecidablePred g] (st : SSt) (hst : st ≠ .queued)
    (hg : ∀ y, g y → y.st.inLine = true) :
    Moves fun y => if g y then { y with st := st } else y := by
  refine ⟨fun y => by by_cases h : g y <;> simp [h], fun y hy => ?_, fun y hy => ?_,
    fun y => by by_cases h : g y <;> simp [h], fun y x hx => by by_cases h : g y <;> simp [h, hx]⟩
  · by_cases h : g y
    · simp only [h, ite_true] at hy; exact absurd hy hst
    · simp only [h, ite_false] at hy; exact hy
  · by_cases h : g y
    · rw [hg y h] at hy; cases hy
    · simp only [h, ite_false]

theorem moves_mark (r : Rid) (st : SSt) (hst : st ≠ .queued) :
    Moves fun y => if y.rid = r ∧ y.st.inLine then { y with st := st } else y :=
  moves_if _ st hst (fun _ h => h.2)

theorem moves_queued (r : Rid) (st : SSt) (hst : st ≠ .queued) :
    Moves fun y => if y.rid = r ∧ y.st = .queued then { y with st := st } else y :=
  moves_if _ st hst (fun _ h => by rw [h.2]; rfl)

theorem moves_wdraw (i r : Rid) (c : Bool) : Moves (wdrawF i r c) := by
  refine ⟨fun y => by unfold wdrawF; split <;> simp, fun y hy => ?_, fun y hy => ?_,
    fun y => by unfold wdrawF; split <;> rfl, fun y x hx => ?_⟩
  · unfold wdrawF at hy; split at hy
    · next h => exact h.2
    · exact hy
  · unfold wdrawF; split
    · next h => rw [h.2] at hy; cases hy
    · rfl
  · unfold wdrawF; split
    · simp [hx]
    · exact hx

/-- The table after a step, from the one before; an `enqueue` is of a request with `P`. -/
def TabChP (P : Rid → Prop) (tab t : List SEnt) : Prop :=
  t = tab ∨ (∃ f, Moves f ∧ t = tab.map f) ∨ ∃ r ch v, P r ∧ t = (enq tab r ch v).1

abbrev TabCh (tab t : List SEnt) : Prop := TabChP (fun _ => True) tab t

theorem TabChP.weak {P : Rid → Prop} {tab t : List SEnt} (h : TabChP P tab t) : TabCh tab t := by
  rcases h with h | h | ⟨r, ch, v, -, h⟩
  · exact Or.inl h
  · exact Or.inr (Or.inl h)
  · exact Or.inr (Or.inr ⟨r, ch, v, trivial, h⟩)

section
variable {P : Rid → Prop}

theorem tabCh_wdraw (tab : List SEnt) (i r : Rid) (c : Bool) : TabChP P tab (wdraw tab i r c) :=
  Or.inr (Or.inl ⟨_, moves_wdraw i r c, rfl⟩)

theorem tabCh_withdraw {tab t : List SEnt} {y : SEnt} {r : Rid} (h : withdraw tab y r = .done t) :
    TabChP P tab t := by
  rcases withdraw_spec tab y r with ⟨h', -⟩ | ⟨h', -⟩ | ⟨h', -⟩ <;> rw [h'] at h <;> cases h
  · exact Or.inl rfl
  · exact tabCh_wdraw _ _ _ _

theorem tabCh_cancelNet (cfg : Cfg) (s : St) (r : Rid) : TabChP P s.tab (cancelNet cfg s r).1 := by
  rcases cancelNet_tab cfg s r with h | ⟨y, -, -, -, h⟩ <;> rw [h]
  · exact Or.inl rfl
  · exact tabCh_wdraw _ _ _ _

theorem tabCh_enqR (cfg : Cfg) (w : List Rid) (rec : List (Rid × Rid)) (tab : List SEnt) (r : Rid)
    (ch v : Nat) (hP : entryOf cfg tab rec r = none → r ∉ w → P r) :
    TabChP P tab (enqR cfg w rec tab r ch v).1 := by
  rcases enqR_spec cfg w rec tab r ch v with ⟨y, -, he⟩ | ⟨-, -, he⟩ | ⟨h1, h2, he, -⟩ <;> rw [he]
  · exact Or.inl rfl
  · exact Or.inl rfl
  · exact Or.inr (Or.inr ⟨r, ch, v, hP h1 h2, rfl⟩)

theorem tabCh_of_enqR {cfg : Cfg} {w : List Rid} {rec rec' : List (Rid × Rid)} {tab t : List SEnt}
    {r : Rid} {ch v : Nat} {a : Ans} (h : enqR cfg w rec tab r ch v = (t, a, rec'))
    (hP : entryOf cfg tab rec r = none → r ∉ w → P r) : TabChP P tab t := by
  have := tabCh_enqR cfg w rec tab r ch v hP; rw [h] at this; exact this

theorem tabCh_cancelA (cfg : Cfg) (s : St) (m e : Nat) (y : SEnt) (got : Bool) :
    TabChP P s.tab (cancelA cfg s m e y got).tab := by
  obtain ⟨tab, lq, want, late, den, h, htab, -, -⟩ := cancelA_shape cfg s m e y got
  rw [h]; rcases htab with rfl | ⟨t, ht, rfl⟩
  · exact Or.inl rfl
  · exact tabCh_withdraw ht

theorem tabCh_cancelAsk (cfg : Cfg) (s : St) (m e : Nat) (reach got : Bool) :
    TabChP P s.tab (cancelAsk cfg s m e reach got).1.tab := by
  obtain ⟨ep, tab, lq, want, late, wdn, h, htab, -⟩ := cancelAsk_shape cfg s m e reach got
  rw [h]; rcases htab with rfl | rfl
  · exact Or.inl rfl
  · exact tabCh_cancelNet cfg s _

theorem tabCh_askRace (cfg : Cfg) (s : St) (m e : Nat) (got : Bool) :
    TabChP P s.tab (step cfg s (.askRace m e got)).tab := by
  obtain ⟨ep, tab, lq, want, late, wdn, h, htab, -⟩ := askRace_shape cfg s m e got
  rw [h]; rcases htab with rfl | rfl
  · exact Or.inl rfl
  · exact tabCh_cancelNet cfg s _

theorem tabCh_commitF (cfg : Cfg) (s : St) (k : Nat) (f : Fly)
    (hP : ∀ r ch v, f.w = .enq r ch v → entryOf cfg s.tab s.answers r = none → r ∉ s.wdn → P r) :
    TabChP P s.tab (commitF cfg s k f).tab := by
  unfold commitF; split
  · next r ch v hw => exact tabCh_enqR _ _ _ _ _ _ _ (hP r ch v hw)
  · split <;> exact Or.inl rfl

theorem tabCh_endL (cfg : Cfg) (s s' : St) (m e : Nat) (h : s'.tab = s.tab) :
    TabChP P s.tab (endL cfg s' m e).tab := by
  obtain ⟨_, _, he, -⟩ := endL_shape cfg s' m e
  rw [he]; exact Or.inl h

end

/-- Where a request put in line by a step comes from: it was never withdrawn and the core does
not find it; it is phase B's request, its local entry waiting with no denial (or
`Cfg.resendDenied`), or the write of a late send that passes the check now, or that passed it
before (`commitFly`). -/
def Src (cfg : Cfg) (s : St) (a : Act) (r : Rid) : Prop :=
  r ∉ s.wdn ∧ entryOf cfg s.tab s.answers r = none ∧
  ((∃ got, a = .phB r.m r.e got ∧ (∃ l, s.lq r.m r.e = some l ∧ l.st = .waiting) ∧
      (cfg.resendDenied = true ∨ s.den r.m r.e = none)) ∨
    (∃ k f ch v, s.fly[k]? = some f ∧ f.w = .enq r ch v ∧
      ((a = .commitFly k ∧ f.ok = true) ∨ (a = .checkFly k ∧ f.ok = false ∧ refused cfg s f = false))))

theorem tab_stepP (cfg : Cfg) (s : St) (a : Act) : TabChP (Src cfg s a) s.tab (step cfg s a).tab := by
  have same : TabChP (Src cfg s a) s.tab s.tab := Or.inl rfl
  cases a with
  | start r =>
    simp only [step]; split
    · split
      · exact Or.inr (Or.inl ⟨_, moves_queued r .landing (by simp), rfl⟩)
      · exact same
    · exact same
  | land r =>
    simp only [step]; split
    · split
      · exact Or.inr (Or.inl ⟨_, moves_mark r .landed (by simp), rfl⟩)
      · exact same
    · exact same
  | reject r => exact Or.inr (Or.inl ⟨_, moves_mark r .rejected (by simp), rfl⟩)
  | noop r => exact Or.inr (Or.inl ⟨_, moves_mark r .noop (by simp), rfl⟩)
  | commitFly k =>
    simp only [step]; split
    · next f hf =>
      split
      · next hok =>
        exact tabCh_commitF _ _ _ _ fun r ch v hw h1 h2 =>
          ⟨h2, h1, Or.inr ⟨k, f, ch, v, hf, hw, Or.inl ⟨rfl, hok⟩⟩⟩
      · exact same
    · exact same
  | checkFly k =>
    simp only [step]; split
    · next f hf =>
      split
      · exact same
      · next hok =>
        split
        · exact same
        · next hre =>
          split
          · exact same
          · exact tabCh_commitF _ _ _ _ fun r ch v hw h1 h2 =>
              ⟨h2, h1, Or.inr ⟨k, f, ch, v, hf, hw, Or.inr ⟨rfl, by simpa using hok,
                by simpa using hre⟩⟩⟩
    · exact same
  | askRace m e got => exact tabCh_askRace cfg s m e got
  | replace m e v reach got =>
    have hc := tabCh_cancelAsk (P := Src cfg s (.replace m e v reach got)) cfg s m e reach got
    simp only [step]; split
    · split
      · split
        · next s1 h => rw [h] at hc; exact hc
        · next s1 h => rw [h] at hc; exact hc
      · exact same
    · exact same
  | askCancel m e reach got => exact tabCh_cancelAsk cfg s m e reach got
  | phA m e got =>
    simp only [step]; (repeat' split) <;>
      first
      | exact same
      | exact tabCh_cancelA _ _ _ _ _ _
      | exact tabCh_endL _ _ _ _ _ rfl
  | phB m e got =>
    simp only [step]; split
    · next l hl =>
      split
      · next hc =>
        split
        · exact tabCh_endL _ _ _ _ _ rfl
        · split
          · next heq =>
            exact tabCh_of_enqR heq fun h1 h2 =>
              ⟨h2, h1, Or.inl ⟨got, rfl, ⟨l, hl, hc.1⟩, hc.2.2.2.2⟩⟩
          · exact same
          · split
            · exact tabCh_endL _ _ _ _ _ rfl
            · exact same
      · exact same
    · exact same
  | phC m e =>
    simp only [step]; (repeat' split) <;>
      first
      | exact same
      | exact tabCh_endL _ _ _ _ _ rfl
  | _ => simp only [step]; (repeat' split) <;> exact same

theorem tab_step (cfg : Cfg) (s : St) (a : Act) : TabCh s.tab (step cfg s a).tab :=
  (tab_stepP cfg s a).weak

theorem settled_step {cfg : Cfg} {s : St} {r : Rid} (h : Settled s.tab r) (a : Act) :
    Settled (step cfg s a).tab r := by
  rcases tab_step cfg s a with ht | ⟨f, ⟨h1, -, h3, -⟩, ht⟩ | ⟨r', ch, v, -, ht⟩ <;> rw [ht]
  · exact h
  · simpa using h.tab f (fun y => (h1 y).1) (fun y hy => by rw [h3 y hy]; exact hy) []
  · rcases enq_spec s.tab r' ch v with ⟨y, -, -, -, -, he⟩ | ⟨-, -, -, -, -, he⟩ | he <;> rw [he]
    · have := h.tab (whoF y.rid r') (fun z => by unfold whoF; split <;> rfl)
        (fun z h => by unfold whoF; split <;> exact h) []
      rw [List.append_nil] at this; exact this
    · exact h
    · exact h.tab (goneF ch) (fun z => by unfold goneF; split <;> rfl)
        (fun z hz => by
          unfold goneF; split
          · next hc => rw [hc.2] at hz; cases hz
          · exact hz) _

/-- A request among an entry's requesters stays among them (`asked` is kept for good). -/
theorem who_step {cfg : Cfg} {s : St} {y : SEnt} (hy : y ∈ s.tab) {r : Rid} (hr : r ∈ y.who)
    (a : Act) : ∃ z ∈ (step cfg s a).tab, z.rid = y.rid ∧ r ∈ z.who := by
  rcases tab_step cfg s a with ht | ⟨f, ⟨h1, -, -, h4, -⟩, ht⟩ | ⟨r', ch, v, -, ht⟩ <;> rw [ht]
  · exact ⟨y, hy, rfl, hr⟩
  · exact ⟨f y, List.mem_map_of_mem hy, (h1 y).1, by rw [h4]; exact hr⟩
  · rcases enq_spec s.tab r' ch v with ⟨y0, -, -, -, -, he⟩ | ⟨-, -, -, -, -, he⟩ | he <;> rw [he]
    · refine ⟨whoF y0.rid r' y, List.mem_map_of_mem hy, by unfold whoF; split <;> rfl, ?_⟩
      unfold whoF; split
      · simp [hr]
      · exact hr
    · exact ⟨y, hy, rfl, hr⟩
    · exact ⟨goneF ch y, List.mem_append_left _ (List.mem_map_of_mem hy),
        by unfold goneF; split <;> rfl, by unfold goneF; split <;> exact hr⟩

theorem who_run {cfg : Cfg} {r : Rid} :
    ∀ (as : List Act) {s : St} {y : SEnt}, y ∈ s.tab → r ∈ y.who →
      ∃ z ∈ (run cfg s as).tab, z.rid = y.rid ∧ r ∈ z.who
  | [], _, y, hy, hr => ⟨y, hy, rfl, hr⟩
  | a :: as, s, y, hy, hr => by
    obtain ⟨z, hz, h1, h2⟩ := who_step (cfg := cfg) hy hr a
    obtain ⟨w, hw, h3, h4⟩ := who_run as hz h2
    exact ⟨w, hw, h3.trans h1, h4⟩

theorem settled_run {cfg : Cfg} {r : Rid} :
    ∀ (as : List Act) {s : St}, Settled s.tab r → Settled (run cfg s as).tab r
  | [], _, h => h
  | a :: as, _, h => settled_run as (settled_step h a)

/-- The server marks its entry `r` in line `st`. -/
def markF (r : Rid) (st : SSt) (y : SEnt) : SEnt :=
  if y.rid = r ∧ y.st.inLine then { y with st := st } else y

theorem markF_rid (r : Rid) (st : SSt) (y : SEnt) : (markF r st y).rid = y.rid := by
  unfold markF; split <;> rfl

/-- After `land r` of an entry in line, it is landed. -/
theorem findR_mark {tab : List SEnt} {r : Rid} {y : SEnt} (hy : findR tab r = some y)
    (hq : y.st.inLine = true) (st : SSt) :
    findR (mark tab r st) r = some { y with st := st } := by
  have : mark tab r st = tab.map (markF r st) := by simp [mark, markF]
  rw [this, findR_map _ (markF_rid r st), hy]
  simp [markF, (findR_mem hy).2, hq]

end Upstream
