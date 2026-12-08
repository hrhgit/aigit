import AigitFormal.Upstream.Landed

/-!
# (d) A landing request is neither lost nor queued twice, without request ids

The machine sends each local request that is still open (`up.rs` `send_requests`). It first
asks the server's `show` of the change: the version landed, or the change's last request is
this version (a `new` entry takes it only while it waits; a `sending` one whatever its result),
and the entry takes that answer (`asked`). Otherwise it records the entry as `sending` and
calls `enqueue`; the answer may be lost, leaving it `sending`. The server's request ids are
not modelled: they expire after 7 days and nothing here relies on them (`gaps.md` 2).

Premise: the core keeps at most one open queue entry per change (`free`), so while an entry
is open, nothing else changes its change's last request on the server.

* `enqueued_once`: every request is put into the server's queue at most once, however often
  answers were lost, calls repeated, the service killed.
* `lands_once`: every request lands at most once.
* `request_kept`: nothing (a crash of the service included) removes a local request or changes
  its change or version.
* `request_reaches`: an open entry that is sent and gets its answer is `sent` or `landed`.
-/

set_option linter.unusedSimpArgs false

namespace Upstream

/-- The request of each landing commit the server made. -/
def landRids : List Commit → List Rid
  | [] => []
  | .land r _ :: cs => r :: landRids cs
  | _ :: cs => landRids cs

theorem landRids_append (a b : List Commit) : landRids (a ++ b) = landRids a ++ landRids b := by
  induction a with
  | nil => rfl
  | cons c cs ih => cases c <;> simp [landRids, ih]

structure InvD (s : St) : Prop where
  bound : ∀ m e x, s.lq m e = some x → e < s.next m
  one   : ∀ m e e' x x', s.lq m e = some x → s.lq m e' = some x' → x.st.isOpen → x'.st.isOpen →
            x.ch = x'.ch → e = e'
  nd    : s.enqLog.Nodup
  acc   : ∀ r, (s.queue.map (·.1)).count r + (landRids s.landings).count r + s.rejected.count r
            = s.enqLog.count r
  sent  : ∀ r ∈ s.enqLog, ∃ x, s.lq r.m r.e = some x ∧ x.st ≠ .new ∧
            (x.st = .sending → s.last r.m x.ch = some (r, x.v))

theorem invD_init : InvD St.init := by
  constructor <;> simp [St.init, landRids]

/-- Changing only the state of one existing entry. -/
theorem InvD.relabel {s : St} (hs : InvD s) {m e : Nat} {x : Entry} (hx : s.lq m e = some x)
    (st : EState) (hopen : st.isOpen → x.st.isOpen)
    (hsent : ⟨m, e⟩ ∈ s.enqLog → st ≠ .new ∧ (st = .sending → s.last m x.ch = some (⟨m, e⟩, x.v))) :
    InvD { s with lq := setE s m e (some { x with st := st }) } := by
  have get : ∀ m' e' y, setE s m e (some { x with st := st }) m' e' = some y →
      (m' = m ∧ e' = e ∧ y = { x with st := st }) ∨ ((m' ≠ m ∨ e' ≠ e) ∧ s.lq m' e' = some y) := by
    intro m' e' y h; rw [setE_apply] at h; split at h
    · next hme => cases h; exact Or.inl ⟨hme.1, hme.2, rfl⟩
    · next hme => exact Or.inr ⟨by omega, h⟩
  refine ⟨fun m' e' y hy => ?_, fun m' e1 e2 y1 y2 h1 h2 o1 o2 hc => ?_, hs.nd, hs.acc,
    fun r hr => ?_⟩
  · rcases get m' e' y hy with ⟨rfl, rfl, rfl⟩ | ⟨_, hy⟩
    · exact hs.bound _ _ _ hx
    · exact hs.bound _ _ _ hy
  · rcases get m' e1 y1 h1 with ⟨hm1, he1, hy1⟩ | ⟨hne1, h1'⟩ <;>
      rcases get m' e2 y2 h2 with ⟨hm2, he2, hy2⟩ | ⟨hne2, h2'⟩
    · omega
    · subst hm1 he1 hy1; exact hs.one _ _ _ _ _ hx h2' (hopen o1) o2 hc
    · subst hm2 he2 hy2; exact hs.one _ _ _ _ _ h1' hx o1 (hopen o2) hc
    · exact hs.one _ _ _ _ _ h1' h2' o1 o2 hc
  · obtain ⟨y, hy, hn, hl⟩ := hs.sent r hr
    simp only [setE_apply]
    split
    · next hme =>
      obtain ⟨hm, he⟩ := hme
      have hr' : r = ⟨m, e⟩ := by cases r; simp_all
      subst hr'
      rw [hx] at hy; cases hy
      obtain ⟨h1, h2⟩ := hsent hr
      exact ⟨_, rfl, h1, h2⟩
    · exact ⟨y, hy, hn, hl⟩

