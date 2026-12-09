import AigitFormal.Upstream.ReachesStep
import AigitFormal.Upstream.Rewind

/-!
# (f) One entry of a change in line; a request lands at most once

* `one_queued`: the server's queue has at most one entry of each change in line (no premise):
  a request sent again after a lost answer or lost `state.db` writes is never in line twice at
  once, and neither are two versions of one change.
* `lands_once`: the server lands each entry at most once (no premise): `land` takes the entry
  `findR` names only while it is in line, and an entry out of line never comes back
  (`settled_step`).
* `db_loss_queued_once`: without `Cfg.firstOnly`, whatever `state.db` loses and however often
  phase B sends a request again, the request is among the requesters of at most one entry (the
  core finds the entry by any request that got it, `asked`, kept for good), and at most one
  landing is of an entry it asked for. With only the first request id kept,
  `Counter.lost_answer_merged_requeued` puts a request in again after the entry it was merged
  into was rejected.
-/

set_option linter.unusedSimpArgs false

namespace Upstream

/-! ## A request lands at most once -/

structure InvLd (s : St) : Prop where
  nd   : (landRids s.landings).Nodup
  done : ∀ r ∈ landRids s.landings, Settled s.tab r

theorem invLd_step {cfg : Cfg} {s : St} (hs : InvLd s) (a : Act) : InvLd (step cfg s a) := by
  by_cases hl : (step cfg s a).landings = s.landings
  · exact ⟨hl ▸ hs.nd, fun r hr => settled_step (hs.done r (hl ▸ hr)) a⟩
  · rcases landings_only_by_server cfg s a hl with ⟨r, y, hy, ⟨rfl, hq, he⟩ | ⟨rfl, he⟩⟩ | ⟨n, rfl, he⟩
    · have hnot : r ∉ landRids s.landings := fun h => by
        obtain ⟨z, hz, hn⟩ := hs.done r h; rw [hy] at hz; cases hz; rw [hn] at hq; cases hq
      have hset : Settled (step cfg s (.land r)).tab r := by
        refine ⟨{ y with st := .landed }, ?_, by simp [SSt.inLine]⟩
        simp only [step, hy, hq, ite_true]
        exact findR_mark hy hq _
      refine ⟨?_, fun r' hr' => ?_⟩
      · rw [he, landRids_append]
        simp only [landRids, List.nodup_append, List.nodup_cons, List.not_mem_nil,
          not_false_eq_true, List.nodup_nil, and_self, List.mem_singleton, true_and]
        exact ⟨hs.nd, fun a ha b hb => by subst hb; intro h; subst h; exact hnot ha⟩
      · rw [he, landRids_append] at hr'
        simp only [landRids, List.mem_append, List.mem_singleton] at hr'
        rcases hr' with hr' | rfl
        · exact settled_step (hs.done r' hr') _
        · exact hset
    · have hl' : landRids (step cfg s (.revert r)).landings = landRids s.landings := by
        rw [he, landRids_append]; simp [landRids]
      exact ⟨hl' ▸ hs.nd, fun r' hr' => settled_step (hs.done r' (hl' ▸ hr')) _⟩
    · have hl' : landRids (step cfg s (.rollback n)).landings = landRids s.landings := by
        rw [he, landRids_append]; simp [landRids]
      exact ⟨hl' ▸ hs.nd, fun r' hr' => settled_step (hs.done r' (hl' ▸ hr')) _⟩

theorem invLd_reach {cfg : Cfg} {s : St} (h : Reach cfg s) : InvLd s := by
  induction h with
  | init => exact ⟨by simp [St.init, landRids], by simp [St.init, landRids]⟩
  | step a _ ih => exact invLd_step ih a

theorem lands_once {cfg : Cfg} {s : St} (hr : Reach cfg s) (r : Rid) :
    (landRids s.landings).count r ≤ 1 := by
  rw [List.Nodup.count (invLd_reach hr).nd]; split <;> omega

/-! ## At most one entry of a change in line -/

def cntQ (tab : List SEnt) (ch : Nat) : Nat :=
  (tab.filter fun y => decide (y.ch = ch ∧ y.st = .queued)).length

theorem cntQ_append (a b : List SEnt) (ch : Nat) : cntQ (a ++ b) ch = cntQ a ch + cntQ b ch := by
  simp [cntQ, List.filter_append]

theorem cntQ_map_le (l : List SEnt) (ch : Nat) (f : SEnt → SEnt)
    (h : ∀ y, (f y).ch = ch ∧ (f y).st = .queued → y.ch = ch ∧ y.st = .queued) :
    cntQ (l.map f) ch ≤ cntQ l ch := by
  induction l with
  | nil => simp [cntQ]
  | cons y ys ih =>
    simp only [cntQ, List.map_cons, List.filter_cons] at ih ⊢
    by_cases h1 : (f y).ch = ch ∧ (f y).st = .queued
    · simp only [h1, h (y) h1, and_self, decide_true, ite_true, List.length_cons]; omega
    · rw [decide_eq_false h1]
      simp only [Bool.false_eq_true, ite_false]
      split <;> (try simp only [List.length_cons]) <;> omega

