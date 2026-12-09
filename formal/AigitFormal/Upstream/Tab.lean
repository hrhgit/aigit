import AigitFormal.Upstream.Model

/-!
# The server's queue table: lookups, `enqueue`, withdrawing

Facts about `findR` (an entry by the request that created it), `entryOf` (by any request that
got it), `enq`/`enqR`, `withdraw`, and the shape of the client's cancel helpers, that the
results use.
-/

set_option linter.unusedSimpArgs false

namespace Upstream

theorem findR_mem {tab : List SEnt} {i : Rid} {y : SEnt} (h : findR tab i = some y) :
    y ∈ tab ∧ y.rid = i := by
  unfold findR at h
  exact ⟨List.mem_of_find?_eq_some h, by simpa using List.find?_some h⟩

theorem findR_of_mem {tab : List SEnt} {i : Rid} {y : SEnt} (hy : y ∈ tab) (hr : y.rid = i) :
    ∃ z, findR tab i = some z := by
  unfold findR
  cases h : tab.find? (·.rid == i) with
  | some z => exact ⟨z, rfl⟩
  | none => simp [List.find?_eq_none] at h; exact absurd hr (h y hy)

theorem findR_map {tab : List SEnt} {i : Rid} (f : SEnt → SEnt) (hf : ∀ y, (f y).rid = y.rid) :
    findR (tab.map f) i = (findR tab i).map f := by
  have hp : ((fun x : SEnt => x.rid == i) ∘ f) = (fun x => x.rid == i) := by
    funext y; simp [Function.comp, hf]
  unfold findR; rw [List.find?_map, hp]

theorem findR_append {tab t : List SEnt} {i : Rid} {y : SEnt} (h : findR tab i = some y) :
    findR (tab ++ t) i = some y := by
  unfold findR at h ⊢; rw [List.find?_append, h]; rfl

/-- An entry's creating request, its change and version stay: only its state, its requesters
and withdrawals change. -/
def Keeps (f : SEnt → SEnt) : Prop := ∀ y, (f y).rid = y.rid ∧ (f y).ch = y.ch ∧ (f y).v = y.v

theorem mark_keeps (r : Rid) (st : SSt) :
    Keeps fun y => if y.rid = r ∧ y.st.inLine then { y with st := st } else y := by
  intro y; dsimp only; split <;> simp

theorem who_keeps (i r : Rid) :
    Keeps fun z => if z.rid = i then { z with who := z.who ++ [r] } else z := by
  intro y; dsimp only; split <;> simp

theorem gone_keeps (ch : Nat) :
    Keeps fun y => if y.ch = ch ∧ y.st = .queued then { y with st := .gone } else y := by
  intro y; dsimp only; split <;> simp

def whoF (i r : Rid) (z : SEnt) : SEnt := if z.rid = i then { z with who := z.who ++ [r] } else z

def goneF (ch : Nat) (y : SEnt) : SEnt :=
  if y.ch = ch ∧ y.st = .queued then { y with st := .gone } else y

def wdrawF (i r : Rid) (c : Bool) (z : SEnt) : SEnt :=
  if z.rid = i ∧ z.st = .queued then
    { z with wd := z.wd ++ [r], st := if c then .canceled else z.st } else z

theorem wdraw_eq (tab : List SEnt) (i r : Rid) (c : Bool) : wdraw tab i r c = tab.map (wdrawF i r c) := rfl

theorem wdraw_keeps (i r : Rid) (c : Bool) : Keeps (wdrawF i r c) := by
  intro y; unfold wdrawF; split <;> simp

theorem mem_map_keeps {tab : List SEnt} {f : SEnt → SEnt} (hf : Keeps f) {y : SEnt}
    (hy : y ∈ tab.map f) : ∃ z ∈ tab, y = f z ∧ y.rid = z.rid ∧ y.ch = z.ch ∧ y.v = z.v := by
  obtain ⟨z, hz, rfl⟩ := List.mem_map.1 hy
  exact ⟨z, hz, rfl, hf z⟩

