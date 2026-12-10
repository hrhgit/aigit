import AigitFormal.QueueV3.Safety

/-!
# QueueV3 closed-change safety theorems

Proves that once a change `ch` is closed (`ch ∈ s.closed`, in particular after `cancelChange ch`),
no future sequence of normal or crash steps can ever record a new landing of `ch` in `landings`
(only landings already recorded before closing remain) and no active `land` entry for `ch` can
ever exist in `wanted`.
-/

namespace QueueV3

private theorem applyCommitToDb_closed_eq (s : State) (c : Commit) :
    (applyCommitToDb s c).closed = s.closed := by
  unfold applyCommitToDb
  cases commitTrailer c <;> rfl

private theorem applyCommitToDb_closed_no_new_landings {s : State} {c : Commit}
    (h : Inv s) (href : s.refChain = c :: s.dbChain) {ch : ChangeId} (hcl : ch ∈ s.closed) :
    ∀ l ∈ (applyCommitToDb s c).landings, l.change = ch → l ∈ s.landings := by
  intro l hl hlc
  unfold applyCommitToDb at hl
  cases htr : commitTrailer c with
  | none =>
    rw [htr] at hl; exact hl
  | some k =>
    rw [htr] at hl
    cases k with
    | land ch' v =>
      dsimp only at hl
      simp only [List.mem_append, List.mem_singleton] at hl
      rcases hl with hl | rfl
      · exact hl
      · exfalso
        dsimp only at hlc
        subst hlc
        have hisC : c.isCand = true := by
          cases c <;> simp [commitTrailer] at htr <;> rfl
        obtain ⟨_, hcand_or⟩ := h.ref_pending_valid c href
        rcases hcand_or with hfalse | ⟨e, he_mem, htrE, _⟩
        · rw [hisC] at hfalse; cases hfalse
        · rw [htr] at htrE
          injection htrE with hkeq
          exact h.closed_no_active_land ch' hcl e he_mem v hkeq.symm
    | revert _ => exact hl
    | rollback _ _ => exact hl

private theorem passScan_closed_eq (mf : MergeFn) :
    ∀ (rem keptRev : List Entry) (s : State),
      match passScan mf s keptRev rem with
      | .done s'      => s'.closed = s.closed
      | .landed sCr _ => sCr.closed = s.closed
  | [], _, _ => rfl
  | e :: rest, keptRev, s => by
    dsimp only [passScan]
    cases ensureCand mf s e with
    | ended ended v1 =>
      dsimp only
      exact passScan_closed_eq mf rest keptRev { s with verdicts := v1, outcomes := s.outcomes ++ [ended] }
    | ready e1 v1 =>
      dsimp only
      cases firstFail s.required v1 e1 with
      | some by_ =>
        dsimp only
        exact passScan_closed_eq mf rest keptRev _
      | none =>
        dsimp only
        cases allPass s.required v1 e1
        · simp only [Bool.false_eq_true, ite_false]
          exact passScan_closed_eq mf rest (e1 :: keptRev) { s with verdicts := v1 }
        · simp only [↓reduceIte]
          cases e1.cand with
          | none =>
            dsimp only
            exact passScan_closed_eq mf rest (e1 :: keptRev) { s with verdicts := v1 }
          | some _ => rfl

