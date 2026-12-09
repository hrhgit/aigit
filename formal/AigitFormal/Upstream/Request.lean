import AigitFormal.Upstream.Landed

/-!
# (d) The local queue keeps every request

The local center's queue entries are the requests: `aigit-upstream` keeps no row of its own per
request (upreq), it reconciles against the local queue each time. So nothing must take an entry
away or change what it asks for:

* `request_kept`: nothing (a crash of the service, `state.db` losing writes, any cancel or
  reconciling step included) removes a local queue entry or changes its change or version; only
  its state changes.
-/

set_option linter.unusedSimpArgs false

namespace Upstream

/-- Local facts with no premise: entries are numbered below `next`. -/
structure InvB (s : St) : Prop where
  bound : ∀ m e x, s.lq m e = some x → e < s.next m

theorem recon_some {h : List Commit} {q : Nat → Option LEnt} {e : Nat} {y : LEnt}
    (hr : recon h q e = some y) : ∃ x, q e = some x ∧ y.ch = x.ch ∧ y.v = x.v := by
  unfold recon at hr; split at hr
  · next x hx => split at hr
                 · cases hr; exact ⟨x, hx, rfl, rfl⟩
                 · rw [hx] at hr; cases hr; exact ⟨_, hx, rfl, rfl⟩
  · cases hr

theorem recon_of {h : List Commit} {q : Nat → Option LEnt} {e : Nat} {x : LEnt}
    (hx : q e = some x) : ∃ y, recon h q e = some y ∧ y.ch = x.ch ∧ y.v = x.v := by
  unfold recon; simp only [hx]; split
  · exact ⟨_, rfl, rfl, rfl⟩
  · exact ⟨x, rfl, rfl, rfl⟩