/-- What `enqueue` does: the same version in line takes the request among its requesters; a
newer one in line refuses it; otherwise the change's queued entries are `gone` and it goes in
line. -/
theorem enq_spec (tab : List SEnt) (r : Rid) (ch v : Nat) :
    (∃ y ∈ tab, y.ch = ch ∧ y.st.inLine ∧ y.v = v ∧
      enq tab r ch v = (tab.map fun z => if z.rid = y.rid then { z with who := z.who ++ [r] } else z,
        .entry y.rid)) ∨
    (∃ y ∈ tab, y.ch = ch ∧ y.st.inLine ∧ v < y.v ∧ enq tab r ch v = (tab, .older)) ∨
    enq tab r ch v = (tab.map (fun y => if y.ch = ch ∧ y.st = .queued then { y with st := .gone } else y)
      ++ [⟨r, ch, v, .queued, [r], []⟩], .entry r) := by
  unfold enq
  split
  · next y hy =>
    have hm := List.mem_of_find?_eq_some hy
    have hp := List.find?_some hy
    simp only [Bool.and_eq_true, beq_iff_eq] at hp
    exact Or.inl ⟨y, hm, hp.1.1, hp.1.2, hp.2, rfl⟩
  · split
    · next hany =>
      simp only [List.any_eq_true, Bool.and_eq_true, beq_iff_eq, decide_eq_true_eq] at hany
      obtain ⟨y, hy, ⟨h1, h2⟩, h3⟩ := hany
      exact Or.inr (Or.inl ⟨y, hy, h1, h2, h3, rfl⟩)
    · exact Or.inr (Or.inr rfl)

/-- `enq` never answers `withdrawn`. -/
theorem enq_not_withdrawn (tab : List SEnt) (r : Rid) (ch v : Nat) :
    (enq tab r ch v).2 ≠ .withdrawn := by
  rcases enq_spec tab r ch v with ⟨_, -, -, -, -, h⟩ | ⟨_, -, -, -, -, h⟩ | h <;> rw [h] <;>
    simp

/-- `enqueue` with the request's id: a request the core finds is given its entry again and
nothing changes; one withdrawn before it got an entry is refused and nothing changes; otherwise
it is `enq`, and the record may grow by an entry answer. -/
theorem enqR_spec (cfg : Cfg) (w : List Rid) (rec : List (Rid × Rid)) (tab : List SEnt) (r : Rid)
    (ch v : Nat) :
    (∃ y, entryOf cfg tab rec r = some y ∧ enqR cfg w rec tab r ch v = (tab, .entry y.rid, rec)) ∨
    (entryOf cfg tab rec r = none ∧ r ∈ w ∧ enqR cfg w rec tab r ch v = (tab, .withdrawn, rec)) ∨
    (entryOf cfg tab rec r = none ∧ r ∉ w ∧ (enqR cfg w rec tab r ch v).1 = (enq tab r ch v).1 ∧
      (enqR cfg w rec tab r ch v).2.1 = (enq tab r ch v).2 ∧
      ((enqR cfg w rec tab r ch v).2.2 = rec ∨
        ∃ i, (enq tab r ch v).2 = .entry i ∧ (enqR cfg w rec tab r ch v).2.2 = rec ++ [(r, i)])) := by
  unfold enqR
  cases h : entryOf cfg tab rec r with
  | some y => exact Or.inl ⟨y, rfl, rfl⟩
  | none =>
    right
    by_cases hw : r ∈ w
    · exact Or.inl ⟨rfl, hw, by simp [hw]⟩
    · right; refine ⟨rfl, hw, ?_⟩
      have hn := enq_not_withdrawn tab r ch v
      rcases hq : enq tab r ch v with ⟨t, a⟩
      rw [hq] at hn
      cases a with
      | entry i => simp [hw]
      | older => simp [hw]
      | withdrawn => exact absurd rfl hn

theorem recOf_some {rec : List (Rid × Rid)} {r i : Rid} (h : recOf rec r = some i) :
    (r, i) ∈ rec := by
  unfold recOf at h
  cases hf : rec.find? (·.1 == r) with
  | none => simp [hf] at h
  | some p =>
    simp [hf] at h
    have hm := List.mem_of_find?_eq_some hf
    have hp := List.find?_some hf
    simp only [beq_iff_eq] at hp
    obtain ⟨a, b⟩ := p; simp at hp h; subst hp; subst h; exact hm