private theorem passFuel_closed_no_new_landings (mf : MergeFn) :
    ∀ (fuel : Nat) (s : State),
      Inv s → s.refChain = s.dbChain → s.wanted.length < fuel →
      ∀ {ch : ChangeId}, ch ∈ s.closed →
      ∀ l ∈ (passFuel mf fuel s).landings, l.change = ch → l ∈ s.landings
  | 0, _, _, _, hlt, _, _, _, _, _ => by omega
  | fuel + 1, s, hinv, href, hlt, ch, hcl, l, hl, hlc => by
    have hsc : ScanInv s [] s.wanted := ⟨hinv, href, by simp⟩
    have hscan := passScan_inv mf s.wanted [] s hsc
    have hscCl := passScan_closed_eq mf s.wanted [] s
    dsimp only [passFuel] at hl
    cases hres : passScan mf s [] s.wanted with
    | done s' =>
      rw [hres] at hscan hl
      rw [hscan.2.2.2.1] at hl; exact hl
    | landed sCr cand =>
      rw [hres] at hscan hscCl hl
      obtain ⟨hcr_inv, hcr_ref, hisC, _, hlandCr, _, _, _, hlen⟩ := hscan
      obtain ⟨hinv', href'⟩ := hcr_inv.applyCommitToDb_cons hcr_ref
      have hlen' := applyCommitToDb_wanted_lt hcr_inv hcr_ref hisC
      simp at hlen
      have hclCr : ch ∈ sCr.closed := hscCl.symm ▸ hcl
      have hclDb : ch ∈ (applyCommitToDb sCr cand).closed := by
        rw [applyCommitToDb_closed_eq]; exact hclCr
      have hlDb := passFuel_closed_no_new_landings mf fuel (applyCommitToDb sCr cand)
        hinv' href' (by omega) hclDb l hl hlc
      have hlCr := applyCommitToDb_closed_no_new_landings hcr_inv hcr_ref hclCr l hlDb hlc
      rw [hlandCr] at hlCr; exact hlCr

private theorem passCrashFuel_closed_no_new_landings (mf : MergeFn) :
    ∀ (fuel idx : Nat) (s : State),
      Inv s → s.refChain = s.dbChain → s.wanted.length < fuel →
      ∀ {ch : ChangeId}, ch ∈ s.closed →
      ∀ l ∈ (passCrashFuel mf fuel idx s).landings, l.change = ch → l ∈ s.landings
  | 0, _, _, _, _, hlt, _, _, _, _, _ => by omega
  | fuel + 1, idx, s, hinv, href, hlt, ch, hcl, l, hl, hlc => by
    have hsc : ScanInv s [] s.wanted := ⟨hinv, href, by simp⟩
    have hscan := passScan_inv mf s.wanted [] s hsc
    have hscCl := passScan_closed_eq mf s.wanted [] s
    dsimp only [passCrashFuel] at hl
    cases hres : passScan mf s [] s.wanted with
    | done s' =>
      rw [hres] at hscan hl
      rw [hscan.2.2.2.1] at hl; exact hl
    | landed sCr cand =>
      rw [hres] at hscan hscCl hl
      obtain ⟨hcr_inv, hcr_ref, hisC, _, hlandCr, _, _, _, hlen⟩ := hscan
      cases idx with
      | zero =>
        rw [hlandCr] at hl; exact hl
      | succ k =>
        obtain ⟨hinv', href'⟩ := hcr_inv.applyCommitToDb_cons hcr_ref
        have hlen' := applyCommitToDb_wanted_lt hcr_inv hcr_ref hisC
        simp at hlen
        have hclCr : ch ∈ sCr.closed := hscCl.symm ▸ hcl
        have hclDb : ch ∈ (applyCommitToDb sCr cand).closed := by
          rw [applyCommitToDb_closed_eq]; exact hclCr
        have hlDb := passCrashFuel_closed_no_new_landings mf fuel k (applyCommitToDb sCr cand)
          hinv' href' (by omega) hclDb l hl hlc
        have hlCr := applyCommitToDb_closed_no_new_landings hcr_inv hcr_ref hclCr l hlDb hlc
        rw [hlandCr] at hlCr; exact hlCr

private theorem reconcile_closed_no_new_landings (mf : MergeFn) {s : State} (hinv : Inv s)
    {ch : ChangeId} (hcl : ch ∈ s.closed) :
    ∀ l ∈ (reconcile mf s).landings, l.change = ch → l ∈ s.landings := by
  rcases hinv.ref_eq_or_cons with heq | ⟨c, hcons⟩
  · rw [reconcile_eq_of_eq mf heq]; intro l hl _; exact hl
  · rw [reconcile_cons mf hcons]
    obtain ⟨hinv', href'⟩ := hinv.applyCommitToDb_cons hcons
    have hcl' : ch ∈ (applyCommitToDb s c).closed := by rw [applyCommitToDb_closed_eq]; exact hcl
    intro l hl hlc
    have hl' := passFuel_closed_no_new_landings mf _ _ hinv' href' (Nat.lt_succ_self _) hcl' l hl hlc
    exact applyCommitToDb_closed_no_new_landings hinv hcons hcl l hl' hlc

