import AigitFormal.Upstream.Landed
import AigitFormal.Upstream.Tab

/-!
# (d) A landing request is recognized by its exact request id

The local center asks `aigit-upstream` before it lands (`pre-land`): the plugin writes a
`state.db` row `new` for the entry and answers that it waits. The service sends each row that
is `new` or `sending` (`up/requests/mod.rs` `send_landing`): it first asks the server's `show`
of the change; the version landed and was not taken back (`settling`), or the change's last
request has this request's exact id, or (a row that is `sending`) an entry anywhere in the
server's queue has it: the row takes that entry (`sent`). Otherwise it writes `sending` and
calls `enqueue`; the answer may be lost, leaving it `sending`. The core keeps each entry's
request id for good (`queue.request_id`), so nothing here depends on its 7-day request cache.
The results (`up/requests/settle.rs` `check_requests`) are read back by the entry's number.

These hold with `Cfg.oldAsk` off (the plugin before upfix4 took the change's last request of
the same version as this one, `Counter.lean` `s1_old_takes_rejected`), and need nothing else:

* `request_kept`: nothing (a crash of the service, `state.db` losing writes included) removes
  a local queue entry or changes its change or version.
* `request_reaches`: a row that is `new` or `sending`, sent while its entry waits, with the
  answer received, ends up `sent` to a server entry of the same change and version that this
  request was put into (its own, or the one of the same version already in line), `settling`
  because the version landed on the server, or `denied` because a newer version is in line.
* `rejected_by_server`: a row turned down as rejected (`denied` or `told`) is so because the
  server rejected an entry of the same change and version this request was put into.
-/

set_option linter.unusedSimpArgs false

namespace Upstream

/-- Local facts with no premise: entries are numbered below `next`; a `state.db` row is for a
local entry of the same change and version. -/
structure InvB (s : St) : Prop where
  bound : ∀ m e x, s.lq m e = some x → e < s.next m
  row   : ∀ m e x, s.db m e = some x → ∃ l, s.lq m e = some l ∧ l.ch = x.ch ∧ l.v = x.v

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