/-- The entry found by a request's id is in the table, and the request got it: it is among the
requesters, or created it (`firstOnly`), or the answer record gave it. -/
theorem entryOf_some {cfg : Cfg} {tab : List SEnt} {rec : List (Rid × Rid)} {r : Rid} {y : SEnt}
    (h : entryOf cfg tab rec r = some y) :
    y ∈ tab ∧ (holds cfg r y = true ∨ (r, y.rid) ∈ rec) := by
  unfold entryOf at h
  split at h
  · next z hz =>
    cases h; exact ⟨List.mem_of_find?_eq_some hz, Or.inl (List.find?_some hz)⟩
  · split at h
    · next i hi =>
      obtain ⟨hm, hr⟩ := findR_mem h
      exact ⟨hm, Or.inr (hr ▸ recOf_some hi)⟩
    · cases h

/-- Not found by its id: no entry holds the request (and the answer record has none). -/
theorem entryOf_none {cfg : Cfg} {tab : List SEnt} {rec : List (Rid × Rid)} {r : Rid}
    (h : entryOf cfg tab rec r = none) : ∀ y ∈ tab, holds cfg r y = false := by
  unfold entryOf at h
  split at h
  · cases h
  · next hn =>
    intro y hy
    rw [List.find?_eq_none] at hn
    simpa using hn y hy

/-- Request `r` is among an entry's requesters: without `firstOnly`, the core finds it by `r`. -/
theorem entryOf_of_who {cfg : Cfg} (hf : cfg.firstOnly = false) {tab : List SEnt}
    {rec : List (Rid × Rid)} {r : Rid} {y : SEnt} (hy : y ∈ tab) (hr : r ∈ y.who) :
    ∃ z, entryOf cfg tab rec r = some z := by
  cases h : entryOf cfg tab rec r with
  | some z => exact ⟨z, rfl⟩
  | none =>
    have := entryOf_none h y hy
    simp [holds, hf, hr] at this

theorem active_some {cfg : Cfg} {tab : List SEnt} {r : Rid} {y : SEnt}
    (h : active cfg tab r = some y) :
    y ∈ tab ∧ holds cfg r y = true ∧ y.st.inLine = true ∧ r ∉ y.wd := by
  unfold active at h
  have hm := List.mem_of_find?_eq_some h
  have hp := List.find?_some h
  simp only [Bool.and_eq_true, Bool.not_eq_true', List.contains_eq_mem,
    decide_eq_false_iff_not] at hp
  exact ⟨hm, hp.1.1, hp.1.2, hp.2⟩

theorem active_none {cfg : Cfg} {tab : List SEnt} {r : Rid} (h : active cfg tab r = none) :
    ∀ y ∈ tab, holds cfg r y = true → y.st.inLine = true → r ∈ y.wd := by
  intro y hy h1 h2
  unfold active at h
  rw [List.find?_eq_none] at h
  have := h y hy
  simp only [h1, h2, Bool.true_and, Bool.not_eq_true', List.contains_eq_mem,
    decide_eq_false_iff_not, Classical.not_not, Bool.not_eq_eq_eq_not, Bool.not_true] at this
  simpa using this

/-- What withdrawing does to the table: nothing, or `wdraw` of the entry itself. -/
theorem withdraw_spec (tab : List SEnt) (y : SEnt) (r : Rid) :
    (withdraw tab y r = .late ∧ (y.st = .landing ∨ y.st = .landed)) ∨
    (withdraw tab y r = .done tab ∧ y.st ≠ .landing ∧ y.st ≠ .landed ∧ (y.st ≠ .queued ∨ r ∈ y.wd)) ∨
    (withdraw tab y r = .done (wdraw tab y.rid r !(others y r)) ∧ y.st = .queued ∧ r ∉ y.wd) := by
  unfold withdraw
  by_cases h1 : y.st = .landing ∨ y.st = .landed
  · exact Or.inl ⟨by simp [h1], h1⟩
  · simp only [h1, ite_false]
    have ha : y.st ≠ .landing := fun h => h1 (Or.inl h)
    have hb : y.st ≠ .landed := fun h => h1 (Or.inr h)
    by_cases h2 : y.st ≠ .queued ∨ r ∈ y.wd
    · exact Or.inr (Or.inl ⟨by simp [h2], ha, hb, h2⟩)
    · simp only [h2, ite_false]
      have hq : y.st = .queued := Classical.byContradiction fun h => h2 (Or.inl h)
      have hw : r ∉ y.wd := fun h => h2 (Or.inr h)
      exact Or.inr (Or.inr ⟨by simp, hq, hw⟩)