private theorem step_closed_no_new_landings (mf : MergeFn) {s : State} (hinv : Inv s)
    (act : Act) {ch : ChangeId} (hcl : ch ∈ s.closed) :
    ∀ l ∈ (step mf s act).landings, l.change = ch → l ∈ s.landings := by
  intro l hl hlc
  have hcl1 : ch ∈ (reconcile mf s).closed := (reconcile_mono mf hinv).closed_sub ch hcl
  cases act with
  | enqueue req at_ =>
    obtain ⟨h1, href1⟩ := reconcile_inv mf hinv
    obtain ⟨h2, hq2⟩ := pass_inv mf h1 href1
    obtain ⟨h3, href3⟩ := mutateEnqueue_inv req at_ h2 hq2.1
    have hcl2 : ch ∈ (pass mf (reconcile mf s)).closed :=
      (passFuel_mono mf _ _).closed_sub ch hcl1
    have hcl3 : ch ∈ (mutateEnqueue req at_ (pass mf (reconcile mf s))).closed :=
      (mutateEnqueue_mono req at_ _).closed_sub ch hcl2
    have hl3 := passFuel_closed_no_new_landings mf _ _ h3 href3 (Nat.lt_succ_self _) hcl3 l hl hlc
    rw [(mutateEnqueue_unchanged_db req at_ _).2.2.1] at hl3
    have hl1 := passFuel_closed_no_new_landings mf _ _ h1 href1 (Nat.lt_succ_self _) hcl1 l hl3 hlc
    exact reconcile_closed_no_new_landings mf hinv hcl l hl1 hlc
  | cancel id exp =>
    dsimp only [step] at hl
    cases hc : cancelById id exp (dbMain (reconcile mf s)) (reconcile mf s).verdicts (reconcile mf s).wanted with
    | mk o pair =>
      rcases pair with ⟨w', v'⟩
      rw [hc] at hl
      cases o <;> exact reconcile_closed_no_new_landings mf hinv hcl l hl hlc
  | cancelChange ch' =>
    dsimp only [step] at hl
    cases hc : cancelByChange ch' (dbMain (reconcile mf s)) (reconcile mf s).verdicts (reconcile mf s).wanted with
    | mk o pair =>
      rcases pair with ⟨w', v'⟩
      rw [hc] at hl
      cases o <;> exact reconcile_closed_no_new_landings mf hinv hcl l hl hlc
  | verdict by_ c dec =>
    obtain ⟨h1, href1⟩ := reconcile_inv mf hinv
    obtain ⟨h2, hq2⟩ := pass_inv mf h1 href1
    obtain ⟨h3, href3⟩ := mutateVerdict_inv by_ c dec h2 hq2.1
    have hcl2 : ch ∈ (pass mf (reconcile mf s)).closed :=
      (passFuel_mono mf _ _).closed_sub ch hcl1
    have hcl3 : ch ∈ (mutateVerdict by_ c dec (pass mf (reconcile mf s))).closed :=
      (mutateVerdict_mono by_ c dec _).closed_sub ch hcl2
    have hl3 := passFuel_closed_no_new_landings mf _ _ h3 href3 (Nat.lt_succ_self _) hcl3 l hl hlc
    rw [(mutateVerdict_unchanged_db by_ c dec _).2.2.1] at hl3
    have hl1 := passFuel_closed_no_new_landings mf _ _ h1 href1 (Nat.lt_succ_self _) hcl1 l hl3 hlc
    exact reconcile_closed_no_new_landings mf hinv hcl l hl1 hlc
  | advance eid exp =>
    dsimp only [step] at hl
    obtain ⟨h1, href1⟩ := reconcile_inv mf hinv
    have hgo : l ∈ (if hasExt (reconcile mf s).dbChain eid = true then pass mf (reconcile mf s)
        else pass mf { reconcile mf s with
          refChain := Commit.ext eid (dbMain (reconcile mf s)) :: (reconcile mf s).refChain,
          dbChain := Commit.ext eid (dbMain (reconcile mf s)) :: (reconcile mf s).dbChain }).landings →
        l ∈ (reconcile mf s).landings := by
      intro hlA
      cases hext : hasExt (reconcile mf s).dbChain eid
      · rw [hext] at hlA; simp only [Bool.false_eq_true, ite_false] at hlA
        obtain ⟨h2, href2⟩ := inv_ext_both h1 href1 eid
        exact passFuel_closed_no_new_landings mf _ _ h2 href2 (Nat.lt_succ_self _) hcl1 l hlA hlc
      · rw [hext] at hlA; simp only [ite_true] at hlA
        exact passFuel_closed_no_new_landings mf _ _ h1 href1 (Nat.lt_succ_self _) hcl1 l hlA hlc
    cases exp with
    | none =>
      exact reconcile_closed_no_new_landings mf hinv hcl l (hgo (by simpa using hl)) hlc
    | some m =>
      by_cases hm : m ∈ (reconcile mf s).dbChain
      · exact reconcile_closed_no_new_landings mf hinv hcl l (hgo (by simpa [hm] using hl)) hlc
      · simp [hm] at hl
        exact reconcile_closed_no_new_landings mf hinv hcl l hl hlc
  | setChecks _ => exact hl
  | reconcile => exact reconcile_closed_no_new_landings mf hinv hcl l hl hlc

