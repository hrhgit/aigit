import AigitFormal.Upstream.LiveInv
import AigitFormal.Upstream.ReachesStep

/-!
# (h) Every request comes to an end

Liveness under explicit premises, as one statement about runs that exist: from any reachable
state, a waiting local entry `e` of machine `m` ends after one honest round of the service
(`round`), or it is in a server entry still in line; then whatever the server decides for that
entry (`Decides`), one more round ends it. "Ended" (`Final`) is: the local entry is not waiting
and the `state.db` row is in a final state (`DSt.done`). The premises are definitions:

* `round m e`: the service's loop for the row, with every answer received (`got = true`):
  `pre-land`, send, the cancel's call, the status query, fetch, follow, settle, `pre-land`
  again (the core asks again after `reaskAfter`).
* `Synced s m`: the machine's local main has only commits the server's main has (its own
  commits were pushed; a push the server refuses leaves the machine needing
  `aigit upstream reset`, and a `settling` row waits until then, `Counter.lean`
  `s7_stuck_without_settle`).
* `Decides i a`: the server lands, rejects or finds nothing to do for entry `i` (the fairness
  premise: the server's queue does not stop).
* the plugin after upfix4 (`oldAsk`, `noSettle` off).

What the final state says agrees with the server: `landed_by_server`, `rejected_by_server`;
`told reverted` does not always (`README` 18).
-/

set_option linter.unusedSimpArgs false

namespace Upstream

def DSt.done : DSt → Bool
  | .denied _ | .told _ | .noop | .landed | .canceled => true
  | _ => false

def Final (s : St) (m e : Nat) : Prop :=
  (∃ l, s.lq m e = some l ∧ l.st ≠ .waiting) ∧ ∃ x, s.db m e = some x ∧ x.st.done = true

def NotLose : Act → Prop
  | .lose _ _ _ => False
  | _ => True

/-- The row is still at work: being sent, sent, settling, canceling, its cancel pending. -/
def DSt.busy : DSt → Bool
  | .new | .sending | .sent _ | .settling | .canceling | .cancelPending _ => true
  | _ => false

/-- The row after the round's first three calls, before the status query. -/
def Mid : DSt → Bool
  | .sent _ | .settling | .canceling | .denied _ | .noop => true
  | _ => false

/-- The actions of the run: the service's calls for this row with the answer received, fetch
and follow, and any decision of the server. -/
def Honest (m e : Nat) : Act → Prop
  | .preLand m' e' | .query m' e' | .settle m' e' => m' = m ∧ e' = e
  | .sendEnq m' e' g | .cancelSrv m' e' g => m' = m ∧ e' = e ∧ g = true
  | .fetchMain m' | .follow m' => m' = m
  | .land _ | .reject _ | .noop _ => True
  | _ => False

theorem final_step {cfg : Cfg} {s : St} (hb : InvB s) {m e : Nat} (hf : Final s m e) {a : Act}
    (ha : Honest m e a) : Final (step cfg s a) m e := by
  obtain ⟨⟨l, hl, hw⟩, x, hx, hd⟩ := hf
  refine ⟨lq_ended_step hb.bound a hl hw, ?_⟩
  cases hs : x.st <;> simp only [hs, DSt.done] at hd <;>
  cases a <;> simp only [Honest] at ha <;>
    (try obtain ⟨rfl, rfl, rfl⟩ := ha) <;> (try obtain ⟨rfl, rfl⟩ := ha) <;> (try subst ha) <;>
    simp only [step, hl, hx, hs] <;> (repeat' split) <;> simp_all [DSt.done, setD_apply]

theorem final_run {cfg : Cfg} {s : St} (hr : Reach cfg s) {m e : Nat} (hf : Final s m e) :
    ∀ as : List Act, (∀ a ∈ as, Honest m e a) → Final (run cfg s as) m e
  | [], _ => hf
  | a :: as, h => final_run (hr.step a) (final_step (invB_reach hr) hf (h a (by simp)))
      as (fun b hb => h b (by simp [hb]))

/-! ## The calls that leave a row alone -/

section ids
variable {cfg : Cfg} {s : St} {m e : Nat} {x : Row}

theorem preLand_id {l : LEnt} (hl : s.lq m e = some l) (hx : s.db m e = some x)
    (hb : x.st.busy = true) : step cfg s (.preLand m e) = s := by
  cases hs : x.st <;> simp only [hs, DSt.busy] at hb <;> (try contradiction) <;> simp [step, hl, hx, hs]

theorem sendEnq_id (hx : s.db m e = some x) (hn : x.st ≠ .new) (hs : x.st ≠ .sending) :
    step cfg s (.sendEnq m e true) = s := by
  simp only [step, hx]; (repeat' split) <;> simp_all

theorem cancelSrv_id (hx : s.db m e = some x) (hc : ∀ io, x.st ≠ .cancelPending io) :
    step cfg s (.cancelSrv m e true) = s := by
  simp only [step, hx]; (repeat' split) <;> simp_all

theorem query_id (hx : s.db m e = some x) (hc : ∀ i, x.st ≠ .sent i) :
    step cfg s (.query m e) = s := by
  cases hs : x.st <;> simp_all [step]

theorem settle_id (hx : s.db m e = some x) (h1 : x.st ≠ .settling) (h2 : x.st ≠ .canceling) :
    step cfg s (.settle m e) = s := by
  simp only [step, hx]; (repeat' split) <;> simp_all

end ids

/-! ## The round's first three calls -/

section first
variable {cfg : Cfg} {s : St} {m e : Nat}

theorem preLand_res (hn : cfg.noSettle = false) (hr : Reach cfg s) {l : LEnt}
    (hl : s.lq m e = some l) (hw : l.st = .waiting) :
    let s' := step cfg s (.preLand m e)
    Final s' m e ∨ (s'.lq m e = some l ∧ ∃ x, s'.db m e = some x ∧ x.st.busy = true) := by
  intro s'
  cases hd : s.db m e with
  | none =>
    right; exact ⟨by simp [s', step, hl, hw, hd],
      ⟨l.ch, l.v, if !cfg.oldRebuildNew && s.asked m e then .sending else .new⟩,
      by simp [s', step, hl, hw, hd, setD_apply], by split <;> rfl⟩
  | some x =>
    by_cases hb : x.st.busy = true
    · right; rw [show s' = s from preLand_id hl hd hb]; exact ⟨hl, x, hd, hb⟩
    cases hs : x.st <;> simp only [hs, DSt.busy] at hb <;> try contradiction
    case canceled =>
      obtain ⟨l', hl', hw'⟩ := invC_reach hr m e x hd hs
      rw [hl] at hl'; cases hl'; exact absurd hw hw'
    all_goals
      left; refine ⟨⟨{ l with st := .denied }, by simp [s', step, hl, hw, hd, hs, hn, setL_apply], by simp⟩, ?_⟩
      simp [s', step, hl, hw, hd, hs, hn, setD_apply, DSt.done]

theorem cancelSrv_res (hb : InvB s) {x : Row} {io : Option Rid} (hx : s.db m e = some x)
    (hs : x.st = .cancelPending io) :
    let s' := step cfg s (.cancelSrv m e true)
    Final s' m e ∨ ∃ y, s'.db m e = some y ∧ Mid y.st = true := by
  intro s'
  obtain ⟨l, hl, -⟩ := hb.row m e x hx
  have hq : s'.lq m e = some l := by
    simp only [s', step, hx, hl, hs]; split <;> simp [hl]
  have hd : ∃ st, s'.db m e = some { x with st := st } ∧
      (st = .canceling ∨ (st = .canceled ∧ l.st ≠ .waiting) ∨ st = .settling ∨ ∃ i, st = .sent i) := by
    simp only [s', step, hx, hl, hs, ↓reduceIte]; split
    · refine ⟨if l.st = .waiting then .canceling else .canceled, by simp [setD_apply], ?_⟩
      by_cases hw : l.st = .waiting <;> simp [hw]
    · refine ⟨lateSt s.tab l ⟨m, e⟩ io, by simp [setD_apply], ?_⟩
      unfold lateSt; split
      · next hw => exact Or.inr (Or.inl ⟨rfl, hw⟩)
      · split
        · split <;> simp
        · simp
  obtain ⟨st, hd, h⟩ := hd
  rcases h with rfl | ⟨rfl, hw⟩ | rfl | ⟨i, rfl⟩
  · exact Or.inr ⟨_, hd, rfl⟩
  · exact Or.inl ⟨⟨l, hq, hw⟩, _, hd, rfl⟩
  · exact Or.inr ⟨_, hd, rfl⟩
  · exact Or.inr ⟨_, hd, rfl⟩

theorem first3 (ho : cfg.oldAsk = false) (hn : cfg.noSettle = false) (hr : Reach cfg s) {l : LEnt}
    (hl : s.lq m e = some l) (hw : l.st = .waiting) :
    let s3 := run cfg s [.preLand m e, .sendEnq m e true, .cancelSrv m e true]
    Final s3 m e ∨ ∃ x, s3.db m e = some x ∧ Mid x.st = true := by
  intro s3
  have r1 := hr.step (.preLand m e)
  have r2 := r1.step (.sendEnq m e true)
  have e3 : s3 = step cfg (step cfg (step cfg s (.preLand m e)) (.sendEnq m e true)) (.cancelSrv m e true) := rfl
  rw [e3]
  rcases preLand_res hn hr hl hw with hf | ⟨hl1, x, hx1, hb1⟩
  · exact Or.inl (final_step (invB_reach r2) (final_step (invB_reach r1) hf ⟨rfl, rfl, rfl⟩) ⟨rfl, rfl, rfl⟩)
  have h2 : Final (step cfg (step cfg s (.preLand m e)) (.sendEnq m e true)) m e ∨
      ∃ y, (step cfg (step cfg s (.preLand m e)) (.sendEnq m e true)).db m e = some y ∧
        (Mid y.st = true ∨ ∃ io, y.st = .cancelPending io) := by
    by_cases hns : x.st = .new ∨ x.st = .sending
    · obtain ⟨y, hy, -, -, h⟩ := request_reaches ho r1 hx1 hns hl1 hw
      refine Or.inr ⟨y, hy, Or.inl ?_⟩
      rcases h with ⟨i, -, h, -⟩ | ⟨h, -⟩ | ⟨h, -⟩ <;> rw [h] <;> rfl
    · rw [sendEnq_id hx1 (fun h => hns (Or.inl h)) (fun h => hns (Or.inr h))]
      refine Or.inr ⟨x, hx1, ?_⟩
      cases hs : x.st <;> simp_all [DSt.busy, Mid]
  rcases h2 with hf | ⟨y, hy, hm | ⟨io, hio⟩⟩
  · exact Or.inl (final_step (invB_reach r2) hf ⟨rfl, rfl, rfl⟩)
  · right; refine ⟨y, ?_, hm⟩
    rw [cancelSrv_id hy (fun io h => by rw [h] at hm; cases hm)]; exact hy
  · exact cancelSrv_res (invB_reach r2) hy hio

end first

/-! ## The rest of the round -/

/-- The machine's local main has only commits the server's main has. -/
def Synced (s : St) (m : Nat) : Prop := sub (s.lmain m) s.main = true

/-- The row is sent to a server entry that is still in line. -/
def InLine (s : St) (m e : Nat) : Prop :=
  ∃ x i y, s.db m e = some x ∧ x.st = .sent i ∧ findR s.tab i = some y ∧ y.st.inLine = true

/-- The row after the status query: waiting for the local main or the cancel, or turned down. -/
def Rest : DSt → Bool
  | .settling | .canceling | .denied _ | .noop => true
  | _ => false

theorem sub_self (a : List Commit) : sub a a = true := by simp [sub]

section rest
variable {cfg : Cfg} {s : St} {m e : Nat}

theorem query_res (ho : cfg.oldAsk = false) (hn : cfg.noSettle = false) (hr : Reach cfg s)
    {x : Row} (hx : s.db m e = some x) (hm : Mid x.st = true) :
    let s' := step cfg s (.query m e)
    (s' = s ∧ InLine s m e) ∨ ∃ y, s'.db m e = some y ∧ Rest y.st = true := by
  intro s'
  cases hs : x.st
  case sent i =>
    obtain ⟨y, hy, -, h1, h2⟩ := (invW_reach ho hr).sent m e x i hx hs
    cases hys : y.st
    case queued | landing =>
      left; refine ⟨?_, x, i, y, hx, hs, hy, by simp [hys, SSt.inLine]⟩
      simp [s', step, hx, hs, hy, h1, h2, hys]
    all_goals
      right
      simp [s', step, hx, hs, hy, h1, h2, hys, hn, setD_apply, Rest]
  all_goals
    simp only [hs, Mid] at hm
    first
    | contradiction
    | (right; rw [show s' = s from query_id hx (fun i h => by rw [hs] at h; cases h)]
       exact ⟨x, hx, by simp [hs, Rest]⟩)

theorem fetch_follow (hsync : Synced s m) :
    let s2 := run cfg s [.fetchMain m, .follow m]
    s2.db = s.db ∧ s2.tab = s.tab ∧ s2.main = s.main ∧ s2.lmain m = s.main ∧ s2.smain m = s.main ∧
      s2.lq m e = recon s.main (s.lq m) e := by
  simp only [Synced] at hsync
  simp [run, step, hsync, upd_apply]

/-- A row turned down, or with nothing to do, before `pre-land` asks again. -/
def Told (x : DSt) : Bool :=
  match x with
  | .denied _ | .noop => true
  | _ => false

theorem settle_res (hb : InvB s) (heq : s.lmain m = s.smain m)
    (hland : ∀ l, s.lq m e = some l → l.st = .waiting → landedIn (s.smain m) l.v = false)
    {x : Row} (hx : s.db m e = some x) (hm : Rest x.st = true) :
    let s' := step cfg s (.settle m e)
    Final s' m e ∨ ∃ y, s'.db m e = some y ∧ Told y.st = true := by
  intro s'
  obtain ⟨l, hl, h1, h2⟩ := hb.row m e x hx
  cases hs : x.st <;> simp only [hs, Rest] at hm <;> try contradiction
  case settling =>
    by_cases hw : l.st = .waiting
    · right; refine ⟨{ x with st := .denied .reverted }, ?_, rfl⟩
      have := hland l hl hw
      simp [s', step, hx, hl, hs, hw, heq, sub_self, h2 ▸ this, setD_apply]
    · left; exact ⟨⟨l, by simp [s', step, hx, hl, hs, hw], hw⟩, { x with st := .landed },
        by simp [s', step, hx, hl, hs, hw, setD_apply], rfl⟩
  case canceling =>
    left
    by_cases hw : l.st = .waiting
    · exact ⟨⟨{ l with st := .canceled }, by simp [s', step, hx, hl, hs, hw, setL_apply], by simp⟩,
        { x with st := .canceled }, by simp [s', step, hx, hl, hs, hw, setD_apply], rfl⟩
    · exact ⟨⟨l, by simp [s', step, hx, hl, hs, hw], hw⟩, { x with st := .canceled },
        by simp [s', step, hx, hl, hs, hw, setD_apply], rfl⟩
  all_goals
    right; rw [show s' = s from settle_id hx (by simp [hs]) (by simp [hs])]
    exact ⟨x, hx, by simp [hs, Told]⟩

theorem preLand_end (hb : InvB s) {x : Row} (hx : s.db m e = some x) (ht : Told x.st = true) :
    Final (step cfg s (.preLand m e)) m e := by
  obtain ⟨l, hl, -, -⟩ := hb.row m e x hx
  by_cases hw : l.st = .waiting
  · cases hs : x.st <;> simp only [hs, Told] at ht <;> try contradiction
    case denied w =>
      exact ⟨⟨{ l with st := .denied }, by simp [step, hl, hw, hx, hs, setL_apply], by simp⟩,
        { x with st := .told w }, by simp [step, hl, hw, hx, hs, setD_apply], rfl⟩
    case noop =>
      exact ⟨⟨{ l with st := .denied }, by simp [step, hl, hw, hx, hs, setL_apply], by simp⟩,
        { x with st := .told .noop }, by simp [step, hl, hw, hx, hs, setD_apply], rfl⟩
  · have hd : x.st.done = true := by cases hs : x.st <;> simp_all [Told, DSt.done]
    rw [show step cfg s (.preLand m e) = s by simp [step, hl, hw]]
    exact ⟨⟨l, hl, hw⟩, x, hx, hd⟩

theorem query_main (s : St) : (step cfg s (.query m e)).lmain = s.lmain ∧
    (step cfg s (.query m e)).main = s.main := by
  simp only [step]; (repeat' split) <;> exact ⟨rfl, rfl⟩

theorem rest5 (ho : cfg.oldAsk = false) (hn : cfg.noSettle = false) (hr : Reach cfg s)
    (hsync : Synced s m) (hm : Final s m e ∨ ∃ x, s.db m e = some x ∧ Mid x.st = true) :
    let s5 := run cfg s [.query m e, .fetchMain m, .follow m, .settle m e, .preLand m e]
    Final s5 m e ∨ (InLine s m e ∧ InLine s5 m e ∧ Synced s5 m) := by
  intro s5
  rcases hm with hf | ⟨x, hx, hmid⟩
  · left; exact final_run hr hf _ (by simp [Honest])
  have r1 := hr.step (.query m e)
  have q := query_main (cfg := cfg) (m := m) (e := e) s
  have hs1 : Synced (step cfg s (.query m e)) m := by simp only [Synced, q.1, q.2]; exact hsync
  have ff := fetch_follow (cfg := cfg) (e := e) hs1
  have r3 := r1.run [.fetchMain m, .follow m]
  have e5 : s5 = step cfg (step cfg (run cfg (step cfg s (.query m e)) [.fetchMain m, .follow m])
      (.settle m e)) (.preLand m e) := rfl
  rw [e5]
  generalize hs3 : run cfg (step cfg s (.query m e)) [.fetchMain m, .follow m] = s3 at ff r3
  obtain ⟨fdb, ftab, fmain, flmain, fsmain, flq⟩ := ff
  have r4 := r3.step (.settle m e)
  rcases query_res ho hn hr hx hmid with ⟨he, hin⟩ | ⟨y, hy, hrest⟩
  · rw [he] at fdb ftab
    obtain ⟨x', i, z, hx', hi, hz, hzl⟩ := hin
    have hx3 : s3.db m e = some x' := by rw [fdb]; exact hx'
    rw [settle_id hx3 (by simp [hi]) (by simp [hi])]
    obtain ⟨l, hl, -⟩ := (invB_reach r3).row m e x' hx3
    rw [preLand_id hl hx3 (by simp [hi, DSt.busy])]
    refine Or.inr ⟨⟨x', i, z, hx', hi, hz, hzl⟩, ⟨x', i, z, hx3, hi, by rw [ftab]; exact hz, hzl⟩, ?_⟩
    simp only [Synced, flmain, fmain, sub_self]
  · have hy3 : s3.db m e = some y := by rw [fdb]; exact hy
    have hland : ∀ l, s3.lq m e = some l → l.st = .waiting → landedIn (s3.smain m) l.v = false := by
      intro l hl hw; rw [flq] at hl; rw [fsmain]; exact recon_waits hl hw
    rcases settle_res (cfg := cfg) (invB_reach r3) (flmain.trans fsmain.symm) hland hy3 hrest with hf | ⟨y', hy', ht⟩
    · exact Or.inl (final_step (invB_reach r4) hf ⟨rfl, rfl⟩)
    · exact Or.inl (preLand_end (invB_reach r4) hy' ht)

end rest

/-! ## Liveness -/

/-- One round of the service for entry `e` of machine `m`, every answer received. -/
def round (m e : Nat) : List Act :=
  [.preLand m e, .sendEnq m e true, .cancelSrv m e true,
   .query m e, .fetchMain m, .follow m, .settle m e, .preLand m e]

/-- The server decides entry `i`: lands it, rejects it, or finds nothing to land. -/
def Decides (i : Rid) (a : Act) : Prop := a = .land i ∨ a = .reject i ∨ a = .noop i

theorem run_append (cfg : Cfg) (s : St) (as bs : List Act) :
    run cfg s (as ++ bs) = run cfg (run cfg s as) bs := by
  simp [run, List.foldl_append]

theorem sub_append {a b : List Commit} (c : List Commit) (h : sub a b = true) :
    sub a (b ++ c) = true := by
  simp only [sub, List.all_eq_true, decide_eq_true_eq] at h ⊢
  intro x hx; exact List.mem_append_left c (h x hx)

/-- The service's calls for a row leave both mains alone. -/
def MainsKept (s s' : St) : Prop := s'.lmain = s.lmain ∧ s'.main = s.main

theorem keeps_preLand {cfg : Cfg} (s : St) (m e : Nat) : MainsKept s (step cfg s (.preLand m e)) := by
  simp only [step]; (repeat' split) <;> exact ⟨rfl, rfl⟩

theorem keeps_sendEnq {cfg : Cfg} (s : St) (m e : Nat) : MainsKept s (step cfg s (.sendEnq m e true)) := by
  simp only [step]; (repeat' split) <;> exact ⟨rfl, rfl⟩

theorem keeps_cancelSrv {cfg : Cfg} (s : St) (m e : Nat) :
    MainsKept s (step cfg s (.cancelSrv m e true)) := by
  simp only [step]; (repeat' split) <;> exact ⟨rfl, rfl⟩

theorem first_synced {cfg : Cfg} {s : St} {m : Nat} (e : Nat) (h : Synced s m) :
    Synced (run cfg s [.preLand m e, .sendEnq m e true, .cancelSrv m e true]) m := by
  have k1 := keeps_preLand (cfg := cfg) s m e
  have k2 := keeps_sendEnq (cfg := cfg) (step cfg s (.preLand m e)) m e
  have k3 := keeps_cancelSrv (cfg := cfg) (step cfg (step cfg s (.preLand m e)) (.sendEnq m e true)) m e
  show sub _ _ = true
  simp only [run, List.foldl, k3.1, k3.2, k2.1, k2.2, k1.1, k1.2]; exact h

theorem findR_mark {tab : List SEnt} {i : Rid} {y : SEnt} (st : SSt) (hy : findR tab i = some y)
    (hl : y.st.inLine = true) : findR (mark tab i st) i = some { y with st := st } := by
  rw [mark_eq, List.append_nil, findR_map _ (fun z => by split <;> rfl), hy]
  have := (findR_mem hy).2
  simp [this, hl]

/-- After the server decides entry `i`, it is out of line; the machine's side is untouched. -/
theorem decide_res {cfg : Cfg} {s : St} {i : Rid} {y : SEnt} {a : Act} (ha : Decides i a)
    (hy : findR s.tab i = some y) (hl : y.st.inLine = true) :
    let s' := step cfg s a
    s'.db = s.db ∧ s'.lq = s.lq ∧ s'.lmain = s.lmain ∧ (∃ c, s'.main = s.main ++ c) ∧
      ∃ y', findR s'.tab i = some y' ∧ y'.st.inLine = false := by
  rcases ha with rfl | rfl | rfl
  · refine ⟨by simp [step, hy, hl], by simp [step, hy, hl], by simp [step, hy, hl],
      ⟨[.land i y.v], by simp [step, hy, hl]⟩, { y with st := .landed }, ?_, rfl⟩
    simp only [step, hy, hl, ↓reduceIte]; exact findR_mark _ hy hl
  · exact ⟨rfl, rfl, rfl, ⟨[], by simp [step]⟩, _, findR_mark _ hy hl, rfl⟩
  · exact ⟨rfl, rfl, rfl, ⟨[], by simp [step]⟩, _, findR_mark _ hy hl, rfl⟩

/-- **Liveness.** From any reachable state, a waiting local entry whose machine is synced ends
after one round of the service; or its row is sent to a server entry still in line, and
whatever the server decides for that entry, one more round ends it. -/
theorem request_settles {cfg : Cfg} (ho : cfg.oldAsk = false) (hn : cfg.noSettle = false)
    {s : St} (hr : Reach cfg s) {m e : Nat} {l : LEnt} (hl : s.lq m e = some l)
    (hw : l.st = .waiting) (hsync : Synced s m) :
    let s1 := run cfg s (round m e)
    Final s1 m e ∨
      (InLine s1 m e ∧ ∀ x i, s1.db m e = some x → x.st = .sent i →
        ∀ a, Decides i a → Final (run cfg (step cfg s1 a) (round m e)) m e) := by
  intro s1
  have split3 : ∀ s, run cfg s (round m e) = run cfg (run cfg s [.preLand m e, .sendEnq m e true,
      .cancelSrv m e true]) [.query m e, .fetchMain m, .follow m, .settle m e, .preLand m e] :=
    fun s => by rw [← run_append]; rfl
  have r3 := hr.run [.preLand m e, .sendEnq m e true, .cancelSrv m e true]
  have h1 := rest5 ho hn r3 (first_synced e hsync) (first3 ho hn hr hl hw)
  rw [← split3] at h1
  rcases h1 with hf | ⟨-, hin, hsy⟩
  · exact Or.inl hf
  refine Or.inr ⟨hin, fun x i hx hi a ha => ?_⟩
  obtain ⟨x', i', y, hx', hi', hy, hyl⟩ := hin
  rw [hx] at hx'; cases hx'; rw [hi] at hi'; cases hi'
  have r1 : Reach cfg s1 := hr.run _
  obtain ⟨hdb, hlq, hlm, ⟨c, hmain⟩, y', hy', hyl'⟩ := decide_res (cfg := cfg) ha hy hyl
  have r1' := r1.step a
  generalize hs' : step cfg s1 a = s' at hdb hlq hlm hmain hy' r1'
  have hx2 : s'.db m e = some x := by rw [hdb]; exact hx
  obtain ⟨l2, hl2, -⟩ := (invB_reach r1').row m e x hx2
  have same : run cfg s' [.preLand m e, .sendEnq m e true, .cancelSrv m e true] = s' := by
    simp only [run, List.foldl]
    rw [preLand_id hl2 hx2 (by simp [hi, DSt.busy]), sendEnq_id hx2 (by simp [hi]) (by simp [hi]),
      cancelSrv_id hx2 (fun io => by simp [hi])]
  have hsy' : Synced s' m := by
    simp only [Synced, hlm, hmain]; exact sub_append c hsy
  rw [split3, same]
  rcases rest5 ho hn r1' hsy' (Or.inr ⟨x, hx2, by simp [hi, Mid]⟩) with hf | ⟨⟨x2, i2, z, hx3, hi2, hz, hzl⟩, -⟩
  · exact hf
  · rw [hx2] at hx3; cases hx3; rw [hi] at hi2; cases hi2
    rw [hy'] at hz; cases hz; rw [hyl'] at hzl; cases hzl

/-- What a final state says agrees with the server for landed and rejected (`told reverted` and
`told noop` are what the plugin read on the server too, but `README` 18 is a run where
`told reverted` is wrong). -/
theorem final_agrees {cfg : Cfg} (ho : cfg.oldAsk = false) (hc : cfg.localLand = false)
    (hf : cfg.forge = false) {s : St} (hr : Reach cfg s) {m e : Nat} :
    (∀ l, s.lq m e = some l → l.st = .landed → ∃ r, Commit.land r l.v ∈ s.landings) ∧
    (∀ x, s.db m e = some x → x.st = .told .rejected →
      ∃ y ∈ s.tab, (⟨m, e⟩ : Rid) ∈ y.who ∧ y.ch = x.ch ∧ y.v = x.v ∧ y.st = .rejected) :=
  ⟨fun _ hl h => landed_by_server hc hf hr hl h,
   fun _ hx h => rejected_by_server ho hr hx (Or.inr h)⟩

/-- Without `Synced` the row can wait for good: machine 0's pushed commit was rewound away on
the server, so the machine's push is refused (`rewound_tips`) and it can no longer follow;
the request landed, but every round leaves it `settling`. `aigit upstream reset` ends it. -/
def unsyncedRun : List Act :=
  [.gitCommit 0 0, .pushMain 0 true, .rewind 0,
   .request 0 0 5, .preLand 0 0, .sendEnq 0 0 true, .land ⟨0, 0⟩]

theorem unsynced_stuck :
    let s := run {} St.init (unsyncedRun ++ round 0 0 ++ [.pushMain 0 true] ++ round 0 0 ++ round 0 0)
    s.lq 0 0 = some ⟨0, 5, .waiting⟩ ∧ s.db 0 0 = some ⟨0, 5, .settling⟩ := by
  decide

theorem unsynced_reset_ends :
    let s := run {} St.init (unsyncedRun ++ round 0 0 ++ [.reset 0] ++ round 0 0)
    s.lq 0 0 = some ⟨0, 5, .landed⟩ ∧ s.db 0 0 = some ⟨0, 5, .landed⟩ := by
  decide

end Upstream
