import AigitFormal.Upstream.Reaches
import AigitFormal.Upstream.Landed
import AigitFormal.Upstream.Rewind

/-!
# (f) One entry of a change in line; a request lands at most once

* `one_queued`: the server's queue has at most one entry of each change in line (no premise):
  a request put in again after a lost answer or lost `state.db` writes is never in line twice
  at once. That it is never put in twice at all is not proved: the core remembers a request's
  answer for 7 days (`requests`), the model does not, and without it
  `Counter.lost_answer_merged_requeued` puts a request in again after the entry it was merged
  into was rejected.
* `lands_once`: the server lands each request's entry at most once (no premise): `land` takes
  the entry `findR` names only while it is queued, and an entry once landed, rejected or gone is
  never queued again. (With lost `state.db` writes the model can append a second entry under
  the same id that `findR` never names; the server's own queue ids are not modelled.)
-/

set_option linter.unusedSimpArgs false

namespace Upstream

/-! ## Entries leave `queued` for good -/

def Settled (s : St) (r : Rid) : Prop := ∃ y, findR s.tab r = some y ∧ y.st ≠ .queued

theorem Settled.tab {s s' : St} {r : Rid} (h : Settled s r) (f : SEnt → SEnt)
    (hf : ∀ y, (f y).rid = y.rid) (hq : ∀ y, y.st ≠ .queued → (f y).st ≠ .queued)
    (t : List SEnt) (htab : s'.tab = s.tab.map f ++ t) : Settled s' r := by
  obtain ⟨y, hy, hn⟩ := h
  refine ⟨f y, ?_, hq y hn⟩
  rw [htab]; apply findR_append; rw [findR_map f hf, hy]; rfl

theorem settled_step {cfg : Cfg} {s : St} {r : Rid} (h : Settled s r) (a : Act) :
    Settled (step cfg s a) r := by
  have same : ∀ s' : St, s'.tab = s.tab → Settled s' r := fun s' ht =>
    h.tab id (fun _ => rfl) (fun _ h => h) [] (by simp [ht])
  have mk : ∀ s' : St, ∀ r' st, s'.tab = mark s.tab r' st → Settled s' r := fun s' r' st ht =>
    h.tab (markF r' st) (markF_rid r' st) (fun y hy => by unfold markF; split <;> simp_all) []
      (by rw [ht]; simp [mark, markF])
  cases a with
  | land r' =>
    simp only [step]; split
    · split
      · exact mk _ r' .landed rfl
      · exact h
    · exact h
  | reject r' => exact mk _ r' .rejected rfl
  | sendEnq m e got =>
    simp only [step]; split
    · split
      · split
        · exact same _ rfl
        · next x _ _ _ _ _ _ =>
          rcases enq_spec s.tab ⟨m, e⟩ x.ch x.v with ⟨y, -, -, -, -, he⟩ | ⟨-, -, -, -, -, he⟩ | he
          · exact h.tab (fun z => if z.rid = y.rid then { z with who := z.who ++ [⟨m, e⟩] } else z)
              (fun z => by split <;> rfl) (fun z h => by split <;> exact h) [] (by simp [he])
          · exact same _ (by simp [he])
          · exact h.tab (fun z => if z.ch = x.ch ∧ z.st = .queued then { z with st := .gone } else z)
              (fun z => by split <;> rfl) (fun z hz => by split <;> simp_all)
              [⟨⟨m, e⟩, x.ch, x.v, .queued, [⟨m, e⟩]⟩] (by simp [he])
      · exact h
    all_goals exact h
  | _ => exact same _ (by simp only [step]; try ((repeat' split) <;> rfl))

def landRids : List Commit → List Rid
  | [] => []
  | .land r _ :: cs => r :: landRids cs
  | _ :: cs => landRids cs

theorem landRids_append (a b : List Commit) : landRids (a ++ b) = landRids a ++ landRids b := by
  induction a with
  | nil => rfl
  | cons c cs ih => cases c <;> simp [landRids, ih]

structure InvLd (s : St) : Prop where
  nd   : (landRids s.landings).Nodup
  done : ∀ r ∈ landRids s.landings, Settled s r

theorem invLd_step {cfg : Cfg} {s : St} (hs : InvLd s) (a : Act) : InvLd (step cfg s a) := by
  by_cases hl : (step cfg s a).landings = s.landings
  · exact ⟨hl ▸ hs.nd, fun r hr => settled_step (hs.done r (hl ▸ hr)) a⟩
  · obtain ⟨r, y, hy, ⟨rfl, hq, he⟩ | ⟨rfl, he⟩⟩ := landings_only_by_server cfg s a hl
    · have hnot : r ∉ landRids s.landings := fun h => by
        obtain ⟨z, hz, hn⟩ := hs.done r h; rw [hy] at hz; cases hz; exact hn hq
      have hset : Settled (step cfg s (.land r)) r := by
        refine ⟨{ y with st := .landed }, ?_, by simp⟩
        simp only [step, hy, hq, ite_true]
        have : mark s.tab r .landed = s.tab.map (markF r .landed) := by simp [mark, markF]
        rw [this, findR_map _ (markF_rid r .landed), hy]
        simp [markF, (findR_mem hy).2, hq]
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

theorem invLd_reach {cfg : Cfg} {s : St} (h : Reach cfg s) : InvLd s := by
  induction h with
  | init => exact ⟨by simp [St.init, landRids], by simp [St.init, landRids]⟩
  | step a _ ih => exact invLd_step ih a

theorem lands_once {cfg : Cfg} {s : St} (hr : Reach cfg s) (r : Rid) :
    (landRids s.landings).count r ≤ 1 := by
  rw [List.Nodup.count (invLd_reach hr).nd]; split <;> omega

/-! ## At most one entry of a change in line -/

/-- How the server's table changes in one step: not at all, an entry moved out of line, or
`enqueue`. -/
theorem tab_step (cfg : Cfg) (s : St) (a : Act) :
    (step cfg s a).tab = s.tab ∨ (∃ r st, st ≠ .queued ∧ (step cfg s a).tab = mark s.tab r st) ∨
    (∃ r ch v, (step cfg s a).tab = (enq s.tab r ch v).1) := by
  cases a with
  | land r =>
    simp only [step]; split
    · split
      · exact Or.inr (Or.inl ⟨r, .landed, by simp, rfl⟩)
      · exact Or.inl rfl
    · exact Or.inl rfl
  | reject r => exact Or.inr (Or.inl ⟨r, .rejected, by simp, rfl⟩)
  | sendEnq m e got =>
    simp only [step]; split
    · split
      · split
        · exact Or.inl rfl
        · exact Or.inr (Or.inr ⟨_, _, _, rfl⟩)
      · exact Or.inl rfl
    all_goals exact Or.inl rfl
  | _ => exact Or.inl (by simp only [step]; try ((repeat' split) <;> rfl))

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
    rcases tab_step cfg s a with h | ⟨r, st, hst, h⟩ | ⟨r, c, v, h⟩ <;> rw [h]
    · exact ih ch
    · exact Nat.le_trans (cntQ_map_le _ _ _ (fun y hy => by
        split at hy
        · next h' => exact absurd hy.2 hst
        · exact hy)) (ih ch)
    · rcases enq_spec s.tab r c v with ⟨y, -, -, -, -, he⟩ | ⟨-, -, -, -, -, he⟩ | he <;> rw [he]
      · exact Nat.le_trans (cntQ_map_le _ _ _ (fun z hz => by split at hz <;> exact hz)) (ih ch)
      · exact ih ch
      · dsimp only; rw [cntQ_append]
        by_cases hc : c = ch
        · subst hc
          rw [cntQ_map_zero _ _ _ (fun z hz => by split at hz <;> simp_all)]
          simp [cntQ]
        · have : cntQ [⟨r, c, v, .queued, [r]⟩] ch = 0 := by simp [cntQ, hc]
          rw [this, Nat.add_zero]
          exact Nat.le_trans (cntQ_map_le _ _ _ (fun z hz => by split at hz <;> simp_all)) (ih ch)

end Upstream
