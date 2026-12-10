import AigitFormal.Multi.ConvergeFair
import AigitFormal.Multi.NoLoss

/-!
# Multi-machine protocol: Land-Only Trunk Extensions (`ConvergeFullAux.lean`)

Supports `ConvergeFull.lean` (F-18 full-round convergence including `syncReenqueueReverted`):
* `LandOnlyExt d d' a b`: `d'` extends `d` from `a` to `b` by single-parent commits carrying NO
  revert/rollback trailers (the exact shape produced by `doSyncReenqueueReverted`).
* Preserves `isCommitLive`, `liveVersion`, `changeHasAnyTrunkLiveLanding`, and exact membership
  in `pendingSyncReverts false true true`.
* `LandedReconciled s m`: every `.landed`-closed change on `m` has a trunk-live landing on `m.main`.
-/

namespace Multi

/-- `d'` extends `d` from `a` to `b` by single-parent commits carrying NO revert/rollback trailers. -/
def LandOnlyExt (d d' : Dag) (a b : CommitId) : Prop :=
  DagPrefix d d' ∧ isAncestor d' a b = true ∧
  ∀ c, isAncestor d' c b = true → isAncestor d' c a = false →
    (parentsOf d' c).length = 1 ∧ commitRevertTargets d' c = [] ∧ commitSyncRevertTargets d' c = none

theorem landOnlyExt_refl (d : Dag) (a : CommitId) : LandOnlyExt d d a a :=
  ⟨DagPrefix.refl d, isAncestor_refl d a, fun _ h1 h2 => by rw [h1] at h2; cases h2⟩

theorem landOnlyExt_trans {d1 d2 d3 : Dag} (hwf2 : DagWf d2) (hwf3 : DagWf d3)
    {a b c : CommitId} (ha : a < d1.length) (hb : b < d2.length)
    (h12 : LandOnlyExt d1 d2 a b) (h23 : LandOnlyExt d2 d3 b c) :
    LandOnlyExt d1 d3 a c := by
  have hp13 := DagPrefix.trans h12.1 h23.1
  have hab3 : isAncestor d3 a b = true := by rw [isAncestor_prefix hwf2 h23.1 hb]; exact h12.2.1
  refine ⟨hp13, isAncestor_trans hwf3 hab3 h23.2.1, fun x hxc hxa => ?_⟩
  by_cases hxb : isAncestor d3 x b = true
  · have hxb2 : isAncestor d2 x b = true := by rwa [isAncestor_prefix hwf2 h23.1 hb] at hxb
    have hxLt2 : x < d2.length := Nat.lt_of_le_of_lt (isAncestor_le hwf2 hxb2) hb
    have hxa2 : isAncestor d2 x a = false := by
      cases h0 : isAncestor d2 x a; rfl
      rw [isAncestor_prefix hwf2 h23.1 (Nat.lt_of_lt_of_le ha h12.1.1)] at hxa; rw [h0] at hxa; cases hxa
    have ⟨hp2, hr2, hsr2⟩ := h12.2.2 x hxb2 hxa2
    exact ⟨by unfold parentsOf; rw [h23.1.2 x hxLt2]; exact hp2,
           by rw [commitRevertTargets_prefix h23.1 hxLt2]; exact hr2,
           by unfold commitSyncRevertTargets; rw [h23.1.2 x hxLt2]; exact hsr2⟩
  · exact h23.2.2 x hxc (Bool.eq_false_iff.mpr hxb)

theorem firstParentChain_last_eq (d : Dag) (a : CommitId) :
    ∃ pre, firstParentChain d a = pre ++ [a] := by
  unfold firstParentChain
  cases h : firstParent d a with
  | none =>
    cases a with
    | zero => exact ⟨[], rfl⟩
    | succ k => unfold firstParentChainFuel; rw [h]; exact ⟨[], rfl⟩
  | some p =>
    cases a with
    | zero => exact ⟨[], rfl⟩
    | succ k => unfold firstParentChainFuel; rw [h]; exact ⟨firstParentChainFuel d k p, rfl⟩

theorem landOnlyExt_keeps_liveVersion {d d' : Dag} (hwf : DagWf d) (hwf' : DagWf d')
    (hrt : RevertTargetsLt d) {a b : CommitId} (ha : a < d.length) (h : LandOnlyExt d d' a b)
    {ch : ChangeId} {ver : CommitId}
    (hlv : liveVersion false d a ch ver = true) : liveVersion false d' b ch ver = true := by
  have ⟨_, suf, hchain, hsuf⟩ := unshared_chain_descends hwf' b h.2.1 (fun c h1 h2 => (h.2.2 c h1 h2).1)
  have hfpA : firstParentChain d' a = firstParentChain d a := firstParentChain_prefix hwf h.1 ha
  unfold liveVersion at hlv ⊢
  rw [hchain, hfpA, List.foldl_append]
  have hprefEq : (firstParentChain d a).foldl (liveVersionStep false d' ch ver) (none, false) =
      (firstParentChain d a).foldl (liveVersionStep false d ch ver) (none, false) := by
    have hfold : ∀ (cs : List CommitId) (st : Option CommitId × Bool),
        (∀ x ∈ cs, x < d.length) → (∀ p, st.1 = some p → p < d.length) →
        cs.foldl (liveVersionStep false d' ch ver) st = cs.foldl (liveVersionStep false d ch ver) st := by
      intro cs; induction cs with
      | nil => intro _ _ _; rfl
      | cons x xs ih =>
        intro st hcs hst; simp only [List.foldl_cons]
        have hxLt := hcs x (List.Mem.head _)
        rw [liveVersionStep_prefix hwf hrt h.1 false ch ver st x hxLt hst]
        exact ih _ (fun y hy => hcs y (List.Mem.tail _ hy)) (fun p hp => by
          unfold liveVersionStep at hp; injection hp with h0; subst h0; exact hxLt)
    exact hfold (firstParentChain d a) (none, false)
      (fun x hx => Nat.lt_of_le_of_lt (isAncestor_le hwf (firstParentChain_mem_isAncestor hwf hx)) ha)
      (fun _ h0 => by cases h0)
  rw [hprefEq]
  have hfstA : ((firstParentChain d a).foldl (liveVersionStep false d ch ver) (none, false)).1 = some a := by
    rcases firstParentChain_last_eq d a with ⟨pre, hpre⟩
    rw [hpre, List.foldl_append]; simp [liveVersionStep]
  have hstEq : (firstParentChain d a).foldl (liveVersionStep false d ch ver) (none, false) = (some a, true) :=
    Prod.ext hfstA hlv
  rw [hstEq]
  have hstepKeep : ∀ (xs : List CommitId) (p : CommitId),
      isAncestor d' a p = true →
      (∀ x ∈ xs, isAncestor d' a x = true ∧ isAncestor d' x a = false ∧ isAncestor d' x b = true) →
      (xs.foldl (liveVersionStep false d' ch ver) (some p, true)).2 = true := by
    intro xs; induction xs with
    | nil => intro _ _ _; rfl
    | cons x xs ih =>
      intro p hap hxs; simp only [List.foldl_cons]
      have hx := hxs x (List.Mem.head _)
      have hnoRev : ∀ r ∈ stepNewCommits d' (some p) x, commitRevertTargets d' r = [] := by
        intro r hr; unfold stepNewCommits at hr; rw [List.mem_filter] at hr
        have hrAncX := (mem_reachSet hwf').mp hr.1
        have hrNotA : isAncestor d' r a = false := by
          cases h0 : isAncestor d' r a; rfl
          rw [isAncestor_trans hwf' h0 hap] at hr; simp at hr
        exact (h.2.2 r (isAncestor_trans hwf' hrAncX hx.2.2) hrNotA).2.1
      have hstep : liveVersionStep false d' ch ver (some p, true) x = (some x, true) := by
        unfold liveVersionStep
        have hfalse : (stepNewCommits d' (some p) x).any (fun r =>
            (commitRevertTargets d' r).any fun t =>
              commitLanding d' t == some (ch, ver) &&
              !(stepNewCommits d' (some p) x).contains t &&
              prevCommitLive d' (some p) t) = false := by
          rw [Bool.eq_false_iff]; intro h0; rw [List.any_eq_true] at h0
          rcases h0 with ⟨r, hr, hr2⟩; rw [hnoRev r hr] at hr2; simp at hr2
        dsimp only; simp only [Bool.false_eq_true, ↓reduceIte, hfalse]; split <;> rfl
      rw [hstep]; exact ih x hx.1 (fun y hy => hxs y (List.Mem.tail _ hy))
  exact hstepKeep suf a (isAncestor_refl _ a) (fun x hx => by
    have hmem : x ∈ firstParentChain d' b := by rw [hchain]; exact List.mem_append_right _ hx
    exact ⟨(hsuf x hx).1, (hsuf x hx).2, firstParentChain_mem_isAncestor hwf' hmem⟩)

theorem landOnlyExt_keeps_anyTrunkLive {d d' : Dag} (hwf : DagWf d) (hwf' : DagWf d')
    (hrt : RevertTargetsLt d) {a b : CommitId} (ha : a < d.length) (h : LandOnlyExt d d' a b)
    {ch : ChangeId} (hl : changeHasAnyTrunkLiveLanding false d a ch = true) :
    changeHasAnyTrunkLiveLanding false d' b ch = true := by
  unfold changeHasAnyTrunkLiveLanding at hl ⊢; rw [List.any_eq_true] at hl ⊢
  rcases hl with ⟨c, hcR, hcCond⟩
  have hcAnc := (mem_reachSet hwf).mp hcR
  have hcLt := Nat.lt_of_le_of_lt (isAncestor_le hwf hcAnc) ha
  cases hcl : commitLanding d c with
  | none => rw [hcl] at hcCond; simp at hcCond
  | some p =>
    rcases p with ⟨ch0, ver0⟩; rw [hcl] at hcCond; rw [Bool.and_eq_true] at hcCond
    refine ⟨c, (mem_reachSet hwf').mpr (isAncestor_trans hwf' (by rwa [isAncestor_prefix hwf h.1 ha]) h.2.1), ?_⟩
    rw [commitLanding_prefix h.1 hcLt, hcl, Bool.and_eq_true]
    exact ⟨hcCond.1, landOnlyExt_keeps_liveVersion hwf hwf' hrt ha h hcCond.2⟩

theorem landOnlyExt_pendingSyncReverts_mem {d d' : Dag} (hwf : DagWf d) (hwf' : DagWf d')
    (hrt : RevertTargetsLt d) {a b : CommitId} (ha : a < d.length) (h : LandOnlyExt d d' a b) (m : MachineId)
    {r targetL ver entryC : CommitId} :
    (r, targetL, ver, entryC) ∈ pendingSyncReverts false true true d' (some b) b m ↔
    (r, targetL, ver, entryC) ∈ pendingSyncReverts false true true d (some a) a m := by
  have ⟨_, suf, hchain, _⟩ := unshared_chain_descends hwf' b h.2.1 (fun c h1 h2 => (h.2.2 c h1 h2).1)
  have hfpA : firstParentChain d' a = firstParentChain d a := firstParentChain_prefix hwf h.1 ha
  have hentryEq : ∀ r0, isAncestor d r0 a = true →
      entryCommitOnFirstParent d' b r0 = entryCommitOnFirstParent d a r0 := by
    intro r0 hr0
    unfold entryCommitOnFirstParent; rw [hchain, hfpA, List.find?_append]
    have hcongr : (firstParentChain d a).find? (fun fp => isAncestor d' r0 fp) =
        (firstParentChain d a).find? (fun fp => isAncestor d r0 fp) := by
      have hgo : ∀ l : List CommitId, (∀ fp ∈ l, fp < d.length) →
          l.find? (fun fp => isAncestor d' r0 fp) = l.find? (fun fp => isAncestor d r0 fp) := by
        intro l; induction l with
        | nil => intro _; rfl
        | cons x xs ih =>
          intro hl; simp only [List.find?_cons]
          rw [isAncestor_prefix hwf h.1 (hl x (List.Mem.head _))]
          split; rfl; exact ih (fun y hy => hl y (List.Mem.tail _ hy))
      exact hgo _ (fun fp hfp => Nat.lt_of_le_of_lt (isAncestor_le hwf (firstParentChain_mem_isAncestor hwf hfp)) ha)
    rw [hcongr]
    cases hf : (firstParentChain d a).find? (fun fp => isAncestor d r0 fp) with
    | some _ => rfl
    | none =>
      exfalso
      have haIn : a ∈ firstParentChain d a := by
        rcases firstParentChain_last_eq d a with ⟨pre, hpre⟩; rw [hpre]; simp
      have := List.find?_eq_none.mp hf a haIn; rw [hr0] at this; exact this rfl
  have htarLt : ∀ r0 ts cr t, r0 < d.length → commitSyncRevertTargets d r0 = some (ts, cr) → t ∈ ts → t < d.length := by
    intro r0 ts cr t hr0Lt hsr htMem
    have htarIn : t ∈ commitRevertTargets d r0 := by
      unfold commitSyncRevertTargets at hsr; unfold commitRevertTargets
      cases hnd : d[r0]? with
      | none => rw [hnd] at hsr; cases hsr
      | some n =>
        rw [hnd] at hsr; dsimp only at hsr ⊢
        cases hk : n.kind with
        | revert tgt sym =>
          rw [hk] at hsr; cases sym with
          | none => cases hsr
          | some _ => injection hsr with h1; injection h1 with hts _; subst hts; exact htMem
        | rollback tgt revs sym =>
          rw [hk] at hsr; cases sym with
          | none => cases hsr
          | some _ => injection hsr with h1; injection h1 with hts _; subst hts; exact htMem
        | _ => rw [hk] at hsr; cases hsr
    exact hrt r0 t hr0Lt htarIn
  unfold pendingSyncReverts
  simp only [isAncestor_refl, Bool.not_true, Bool.false_eq_true, ↓reduceIte, foldl_insByTarget_mem,
    List.not_mem_nil, or_false, List.mem_flatMap]
  constructor
  · rintro ⟨r0, hr0B, hitem⟩
    have hr0AncB := (mem_reachSet hwf').mp hr0B
    cases hsr : commitSyncRevertTargets d' r0 with
    | none => rw [hsr] at hitem; cases hitem
    | some pair =>
      have hr0AncA : isAncestor d' r0 a = true := by
        cases h0 : isAncestor d' r0 a
        · exfalso; rw [(h.2.2 r0 hr0AncB h0).2.2] at hsr; cases hsr
        · rfl
      have hr0A : isAncestor d r0 a = true := by rwa [isAncestor_prefix hwf h.1 ha] at hr0AncA
      have hr0Lt : r0 < d.length := Nat.lt_of_le_of_lt (isAncestor_le hwf hr0A) ha
      have hsrD : commitSyncRevertTargets d r0 = some pair := by
        unfold commitSyncRevertTargets at hsr ⊢; rwa [h.1.2 r0 hr0Lt] at hsr
      rcases pair with ⟨ts, cr⟩; rw [hsr] at hitem; dsimp only at hitem
      split at hitem
      · cases hitem
      · rename_i hcr; rw [List.mem_filterMap] at hitem; rcases hitem with ⟨t, htMem, htRes⟩
        have htLt := htarLt r0 ts cr t hr0Lt hsrD htMem
        rw [commitLanding_prefix h.1 htLt] at htRes
        refine ⟨r0, (mem_reachSet hwf).mpr hr0A, ?_⟩
        rw [hsrD]; dsimp only
        simp only [Bool.eq_false_iff.mpr hcr, Bool.false_eq_true, ↓reduceIte, List.mem_filterMap]
        refine ⟨t, htMem, ?_⟩
        cases hcl : commitLanding d t with
        | none => rw [hcl] at htRes; cases htRes
        | some p => rw [hcl] at htRes; dsimp only at htRes ⊢; simp only [hr0A, ↓reduceIte, hentryEq r0 hr0A] at htRes ⊢; exact htRes
  · rintro ⟨r0, hr0A', hitem⟩
    have hr0A := (mem_reachSet hwf).mp hr0A'
    have hr0Lt : r0 < d.length := Nat.lt_of_le_of_lt (isAncestor_le hwf hr0A) ha
    have hr0AncB : isAncestor d' r0 b = true :=
      isAncestor_trans hwf' (by rwa [isAncestor_prefix hwf h.1 ha]) h.2.1
    cases hsrD : commitSyncRevertTargets d r0 with
    | none => rw [hsrD] at hitem; cases hitem
    | some pair =>
      have hsr' : commitSyncRevertTargets d' r0 = some pair := by
        unfold commitSyncRevertTargets at hsrD ⊢; rwa [h.1.2 r0 hr0Lt]
      rcases pair with ⟨ts, cr⟩; rw [hsrD] at hitem; dsimp only at hitem
      split at hitem
      · cases hitem
      · rename_i hcr; rw [List.mem_filterMap] at hitem; rcases hitem with ⟨t, htMem, htRes⟩
        have htLt := htarLt r0 ts cr t hr0Lt hsrD htMem
        refine ⟨r0, (mem_reachSet hwf').mpr hr0AncB, ?_⟩
        rw [hsr']; dsimp only
        simp only [Bool.eq_false_iff.mpr hcr, Bool.false_eq_true, ↓reduceIte, List.mem_filterMap]
        refine ⟨t, htMem, ?_⟩
        rw [commitLanding_prefix h.1 htLt]
        cases hcl : commitLanding d t with
        | none => rw [hcl] at htRes; cases htRes
        | some p => rw [hcl] at htRes; dsimp only at htRes ⊢; simp only [hr0AncB, ↓reduceIte, hentryEq r0 hr0A] at htRes ⊢; exact htRes

theorem kernelLandVersion_landOnlyExt {s : State} (hi : FullBasicInv {} s) (m : MachineId) (ver : CommitId) :
    let s' := kernelLandVersion {} s m ver
    LandOnlyExt s.dag s'.dag (s.machines m).main (s'.machines m).main ∧
    s'.remote = s.remote ∧ (∀ m', m' ≠ m → s'.machines m' = s.machines m') ∧
    (s'.machines m).online = (s.machines m).online ∧ (s'.machines m).forgotten = (s.machines m).forgotten ∧
    (s'.machines m).dupMachine = (s.machines m).dupMachine ∧ (s'.machines m).site = (s.machines m).site ∧
    (s'.machines m).preLandBlocksRollback = (s.machines m).preLandBlocksRollback ∧
    (s'.machines m).knownVersions = (s.machines m).knownVersions ∧
    (∀ r ∈ (s.machines m).reqLog, r ∈ (s'.machines m).reqLog) := by
  have htriv : LandOnlyExt s.dag s.dag (s.machines m).main (s.machines m).main ∧
      s.remote = s.remote ∧ (∀ m', m' ≠ m → s.machines m' = s.machines m') ∧
      (s.machines m).online = (s.machines m).online ∧ (s.machines m).forgotten = (s.machines m).forgotten ∧
      (s.machines m).dupMachine = (s.machines m).dupMachine ∧ (s.machines m).site = (s.machines m).site ∧
      (s.machines m).preLandBlocksRollback = (s.machines m).preLandBlocksRollback ∧
      (s.machines m).knownVersions = (s.machines m).knownVersions ∧
      (∀ r ∈ (s.machines m).reqLog, r ∈ (s.machines m).reqLog) :=
    ⟨landOnlyExt_refl _ _, rfl, fun _ _ => rfl, rfl, rfl, rfl, rfl, rfl, rfl, fun _ h => h⟩
  unfold kernelLandVersion; dsimp only
  split
  · exact htriv
  · split
    · exact htriv
    · rename_i ch vs ow base _
      split
      · exact htriv
      · rename_i e _
        split
        · exact htriv
        · split
          · exact htriv
          · split
            · exact htriv
            · split
              · exact htriv
              · split
                · exact ⟨by simp [updMachine_same]; exact landOnlyExt_refl _ _, rfl, fun _ hne => updMachine_other hne,
                    by simp [updMachine_same], by simp [updMachine_same], by simp [updMachine_same],
                    by simp [updMachine_same], by simp [updMachine_same], by simp [updMachine_same],
                    fun r hr => by simp [updMachine_same, hr]⟩
                · rename_i mergedTree _
                  split
                  · exact ⟨by simp [updMachine_same]; exact landOnlyExt_refl _ _, rfl, fun _ hne => updMachine_other hne,
                      by simp [updMachine_same], by simp [updMachine_same], by simp [updMachine_same],
                      by simp [updMachine_same], by simp [updMachine_same], by simp [updMachine_same],
                      fun r hr => by simp [updMachine_same, hr]⟩
                  · let node : CommitNode := { parents := [(s.machines m).main], kind := .land ch ver m, tree := mergedTree }
                    let d' := (internCommit s.dag node).1
                    let lid := (internCommit s.dag node).2
                    have hp := internCommit_prefix s.dag node
                    have hwf' : DagWf d' := internCommit_wf hi.dagWf (fun p hp0 => by
                      simp only [node, List.mem_singleton] at hp0; subst hp0; exact hi.mainLt m)
                    have hpar : parentsOf d' lid = [(s.machines m).main] := by
                      unfold parentsOf; rw [internCommit_node s.dag node]
                    have hanc : isAncestor d' (s.machines m).main lid = true :=
                      isAncestor_step hwf' (by rw [hpar]; exact List.Mem.head _) (isAncestor_refl _ _)
                    have hext : LandOnlyExt s.dag d' (s.machines m).main lid := by
                      refine ⟨hp, hanc, fun c hcL hcNotM => ?_⟩
                      rcases isAncestor_cases hwf' hcL with rfl | ⟨q, hq, hcq⟩
                      · exact ⟨by rw [hpar]; rfl, by unfold commitRevertTargets; rw [internCommit_node s.dag node],
                          by unfold commitSyncRevertTargets; rw [internCommit_node s.dag node]⟩
                      · rw [hpar, List.mem_singleton] at hq; subst hq; rw [hcq] at hcNotM; cases hcNotM
                    exact ⟨by simp only [updMachine_same, reconcileChangesOnMain]; exact hext, rfl,
                      fun _ hne => updMachine_other hne,
                      by simp [updMachine_same, reconcileChangesOnMain], by simp [updMachine_same, reconcileChangesOnMain],
                      by simp [updMachine_same, reconcileChangesOnMain], by simp [updMachine_same, reconcileChangesOnMain],
                      by simp [updMachine_same, reconcileChangesOnMain], by simp [updMachine_same, reconcileChangesOnMain],
                      fun r hr => by simp [updMachine_same, reconcileChangesOnMain, hr]⟩

/-- Every `.landed`-closed change on `m` currently has a trunk-live landing on `m.main`. -/
def LandedReconciled (s : State) (m : MachineId) : Prop :=
  ∀ e ∈ (s.machines m).changes, e.closed = some .landed →
    changeHasAnyTrunkLiveLanding false s.dag (s.machines m).main e.id = true

theorem reconcileChangesOnMain_landedReconciled (d : Dag) (ms : MachineState) :
    ∀ e ∈ (reconcileChangesOnMain {} d ms).changes, e.closed = some .landed →
      changeHasAnyTrunkLiveLanding false d ms.main e.id = true := by
  intro e he hcl
  unfold reconcileChangesOnMain at he; dsimp only at he
  rw [List.mem_map] at he; rcases he with ⟨e0, _, rfl⟩
  cases h0 : e0.closed with
  | none => simp [h0] at hcl
  | some r => cases r with
    | closed => simp [h0] at hcl
    | landed =>
      simp only [h0, Bool.false_eq_true, ↓reduceIte] at hcl ⊢
      cases hl : changeHasAnyTrunkLiveLanding false d ms.main e0.id
      · rw [hl] at hcl; simp at hcl
      · exact hl

theorem reconcileChangesOnMain_preserves_closed_of_reconciled
    {d d' : Dag} (hwf : DagWf d) (hwf' : DagWf d') (hrt : RevertTargetsLt d)
    {sh sh' : CommitId} (hshLt : sh < d.length) (hext : LandOnlyExt d d' sh sh')
    {ms : MachineState}
    (hrec : ∀ e ∈ ms.changes, e.closed = some .landed → changeHasAnyTrunkLiveLanding false d sh e.id = true) :
    let ms' := reconcileChangesOnMain {} d' { ms with main := sh' }
    (∀ ch e, findChange ms.changes ch = some e →
      ∃ e', findChange ms'.changes ch = some e' ∧ (e.closed.isSome = true → e'.closed.isSome = true)) ∧
    (∀ ch, findChange ms.changes ch = none → findChange ms'.changes ch = none) := by
  let f : ChangeEntry → ChangeEntry := fun e =>
    match e.closed with
    | none => e
    | some .landed => if !changeHasAnyTrunkLiveLanding false d' sh' e.id then { e with closed := none } else e
    | some .closed => e
  have hfId : ∀ e, (f e).id = e.id := fun e => by
    dsimp only [f]; cases e.closed with
    | none => rfl
    | some r => cases r with
      | closed => rfl
      | landed => dsimp only; split <;> rfl
  have hfCl : ∀ e ∈ ms.changes, e.closed.isSome = true → (f e).closed.isSome = true := by
    intro e he hcl; dsimp only [f]
    cases h0 : e.closed with
    | none => rw [h0] at hcl; cases hcl
    | some r => cases r with
      | closed => simp [h0]
      | landed =>
        have hl' := landOnlyExt_keeps_anyTrunkLive hwf hwf' hrt hshLt hext (hrec e he h0)
        simp [hl', h0]
  have hmap : (reconcileChangesOnMain {} d' { ms with main := sh' }).changes = ms.changes.map f := by
    unfold reconcileChangesOnMain; rfl
  refine ⟨fun ch e hfc => ?_, fun ch hnone => ?_⟩
  · rw [hmap]
    have hgo : ∀ (cs : List ChangeEntry), (∀ x ∈ cs, x ∈ ms.changes) →
        findChange cs ch = some e → ∃ e', findChange (cs.map f) ch = some e' ∧ (e.closed.isSome = true → e'.closed.isSome = true) := by
      intro cs; induction cs with
      | nil => intro _ h; cases h
      | cons x xs ih =>
        intro hsub h; unfold findChange at h ⊢; simp only [List.map_cons, List.find?_cons, hfId] at h ⊢
        cases hx : (x.id == ch)
        · rw [hx] at h; exact ih (fun y hy => hsub y (List.Mem.tail _ hy)) h
        · rw [hx] at h; injection h with hEq; subst hEq
          exact ⟨f x, rfl, hfCl x (hsub x (List.Mem.head _))⟩
    exact hgo ms.changes (fun _ h => h) hfc
  · rw [hmap]; unfold findChange at hnone ⊢
    rw [List.find?_eq_none] at hnone ⊢
    intro e' he'; rw [List.mem_map] at he'; rcases he' with ⟨e, he, rfl⟩
    rw [hfId]; exact hnone e he

/-- A single pending sync-revert item `(targetL, ver, entryC)` is already settled for `m` at `sh`
(either live, already requested since `entryC`, or permanently guarded off in `kernelLandVersion`). -/
def ItemSettledAt (s : State) (m : MachineId) (sh targetL ver entryC : CommitId) : Prop :=
  (match commitLanding s.dag targetL with
    | some (ch, _) => liveVersion false s.dag sh ch ver
    | none => false) = true ∨
  (s.machines m).reqLog.any (fun r0 => r0.ver == ver && isAncestor s.dag entryC r0.mainAt) = true ∨
  (s.machines m).knownVersions.contains ver = false ∨
  (match commitVersionInfo s.dag ver with
    | none => True
    | some (ch, vs, _, _) =>
      match findChange (s.machines m).changes ch with
      | none => True
      | some e =>
        liveVersion false s.dag sh ch ver = true ∨
        e.closed.isSome = true ∨
        (computeLandings false s.dag sh (s.machines m).knownVersions).any (fun rRec =>
          rRec.change == ch && rRec.live &&
          match commitVersionInfo s.dag rRec.ver with
          | some (_, rSeq, _, _) => decide (vs < rSeq)
          | none => false) = true)

theorem itemSettledAt_transport {s s' : State} (ht : TrunkInv s) (ht' : TrunkInv s')
    {m : MachineId} {sh sh' targetL ver entryC : CommitId}
    (hshLt : sh < s.dag.length) (htlLt : targetL < s.dag.length) (hverLt : ver < s.dag.length)
    (hext : LandOnlyExt s.dag s'.dag sh sh')
    (hkv : (s'.machines m).knownVersions = (s.machines m).knownVersions)
    (hreq : ∀ r ∈ (s.machines m).reqLog, r ∈ (s'.machines m).reqLog)
    (hchClosed : ∀ ch e, findChange (s.machines m).changes ch = some e →
      ∃ e', findChange (s'.machines m).changes ch = some e' ∧ (e.closed.isSome = true → e'.closed.isSome = true))
    (hchNone : ∀ ch, findChange (s.machines m).changes ch = none → findChange (s'.machines m).changes ch = none)
    (hitem : ItemSettledAt s m sh targetL ver entryC) :
    ItemSettledAt s' m sh' targetL ver entryC := by
  rcases hitem with hlv | hask | hnotKv | hguard
  · left; rw [commitLanding_prefix hext.1 htlLt]
    cases hcl : commitLanding s.dag targetL with
    | none => rw [hcl] at hlv; cases hlv
    | some _ =>
      rw [hcl] at hlv
      exact landOnlyExt_keeps_liveVersion ht.dagWf ht'.dagWf ht.revertTargets hshLt hext hlv
  · right; left; rw [List.any_eq_true] at hask ⊢
    rcases hask with ⟨req, hreqIn, hcond⟩; rw [Bool.and_eq_true] at hcond
    exact ⟨req, hreq req hreqIn, by
      rw [Bool.and_eq_true]; exact ⟨hcond.1, isAncestor_mono_prefix ht.dagWf hext.1 hcond.2⟩⟩
  · right; right; left; rw [hkv]; exact hnotKv
  · right; right; right
    rw [commitVersionInfo_prefix hext.1 hverLt]
    cases hvi : commitVersionInfo s.dag ver with
    | none => trivial
    | some info =>
      rcases info with ⟨ch, vs, _, _⟩
      rw [hvi] at hguard; dsimp only at hguard ⊢
      cases hfc : findChange (s.machines m).changes ch with
      | none => rw [hchNone ch hfc]; trivial
      | some e =>
        rw [hfc] at hguard; dsimp only at hguard ⊢
        rcases hchClosed ch e hfc with ⟨e', hfc', hclImp⟩
        rw [hfc']; dsimp only
        rcases hguard with hlv | hcl | hnew
        · exact Or.inl (landOnlyExt_keeps_liveVersion ht.dagWf ht'.dagWf ht.revertTargets hshLt hext hlv)
        · exact Or.inr (Or.inl (hclImp hcl))
        · right; right; rw [List.any_eq_true] at hnew ⊢
          rcases hnew with ⟨rRec, hrMem, hrCond⟩
          rw [Bool.and_eq_true, Bool.and_eq_true] at hrCond
          unfold computeLandings at hrMem ⊢; rw [List.mem_filterMap] at hrMem
          rcases hrMem with ⟨v2, hv2k, hv2res⟩
          have hv2Lt := ht.knownVerLt m v2 hv2k
          cases hvi2 : commitVersionInfo s.dag v2 with
          | none => rw [hvi2] at hv2res; cases hv2res
          | some info2 =>
            rcases info2 with ⟨ch2, rSeq, _, _⟩
            rw [hvi2] at hv2res; dsimp only at hv2res
            split at hv2res
            · cases hv2res
            · rename_i hneOld
              injection hv2res with hreqEq; subst hreqEq; dsimp only at hrCond
              have hlv2' := landOnlyExt_keeps_liveVersion ht.dagWf ht'.dagWf ht.revertTargets hshLt hext hrCond.1.2
              have hne' : (landingCommitsFor s'.dag sh' ch2 v2).isEmpty = false := by
                cases hcsOld : landingCommitsFor s.dag sh ch2 v2 with
                | nil => rw [hcsOld] at hneOld; exact absurd rfl hneOld
                | cons c _ =>
                  have hcMem : c ∈ landingCommitsFor s.dag sh ch2 v2 := by rw [hcsOld]; exact List.Mem.head _
                  unfold landingCommitsFor at hcMem
                  rw [List.mem_filter, mem_reachSet ht.dagWf] at hcMem
                  have hcLt := Nat.lt_of_le_of_lt (isAncestor_le ht.dagWf hcMem.1) hshLt
                  have hcMem' : c ∈ landingCommitsFor s'.dag sh' ch2 v2 := by
                    unfold landingCommitsFor; rw [List.mem_filter, mem_reachSet ht'.dagWf]
                    exact ⟨isAncestor_trans ht'.dagWf (isAncestor_mono_prefix ht.dagWf hext.1 hcMem.1) hext.2.1,
                      by rw [commitLanding_prefix hext.1 hcLt]; exact hcMem.2⟩
                  cases hcs' : landingCommitsFor s'.dag sh' ch2 v2 with
                  | nil => rw [hcs'] at hcMem'; cases hcMem'
                  | cons _ _ => rfl
              refine ⟨{ change := ch2, ver := v2, commits := landingCommitsFor s'.dag sh' ch2 v2, live := true }, ?_, by
                simp only [Bool.and_eq_true]
                rw [commitVersionInfo_prefix hext.1 hv2Lt]
                exact ⟨⟨hrCond.1.1, trivial⟩, hrCond.2⟩⟩
              rw [List.mem_filterMap]; refine ⟨v2, by rw [hkv]; exact hv2k, ?_⟩
              rw [commitVersionInfo_prefix hext.1 hv2Lt, hvi2]
              simp [hne', hlv2']

end Multi