theorem cntQ_map_zero (l : List SEnt) (ch : Nat) (f : SEnt → SEnt)
    (h : ∀ y, ¬((f y).ch = ch ∧ (f y).st = .queued)) : cntQ (l.map f) ch = 0 := by
  induction l with
  | nil => rfl
  | cons y ys ih =>
    simp only [cntQ, List.map_cons, List.filter_cons] at ih ⊢
    simp only [h y, decide_false]; exact ih

/-- The server's queue has at most one entry of each change in line: a request whose answer was
lost and that is put in again cannot be in line twice at once, and neither can two versions of
one change (no premise). -/
theorem one_queued {cfg : Cfg} {s : St} (hr : Reach cfg s) (ch : Nat) : cntQ s.tab ch ≤ 1 := by
  induction hr generalizing ch with
  | init => simp [St.init, cntQ]
  | @step s a _ ih =>
    rcases tab_step cfg s a with h | ⟨f, ⟨h1, h2, -⟩, h⟩ | ⟨r, c, v, -, h⟩ <;> rw [h]
    · exact ih ch
    · exact Nat.le_trans (cntQ_map_le _ _ _ (fun y hy => ⟨(h1 y).2 ▸ hy.1, h2 y hy.2⟩)) (ih ch)
    · rcases enq_spec s.tab r c v with ⟨y, -, -, -, -, he⟩ | ⟨-, -, -, -, -, he⟩ | he <;> rw [he]
      · exact Nat.le_trans (cntQ_map_le _ _ _ (fun z hz => by split at hz <;> exact hz)) (ih ch)
      · exact ih ch
      · dsimp only; rw [cntQ_append]
        by_cases hc : c = ch
        · subst hc
          rw [cntQ_map_zero _ _ _ (fun z hz => by split at hz <;> simp_all)]
          simp [cntQ]
        · have : cntQ [⟨r, c, v, .queued, [r], []⟩] ch = 0 := by simp [cntQ, hc]
          rw [this, Nat.add_zero]
          exact Nat.le_trans (cntQ_map_le _ _ _ (fun z hz => by split at hz <;> simp_all)) (ih ch)

/-! ## A request is in at most one entry, landed at most once -/

theorem length_le_one {α : Type} {l : List α} (hn : l.Nodup) (h : ∀ a ∈ l, ∀ b ∈ l, a = b) :
    l.length ≤ 1 := by
  match l, hn, h with
  | [], _, _ => simp
  | [_], _, _ => simp
  | a :: b :: _, hn, h =>
    have := h a (by simp) b (by simp)
    subst this; simp at hn

/-- Without `firstOnly`, a request is a requester of at most one server entry, and at most one
landing the server made is of an entry it asked for, whatever `state.db` lost (`Cfg.dbLoss`) and
however often a request was sent again. -/
theorem db_loss_queued_once {cfg : Cfg} (hf : cfg.firstOnly = false) {s : St} (hr : Reach cfg s)
    (r : Rid) :
    (s.tab.filter fun y => r ∈ y.who).length ≤ 1 ∧
    ((landRids s.landings).filter fun i =>
      (findR s.tab i).any fun y => r ∈ y.who).length ≤ 1 := by
  have hw := invW_reach hf hr
  have hl := invLd_reach hr
  constructor
  · rw [← List.length_map (f := (·.rid))]
    refine length_le_one (hw.nd.sublist ((List.filter_sublist).map _)) ?_
    intro a ha b hb
    obtain ⟨y, hy, rfl⟩ := List.mem_map.1 ha
    obtain ⟨z, hz, rfl⟩ := List.mem_map.1 hb
    obtain ⟨hy1, hy2⟩ := List.mem_filter.1 hy
    obtain ⟨hz1, hz2⟩ := List.mem_filter.1 hz
    exact hw.one y hy1 z hz1 r (by simpa using hy2) (by simpa using hz2)
  · refine length_le_one (hl.nd.sublist List.filter_sublist) ?_
    intro a ha b hb
    obtain ⟨-, ha2⟩ := List.mem_filter.1 ha
    obtain ⟨-, hb2⟩ := List.mem_filter.1 hb
    simp only [Option.any_eq_true, decide_eq_true_eq] at ha2 hb2
    obtain ⟨y, hy, hry⟩ := ha2
    obtain ⟨z, hz, hrz⟩ := hb2
    obtain ⟨hym, rfl⟩ := findR_mem hy
    obtain ⟨hzm, rfl⟩ := findR_mem hz
    exact hw.one y hym z hzm r hry hrz

end Upstream