theorem cancelNet_tab (cfg : Cfg) (s : St) (r : Rid) :
    (cancelNet cfg s r).1 = s.tab ∨
      ∃ y, entryOf cfg s.tab s.answers r = some y ∧ y.st = .queued ∧ r ∉ y.wd ∧
        (cancelNet cfg s r).1 = wdraw s.tab y.rid r !(others y r) := by
  unfold cancelNet
  split
  · exact Or.inl rfl
  · next y hy =>
    rcases withdraw_spec s.tab y r with ⟨h, -⟩ | ⟨h, -⟩ | ⟨h, h1, h2⟩ <;> rw [h]
    · exact Or.inl rfl
    · exact Or.inl rfl
    · exact Or.inr ⟨y, hy, h1, h2, rfl⟩

/-! ## The shape of the client's cancel helpers -/

/-- `cancelSrv` changes only the session, the table, `withdrawn_requests`, the local queue,
`want_cancel` and `late`; the table only by canceling on the server, `withdrawn_requests` only by
`cancelW`, the queue only by canceling entry `e`, `late` only by adding the request. -/
theorem cancelSrv_shape (cfg : Cfg) (s : St) (m e : Nat) (reach got : Bool) :
    ∃ ep tab lq want late wdn, (cancelSrv cfg s m e reach got).1 =
      { s with ep := ep, tab := tab, lq := lq, want := want, late := late, wdn := wdn } ∧
      (tab = s.tab ∨ tab = (cancelNet cfg s ⟨m, e⟩).1) ∧ (lq = s.lq ∨ lq = cancelL s m e) ∧
      (late = s.late ∨ late = s.late ++ [⟨m, e⟩]) ∧ (wdn = s.wdn ∨ wdn = cancelW cfg s ⟨m, e⟩) := by
  unfold cancelSrv
  repeat' split
  all_goals first
    | exact ⟨_, _, _, _, _, _, rfl, Or.inl rfl, Or.inl rfl, Or.inl rfl, Or.inl rfl⟩
    | exact ⟨_, _, _, _, _, _, rfl, Or.inr rfl, Or.inl rfl, Or.inl rfl, Or.inr rfl⟩
    | exact ⟨_, _, _, _, _, _, rfl, Or.inl rfl, Or.inl rfl, Or.inr rfl, Or.inl rfl⟩
    | exact ⟨_, _, _, _, _, _, rfl, Or.inr rfl, Or.inr rfl, Or.inl rfl, Or.inr rfl⟩

/-- The same for `cancelAsk`. -/
theorem cancelAsk_shape (cfg : Cfg) (s : St) (m e : Nat) (reach got : Bool) :
    ∃ ep tab lq want late wdn, (cancelAsk cfg s m e reach got).1 =
      { s with ep := ep, tab := tab, lq := lq, want := want, late := late, wdn := wdn } ∧
      (tab = s.tab ∨ tab = (cancelNet cfg s ⟨m, e⟩).1) ∧ (lq = s.lq ∨ lq = cancelL s m e) ∧
      (late = s.late ∨ late = s.late ++ [⟨m, e⟩]) ∧ (wdn = s.wdn ∨ wdn = cancelW cfg s ⟨m, e⟩) := by
  unfold cancelAsk
  split
  · split
    · split
      · exact ⟨_, _, _, _, _, _, rfl, Or.inl rfl, Or.inr rfl, Or.inl rfl, Or.inl rfl⟩
      · exact cancelSrv_shape cfg s m e reach got
    · exact ⟨_, _, _, _, _, _, rfl, Or.inl rfl, Or.inl rfl, Or.inl rfl, Or.inl rfl⟩
  · exact ⟨_, _, _, _, _, _, rfl, Or.inl rfl, Or.inl rfl, Or.inl rfl, Or.inl rfl⟩

