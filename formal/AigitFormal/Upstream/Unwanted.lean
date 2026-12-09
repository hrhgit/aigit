import AigitFormal.Upstream.UnwantedSafe

/-!
# (h) A request `pre-land` let go is never landed

`no_unwanted_landing`: once the local entry of request `r` is canceled or denied, or has a
denial, `r` is in line on the server only on entries it withdrew from; `land` lands only entries
in line (`landed_only_withdrawn`). Premises: `Fenced` (the code after upfence, `serve` not killed
past the check, `server.db` kept); with or without `Cfg.denyCancel` (upreq2).

`marked_step`: a step that marks a request leaves it `Safe`. Each way:

* `pre-land` cancels on the server (`cancelSrv`): done by its id, the request is out of line and
  among its entry's requesters, or in `withdrawn_requests` (the core refuses its `enqueue`);
* phase A cancels it (`cancelA`), or finds no entry and records it withdrawn (`cancelW`);
* phase B cancels a wanted one locally or writes `older`: its `hello` made every write of it on
  its way stale (`Stale`); `withdrawn` → it is in `withdrawn_requests`;
* phase C ends or denies one whose entry is out of line, or withdrawn by it;
* `pre-land` allows a cancel or denies a landing only with a denial, already `Safe`.

Then `InvU` (every marked request is `Safe`) holds from the start, and `safe_keep` keeps it.
-/

set_option linter.unusedSimpArgs false

namespace Upstream

/-! ## How a step marks -/

