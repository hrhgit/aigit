import AigitFormal.Upstream.UnwantedStep

/-!
# A request given up stays out of line

`Safe s r`: request `r` is in line on the server only on entries it withdrew from (`Out`), and it
cannot get back in line: it is in `withdrawn_requests` (the core refuses its `enqueue`), or it
is among an entry's requesters (an `enqueue` of it gets that entry again), or every write of it
on its way is from an older session (the session check refuses it, `Stale`).

`Marked s r`: the local entry of `r` is canceled or denied (`pre-land` allowed its cancel, or
said deny), or it has a denial (`pre-land` allows its cancel at once, upfence; `denial_for`).

`safe_keep`: once marked, a step keeps `Safe` (nothing can put `r` in line: phase B sends no
request with a denial or an ended local entry, a late write of it is refused). `Unwanted.lean`
shows every step that marks a request makes it `Safe`.
-/

set_option linter.unusedSimpArgs false

namespace Upstream

def Out (tab : List SEnt) (r : Rid) : Prop := ∀ y ∈ tab, r ∈ y.who → y.st.inLine = true → r ∈ y.wd

def Stale (s : St) (r : Rid) : Prop := ∀ f ∈ s.fly, f.isFor r = true → f.ep < s.ep f.m

def Safe (s : St) (r : Rid) : Prop :=
  Out s.tab r ∧ (r ∈ s.wdn ∨ (∃ y ∈ s.tab, r ∈ y.who) ∨ Stale s r)

def GaveUp (s : St) (r : Rid) : Prop :=
  ∃ l, s.lq r.m r.e = some l ∧ (l.st = .canceled ∨ l.st = .denied)

def Marked (s : St) (r : Rid) : Prop := GaveUp s r ∨ (s.den r.m r.e).isSome = true

/-- What a write on its way is, past the start (`Fenced`): not past the check (no `ok`), of a
session the server gave, by the machine of its request. -/
structure FlyOk (s : St) : Prop where
  ok : ∀ f ∈ s.fly, f.ok = false
  le : ∀ f ∈ s.fly, f.ep ≤ s.ep f.m
  fm : ∀ f ∈ s.fly, ∀ r, f.isFor r = true → f.m = r.m

theorem isFor_enq {f : Fly} {r : Rid} (h : f.isFor r = true) : ∃ ch v, f.w = .enq r ch v := by
  unfold Fly.isFor at h; split at h
  · next r' ch v hw => simp at h; subst h; exact ⟨ch, v, hw⟩
  · cases h

theorem flyOk_step {cfg : Cfg} (hc : Fenced cfg) {s : St} (h : FlyOk s) (a : Act) :
    FlyOk (step cfg s a) := by
  have hep := ep_step hc.loss s a
  refine ⟨fun f hf => ?_, fun f hf => ?_, fun f hf r hr => ?_⟩ <;>
    rcases fly_step hc.lock hc.kill s a hf with hf | ⟨m, e, l, -, rfl, -⟩ | ⟨m, on, -, rfl⟩
  · exact h.ok f hf
  · rfl
  · rfl
  · exact Nat.le_trans (h.le f hf) (hep _)
  · exact hep m
  · exact hep m
  · exact h.fm f hf r hr
  · simp [Fly.isFor] at hr; rw [← hr]
  · simp [Fly.isFor] at hr

theorem flyOk_init : FlyOk St.init := ⟨by simp [St.init], by simp [St.init], by simp [St.init]⟩

/-- A write of a session older than its machine's is refused. -/
theorem refused_old {cfg : Cfg} (hn : cfg.noSession = false) {s : St} {f : Fly}
    (h : f.ep < s.ep f.m) : refused cfg s f = true := by
  simp only [refused, hn, Bool.not_false, Bool.true_and, Bool.or_eq_true, beq_iff_eq]
  right; split
  · simpa using h
  · simp; omega