/-- The same for the step `askRace`. -/
theorem askRace_shape (cfg : Cfg) (s : St) (m e : Nat) (got : Bool) :
    ∃ ep tab lq want late wdn, step cfg s (.askRace m e got) =
      { s with ep := ep, tab := tab, lq := lq, want := want, late := late, wdn := wdn } ∧
      (tab = s.tab ∨ tab = (cancelNet cfg s ⟨m, e⟩).1) ∧ (lq = s.lq ∨ lq = cancelL s m e) ∧
      (late = s.late ∨ late = s.late ++ [⟨m, e⟩]) ∧ (wdn = s.wdn ∨ wdn = cancelW cfg s ⟨m, e⟩) := by
  simp only [step]
  split
  · split
    · exact cancelSrv_shape cfg s m e true got
    · exact ⟨_, _, _, _, _, _, rfl, Or.inl rfl, Or.inl rfl, Or.inl rfl, Or.inl rfl⟩
  · exact ⟨_, _, _, _, _, _, rfl, Or.inl rfl, Or.inl rfl, Or.inl rfl, Or.inl rfl⟩

/-- `endL` changes only the local queue (canceling entry `e`) or, with `Cfg.denyCancel`, the
denial of `e` (to `canceled`). -/
theorem endL_shape (cfg : Cfg) (s : St) (m e : Nat) :
    ∃ lq den, endL cfg s m e = { s with lq := lq, den := den } ∧
      (lq = s.lq ∨ lq = cancelL s m e) ∧ (den = s.den ∨ den = setN s m e (some .canceled)) := by
  unfold endL; split
  · exact ⟨_, _, rfl, Or.inl rfl, Or.inr rfl⟩
  · exact ⟨_, _, rfl, Or.inr rfl, Or.inl rfl⟩

/-- `endL` leaves every field but the local queue and the denials. -/
@[simp] theorem endL_main (cfg : Cfg) (s : St) (m e : Nat) : (endL cfg s m e).main = s.main := by
  unfold endL; split <;> rfl
@[simp] theorem endL_tab (cfg : Cfg) (s : St) (m e : Nat) : (endL cfg s m e).tab = s.tab := by
  unfold endL; split <;> rfl
@[simp] theorem endL_dropped (cfg : Cfg) (s : St) (m e : Nat) : (endL cfg s m e).dropped = s.dropped := by
  unfold endL; split <;> rfl
@[simp] theorem endL_ep (cfg : Cfg) (s : St) (m e : Nat) : (endL cfg s m e).ep = s.ep := by
  unfold endL; split <;> rfl
@[simp] theorem endL_fly (cfg : Cfg) (s : St) (m e : Nat) : (endL cfg s m e).fly = s.fly := by
  unfold endL; split <;> rfl
@[simp] theorem endL_answers (cfg : Cfg) (s : St) (m e : Nat) : (endL cfg s m e).answers = s.answers := by
  unfold endL; split <;> rfl
@[simp] theorem endL_apart (cfg : Cfg) (s : St) (m e : Nat) : (endL cfg s m e).apart = s.apart := by
  unfold endL; split <;> rfl
@[simp] theorem endL_capart (cfg : Cfg) (s : St) (m e : Nat) : (endL cfg s m e).capart = s.capart := by
  unfold endL; split <;> rfl
@[simp] theorem endL_lmain (cfg : Cfg) (s : St) (m e : Nat) : (endL cfg s m e).lmain = s.lmain := by
  unfold endL; split <;> rfl
@[simp] theorem endL_next (cfg : Cfg) (s : St) (m e : Nat) : (endL cfg s m e).next = s.next := by
  unfold endL; split <;> rfl
@[simp] theorem endL_want (cfg : Cfg) (s : St) (m e : Nat) : (endL cfg s m e).want = s.want := by
  unfold endL; split <;> rfl