theorem marked_frame {s s' : St} {r : Rid} (hq : s'.lq = s.lq) (hd : s'.den = s.den)
    (h : Marked s' r) : Marked s r := by
  unfold Marked GaveUp at *; rw [hq, hd] at h; exact h

/-- Only request `⟨m, e⟩`'s local entry and denial changed. -/
theorem marked_at {s s' : St} {m e : Nat} {r : Rid} (h : Marked s' r)
    (hq : ∀ r : Rid, ¬(r.m = m ∧ r.e = e) → s'.lq r.m r.e = s.lq r.m r.e)
    (hd : ∀ r : Rid, ¬(r.m = m ∧ r.e = e) → s'.den r.m r.e = s.den r.m r.e)
    : r = ⟨m, e⟩ ∨ Marked s r := by
  by_cases hr : r.m = m ∧ r.e = e
  · left; cases r; simp_all
  · right; unfold Marked GaveUp at *; rw [hq r hr, hd r hr] at h; exact h

theorem cancelL_ne (s : St) {m e : Nat} (r : Rid) (h : ¬(r.m = m ∧ r.e = e)) :
    cancelL s m e r.m r.e = s.lq r.m r.e := by rw [cancelL_apply]; simp [h]

theorem setL_ne (s : St) {m e : Nat} (x : Option LEnt) (r : Rid) (h : ¬(r.m = m ∧ r.e = e)) :
    setL s m e x r.m r.e = s.lq r.m r.e := by rw [setL_apply]; simp [h]

theorem setN_ne (s : St) {m e : Nat} (o : Option Why) (r : Rid) (h : ¬(r.m = m ∧ r.e = e)) :
    setN s m e o r.m r.e = s.den r.m r.e := by rw [setN_apply]; simp [h]

theorem endL_at (cfg : Cfg) (s : St) (m e : Nat) {r : Rid} (h : Marked (endL cfg s m e) r) :
    r = ⟨m, e⟩ ∨ Marked s r := by
  obtain ⟨lq, den, he, hq, hd⟩ := endL_shape cfg s m e
  rw [he] at h
  refine marked_at (s := s) (m := m) (e := e) h (fun r hr => ?_) (fun r hr => ?_)
  · rcases hq with rfl | rfl
    · rfl
    · exact cancelL_ne s r hr
  · rcases hd with rfl | rfl
    · rfl
    · exact setN_ne s _ r hr

/-- A new local entry, not ended: what is marked was marked. -/
theorem marked_setL {s s' : St} {m e : Nat} {l : LEnt} {r : Rid} (h : Marked s' r) (hq : s'.lq = setL s m e (some l))
    (hl : l.st ≠ .canceled ∧ l.st ≠ .denied) (hd : s'.den = s.den) :
    Marked s r := by
  rcases marked_at (s := s) (m := m) (e := e) h (fun r hr => by rw [hq]; exact setL_ne s _ r hr) (fun r _ => by rw [hd])
    with rfl | h
  · rcases h with ⟨x, hx, hs⟩ | hd'
    · rw [hq, setL_apply] at hx; simp at hx; subst hx; simp_all
    · rw [hd] at hd'; exact Or.inr hd'
  · exact h

theorem marked_recon {s s' : St} {m : Nat} {h : List Commit} {r : Rid} (hm : Marked s' r) (hq : s'.lq = upd s.lq m (recon h (s.lq m)))
    (hd : s'.den = s.den) : Marked s r := by
  rcases hm with ⟨x, hx, hs⟩ | hd'
  · left; rw [hq, upd_apply] at hx; split at hx
    · next he =>
      subst he; unfold recon at hx; split at hx
      · next y hy =>
        split at hx
        · cases hx; simp at hs
        · exact ⟨x, hy ▸ hx, hs⟩
      · cases hx
    · exact ⟨x, hx, hs⟩
  · right; rw [hd] at hd'; exact hd'

/-- A step marks only what is `Safe` after it, or was marked. -/
def NewSafe (s s' : St) : Prop := ∀ r, Marked s' r → Marked s r ∨ Safe s' r

theorem newSafe_frame {s s' : St} (hq : s'.lq = s.lq) (hd : s'.den = s.den) : NewSafe s s' :=
  fun _ h => Or.inl (marked_frame hq hd h)

theorem newSafe_at {s s' : St} {m e : Nat} (hat : ∀ r, Marked s' r → r = ⟨m, e⟩ ∨ Marked s r)
    (hs : Safe s' ⟨m, e⟩) : NewSafe s s' := fun r h => by
  rcases hat r h with rfl | h
  · exact Or.inr hs
  · exact Or.inl h

theorem newSafe_endL {cfg : Cfg} {s s1 : St} {m e : Nat} (h1 : s1.lq = s.lq) (h2 : s1.den = s.den)
    (hs : Safe s1 ⟨m, e⟩) : NewSafe s (endL cfg s1 m e) :=
  newSafe_at (fun _ h => (endL_at cfg s1 m e h).imp id (marked_frame h1 h2))
    (hs.congr (endL_tab ..) (endL_wdn ..) (endL_fly ..) (endL_ep ..))

/-! ## Each step -/

theorem cancelSrv_new {cfg : Cfg} (hc : Fenced cfg) {s : St} (hs : InvW s) (m e : Nat)
    (reach got : Bool) : NewSafe s (cancelSrv cfg s m e reach got).1 := by
  unfold cancelSrv; split
  · exact newSafe_frame rfl rfl
  · split
    · exact newSafe_frame rfl rfl
    · split
      · exact newSafe_frame rfl rfl
      · next hl =>
        refine newSafe_at (fun r h => marked_at (s := s) (m := m) (e := e) h (fun r hr => cancelL_ne s r hr) (fun _ _ => rfl)) ?_
        exact cancelNet_safe hc hs (by simpa using hl) _ rfl rfl

theorem cancelAsk_new {cfg : Cfg} (hc : Fenced cfg) {s : St} (hs : InvW s) (m e : Nat)
    (reach got : Bool) : NewSafe s (cancelAsk cfg s m e reach got).1 := by
  unfold cancelAsk; split
  · split
    · split
      · next hd =>
        intro r h
        rcases marked_at (s := s) (m := m) (e := e) h (fun r hr => cancelL_ne s r hr) (fun _ _ => rfl) with rfl | h
        · exact Or.inl (Or.inr hd)
        · exact Or.inl h
      · exact cancelSrv_new hc hs m e reach got
    · exact newSafe_frame rfl rfl
  · exact newSafe_frame rfl rfl

theorem cancelA_new {cfg : Cfg} {s : St} (hs : InvW s) {m e : Nat} {y : SEnt}
    (hy : y ∈ s.tab) (hr : (⟨m, e⟩ : Rid) ∈ y.who) (got : Bool) :
    NewSafe s (cancelA cfg s m e y got) := by
  unfold cancelA; split
  · next t ht =>
    split
    · unfold cancelDone; simp only [Bool.false_eq_true, ite_false]
      split
      · split
        · obtain ⟨ho, z, hz, hrz⟩ := withdraw_out hs hy hr ht
          exact newSafe_endL rfl rfl ⟨ho, Or.inr (Or.inl ⟨z, hz, hrz⟩)⟩
        · exact newSafe_frame rfl rfl
      · exact newSafe_frame rfl rfl
    · exact newSafe_frame rfl rfl
  · split
    · unfold cancelDone; simp only [ite_true]; exact newSafe_frame rfl rfl
    · exact newSafe_frame rfl rfl

theorem enqR_withdrawn {cfg : Cfg} {w : List Rid} {rec : List (Rid × Rid)} {tab : List SEnt}
    {r : Rid} {ch v : Nat} (h : (enqR cfg w rec tab r ch v).2.1 = .withdrawn) : r ∈ w := by
  rcases enqR_spec cfg w rec tab r ch v with ⟨y, -, he⟩ | ⟨-, hw, -⟩ | ⟨-, -, -, he, -⟩
  · rw [he] at h; cases h
  · exact hw
  · rw [he] at h; exact absurd h (enq_not_withdrawn _ _ _ _)

theorem phA_new {cfg : Cfg} (hc : Fenced cfg) {s : St} (hs : InvW s) (m e : Nat) (got : Bool) :
    NewSafe s (step cfg s (.phA m e got)) := by
  simp only [step]; split
  · split
    · next y hy =>
      obtain ⟨hym, hry, -, -⟩ := active_who hc.first hy
      split
      · exact cancelA_new hs hym hry got
      · exact newSafe_frame rfl rfl
    · split
      · split
        · exact newSafe_frame rfl rfl
        · split
          · next hn =>
            split
            · refine newSafe_endL rfl rfl ⟨fun y hy hr => absurd hr (entryOf_none_who hc.first hn y hy),
                Or.inl ?_⟩
              show _ ∈ cancelW cfg s _
              unfold cancelW; simp [hc.fence, hn]
            · exact newSafe_frame rfl rfl
          · next y hy =>
            obtain ⟨hym, hry⟩ := entryOf_who hc.first hs hy
            exact cancelA_new hs hym hry got
      · exact newSafe_frame rfl rfl
  · exact newSafe_frame rfl rfl

theorem phB_new {cfg : Cfg} (hc : Fenced cfg) {s : St} (hf : FlyOk s) (m e : Nat) (got : Bool) :
    NewSafe s (step cfg s (.phB m e got)) := by
  simp only [step]; split
  · split
    · next hg =>
      have hn := hg.2.2.1
      have hno : ∀ y ∈ s.tab, (⟨m, e⟩ : Rid) ∉ y.who := entryOf_none_who hc.first hn
      split
      · refine newSafe_at (fun r h => marked_at (s := s) (m := m) (e := e) h (fun r hr => cancelL_ne s r hr) (fun _ _ => rfl))
          (safe_stale hno fun f hf' hr => stale_bump hf ⟨m, e⟩ f hf' hr)
      · split
        · exact newSafe_frame rfl rfl
        · refine newSafe_at (fun r h => marked_at (s := s) (m := m) (e := e) h (fun _ _ => rfl) (fun r hr => ?_))
            (safe_stale hno fun f hf' hr => stale_bump hf ⟨m, e⟩ f hf' hr)
          show (if got = true then setN s m e (some .older) else s.den) r.m r.e = _
          split
          · exact setN_ne s _ r hr
          · rfl
        · next heq =>
          have hw : (⟨m, e⟩ : Rid) ∈ s.wdn := enqR_withdrawn (by rw [heq])
          split
          · exact newSafe_endL rfl rfl ⟨fun y hy hr => absurd hr (hno y hy), Or.inl hw⟩
          · exact newSafe_frame rfl rfl
    · exact newSafe_frame rfl rfl
  · exact newSafe_frame rfl rfl

theorem phC_new {cfg : Cfg} (hc : Fenced cfg) {s : St} (hs : InvW s) (m e : Nat) :
    NewSafe s (step cfg s (.phC m e)) := by
  simp only [step]; split
  · split
    · intro r h
      rcases marked_at (s := s) (m := m) (e := e) h (fun _ _ => rfl) (fun r hr => setN_ne s _ r hr) with rfl | h
      · rcases h with hg | hd
        · exact Or.inl (Or.inl hg)
        · simp [setN_apply] at hd
      · exact Or.inl h
    · split
      · exact newSafe_frame rfl rfl
      · next y hy =>
        obtain ⟨hym, hry⟩ := entryOf_who hc.first hs hy
        have byDen : ∀ w : Why, (y.st.inLine = true → (⟨m, e⟩ : Rid) ∈ y.wd) →
            NewSafe s { s with den := setN s m e (some w) } := fun w hl =>
          newSafe_at (fun r h => marked_at (s := s) (m := m) (e := e) h (fun _ _ => rfl) (fun r hr => setN_ne s _ r hr))
            (safe_of_entry hs hym hry hl)
        split
        · next hc' =>
          refine newSafe_endL rfl rfl (safe_of_entry hs hym hry fun hl => ?_)
          rcases hc' with h | h | h
          · exact h
          · rw [h] at hl; cases hl
          · rw [h] at hl; cases hl
        · split
          · next h => exact byDen _ fun hl => by rw [h] at hl; cases hl
          · split
            · next h => exact byDen _ fun hl => by rw [h] at hl; cases hl
            · split
              · next h => exact byDen _ fun hl => by rw [h.1] at hl; cases hl
              · exact newSafe_frame rfl rfl
  · exact newSafe_frame rfl rfl

theorem marked_step {cfg : Cfg} (hc : Fenced cfg) {s : St} (hs : InvW s) (hf : FlyOk s) (a : Act) :
    NewSafe s (step cfg s a) := by
  cases a with
  | askCancel m e reach got => exact cancelAsk_new hc hs m e reach got
  | askRace m e got =>
    simp only [step]; split
    · split
      · exact cancelSrv_new hc hs m e true got
      · exact newSafe_frame rfl rfl
    · exact newSafe_frame rfl rfl
  | replace m e v reach got =>
    simp only [step]; split
    · split
      · have h1 := cancelAsk_new hc hs m e reach got
        split
        · next s1 hs1 =>
          rw [hs1] at h1
          intro r h
          rcases h1 r (marked_setL (s := s1) (m := m) (e := s1.next m) h rfl (by simp) rfl) with h | h
          · exact Or.inl h
          · exact Or.inr (h.congr rfl rfl rfl rfl)
        · next s1 hs1 => rw [hs1] at h1; exact h1
      · exact newSafe_frame rfl rfl
    · exact newSafe_frame rfl rfl
  | phA m e got => exact phA_new hc hs m e got
  | phB m e got => exact phB_new hc hf m e got
  | phC m e => exact phC_new hc hs m e
  | preLand m e =>
    simp only [step]; split
    · split
      · next hd =>
        intro r h
        rcases marked_at (s := s) (m := m) (e := e) h (fun r hr => setL_ne s _ r hr) (fun _ _ => rfl) with rfl | h
        · exact Or.inl (Or.inr hd.2)
        · exact Or.inl h
      · exact newSafe_frame rfl rfl
    · exact newSafe_frame rfl rfl
  | request m ch v =>
    simp only [step]; split
    · exact fun r h => Or.inl (marked_setL h rfl (by simp) rfl)
    · exact newSafe_frame rfl rfl
  | localLand m e =>
    simp only [step]; split
    · split
      · exact fun r h => Or.inl (marked_setL h rfl (by simp) rfl)
      · exact newSafe_frame rfl rfl
    · exact newSafe_frame rfl rfl
  | lose m e w d =>
    simp only [step]; split
    · intro r h
      rcases marked_at (s := s) (m := m) (e := e) h (fun _ _ => rfl)
          (fun r hr => by dsimp only; split <;> first | exact setN_ne s _ r hr | rfl) with rfl | h
      · rcases h with hg | hd
        · exact Or.inl (Or.inl hg)
        · left; right; revert hd; dsimp only; split
          · simp [setN_apply]
          · exact id
      · exact Or.inl h
    · exact newSafe_frame rfl rfl
  | forge m n v =>
    simp only [step]; split
    · exact fun r h => Or.inl (marked_recon h rfl rfl)
    · exact newSafe_frame rfl rfl
  | reset m => exact fun r h => Or.inl (marked_recon h rfl rfl)
  | gitReset m => exact fun r h => Or.inl (marked_recon h rfl rfl)
  | follow m =>
    simp only [step]; split
    · exact fun r h => Or.inl (marked_recon h rfl rfl)
    · exact newSafe_frame rfl rfl
  | _ =>
    simp only [step]; (repeat' split) <;>
      first
      | exact newSafe_frame rfl rfl
      | exact newSafe_frame (commitF_lq ..) (commitF_den ..)

/-! ## The invariant and the theorem -/

structure InvU (s : St) : Prop where
  fly  : FlyOk s
  safe : ∀ r, Marked s r → Safe s r

theorem invU_reach {cfg : Cfg} (hc : Fenced cfg) {s : St} (h : Reach cfg s) : InvU s := by
  induction h with
  | init =>
    refine ⟨flyOk_init, fun r h => ?_⟩
    rcases h with ⟨l, hl, -⟩ | hd
    · simp [St.init] at hl
    · simp [St.init] at hd
  | step a hr ih =>
    have hs := invW_reach hc.first hr
    refine ⟨flyOk_step hc ih.fly a, fun r h => ?_⟩
    rcases marked_step hc hs ih.fly a r h with h0 | h0
    · exact safe_keep hc ih.fly a h0 (ih.safe r h0)
    · exact h0

/-- A request whose local entry is canceled or denied, or that has a denial, is in line on the
server only on entries it withdrew from. -/
theorem no_unwanted_landing {cfg : Cfg} (hc : Fenced cfg) {s : St} (hr : Reach cfg s) {r : Rid}
    (hm : (∃ l, s.lq r.m r.e = some l ∧ (l.st = .canceled ∨ l.st = .denied)) ∨
      (s.den r.m r.e).isSome = true) :
    ∀ y ∈ s.tab, r ∈ y.who → y.st.inLine = true → r ∈ y.wd :=
  ((invU_reach hc hr).safe r hm).1

/-- `land i` lands entry `y` only when it is in line: a request given up is on it only withdrawn
(it lands for its other requesters). -/
theorem landed_only_withdrawn {cfg : Cfg} (hc : Fenced cfg) {s : St} (hr : Reach cfg s) {r : Rid}
    (hm : (∃ l, s.lq r.m r.e = some l ∧ (l.st = .canceled ∨ l.st = .denied)) ∨
      (s.den r.m r.e).isSome = true)
    {i : Rid} {y : SEnt} (hy : findR s.tab i = some y) (hry : r ∈ y.who)
    (hland : (step cfg s (.land i)).main ≠ s.main) : r ∈ y.wd := by
  have hl : y.st.inLine = true := by
    simp only [step, hy] at hland; split at hland
    · next h => exact h
    · exact absurd rfl hland
  exact no_unwanted_landing hc hr hm y (findR_mem hy).1 hry hl

end Upstream