theorem recon_cases {h : List Commit} {q : Nat → Option Entry} {e : Nat} {y : Entry}
    (hr : recon h q e = some y) :
    q e = some y ∨ ∃ x, q e = some x ∧ y = { x with st := .landed } := by
  unfold recon at hr
  split at hr
  · next x hx =>
    split at hr
    · cases hr; exact Or.inr ⟨x, hx, rfl⟩
    · left; rw [hx] at hr ⊢; exact hr
  · cases hr

theorem recon_none {h : List Commit} {q : Nat → Option Entry} {e : Nat} :
    recon h q e = none ↔ q e = none := by
  unfold recon; split
  · next x hx => split <;> simp [hx]
  · next hx => simp [hx]

theorem invD_step {cfg : Cfg} (hd : cfg.dbLoss = false) {s : St} (hs : InvD s) (a : Act) :
    InvD (step cfg s a) := by
  cases a with
  | lose m e => simp only [step, hd]; split <;> simp_all
  | land =>
    simp only [step]; split
    · exact hs
    · next r ch v rest hq =>
      refine ⟨hs.bound, hs.one, hs.nd, fun r' => ?_, hs.sent⟩
      have := hs.acc r'
      rw [hq] at this
      simp only [List.map_cons, List.count_cons, landRids_append, landRids,
        List.count_append] at this ⊢
      simp at this ⊢; omega
  | reject =>
    simp only [step]; split
    · exact hs
    · next r ch v rest hq =>
      refine ⟨hs.bound, hs.one, hs.nd, fun r' => ?_, hs.sent⟩
      have := hs.acc r'
      rw [hq] at this
      simp only [List.map_cons, List.count_cons, List.count_append] at this ⊢
      simp at this ⊢; omega
  | request m ch v =>
    simp only [step]; split
    · next hfree =>
      have hnone : s.lq m (s.next m) = none := by
        cases h : s.lq m (s.next m) with
        | none => rfl
        | some x => exact absurd (hs.bound _ _ _ h) (Nat.lt_irrefl _)
      have get : ∀ m' e' y, setE s m (s.next m) (some ⟨ch, v, .new⟩) m' e' = some y →
          (m' = m ∧ e' = s.next m ∧ y = ⟨ch, v, .new⟩) ∨ ((m' ≠ m ∨ e' ≠ s.next m) ∧ s.lq m' e' = some y) := by
        intro m' e' y h; rw [setE_apply] at h; split at h
        · next hme => cases h; exact Or.inl ⟨hme.1, hme.2, rfl⟩
        · next hme => exact Or.inr ⟨by omega, h⟩
      refine ⟨fun m' e' y hy => ?_, fun m' e1 e2 y1 y2 h1 h2 o1 o2 hc => ?_, hs.nd, hs.acc,
        fun r hr => ?_⟩
      · rcases get m' e' y hy with ⟨rfl, rfl, rfl⟩ | ⟨_, hy⟩
        · simp [upd_apply]
        · have := hs.bound _ _ _ hy; simp only [upd_apply]; split <;> (try subst_vars) <;> omega
      · have other : ∀ e' y', s.lq m e' = some y' → y'.st.isOpen → y'.ch ≠ ch := by
          intro e' y' hy' ho hch
          have hlt := hs.bound _ _ _ hy'
          simp only [free, List.all_eq_true, List.mem_range] at hfree
          have := hfree e' hlt
          rw [hy'] at this; simp_all
        rcases get m' e1 y1 h1 with ⟨hm1, he1, hy1⟩ | ⟨hne1, h1'⟩ <;>
          rcases get m' e2 y2 h2 with ⟨hm2, he2, hy2⟩ | ⟨hne2, h2'⟩
        · omega
        · subst hm1 hy1; exact absurd hc.symm (other _ _ h2' o2)
        · subst hm2 hy2; exact absurd hc (other _ _ h1' o1)
        · exact hs.one _ _ _ _ _ h1' h2' o1 o2 hc
      · obtain ⟨y, hy, hn, hl⟩ := hs.sent r hr
        refine ⟨y, ?_, hn, hl⟩
        dsimp only; rw [setE_apply]; split
        · next hme => obtain ⟨h1, h2⟩ := hme; rw [h1, h2, hnone] at hy; cases hy
        · exact hy
    · exact hs
  | markSending m e =>
    simp only [step]; split
    · next x hx =>
      split
      · next hn =>
        refine hs.relabel hx _ (fun _ => by rw [hn]; rfl) (fun hr => ?_)
        obtain ⟨y, hy, hn', _⟩ := hs.sent _ hr
        simp only at hy; rw [hx] at hy; cases hy; exact absurd hn hn'
      · exact hs
    · exact hs
  | localLand m e =>
    simp only [step]; split
    · next x hx =>
      split
      · exact { hs.relabel hx .landed (by simp [EState.isOpen]) (fun _ => by simp) with }
      · exact hs
    · exact hs
  | query m e =>
    simp only [step]; split
    · next x hx =>
      split
      · split
        · exact hs.relabel hx .rejected (by simp [EState.isOpen]) (fun _ => by simp)
        · exact hs
      · exact hs
    · exact hs
  | sendEnq m e g =>
    simp only [step]; split
    · next x hx =>
      split
      · next hopen =>
        split
        · next st hst =>
          refine hs.relabel hx st (fun _ => by rcases hopen with h | h <;> simp [h, EState.isOpen])
            (fun _ => ?_)
          unfold asked at hst; split at hst
          · cases hst; simp
          · split at hst
            · split at hst
              · cases hst; simp
              · cases hst
            · cases hst
        · next hnone =>
          have hnot : (⟨m, e⟩ : Rid) ∉ s.enqLog := by
            intro hr
            obtain ⟨y, hy, hn, hl⟩ := hs.sent _ hr
            simp only at hy; rw [hx] at hy; cases hy
            have hsd : x.st = .sending := by rcases hopen with h | h <;> simp_all
            have := hl hsd
            unfold asked at hnone; split at hnone
            · cases hnone
            · rw [this] at hnone; simp [hsd] at hnone
          have hrel := hs.relabel hx (if g then .sent else .sending)
            (fun _ => by rcases hopen with h | h <;> simp [h, EState.isOpen])
            (fun hr => absurd hr hnot)
          refine ⟨hrel.bound, hrel.one, ?_, fun r => ?_, fun r hr => ?_⟩
          · rw [List.nodup_append]
            exact ⟨hs.nd, by simp, fun a ha b hb => by
              simp at hb; subst hb; intro h; subst h; exact hnot ha⟩
          · have := hs.acc r
            simp only [List.map_append, List.count_append] at this ⊢
            simp at this ⊢; omega
          · simp only [List.mem_append, List.mem_singleton] at hr
            have hlast : ∀ m' c, upd s.last m (upd (s.last m) x.ch (some (⟨m, e⟩, x.v))) m' c =
                if m' = m ∧ c = x.ch then some (⟨m, e⟩, x.v) else s.last m' c := by
              intro m' c; simp only [upd_apply]; by_cases h1 : m' = m <;> by_cases h2 : c = x.ch <;>
                simp_all [upd_apply]
            rcases hr with hr | rfl
            · obtain ⟨y, hy, hn, hl⟩ := hrel.sent r hr
              refine ⟨y, hy, hn, fun hsd => ?_⟩
              dsimp only; rw [hlast]; split
              · next hme =>
                obtain ⟨hm, hc⟩ := hme
                -- `r`'s entry and `(m, e)` are both open for the same change: the same entry.
                have hy' : s.lq r.m r.e = some y ∨ (r.m = m ∧ r.e = e) := by
                  simp only [setE_apply] at hy; split at hy
                  · next h => exact Or.inr h
                  · exact Or.inl hy
                rcases hy' with hy' | ⟨h1, h2⟩
                · have := hs.one m r.e e y x (hm ▸ hy') hx (by simp [hsd, EState.isOpen])
                    (by rcases hopen with h | h <;> simp [h, EState.isOpen]) hc
                  have hr' : r = ⟨m, e⟩ := by cases r; simp_all
                  exact absurd (hr' ▸ hr) hnot
                · have hr' : r = ⟨m, e⟩ := by cases r; simp_all
                  exact absurd (hr' ▸ hr) hnot
              · exact hl hsd
            · refine ⟨{ x with st := if g then .sent else .sending }, by simp [setE_apply], ?_,
                fun _ => by simp [hlast]⟩
              split <;> simp
      · exact hs
    · exact hs
  | follow m =>
    simp only [step]; split
    · have get : ∀ m' e' y, upd s.lq m (recon (s.smain m) (s.lq m)) m' e' = some y →
          s.lq m' e' = some y ∨ ∃ x, s.lq m' e' = some x ∧ y = { x with st := .landed } := by
        intro m' e' y h; simp only [upd_apply] at h; split at h
        · subst_vars; exact recon_cases h
        · exact Or.inl h
      refine ⟨fun m' e' y hy => ?_, fun m' e1 e2 y1 y2 h1 h2 o1 o2 hc => ?_, hs.nd, hs.acc,
        fun r hr => ?_⟩
      · rcases get m' e' y hy with h | ⟨x, h, _⟩ <;> exact hs.bound _ _ _ h
      · rcases get m' e1 y1 h1 with h1 | ⟨x1, h1, rfl⟩
        · rcases get m' e2 y2 h2 with h2 | ⟨x2, h2, rfl⟩
          · exact hs.one _ _ _ _ _ h1 h2 o1 o2 hc
          · simp [EState.isOpen] at o2
        · simp [EState.isOpen] at o1
      · obtain ⟨y, hy, hn, hl⟩ := hs.sent r hr
        simp only [upd_apply]; split
        · subst_vars
          unfold recon; simp only [hy]; split
          · exact ⟨_, rfl, by simp, by simp⟩
          · exact ⟨y, rfl, hn, hl⟩
        · exact ⟨y, hy, hn, hl⟩
    · exact hs
  | _ => simp only [step]; (repeat' split) <;> exact ⟨hs.1, hs.2, hs.3, hs.4, hs.5⟩

theorem invD_reach {cfg : Cfg} (hd : cfg.dbLoss = false) {s : St} (h : Reach cfg s) : InvD s := by
  induction h with
  | init => exact invD_init
  | step a _ ih => exact invD_step hd ih a

theorem enqueued_once {cfg : Cfg} (hd : cfg.dbLoss = false) {s : St} (hr : Reach cfg s)
    (r : Rid) : s.enqLog.count r ≤ 1 := by
  rw [List.Nodup.count (invD_reach hd hr).nd]; split <;> omega

theorem lands_once {cfg : Cfg} (hd : cfg.dbLoss = false) {s : St} (hr : Reach cfg s) (r : Rid) :
    (landRids s.landings).count r ≤ 1 := by
  have := (invD_reach hd hr).acc r
  have := enqueued_once hd hr r
  omega

theorem setE_kept {s : St} {m e m' e' : Nat} {x x' : Entry} (h : s.lq m e = some x)
    (h' : s.lq m' e' = some x') (st : EState) :
    ∃ st2, setE s m' e' (some { x' with st := st }) m e = some { x with st := st2 } := by
  rw [setE_apply]; split
  · next hme => obtain ⟨rfl, rfl⟩ := hme; rw [h] at h'; cases h'; exact ⟨st, rfl⟩
  · exact ⟨x.st, by simp [h]⟩

theorem request_kept {cfg : Cfg} (hd : cfg.dbLoss = false) {s : St} (hr : Reach cfg s) (a : Act) {m e : Nat} {x : Entry}
    (h : s.lq m e = some x) : ∃ st, (step cfg s a).lq m e = some { x with st := st } := by
  have keep : ∃ st, s.lq m e = some { x with st := st } := ⟨x.st, by simp [h]⟩
  cases a with
  | request m' ch v =>
    simp only [step]; split
    · dsimp only; rw [setE_apply]; split
      · next hme =>
        obtain ⟨rfl, rfl⟩ := hme
        exact absurd ((invD_reach hd hr).bound _ _ _ h) (Nat.lt_irrefl _)
      · exact keep
    · exact keep
  | follow m' =>
    simp only [step]; split
    · simp only [upd_apply]; split
      · subst_vars; unfold recon; simp only [h]; split
        · exact ⟨_, rfl⟩
        · exact ⟨x.st, rfl⟩
      · exact keep
    · exact keep
  | localLand m' e' =>
    simp only [step]; split
    · next x' hx' => split
                     · exact setE_kept h hx' _
                     · exact keep
    · exact keep
  | markSending m' e' =>
    simp only [step]; split
    · next x' hx' => split
                     · exact setE_kept h hx' _
                     · exact keep
    · exact keep
  | sendEnq m' e' g =>
    simp only [step]; split
    · next x' hx' => split
                     · split
                       · exact setE_kept h hx' _
                       · exact setE_kept h hx' _
                     · exact keep
    · exact keep
  | query m' e' =>
    simp only [step]; split
    · next x' hx' => split
                     · split
                       · exact setE_kept h hx' _
                       · exact keep
                     · exact keep
    · exact keep
  | lose m' e' =>
    simp only [step]; split
    · next x' hx' => split
                     · exact setE_kept h hx' _
                     · exact keep
    · exact keep
  | _ => simp only [step]; (repeat' split) <;> exact keep

theorem request_reaches {cfg : Cfg} {s : St} {m e : Nat} {x : Entry} (h : s.lq m e = some x)
    (hx : x.st = .new ∨ x.st = .sending) :
    ∃ y, (step cfg s (.sendEnq m e true)).lq m e = some y ∧ (y.st = .sent ∨ y.st = .landed) := by
  simp only [step, h, hx]
  split
  · split
    · next st hst =>
      refine ⟨{ x with st := st }, by simp [setE_apply], ?_⟩
      unfold asked at hst; split at hst
      · cases hst; simp
      · split at hst
        · split at hst
          · cases hst; simp
          · cases hst
        · cases hst
    · exact ⟨{ x with st := .sent }, by simp [setE_apply], by simp⟩
  · simp_all

end Upstream