@[simp] theorem endL_smain (cfg : Cfg) (s : St) (m e : Nat) : (endL cfg s m e).smain = s.smain := by
  unfold endL; split <;> rfl
@[simp] theorem endL_rew (cfg : Cfg) (s : St) (m e : Nat) : (endL cfg s m e).rew = s.rew := by
  unfold endL; split <;> rfl
@[simp] theorem endL_mail (cfg : Cfg) (s : St) (m e : Nat) : (endL cfg s m e).mail = s.mail := by
  unfold endL; split <;> rfl
@[simp] theorem endL_landings (cfg : Cfg) (s : St) (m e : Nat) : (endL cfg s m e).landings = s.landings := by
  unfold endL; split <;> rfl
@[simp] theorem endL_made (cfg : Cfg) (s : St) (m e : Nat) : (endL cfg s m e).made = s.made := by
  unfold endL; split <;> rfl
@[simp] theorem endL_late (cfg : Cfg) (s : St) (m e : Nat) : (endL cfg s m e).late = s.late := by
  unfold endL; split <;> rfl
@[simp] theorem endL_wdn (cfg : Cfg) (s : St) (m e : Nat) : (endL cfg s m e).wdn = s.wdn := by
  unfold endL; split <;> rfl

/-- A write that reaches the server changes only the table, answers, alarms and the wire. -/
@[simp] theorem commitF_main (cfg : Cfg) (s : St) (k : Nat) (f : Fly) :
    (commitF cfg s k f).main = s.main := by
  unfold commitF; split
  · rfl
  · split <;> rfl
@[simp] theorem commitF_dropped (cfg : Cfg) (s : St) (k : Nat) (f : Fly) :
    (commitF cfg s k f).dropped = s.dropped := by
  unfold commitF; split
  · rfl
  · split <;> rfl
@[simp] theorem commitF_ep (cfg : Cfg) (s : St) (k : Nat) (f : Fly) :
    (commitF cfg s k f).ep = s.ep := by
  unfold commitF; split
  · rfl
  · split <;> rfl
@[simp] theorem commitF_lmain (cfg : Cfg) (s : St) (k : Nat) (f : Fly) :
    (commitF cfg s k f).lmain = s.lmain := by
  unfold commitF; split
  · rfl
  · split <;> rfl
@[simp] theorem commitF_next (cfg : Cfg) (s : St) (k : Nat) (f : Fly) :
    (commitF cfg s k f).next = s.next := by
  unfold commitF; split
  · rfl
  · split <;> rfl
@[simp] theorem commitF_lq (cfg : Cfg) (s : St) (k : Nat) (f : Fly) :
    (commitF cfg s k f).lq = s.lq := by
  unfold commitF; split
  · rfl
  · split <;> rfl
@[simp] theorem commitF_want (cfg : Cfg) (s : St) (k : Nat) (f : Fly) :
    (commitF cfg s k f).want = s.want := by
  unfold commitF; split
  · rfl
  · split <;> rfl
@[simp] theorem commitF_den (cfg : Cfg) (s : St) (k : Nat) (f : Fly) :
    (commitF cfg s k f).den = s.den := by
  unfold commitF; split
  · rfl
  · split <;> rfl
@[simp] theorem commitF_smain (cfg : Cfg) (s : St) (k : Nat) (f : Fly) :
    (commitF cfg s k f).smain = s.smain := by
  unfold commitF; split
  · rfl
  · split <;> rfl
@[simp] theorem commitF_rew (cfg : Cfg) (s : St) (k : Nat) (f : Fly) :
    (commitF cfg s k f).rew = s.rew := by
  unfold commitF; split
  · rfl
  · split <;> rfl
@[simp] theorem commitF_mail (cfg : Cfg) (s : St) (k : Nat) (f : Fly) :
    (commitF cfg s k f).mail = s.mail := by
  unfold commitF; split
  · rfl
  · split <;> rfl
@[simp] theorem commitF_landings (cfg : Cfg) (s : St) (k : Nat) (f : Fly) :
    (commitF cfg s k f).landings = s.landings := by
  unfold commitF; split
  · rfl
  · split <;> rfl