theorem Safe.congr {s s' : St} {r : Rid} (h : Safe s r) (h1 : s'.tab = s.tab) (h2 : s'.wdn = s.wdn)
    (h3 : s'.fly = s.fly) (h4 : s'.ep = s.ep) : Safe s' r := by
  obtain ⟨ho, hh⟩ := h
  unfold Safe Stale; rw [h1, h2, h3, h4]; exact ⟨ho, hh⟩

/-- A request with an entry it got, withdrawn from it if it is in line, is `Safe`. -/
theorem safe_of_entry {s : St} (hs : InvW s) {r : Rid} {y : SEnt} (hy : y ∈ s.tab)
    (hr : r ∈ y.who) (hl : y.st.inLine = true → r ∈ y.wd) : Safe s r := by
  refine ⟨fun z hz hrz hzl => ?_, Or.inr (Or.inl ⟨y, hy, hr⟩)⟩
  have e : z = y := nodup_rid hs.nd hz hy (hs.one z hz y hy r hrz hr)
  subst e; exact hl hzl

/-- A request no entry has, with every write of it on its way older than its machine's session. -/
theorem safe_stale {s : St} {r : Rid} (hn : ∀ y ∈ s.tab, r ∉ y.who) (hq : Stale s r) : Safe s r :=
  ⟨fun y hy hr => absurd hr (hn y hy), Or.inr (Or.inr hq)⟩

/-- After a `hello` of `r`'s machine, every write of `r` on its way is older. -/
theorem stale_bump {s : St} (hf : FlyOk s) (r : Rid) : ∀ f ∈ s.fly, f.isFor r = true →
    f.ep < bump s r.m f.m := by
  intro f hf' hr
  have hm := hf.fm f hf' r hr
  have hle := hf.le f hf'
  rw [hm] at hle ⊢
  unfold bump; rw [upd_apply]; simp; omega

/-- Withdrawing request `r` from an entry it got, answered as done, leaves `r` out of line and
still among that entry's requesters. -/
theorem withdraw_out {s : St} (hs : InvW s) {y : SEnt} (hy : y ∈ s.tab) {r : Rid} (hr : r ∈ y.who)
    {t : List SEnt} (ht : withdraw s.tab y r = .done t) : Out t r ∧ ∃ z ∈ t, r ∈ z.who := by
  rcases withdraw_spec s.tab y r with ⟨h, -⟩ | ⟨h, h1, h2, h3⟩ | ⟨h, hq, -⟩ <;> rw [h] at ht <;>
    cases ht
  · refine ⟨fun z hz hrz hzl => ?_, y, hy, hr⟩
    have e : z = y := nodup_rid hs.nd hz hy (hs.one z hz y hy r hrz hr)
    subst e
    rcases h3 with h3 | h3
    · cases hst : z.st <;> simp_all [SSt.inLine]
    · exact h3
  · refine ⟨fun z hz hrz _ => ?_, wdrawF y.rid r (!others y r) y, List.mem_map_of_mem hy, ?_⟩
    · obtain ⟨z0, hz0, rfl⟩ := List.mem_map.1 hz
      have hr0 : r ∈ z0.who := by split at hrz <;> exact hrz
      have e : z0 = y := nodup_rid hs.nd hz0 hy (hs.one z0 hz0 y hy r hr0 hr)
      subst e; simp [hq]
    · rw [(moves_wdraw y.rid r _).2.2.2.1]; exact hr

/-- A cancel on the server by the request's id that was not too late leaves it `Safe`, given
the table and `withdrawn_requests` after it (`cancelNet`, `cancelW`). -/
theorem cancelNet_safe {cfg : Cfg} (hc : Fenced cfg) {s : St} (hs : InvW s) {r : Rid}
    (hl : (cancelNet cfg s r).2 = false) (s' : St) (h1 : s'.tab = (cancelNet cfg s r).1)
    (h2 : s'.wdn = cancelW cfg s r) : Safe s' r := by
  unfold cancelNet at h1 hl; split at h1
  · next hn =>
    have h1' : s'.tab = s.tab := h1
    refine ⟨fun y hy hr => absurd hr (entryOf_none_who hc.first hn y (h1' ▸ hy)), Or.inl ?_⟩
    rw [h2]; unfold cancelW; simp [hc.fence, hn]
  · next y hy =>
    obtain ⟨hym, hry⟩ := entryOf_who hc.first hs hy
    split at h1
    · next t ht =>
      obtain ⟨ho, z, hz, hrz⟩ := withdraw_out hs hym hry ht
      have h1' : s'.tab = t := h1
      exact ⟨h1' ▸ ho, Or.inr (Or.inl ⟨z, h1' ▸ hz, hrz⟩)⟩
    · next ht => rw [hy] at hl; simp only [ht] at hl; cases hl

/-- No step puts a marked request that is `Safe` in line. -/
theorem not_src {cfg : Cfg} (hc : Fenced cfg) {s : St} (hf : FlyOk s) (a : Act)
    {r : Rid} (hm : Marked s r) (h : Safe s r) : ¬ Src cfg s a r := by
    rintro ⟨hw, hn, ⟨got, -, ⟨l, hl, hlw⟩, hd⟩ | ⟨k, f, ch, v, hk, hfw, hok⟩⟩
    · rw [hc.den] at hd
      rcases hm with ⟨l', hl', h'⟩ | hd'
      · rw [hl] at hl'; cases hl'; rw [hlw] at h'; simp at h'
      · rcases hd with hd | hd
        · cases hd
        · rw [hd] at hd'; cases hd'
    · have hfor : f.isFor r = true := by simp [Fly.isFor, hfw]
      rcases h.2 with hw' | ⟨y, hy, hry⟩ | hq
      · exact hw hw'
      · exact entryOf_none_who hc.first hn y hy hry
      · rcases hok with ⟨-, hok⟩ | ⟨-, -, hre⟩
        · rw [hf.ok f (fly_mem hk)] at hok; cases hok
        · rw [refused_old hc.sess (hq f (fly_mem hk) hfor)] at hre; cases hre

/-- Once marked, a step keeps a request `Safe`: no step puts it in line again. -/
theorem safe_keep {cfg : Cfg} (hc : Fenced cfg) {s : St} (hf : FlyOk s) (a : Act)
    {r : Rid} (hm : Marked s r) (h : Safe s r) : Safe (step cfg s a) r := by
  have hns := not_src hc hf a hm h
  refine ⟨fun z hz hr hl => ?_, ?_⟩
  · rcases track_step cfg s a hz hr with ⟨y, hy, hry, hyl, hwd, -⟩ | hsrc
    · exact hwd r (h.1 y hy hry (hyl hl))
    · exact absurd hsrc hns
  · rcases h.2 with hw | ⟨y, hy, hry⟩ | hq
    · exact Or.inl (wdn_step cfg s a hw)
    · obtain ⟨z, hz, -, hrz⟩ := who_step (cfg := cfg) hy hry a
      exact Or.inr (Or.inl ⟨z, hz, hrz⟩)
    · refine Or.inr (Or.inr fun f hf' hfor => ?_)
      rcases fly_step hc.lock hc.kill s a hf' with hf' | ⟨m, e, l, rfl, rfl, hl, hlw, hd⟩ |
          ⟨m, on, -, rfl⟩
      · exact Nat.lt_of_lt_of_le (hq f hf' hfor) (ep_step hc.loss s a _)
      · simp [Fly.isFor] at hfor; subst hfor
        rw [hc.den] at hd
        rcases hm with ⟨l', hl', h'⟩ | hd'
        · rw [hl] at hl'; cases hl'; rw [hlw] at h'; simp at h'
        · rcases hd with hd | hd
          · cases hd
          · simp [hd] at hd'
      · simp [Fly.isFor] at hfor

end Upstream