/-- The local queue after an action: every entry is still there with its change and version,
and an entry that is there now was there before, or is the new one at `next`. -/
def KeepQ (s s' : St) : Prop :=
  (∀ m e x, s.lq m e = some x → ∃ y, s'.lq m e = some y ∧ y.ch = x.ch ∧ y.v = x.v) ∧
  (∀ m e y, s'.lq m e = some y →
    (∃ x, s.lq m e = some x ∧ y.ch = x.ch ∧ y.v = x.v) ∨ (s.lq m e = none ∧ e < s'.next m)) ∧
  (∀ m, s.next m ≤ s'.next m)

theorem keepQ_same {s s' : St} (h1 : s'.lq = s.lq) (h2 : s'.next = s.next) : KeepQ s s' := by
  refine ⟨fun m e x hx => ⟨x, by rw [h1]; exact hx, rfl, rfl⟩,
    fun m e y hy => Or.inl ⟨y, by rw [h1] at hy; exact hy, rfl, rfl⟩, fun m => Nat.le_of_eq (by rw [h2])⟩

theorem keepQ_setL {s s' : St} {m e : Nat} {x : LEnt} (hx : s.lq m e = some x) (st : LSt)
    (h1 : s'.lq = setL s m e (some { x with st := st })) (h2 : s'.next = s.next) : KeepQ s s' := by
  refine ⟨fun m' e' y hy => ?_, fun m' e' y hy => ?_, fun m => Nat.le_of_eq (by rw [h2])⟩
  · rw [h1, setL_apply]; split
    · next he => obtain ⟨rfl, rfl⟩ := he; rw [hx] at hy; cases hy; exact ⟨_, rfl, rfl, rfl⟩
    · exact ⟨y, hy, rfl, rfl⟩
  · rw [h1, setL_apply] at hy; split at hy
    · next he => obtain ⟨rfl, rfl⟩ := he; cases hy; exact Or.inl ⟨x, hx, rfl, rfl⟩
    · exact Or.inl ⟨y, hy, rfl, rfl⟩

theorem keepQ_recon {s s' : St} {m : Nat} (h : List Commit)
    (h1 : s'.lq = upd s.lq m (recon h (s.lq m))) (h2 : s'.next = s.next) : KeepQ s s' := by
  refine ⟨fun m' e y hy => ?_, fun m' e y hy => ?_, fun m => Nat.le_of_eq (by rw [h2])⟩
  · rw [h1, upd_apply]; split
    · subst_vars; exact recon_of hy
    · exact ⟨y, hy, rfl, rfl⟩
  · rw [h1, upd_apply] at hy; split at hy
    · subst_vars; exact Or.inl (recon_some hy)
    · exact Or.inl ⟨y, hy, rfl, rfl⟩

theorem put_apply (q : Nat → Nat → Option LEnt) (m n : Nat) (w : Option LEnt) (m' e' : Nat) :
    upd q m (upd (q m) n w) m' e' = if m' = m ∧ e' = n then w else q m' e' := by
  simp only [upd_apply]; by_cases h1 : m' = m <;> by_cases h2 : e' = n <;> simp_all [upd_apply]

/-- A new entry at `next` on top of a queue change `q` that `KeepQ` allows. -/
theorem keepQ_new {s s' : St} {m : Nat} (hb : ∀ m e x, s.lq m e = some x → e < s.next m)
    {q : Nat → Nat → Option LEnt} (w : LEnt)
    (h1 : s'.lq = upd q m (upd (q m) (s.next m) (some w)))
    (h2 : s'.next = upd s.next m (s.next m + 1))
    (hq : KeepQ s { s with lq := q }) : KeepQ s s' := by
  refine ⟨fun m' e x hx => ?_, fun m' e y hy => ?_, fun m' => ?_⟩
  · obtain ⟨y, hy, h3, h4⟩ := hq.1 m' e x hx
    rw [h1, put_apply]; split
    · next h => obtain ⟨rfl, rfl⟩ := h; exact absurd (hb _ _ _ hx) (Nat.lt_irrefl _)
    · exact ⟨y, hy, h3, h4⟩
  · rw [h1, put_apply] at hy; split at hy
    · next h =>
      obtain ⟨rfl, rfl⟩ := h
      right; refine ⟨?_, by rw [h2]; simp⟩
      cases hx : s.lq m' (s.next m') with
      | none => rfl
      | some x => exact absurd (hb _ _ _ hx) (Nat.lt_irrefl _)
    · rcases hq.2.1 m' e y hy with h | ⟨h, h'⟩
      · exact Or.inl h
      · right; refine ⟨h, ?_⟩
        rw [h2]; simp only [upd_apply]; dsimp only at h'; split <;> (try subst_vars) <;> omega
  · rw [h2]; simp only [upd_apply]; split <;> (try subst_vars) <;> omega

theorem keepQ_cancelL {s s' : St} {m e : Nat} (h1 : s'.lq = cancelL s m e) (h2 : s'.next = s.next) :
    KeepQ s s' := by
  unfold cancelL at h1
  split at h1
  · next l hl => exact keepQ_setL hl .canceled h1 h2
  · exact keepQ_same h1 h2

theorem cancelA_keepQ (cfg : Cfg) (s : St) (m e : Nat) (y : SEnt) (got : Bool) :
    KeepQ s (cancelA cfg s m e y got) := by
  obtain ⟨_, lq, _, _, _, h, -, hlq, -⟩ := cancelA_shape cfg s m e y got
  rw [h]; rcases hlq with rfl | rfl
  · exact keepQ_same rfl rfl
  · exact keepQ_cancelL rfl rfl

theorem keepQ_step {cfg : Cfg} {s : St} (hb : ∀ m e x, s.lq m e = some x → e < s.next m)
    (a : Act) : KeepQ s (step cfg s a) := by
  cases a with
  | request m ch v =>
    simp only [step]; split
    · exact keepQ_new hb (q := s.lq) ⟨ch, v, .waiting⟩ rfl rfl (keepQ_same rfl rfl)
    · exact keepQ_same rfl rfl
  | replace m e v reach got =>
    simp only [step]; split
    · next l hl =>
      split
      · split
        · next s1 h =>
          obtain ⟨_, _, lq, _, _, _, hs1, -, hlq, -⟩ := cancelAsk_shape cfg s m e reach got
          rw [h] at hs1; subst hs1
          refine keepQ_new hb (q := lq) _ rfl rfl ?_
          rcases hlq with rfl | rfl
          · exact keepQ_same rfl rfl
          · exact keepQ_cancelL rfl rfl
        · next s1 h =>
          obtain ⟨_, _, lq, _, _, _, hs1, -, hlq, -⟩ := cancelAsk_shape cfg s m e reach got
          rw [h] at hs1; simp only at hs1; rw [hs1]
          rcases hlq with rfl | rfl
          · exact keepQ_same rfl rfl
          · exact keepQ_cancelL rfl rfl
      · exact keepQ_same rfl rfl
    · exact keepQ_same rfl rfl
  | askCancel m e reach got =>
    obtain ⟨_, _, lq, _, _, _, hs1, -, hlq, -⟩ := cancelAsk_shape cfg s m e reach got
    simp only [step]; rw [hs1]
    rcases hlq with rfl | rfl
    · exact keepQ_same rfl rfl
    · exact keepQ_cancelL rfl rfl
  | forge m n v =>
    simp only [step]; split
    · exact keepQ_recon _ rfl rfl
    · exact keepQ_same rfl rfl
  | reset m => exact keepQ_recon _ rfl rfl
  | gitReset m => exact keepQ_recon _ rfl rfl
  | follow m =>
    simp only [step]; split
    · exact keepQ_recon _ rfl rfl
    · exact keepQ_same rfl rfl
  | askRace m e got =>
    obtain ⟨_, _, lq, _, _, _, hs1, -, hlq, -⟩ := askRace_shape cfg s m e got
    rw [hs1]
    rcases hlq with rfl | rfl
    · exact keepQ_same rfl rfl
    · exact keepQ_cancelL rfl rfl
  | _ =>
    simp only [step, endL, commitF]; (repeat' split) <;>
      first
      | exact keepQ_same rfl rfl
      | exact keepQ_setL (by assumption) _ rfl rfl
      | exact keepQ_cancelL rfl rfl
      | exact cancelA_keepQ _ _ _ _ _ _

theorem invB_step {cfg : Cfg} {s : St} (hs : InvB s) (a : Act) : InvB (step cfg s a) := by
  have hq := keepQ_step (cfg := cfg) hs.bound a
  refine ⟨fun m e y hy => ?_⟩
  rcases hq.2.1 m e y hy with ⟨x, hx, _⟩ | ⟨_, h⟩
  · exact Nat.lt_of_lt_of_le (hs.bound _ _ _ hx) (hq.2.2 m)
  · exact h

theorem invB_reach {cfg : Cfg} {s : St} (h : Reach cfg s) : InvB s := by
  induction h with
  | init => constructor; simp [St.init]
  | step a _ ih => exact invB_step ih a

theorem request_kept {cfg : Cfg} {s : St} (hr : Reach cfg s) (a : Act) {m e : Nat} {x : LEnt}
    (h : s.lq m e = some x) :
    ∃ y, (step cfg s a).lq m e = some y ∧ y.ch = x.ch ∧ y.v = x.v :=
  (keepQ_step (invB_reach hr).bound a).1 m e x h

end Upstream