@[simp] theorem commitF_made (cfg : Cfg) (s : St) (k : Nat) (f : Fly) :
    (commitF cfg s k f).made = s.made := by
  unfold commitF; split
  · rfl
  · split <;> rfl
@[simp] theorem commitF_late (cfg : Cfg) (s : St) (k : Nat) (f : Fly) :
    (commitF cfg s k f).late = s.late := by
  unfold commitF; split
  · rfl
  · split <;> rfl
@[simp] theorem commitF_wdn (cfg : Cfg) (s : St) (k : Nat) (f : Fly) :
    (commitF cfg s k f).wdn = s.wdn := by
  unfold commitF; split
  · rfl
  · split <;> rfl

theorem cancelA_shape (cfg : Cfg) (s : St) (m e : Nat) (y : SEnt) (got : Bool) :
    ∃ tab lq want late den, cancelA cfg s m e y got =
      { s with tab := tab, lq := lq, want := want, late := late, den := den } ∧
      (tab = s.tab ∨ ∃ t, withdraw s.tab y ⟨m, e⟩ = .done t ∧ tab = t) ∧
      (lq = s.lq ∨ lq = cancelL s m e) ∧ (late = s.late ∨ late = s.late ++ [⟨m, e⟩]) ∧
      (den = s.den ∨ den = setN s m e (some .canceled)) := by
  unfold cancelA
  split
  · next t ht =>
    split
    · unfold cancelDone
      simp only [Bool.false_eq_true, ite_false]
      split
      · split
        · obtain ⟨lq, den, h, hlq, hden⟩ :=
            endL_shape cfg { s with tab := t, want := setW s m e false } m e
          rw [h]
          exact ⟨_, _, _, _, _, rfl, Or.inr ⟨t, ht, rfl⟩, hlq, Or.inl rfl, hden⟩
        · exact ⟨_, _, _, _, _, rfl, Or.inr ⟨t, ht, rfl⟩, Or.inl rfl, Or.inl rfl, Or.inl rfl⟩
      · exact ⟨_, _, _, _, _, rfl, Or.inr ⟨t, ht, rfl⟩, Or.inl rfl, Or.inl rfl, Or.inl rfl⟩
    · exact ⟨_, _, _, _, _, rfl, Or.inr ⟨t, ht, rfl⟩, Or.inl rfl, Or.inl rfl, Or.inl rfl⟩
  · split
    · unfold cancelDone
      simp only [ite_true]
      exact ⟨_, _, _, _, _, rfl, Or.inl rfl, Or.inl rfl, Or.inr rfl, Or.inl rfl⟩
    · exact ⟨_, _, _, _, _, rfl, Or.inl rfl, Or.inl rfl, Or.inl rfl, Or.inl rfl⟩

theorem cancelL_apply (s : St) (m e m' e' : Nat) :
    cancelL s m e m' e' = if m' = m ∧ e' = e then (s.lq m e).map (fun l => { l with st := .canceled })
      else s.lq m' e' := by
  unfold cancelL
  cases hl : s.lq m e with
  | some l =>
    simp only [setL, upd_apply]
    by_cases h1 : m' = m <;> by_cases h2 : e' = e <;> simp_all [upd_apply]
  | none => by_cases h1 : m' = m <;> by_cases h2 : e' = e <;> simp_all

/-- Two entries of a table whose creating requests are all different, with one, are one. -/
theorem nodup_rid {tab : List SEnt} (h : (tab.map (·.rid)).Nodup) {y z : SEnt} (hy : y ∈ tab)
    (hz : z ∈ tab) (he : y.rid = z.rid) : y = z := by
  induction tab with
  | nil => simp at hy
  | cons a t ih =>
    simp only [List.map_cons, List.nodup_cons, List.mem_map] at h
    simp only [List.mem_cons] at hy hz
    rcases hy with rfl | hy <;> rcases hz with rfl | hz
    · rfl
    · exact absurd ⟨z, hz, he.symm⟩ h.1
    · exact absurd ⟨y, hy, he⟩ h.1
    · exact ih h.2 hy hz

end Upstream