private theorem stepCrash_closed_no_new_landings (mf : MergeFn) {s : State} (hinv : Inv s)
    (act : Act) (cp : CrashPoint) {ch : ChangeId} (hcl : ch ∈ s.closed) :
    ∀ l ∈ (stepCrash mf s act cp).landings, l.change = ch → l ∈ s.landings := by
  intro l hl hlc
  have hcl1 : ch ∈ (reconcile mf s).closed := (reconcile_mono mf hinv).closed_sub ch hcl
  cases act with
  | enqueue req at_ =>
    cases cp with
    | passAt idx =>
      dsimp only [stepCrash] at hl
      obtain ⟨h1, href1⟩ := reconcile_inv mf hinv
      obtain ⟨h2, hq2⟩ := pass_inv mf h1 href1
      obtain ⟨h3, href3⟩ := mutateEnqueue_inv req at_ h2 hq2.1
      have hcl2 : ch ∈ (pass mf (reconcile mf s)).closed :=
        (passFuel_mono mf _ _).closed_sub ch hcl1
      have hcl3 : ch ∈ (mutateEnqueue req at_ (pass mf (reconcile mf s))).closed :=
        (mutateEnqueue_mono req at_ _).closed_sub ch hcl2
      have hl3 := passCrashFuel_closed_no_new_landings mf _ idx _ h3 href3 (Nat.lt_succ_self _) hcl3 l hl hlc
      rw [(mutateEnqueue_unchanged_db req at_ _).2.2.1] at hl3
      have hl1 := passFuel_closed_no_new_landings mf _ _ h1 href1 (Nat.lt_succ_self _) hcl1 l hl3 hlc
      exact reconcile_closed_no_new_landings mf hinv hcl l hl1 hlc
    | passBeforeAt idx =>
      dsimp only [stepCrash] at hl
      obtain ⟨h1, href1⟩ := reconcile_inv mf hinv
      have hl1 := passCrashFuel_closed_no_new_landings mf _ idx _ h1 href1 (Nat.lt_succ_self _) hcl1 l hl hlc
      exact reconcile_closed_no_new_landings mf hinv hcl l hl1 hlc
    | advanceRef => exact step_closed_no_new_landings mf hinv _ hcl l hl hlc
  | verdict by_ c dec =>
    cases cp with
    | passAt idx =>
      dsimp only [stepCrash] at hl
      obtain ⟨h1, href1⟩ := reconcile_inv mf hinv
      obtain ⟨h2, hq2⟩ := pass_inv mf h1 href1
      obtain ⟨h3, href3⟩ := mutateVerdict_inv by_ c dec h2 hq2.1
      have hcl2 : ch ∈ (pass mf (reconcile mf s)).closed :=
        (passFuel_mono mf _ _).closed_sub ch hcl1
      have hcl3 : ch ∈ (mutateVerdict by_ c dec (pass mf (reconcile mf s))).closed :=
        (mutateVerdict_mono by_ c dec _).closed_sub ch hcl2
      have hl3 := passCrashFuel_closed_no_new_landings mf _ idx _ h3 href3 (Nat.lt_succ_self _) hcl3 l hl hlc
      rw [(mutateVerdict_unchanged_db by_ c dec _).2.2.1] at hl3
      have hl1 := passFuel_closed_no_new_landings mf _ _ h1 href1 (Nat.lt_succ_self _) hcl1 l hl3 hlc
      exact reconcile_closed_no_new_landings mf hinv hcl l hl1 hlc
    | passBeforeAt idx =>
      dsimp only [stepCrash] at hl
      obtain ⟨h1, href1⟩ := reconcile_inv mf hinv
      have hl1 := passCrashFuel_closed_no_new_landings mf _ idx _ h1 href1 (Nat.lt_succ_self _) hcl1 l hl hlc
      exact reconcile_closed_no_new_landings mf hinv hcl l hl1 hlc
    | advanceRef => exact step_closed_no_new_landings mf hinv _ hcl l hl hlc
  | advance eid exp =>
    cases cp with
    | passAt idx =>
      dsimp only [stepCrash] at hl
      obtain ⟨h1, href1⟩ := reconcile_inv mf hinv
      have hgo : l ∈ (if hasExt (reconcile mf s).dbChain eid = true then passCrash mf idx (reconcile mf s)
          else passCrash mf idx { reconcile mf s with
            refChain := Commit.ext eid (dbMain (reconcile mf s)) :: (reconcile mf s).refChain,
            dbChain := Commit.ext eid (dbMain (reconcile mf s)) :: (reconcile mf s).dbChain }).landings →
          l ∈ (reconcile mf s).landings := by
        intro hlA
        cases hext : hasExt (reconcile mf s).dbChain eid
        · rw [hext] at hlA; simp only [Bool.false_eq_true, ite_false] at hlA
          obtain ⟨h2, href2⟩ := inv_ext_both h1 href1 eid
          exact passCrashFuel_closed_no_new_landings mf _ idx _ h2 href2 (Nat.lt_succ_self _) hcl1 l hlA hlc
        · rw [hext] at hlA; simp only [ite_true] at hlA
          exact passCrashFuel_closed_no_new_landings mf _ idx _ h1 href1 (Nat.lt_succ_self _) hcl1 l hlA hlc
      cases exp with
      | none =>
        exact reconcile_closed_no_new_landings mf hinv hcl l (hgo (by simpa using hl)) hlc
      | some m =>
        by_cases hm : m ∈ (reconcile mf s).dbChain
        · exact reconcile_closed_no_new_landings mf hinv hcl l (hgo (by simpa [hm] using hl)) hlc
        · simp [hm] at hl
          exact reconcile_closed_no_new_landings mf hinv hcl l hl hlc
    | passBeforeAt _ => exact step_closed_no_new_landings mf hinv _ hcl l hl hlc
    | advanceRef =>
      dsimp only [stepCrash] at hl
      obtain ⟨h1, href1⟩ := reconcile_inv mf hinv
      have hgo : l ∈ (if hasExt (reconcile mf s).dbChain eid = true then pass mf (reconcile mf s)
          else { reconcile mf s with
            refChain := Commit.ext eid (dbMain (reconcile mf s)) :: (reconcile mf s).refChain }).landings →
          l ∈ (reconcile mf s).landings := by
        intro hlA
        cases hext : hasExt (reconcile mf s).dbChain eid
        · rw [hext] at hlA; simp only [Bool.false_eq_true, ite_false] at hlA; exact hlA
        · rw [hext] at hlA; simp only [ite_true] at hlA
          exact passFuel_closed_no_new_landings mf _ _ h1 href1 (Nat.lt_succ_self _) hcl1 l hlA hlc
      cases exp with
      | none =>
        exact reconcile_closed_no_new_landings mf hinv hcl l (hgo (by simpa using hl)) hlc
      | some m =>
        by_cases hm : m ∈ (reconcile mf s).dbChain
        · exact reconcile_closed_no_new_landings mf hinv hcl l (hgo (by simpa [hm] using hl)) hlc
        · simp [hm] at hl
          exact reconcile_closed_no_new_landings mf hinv hcl l hl hlc
  | cancel _ _ => cases cp <;> exact step_closed_no_new_landings mf hinv _ hcl l hl hlc
  | cancelChange _ => cases cp <;> exact step_closed_no_new_landings mf hinv _ hcl l hl hlc
  | setChecks _ => cases cp <;> exact step_closed_no_new_landings mf hinv _ hcl l hl hlc
  | reconcile => cases cp <;> exact step_closed_no_new_landings mf hinv _ hcl l hl hlc