theorem keepQ_step {cfg : Cfg} {s : St} (hb : ∀ m e x, s.lq m e = some x → e < s.next m)
    (a : Act) : KeepQ s (step cfg s a) := by
  cases a with
  | request m ch v =>
    simp only [step]; split
    · have hnone : s.lq m (s.next m) = none := by
        cases h : s.lq m (s.next m) with
        | none => rfl
        | some x => exact absurd (hb _ _ _ h) (Nat.lt_irrefl _)
      refine ⟨fun m' e x hx => ?_, fun m' e y hy => ?_, fun m' => ?_⟩
      · dsimp only; rw [setL_apply]; split
        · next he => obtain ⟨rfl, rfl⟩ := he; rw [hnone] at hx; cases hx
        · exact ⟨x, hx, rfl, rfl⟩
      · dsimp only at hy; rw [setL_apply] at hy; split at hy
        · next he => obtain ⟨rfl, rfl⟩ := he; exact Or.inr ⟨hnone, by simp⟩
        · exact Or.inl ⟨y, hy, rfl, rfl⟩
      · dsimp only; simp only [upd_apply]; split <;> (try subst_vars) <;> omega
    · exact keepQ_same rfl rfl
  | forge m n v =>
    simp only [step]; split
    · exact keepQ_recon _ rfl rfl
    · exact keepQ_same rfl rfl
  | localLand m e =>
    simp only [step]; split
    · next x hx => split
                   · exact keepQ_setL hx _ rfl rfl
                   · exact keepQ_same rfl rfl
    · exact keepQ_same rfl rfl
  | reset m => exact keepQ_recon _ rfl rfl
  | gitReset m => exact keepQ_recon _ rfl rfl
  | follow m =>
    simp only [step]; split
    · exact keepQ_recon _ rfl rfl
    · exact keepQ_same rfl rfl
  | preLand m e =>
    simp only [step]; split
    · next l hl =>
      split
      · split
        · exact keepQ_same rfl rfl
        · split
          · exact keepQ_setL hl _ rfl rfl
          · exact keepQ_setL hl _ rfl rfl
          · split
            · exact keepQ_same rfl rfl
            · exact keepQ_setL hl _ rfl rfl
          · exact keepQ_same rfl rfl
      · exact keepQ_same rfl rfl
    · exact keepQ_same rfl rfl
  | settle m e =>
    simp only [step]; split
    · next x l hx hl =>
      split
      · (repeat' split) <;> exact keepQ_same rfl rfl
      · split
        · exact keepQ_setL hl _ rfl rfl
        · exact keepQ_same rfl rfl
      · exact keepQ_same rfl rfl
    · exact keepQ_same rfl rfl
  | _ => simp only [step]; (repeat' split) <;> exact keepQ_same rfl rfl

theorem fromSetD {s : St} {m e m' e' : Nat} {o : Option Row} {x : Row}
    (hrow : ∀ m e x, s.db m e = some x → ∃ l, s.lq m e = some l ∧ l.ch = x.ch ∧ l.v = x.v)
    (hx : setD s m e o m' e' = some x)
    (ho : ∀ y, o = some y → ∃ l, s.lq m e = some l ∧ l.ch = y.ch ∧ l.v = y.v) :
    ∃ l, s.lq m' e' = some l ∧ l.ch = x.ch ∧ l.v = x.v := by
  rw [setD_apply] at hx; split at hx
  · next he => obtain ⟨rfl, rfl⟩ := he; exact ho x hx
  · exact hrow _ _ _ hx

/-- After any action, a `state.db` row is for an entry the local queue had before. -/
theorem row_old {cfg : Cfg} {s : St} (hs : InvB s) (a : Act) {m e : Nat} {x : Row}
    (hx : (step cfg s a).db m e = some x) : ∃ l, s.lq m e = some l ∧ l.ch = x.ch ∧ l.v = x.v := by
  have same := fun {m e : Nat} {x : Row} (h : s.db m e = some x) => hs.row m e x h
  have rowOf : ∀ {m e : Nat} {x : Row} (st : DSt), s.db m e = some x → ∀ y,
      some ({ x with st := st } : Row) = some y → ∃ l, s.lq m e = some l ∧ l.ch = y.ch ∧ l.v = y.v := by
    intro m e x st hx y hy; cases hy
    obtain ⟨l, hl, h1, h2⟩ := hs.row _ _ _ hx; exact ⟨l, hl, h1, h2⟩
  cases a with
  | preLand m' e' =>
    simp only [step] at hx; split at hx
    · next l hl =>
      split at hx
      · split at hx
        · exact fromSetD hs.row hx (fun y h => by cases h; exact ⟨l, hl, rfl, rfl⟩)
        · next x' hx' =>
          split at hx
          · exact fromSetD hs.row hx (rowOf _ hx')
          · exact same hx
          · split at hx
            · exact same hx
            · exact fromSetD hs.row hx (rowOf _ hx')
          · exact same hx
      · exact same hx
    · exact same hx
  | markSending m' e' =>
    simp only [step] at hx; split at hx
    · next x' hx' => split at hx
                     · exact fromSetD hs.row hx (rowOf _ hx')
                     · exact same hx
    · exact same hx
  | sendEnq m' e' got =>
    simp only [step] at hx; split at hx
    · next x' l hx' hl =>
      split at hx
      · split at hx
        · exact fromSetD hs.row hx (rowOf _ hx')
        · exact fromSetD hs.row hx (rowOf _ hx')
      · exact same hx
    · exact same hx
  | query m' e' =>
    simp only [step] at hx; split at hx
    · next x' hx' =>
      (repeat' split at hx) <;>
        first
        | exact same hx
        | exact fromSetD hs.row hx (rowOf _ hx')
    · exact same hx
  | settle m' e' =>
    simp only [step] at hx; split at hx
    · next x' l hx' hl =>
      (repeat' split at hx) <;>
        first
        | exact same hx
        | exact fromSetD hs.row hx (rowOf _ hx')
    · exact same hx
  | lose m' e' all =>
    simp only [step] at hx; split at hx
    · split at hx
      · next x' hx' =>
        (repeat' split at hx) <;>
          first
          | exact same hx
          | exact fromSetD hs.row hx (rowOf _ hx')
          | exact fromSetD hs.row hx (fun _ h => by cases h)
      · exact same hx
    · exact same hx
  | recover m' e' =>
    simp only [step] at hx; split at hx
    · next l hl _ =>
      split at hx
      · exact fromSetD hs.row hx (fun y h => by cases h; exact ⟨l, hl, rfl, rfl⟩)
      · exact same hx
    · exact same hx
  | _ => simp only [step] at hx; (repeat' split at hx) <;> exact same hx

theorem invB_step {cfg : Cfg} {s : St} (hs : InvB s) (a : Act) : InvB (step cfg s a) := by
  have hq := keepQ_step (cfg := cfg) hs.bound a
  refine ⟨fun m e y hy => ?_, fun m e x hx => ?_⟩
  · rcases hq.2.1 m e y hy with ⟨x, hx, _⟩ | ⟨_, h⟩
    · exact Nat.lt_of_lt_of_le (hs.bound _ _ _ hx) (hq.2.2 m)
    · exact h
  · obtain ⟨l, hl, h1, h2⟩ := row_old hs a hx
    obtain ⟨y, hy, h3, h4⟩ := hq.1 _ _ _ hl
    exact ⟨y, hy, h3.trans h1, h4.trans h2⟩

theorem invB_reach {cfg : Cfg} {s : St} (h : Reach cfg s) : InvB s := by
  induction h with
  | init => constructor <;> simp [St.init]
  | step a _ ih => exact invB_step ih a

theorem request_kept {cfg : Cfg} {s : St} (hr : Reach cfg s) (a : Act) {m e : Nat} {x : LEnt}
    (h : s.lq m e = some x) :
    ∃ y, (step cfg s a).lq m e = some y ∧ y.ch = x.ch ∧ y.v = x.v :=
  (keepQ_step (invB_reach hr).bound a).1 m e x h

end Upstream