/-- Once a change `ch` is closed in a reachable state `s`, in every future state `s'` reachable
from `s` via normal or crash steps: `ch` stays closed, no new landings of `ch` ever appear in
`s'.landings` (any landing of `ch` in `s'.landings` was already in `s.landings`), and no active
`land` entry for `ch` exists in `s'.wanted`. -/
theorem closed_change_no_new_landings {mf : MergeFn} {req0 : List CheckName} {s s' : State}
    (hr : Reachable mf req0 s) (hs : Steps mf s s') {ch : ChangeId}
    (hcl : ch ∈ s.closed) :
    ch ∈ s'.closed ∧
    (∀ l ∈ s'.landings, l.change = ch → l ∈ s.landings) ∧
    (∀ e ∈ s'.wanted, ∀ v, e.kind ≠ .land ch v) := by
  have hnoLand : ∀ l ∈ s'.landings, l.change = ch → l ∈ s.landings := by
    induction hs with
    | refl => intro l hl _; exact hl
    | tail hpre hst ih =>
      intro l hl hlc
      have hinv2 := Steps.inv (reachable_inv hr) hpre
      have hcl2 := (Steps_mono (reachable_inv hr) hpre).closed_sub ch hcl
      cases hst with
      | normal act => exact ih l (step_closed_no_new_landings mf hinv2 act hcl2 l hl hlc) hlc
      | crash act cp => exact ih l (stepCrash_closed_no_new_landings mf hinv2 act cp hcl2 l hl hlc) hlc
  have hinv' := reachable_inv (Steps.reachable hr hs)
  have hcl' : ch ∈ s'.closed := (Steps_mono (reachable_inv hr) hs).closed_sub ch hcl
  exact ⟨hcl', hnoLand, hinv'.closed_no_active_land ch hcl'⟩

/-- Corollary directly after `close` (`cancelChange ch`): no future step can add any new landing
of `ch` beyond what had already landed before closing (and when `s.refChain = s.dbChain`, beyond
`s.landings` itself). -/
theorem after_close_no_new_landings {mf : MergeFn} {req0 : List CheckName} {s s' : State}
    (hr : Reachable mf req0 s) (ch : ChangeId)
    (hs : Steps mf (step mf s (.cancelChange ch)) s') :
    ch ∈ s'.closed ∧
    (∀ l ∈ s'.landings, l.change = ch → l ∈ (step mf s (.cancelChange ch)).landings) ∧
    (s.refChain = s.dbChain → ∀ l ∈ s'.landings, l.change = ch → l ∈ s.landings) ∧
    (∀ e ∈ s'.wanted, ∀ v, e.kind ≠ .land ch v) := by
  have hr1 : Reachable mf req0 (step mf s (.cancelChange ch)) :=
    Reachable.step hr (Step.normal s (.cancelChange ch))
  have hcl1 : ch ∈ (step mf s (.cancelChange ch)).closed := by
    dsimp only [step]
    cases cancelByChange ch (dbMain (reconcile mf s)) (reconcile mf s).verdicts (reconcile mf s).wanted with
    | mk o pair =>
      rcases pair with ⟨w', v'⟩
      cases o <;> exact appendUnique_mem.2 (Or.inr rfl)
  obtain ⟨hcl', hland', hw'⟩ := closed_change_no_new_landings hr1 hs hcl1
  refine ⟨hcl', hland', ?_, hw'⟩
  intro href l hl hlc
  have hl1 := hland' l hl hlc
  dsimp only [step] at hl1
  rw [reconcile_eq_of_eq mf href] at hl1
  cases hc : cancelByChange ch (dbMain s) s.verdicts s.wanted with
  | mk o pair =>
    rcases pair with ⟨w', v'⟩
    rw [hc] at hl1
    cases o <;> exact hl1

end QueueV3
