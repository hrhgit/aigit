import AigitFormal.Multi.Live

/-!
# Multi-machine protocol: Rollback Progress & Exact Stopping Exits (`RollbackProg.lean`)

Defines the `killSync`-invariant rollback progress measure `machineWork` and proves
`rollbackLostRace_exact_outcome` (Rules 1 & 7, F-07, F-18):
* `rollbackLostRace {}` NEVER hits a spurious `mainConflict`.
* Its ONLY stopping exits are:
  1. `hasHumanCommitInSegment s.dag mb m.main = true` (`mainConflict = true`), or
  2. `(s.machines m).preLandBlocksRollback = true` (`preLandBlocked = true`).
* Otherwise BOTH flags are `false`, `m.main` stays diverged with the same `mergeBase = mb`,
  `hasHumanCommitInSegment = false` is preserved, and `machineWork` STRICTLY DECREASES.
-/

namespace Multi

/-- `killSync`-invariant rollback work measure for machine `m` relative to shared commit `sh`:
number of local-only live landings plus `1` if `treeOf d main ≠ treeOf d (mergeBase d sh main)`. -/
def machineWork (d : Dag) (sh main : CommitId) (kv : List CommitId) : Nat :=
  (localOnlyLiveLandings d sh main kv).length +
    (if treeOf d main == treeOf d (mergeBase d sh main) then 0 else 1)

private theorem reachSetGo_nodup (d : Dag) : ∀ k pending out,
    out.Nodup → (∀ x ∈ out, k ≤ x) → (reachSetGo d k pending out).Nodup := by
  intro k; induction k with
  | zero => intro _ _ h _; exact h
  | succ k ih =>
    intro pending out hnd hge
    unfold reachSetGo; split
    · apply ih
      · rw [List.nodup_cons]
        exact ⟨fun hm => Nat.lt_irrefl k (Nat.lt_of_lt_of_le (Nat.lt_succ_self k) (hge k hm)), hnd⟩
      · intro x hx; simp only [List.mem_cons] at hx
        rcases hx with rfl | hrest
        · exact Nat.le_refl _
        · exact Nat.le_of_lt (Nat.lt_of_lt_of_le (Nat.lt_succ_self k) (hge x hrest))
    · exact ih _ _ hnd (fun x hx => Nat.le_of_lt (Nat.lt_of_lt_of_le (Nat.lt_succ_self k) (hge x hx)))

theorem reachSet_nodup (d : Dag) (b : CommitId) : (reachSet d b).Nodup :=
  reachSetGo_nodup d (b + 1) [b] [] List.nodup_nil (fun _ h => by cases h)

theorem nodup_length_le {α : Type} [BEq α] [LawfulBEq α] :
    ∀ (l1 l2 : List α), l1.Nodup → (∀ x ∈ l1, x ∈ l2) → l1.length ≤ l2.length := by
  intro l1; induction l1 with
  | nil => intro _ _ _; exact Nat.zero_le _
  | cons a rest ih =>
    intro l2 hnd hsub
    rw [List.nodup_cons] at hnd
    have ha : a ∈ l2 := hsub a (List.Mem.head _)
    have hsub' : ∀ x ∈ rest, x ∈ l2.erase a := by
      intro x hx
      have hne : x ≠ a := fun h => hnd.1 (h ▸ hx)
      exact (List.mem_erase_of_ne hne).mpr (hsub x (List.Mem.tail _ hx))
    have hle := ih (l2.erase a) hnd.2 hsub'
    have hlen : (l2.erase a).length = l2.length - 1 := List.length_erase_of_mem ha
    have hpos : 0 < l2.length := List.length_pos_of_mem ha
    simp only [List.length_cons]; omega

theorem nodup_filter {α : Type} (p : α → Bool) :
    ∀ {l : List α}, l.Nodup → (l.filter p).Nodup
  | [], _ => List.nodup_nil
  | a :: rest, hnd => by
    rw [List.nodup_cons] at hnd; simp only [List.filter_cons]
    split
    · rw [List.nodup_cons]
      exact ⟨fun hm => hnd.1 (List.mem_filter.mp hm).1, nodup_filter p hnd.2⟩
    · exact nodup_filter p hnd.2

theorem nodup_length_lt {α : Type} [BEq α] [LawfulBEq α] {l1 l2 : List α} {y : α}
    (hnd : l1.Nodup) (hsub : ∀ x ∈ l1, x ∈ l2) (hyIn : y ∈ l2) (hyOut : y ∉ l1) :
    l1.length < l2.length := by
  have hnd' : (y :: l1).Nodup := List.nodup_cons.mpr ⟨hyOut, hnd⟩
  have hsub' : ∀ x ∈ y :: l1, x ∈ l2 := by
    intro x hx; simp only [List.mem_cons] at hx
    rcases hx with rfl | hrest
    · exact hyIn
    · exact hsub x hrest
  exact nodup_length_le (y :: l1) l2 hnd' hsub'

theorem hasHumanCommitInSegment_mono {d : Dag} (hwf : DagWf d) {mb target main : CommitId}
    (hmbT : isAncestor d mb target = true)
    (h : hasHumanCommitInSegment d target main = true) :
    hasHumanCommitInSegment d mb main = true := by
  unfold hasHumanCommitInSegment at h ⊢
  rw [List.any_eq_true] at h ⊢
  rcases h with ⟨c, hcR, hcond⟩
  rw [Bool.and_eq_true] at hcond
  have hnotMb : isAncestor d c mb = false := by
    cases h0 : isAncestor d c mb
    · rfl
    · have := isAncestor_trans hwf h0 hmbT; rw [this] at hcond; simp at hcond
  exact ⟨c, hcR, by simp [hnotMb, hcond.2]⟩

private theorem filter_range_eq_of_false (p : Nat → Bool) (m : Nat)
    (hfalse : ∀ x, m ≤ x → p x = false) :
    ∀ n, m ≤ n → (List.range n).filter p = (List.range m).filter p := by
  intro n; induction n with
  | zero => intro h; rw [Nat.le_zero.mp h]
  | succ k ih =>
    intro hle
    by_cases heq : m = k + 1
    · subst heq; rfl
    · have hmk : m ≤ k := by omega
      rw [List.range_succ, List.filter_append, ih hmk]
      simp [hfalse k hmk]

private theorem mergeBase_singleParent_append {d d' : Dag} (hwf : DagWf d) (hwf' : DagWf d')
    (hp : DagPrefix d d') {sh main newC : CommitId}
    (hshLt : sh < d.length) (hmLt : main < d.length)
    (hpar : parentsOf d' newC = [main])
    (hnewNotSh : isAncestor d' newC sh = false) :
    mergeBase d' sh newC = mergeBase d sh main := by
  have hmLtNew : main < newC := parentsOf_lt hwf' (by rw [hpar]; exact List.Mem.head _)
  have hmemIff : ∀ x,
      ((reachSet d' sh).contains x && (reachSet d' newC).contains x) =
      ((reachSet d sh).contains x && (reachSet d main).contains x) := by
    intro x
    by_cases hxs : isAncestor d' x sh = true
    · have hxsOld : isAncestor d x sh = true := by rw [isAncestor_prefix hwf hp hshLt] at hxs; exact hxs
      have hxNeNew : x ≠ newC := fun heq => by rw [heq, hnewNotSh] at hxs; cases hxs
      have h1' : (reachSet d' sh).contains x = true := List.contains_iff_mem.mpr ((mem_reachSet hwf').mpr hxs)
      have h1 : (reachSet d sh).contains x = true := List.contains_iff_mem.mpr ((mem_reachSet hwf).mpr hxsOld)
      rw [h1', h1, Bool.true_and, Bool.true_and]
      cases hxm : isAncestor d x main with
      | true =>
        have hxm' : isAncestor d' x newC = true :=
          isAncestor_step hwf' (by rw [hpar]; exact List.Mem.head _)
            (by rw [isAncestor_prefix hwf hp hmLt]; exact hxm)
        rw [List.contains_iff_mem.mpr ((mem_reachSet hwf').mpr hxm'),
            List.contains_iff_mem.mpr ((mem_reachSet hwf).mpr hxm)]
      | false =>
        have hxm' : isAncestor d' x newC = false := by
          cases h0 : isAncestor d' x newC; rfl
          rcases isAncestor_cases hwf' h0 with rfl | ⟨q, hq, hxq⟩
          · exact absurd rfl hxNeNew
          · rw [hpar, List.mem_singleton] at hq; subst hq
            rw [isAncestor_prefix hwf hp hmLt] at hxq; rw [hxq] at hxm; cases hxm
        have hc1 : (reachSet d' newC).contains x = false := by
          cases hc : (reachSet d' newC).contains x; rfl
          have := (mem_reachSet hwf').mp (List.contains_iff_mem.mp hc); rw [this] at hxm'; cases hxm'
        have hc2 : (reachSet d main).contains x = false := by
          cases hc : (reachSet d main).contains x; rfl
          have := (mem_reachSet hwf).mp (List.contains_iff_mem.mp hc); rw [this] at hxm; cases hxm
        rw [hc1, hc2]
    · have hxsF : isAncestor d' x sh = false := Bool.eq_false_iff.mpr hxs
      have hxsOldF : isAncestor d x sh = false := by rw [← isAncestor_prefix hwf hp hshLt]; exact hxsF
      have hc1 : (reachSet d' sh).contains x = false := by
        cases hc : (reachSet d' sh).contains x; rfl
        have := (mem_reachSet hwf').mp (List.contains_iff_mem.mp hc); rw [this] at hxsF; cases hxsF
      have hc2 : (reachSet d sh).contains x = false := by
        cases hc : (reachSet d sh).contains x; rfl
        have := (mem_reachSet hwf).mp (List.contains_iff_mem.mp hc); rw [this] at hxsOldF; cases hxsOldF
      rw [hc1, hc2, Bool.false_and, Bool.false_and]
  have hfunEq : (fun c => (reachSet d' sh).contains c && (reachSet d' newC).contains c) =
      (fun c => (reachSet d sh).contains c && (reachSet d main).contains c) := funext hmemIff
  have hfalseAbove : ∀ x, min sh main + 1 ≤ x →
      ((reachSet d sh).contains x && (reachSet d main).contains x) = false := by
    intro x hx
    cases h0 : ((reachSet d sh).contains x && (reachSet d main).contains x)
    · rfl
    · exfalso; rw [Bool.and_eq_true] at h0
      have h1 : x ≤ sh := isAncestor_le hwf ((mem_reachSet hwf).mp (List.contains_iff_mem.mp h0.1))
      have h2 : x ≤ main := isAncestor_le hwf ((mem_reachSet hwf).mp (List.contains_iff_mem.mp h0.2))
      have h3 : x ≤ min sh main := Nat.le_min.mpr ⟨h1, h2⟩
      exact absurd h3 (Nat.not_le_of_gt (Nat.lt_of_succ_le hx))
  unfold mergeBase; dsimp only
  have hminLe : min sh main + 1 ≤ min sh newC + 1 := Nat.succ_le_succ (Nat.le_min.mpr ⟨Nat.min_le_left _ _, Nat.le_trans (Nat.min_le_right _ _) (Nat.le_of_lt hmLtNew)⟩)
  rw [hfunEq, filter_range_eq_of_false _ (min sh main + 1) hfalseAbove (min sh newC + 1) hminLe]

/-- **Exact outcome & stopping-exit characterization of `rollbackLostRace {}`** (Rule 1 & Rule 7):
Under `TrunkInv s` with a diverged conflicting machine `m` (`lastShared = some sh`, `mb := mergeBase`),
`rollbackLostRace {}` preserves `remote`, all other machines, and `m`'s identity/flags, and satisfies
an EXACT trichotomy:
1. `mainConflict = true` ONLY when `hasHumanCommitInSegment s.dag mb m.main = true`;
2. `preLandBlocked = true` ONLY when `(s.machines m).preLandBlocksRollback = true`;
3. Otherwise BOTH flags are `false`, `m.main` stays diverged with the SAME `mergeBase = mb`,
   `hasHumanCommitInSegment = false` is preserved, and `machineWork` STRICTLY DECREASES! -/
theorem rollbackLostRace_exact_outcome {s : State} (ht : TrunkInv s) {m : MachineId}
    {sh : CommitId} {cfiles : List FileId}
    (hls : (s.machines m).sync.lastShared = some sh)
    (hdiv1 : isAncestor s.dag sh (s.machines m).main = false)
    (hdiv2 : isAncestor s.dag (s.machines m).main sh = false)
    (hconf : merge3Tree (treeOf s.dag (mergeBase s.dag sh (s.machines m).main))
      (treeOf s.dag sh) (treeOf s.dag (s.machines m).main) = .conflict cfiles) :
    let mb := mergeBase s.dag sh (s.machines m).main
    let s1 := rollbackLostRace {} s m sh mb cfiles
    s1.remote = s.remote ∧
    (∀ m', m' ≠ m → s1.machines m' = s.machines m') ∧
    (s1.machines m).online = (s.machines m).online ∧
    (s1.machines m).forgotten = (s.machines m).forgotten ∧
    (s1.machines m).dupMachine = (s.machines m).dupMachine ∧
    (s1.machines m).site = (s.machines m).site ∧
    (s1.machines m).preLandBlocksRollback = (s.machines m).preLandBlocksRollback ∧
    (s1.machines m).knownVersions = (s.machines m).knownVersions ∧
    (s1.machines m).sync.lastShared = some sh ∧
    (s1.machines m).sync.pendingMerge = none ∧
    ((s1.dag = s.dag ∧ (s1.machines m).main = (s.machines m).main ∧
        (s1.machines m).sync.mainConflict = true ∧ (s1.machines m).sync.preLandBlocked = false ∧
        hasHumanCommitInSegment s.dag mb (s.machines m).main = true) ∨
     (s1.dag = s.dag ∧ (s1.machines m).main = (s.machines m).main ∧
        (s1.machines m).sync.preLandBlocked = true ∧ (s1.machines m).sync.mainConflict = false ∧
        (s.machines m).preLandBlocksRollback = true) ∨
     ((s1.machines m).sync.mainConflict = false ∧ (s1.machines m).sync.preLandBlocked = false ∧
        parentsOf s1.dag (s1.machines m).main = [(s.machines m).main] ∧
        isAncestor s1.dag sh (s1.machines m).main = false ∧
        isAncestor s1.dag (s1.machines m).main sh = false ∧
        mergeBase s1.dag sh (s1.machines m).main = mb ∧
        (hasHumanCommitInSegment s.dag mb (s.machines m).main = false →
          hasHumanCommitInSegment s1.dag mb (s1.machines m).main = false) ∧
        machineWork s1.dag sh (s1.machines m).main (s1.machines m).knownVersions <
          machineWork s.dag sh (s.machines m).main (s.machines m).knownVersions)) := by
  let mb := mergeBase s.dag sh (s.machines m).main
  have hshLt := ht.lastSharedLt m sh hls
  have hmLt := ht.mainLt m
  have hsp := singleParent_mergeBase ht.dagWf (s.machines m).main
    (ht.zeroAnc sh hshLt) (ht.zeroAnc _ hmLt) (fun c h1 h2 => ht.mainAboveLastSharedSingleParent m sh c hls h1 h2)
  have hmbFp : mb ∈ firstParentChain s.dag (s.machines m).main := hsp.1
  have hmbSh : isAncestor s.dag mb sh = true := hsp.2.1
  have hiff : ∀ c, isAncestor s.dag c (s.machines m).main = true →
      (isAncestor s.dag c sh = true ↔ isAncestor s.dag c mb = true) := hsp.2.2.2.1
  have habove : ∀ c, isAncestor s.dag c (s.machines m).main = true → isAncestor s.dag c mb = false →
      c ∈ firstParentChain s.dag (s.machines m).main ∧ isAncestor s.dag mb c = true ∧ (parentsOf s.dag c).length = 1 :=
    hsp.2.2.2.2
  have hmbLt : mb < s.dag.length := Nat.lt_of_le_of_lt (isAncestor_le ht.dagWf hmbSh) hshLt
  have hmbNeMain : mb ≠ (s.machines m).main := fun h => by rw [h, hdiv2] at hmbSh; cases hmbSh
  have hmbOk : (mb != (s.machines m).main && (firstParentChain s.dag (s.machines m).main).contains mb) = true := by
    rw [bne_iff_ne.mpr hmbNeMain, List.contains_iff_mem.mpr hmbFp]; rfl
  have htreeNe : treeOf s.dag (s.machines m).main ≠ treeOf s.dag mb := by
    intro heq
    have ⟨t, htOk⟩ := merge3Tree_same_right (treeOf s.dag mb) (treeOf s.dag sh)
    rw [heq, htOk] at hconf; cases hconf
  have htreeNeB : (treeOf s.dag (s.machines m).main == treeOf s.dag mb) = false := beq_false_of_ne htreeNe
  let locals := localOnlyLiveLandings s.dag sh (s.machines m).main (s.machines m).knownVersions
  let hitting := locals.filter fun c => listsIntersect (commitChangedFiles s.dag c) cfiles
  let candTarget : CommitId :=
    if (s.machines m).sync.rolledBackOnce then mb
    else match hitting.head? with
      | some earliest => match firstParent s.dag earliest with | some lp => lp | none => mb
      | none => mb
  let targetOpt : Option CommitId :=
    if candTarget != (s.machines m).main && (firstParentChain s.dag (s.machines m).main).contains candTarget then
      some candTarget
    else if mb != (s.machines m).main && (firstParentChain s.dag (s.machines m).main).contains mb then some mb
    else none
  have hcandInfo : (candTarget = mb) ∨
      (∃ earliest, earliest ∈ locals ∧ firstParent s.dag earliest = some candTarget ∧
        isAncestor s.dag mb candTarget = true ∧
        candTarget ∈ firstParentChain s.dag (s.machines m).main ∧ candTarget ≠ (s.machines m).main) := by
    dsimp only [candTarget]
    cases (s.machines m).sync.rolledBackOnce with
    | true => left; rfl
    | false =>
      simp only [Bool.false_eq_true, ↓reduceIte]
      cases hh : hitting.head? with
      | none => left; rfl
      | some earliest =>
        have hmemHit : earliest ∈ hitting := List.mem_of_head? hh
        have hmemLoc : earliest ∈ locals := (List.mem_filter.mp hmemHit).1
        have hlocUnf := hmemLoc
        unfold locals localOnlyLiveLandings at hlocUnf; rw [List.mem_filter] at hlocUnf
        have heAncM : isAncestor s.dag earliest (s.machines m).main = true := (mem_reachSet ht.dagWf).mp hlocUnf.1
        have heNotSh : isAncestor s.dag earliest sh = false := by
          cases h0 : isAncestor s.dag earliest sh; rfl; simp [h0] at hlocUnf
        have heNotMb : isAncestor s.dag earliest mb = false := by
          cases h0 : isAncestor s.dag earliest mb; rfl
          have := (hiff earliest heAncM).mpr h0; rw [this] at heNotSh; cases heNotSh
        have ⟨_, hmbHe, hlen1⟩ := habove earliest heAncM heNotMb
        cases hps : parentsOf s.dag earliest with
        | nil => rw [hps] at hlen1; cases hlen1
        | cons lp rest =>
          cases rest with
          | cons _ _ => rw [hps] at hlen1; cases hlen1
          | nil =>
            have hfpEq : firstParent s.dag earliest = some lp := by unfold firstParent; rw [hps]; rfl
            dsimp only; rw [hfpEq]; right
            have hlpLt : lp < earliest := parentsOf_lt ht.dagWf (by rw [hps]; exact List.Mem.head _)
            have hmbLp : isAncestor s.dag mb lp = true := by
              rcases isAncestor_cases ht.dagWf hmbHe with heq | ⟨q, hq, hmq⟩
              · subst heq; rw [isAncestor_refl] at heNotMb; cases heNotMb
              · rw [hps, List.mem_singleton] at hq; subst hq; exact hmq
            have hlpAncM : isAncestor s.dag lp (s.machines m).main = true :=
              isAncestor_trans ht.dagWf (isAncestor_step ht.dagWf (by rw [hps]; exact List.Mem.head _) (isAncestor_refl _ _)) heAncM
            have hlpFp : lp ∈ firstParentChain s.dag (s.machines m).main := by
              cases h0 : isAncestor s.dag lp mb with
              | true =>
                have hlpEqMb : lp = mb := isAncestor_antisymm ht.dagWf h0 hmbLp
                subst hlpEqMb; exact hmbFp
              | false => exact (habove lp hlpAncM h0).1
            have hlpNeM : lp ≠ (s.machines m).main :=
              Nat.ne_of_lt (Nat.lt_of_lt_of_le hlpLt (isAncestor_le ht.dagWf heAncM))
            exact ⟨earliest, hmemLoc, hfpEq, hmbLp, hlpFp, hlpNeM⟩
  have htargetSome : ∃ target, targetOpt = some target ∧
      target ≠ (s.machines m).main ∧
      target ∈ firstParentChain s.dag (s.machines m).main ∧
      isAncestor s.dag mb target = true ∧
      (target = mb ∨ ∃ earliest, earliest ∈ locals ∧ firstParent s.dag earliest = some target) := by
    dsimp only [targetOpt]
    rcases hcandInfo with hEqMb | ⟨earliest, hmemLoc, hfpEq, hmbLp, hlpFp, hlpNeM⟩
    · rw [hEqMb, hmbOk]; exact ⟨mb, rfl, hmbNeMain, hmbFp, isAncestor_refl _ _, Or.inl rfl⟩
    · have hok : (candTarget != (s.machines m).main && (firstParentChain s.dag (s.machines m).main).contains candTarget) = true := by
        rw [bne_iff_ne.mpr hlpNeM, List.contains_iff_mem.mpr hlpFp]; rfl
      rw [hok]; exact ⟨candTarget, rfl, hlpNeM, hlpFp, hmbLp, Or.inr ⟨earliest, hmemLoc, hfpEq⟩⟩
  rcases htargetSome with ⟨target, htOptEq, htNeM, htFp, hmbT, htCase⟩
  have hrbEq : rollbackLostRace {} s m sh mb cfiles =
      if hasHumanCommitInSegment s.dag target (s.machines m).main then
        { s with machines := updMachine s.machines m { s.machines m with sync := { (s.machines m).sync with mainConflict := true, pendingMerge := none, preLandBlocked := false } } }
      else match kernelRollback {} s m target (some m) with
        | .ok s' =>
          let ms' := s'.machines m
          { s' with machines := updMachine s'.machines m { ms' with sync := { ms'.sync with pendingMerge := none, mainConflict := false, preLandBlocked := false, rolledBackOnce := true } } }
        | .preLandBlocked =>
          { s with machines := updMachine s.machines m { s.machines m with sync := { (s.machines m).sync with preLandBlocked := true, pendingMerge := none, mainConflict := false } } }
        | .noop =>
          { s with machines := updMachine s.machines m { s.machines m with sync := { (s.machines m).sync with mainConflict := true, pendingMerge := none, preLandBlocked := false } } } := by
    unfold rollbackLostRace; dsimp only
    change (match targetOpt with | none => _ | some t => _) = _
    rw [htOptEq]; rfl
  dsimp only; rw [hrbEq]
  cases hhum : hasHumanCommitInSegment s.dag target (s.machines m).main with
  | true =>
    simp only [↓reduceIte, updMachine_same]
    refine ⟨trivial, fun m' hne => updMachine_other hne, trivial, trivial, trivial, trivial, trivial, trivial, hls, trivial,
      Or.inl ⟨trivial, trivial, trivial, trivial, hasHumanCommitInSegment_mono ht.dagWf hmbT hhum⟩⟩
  | false =>
    simp only [Bool.false_eq_true, ↓reduceIte]
    cases hplb : (s.machines m).preLandBlocksRollback with
    | true =>
      have hkrPlb : kernelRollback {} s m target (some m) = .preLandBlocked := by
        unfold kernelRollback
        simp only [beq_false_of_ne htNeM, List.contains_iff_mem.mpr htFp, hplb,
          Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte]
      rw [hkrPlb]; simp only [updMachine_same]
      exact ⟨trivial, fun m' hne => updMachine_other hne, trivial, trivial, trivial, trivial, trivial, trivial, hls, trivial,
        Or.inr (Or.inl ⟨trivial, trivial, trivial, trivial, trivial⟩)⟩
    | false =>
      have hnotNoop : (treeOf s.dag target == treeOf s.dag (s.machines m).main &&
          (rollbackTargets s.dag (s.machines m).main (s.machines m).knownVersions target).isEmpty) = false := by
        rcases htCase with rfl | ⟨earliest, hmemLoc, hfpEq⟩
        · have hne2 : (treeOf s.dag mb == treeOf s.dag (s.machines m).main) = false := beq_false_of_ne htreeNe.symm
          simp [hne2]
        · have hearlIn : earliest ∈ rollbackTargets s.dag (s.machines m).main (s.machines m).knownVersions target := by
            unfold locals localOnlyLiveLandings at hmemLoc; rw [List.mem_filter] at hmemLoc
            have hcond := hmemLoc.2; rw [Bool.and_eq_true, Bool.and_eq_true] at hcond
            have hnotAnc : isAncestor s.dag earliest target = false := by
              cases h0 : isAncestor s.dag earliest target; rfl
              exact absurd (isAncestor_le ht.dagWf h0) (Nat.not_le_of_gt (firstParent_lt ht.dagWf hfpEq))
            unfold rollbackTargets; rw [List.mem_filter]
            exact ⟨hmemLoc.1, by simp only [hnotAnc, hcond.1.2, hcond.2, Bool.not_false, Bool.true_and]⟩
          have hneEmp : (rollbackTargets s.dag (s.machines m).main (s.machines m).knownVersions target).isEmpty = false := by
            cases h0 : rollbackTargets s.dag (s.machines m).main (s.machines m).knownVersions target
            · rw [h0] at hearlIn; cases hearlIn
            · rfl
          simp [hneEmp]
      let reverts := rollbackTargets s.dag (s.machines m).main (s.machines m).knownVersions target
      let node : CommitNode := { parents := [(s.machines m).main], kind := .rollback target reverts (some m), tree := treeOf s.dag target }
      let d' := (internCommit s.dag node).1
      let rbId := (internCommit s.dag node).2
      have hkrOk : kernelRollback {} s m target (some m) = .ok
          { s with dag := d', machines := updMachine s.machines m (reconcileChangesOnMain {} d' { s.machines m with main := rbId }) } := by
        unfold kernelRollback
        simp only [beq_false_of_ne htNeM, List.contains_iff_mem.mpr htFp, hplb, Bool.not_true,
          Bool.false_or, Bool.false_eq_true, ↓reduceIte, hnotNoop, reverts, node, d', rbId]
      rw [hkrOk]; dsimp only
      have hp := internCommit_prefix s.dag node
      have hwf' : DagWf d' := internCommit_wf ht.dagWf (fun p hp0 => by
        simp only [node, List.mem_singleton] at hp0; subst hp0; exact hmLt)
      have hparRb : parentsOf d' rbId = [(s.machines m).main] := by
        unfold parentsOf; rw [internCommit_node s.dag node]
      have htreeRb : treeOf d' rbId = treeOf s.dag target := by
        unfold treeOf; rw [internCommit_node s.dag node]; rfl
      have hrbNotSh : isAncestor d' rbId sh = false := by
        cases h0 : isAncestor d' rbId sh; rfl
        have h1 : isAncestor d' (s.machines m).main sh = true :=
          isAncestor_trans hwf' (isAncestor_step hwf' (by rw [hparRb]; exact List.Mem.head _) (isAncestor_refl _ _)) h0
        rw [isAncestor_prefix ht.dagWf hp hshLt] at h1; rw [h1] at hdiv2; cases hdiv2
      have hshNotRb : isAncestor d' sh rbId = false := by
        cases h0 : isAncestor d' sh rbId; rfl
        rcases isAncestor_cases hwf' h0 with heq | ⟨q, hq, hsq⟩
        · rw [heq, isAncestor_refl] at hrbNotSh; cases hrbNotSh
        · rw [hparRb, List.mem_singleton] at hq; subst hq
          rw [isAncestor_prefix ht.dagWf hp hmLt] at hsq; rw [hsq] at hdiv1; cases hdiv1
      have hmbEq' : mergeBase d' sh rbId = mb :=
        mergeBase_singleParent_append ht.dagWf hwf' hp hshLt hmLt hparRb hrbNotSh
      have hnoHum' : hasHumanCommitInSegment s.dag mb (s.machines m).main = false →
          hasHumanCommitInSegment d' mb rbId = false := by
        intro hno
        cases h0 : hasHumanCommitInSegment d' mb rbId; rfl
        exfalso; unfold hasHumanCommitInSegment at h0; rw [List.any_eq_true] at h0
        rcases h0 with ⟨c, hcR, hcond⟩; rw [Bool.and_eq_true] at hcond
        have hcAncRb := (mem_reachSet hwf').mp hcR
        rcases isAncestor_cases hwf' hcAncRb with rfl | ⟨q, hq, hcq⟩
        · have hnotH : isHumanCommit d' rbId = false := by
            unfold isHumanCommit; rw [internCommit_node s.dag node]
          rw [hnotH] at hcond; simp at hcond
        · rw [hparRb, List.mem_singleton] at hq; subst hq
          rw [isAncestor_prefix ht.dagWf hp hmLt] at hcq
          have hcLt := Nat.lt_of_le_of_lt (isAncestor_le ht.dagWf hcq) hmLt
          have hcNotMb : isAncestor s.dag c mb = false := by
            rw [← isAncestor_prefix ht.dagWf hp hmbLt]; cases h1 : isAncestor d' c mb; rfl; simp [h1] at hcond
          have hhc : isHumanCommit s.dag c = true := by
            unfold isHumanCommit at hcond ⊢; rw [hp.2 c hcLt] at hcond; exact hcond.2
          have hany : hasHumanCommitInSegment s.dag mb (s.machines m).main = true := by
            unfold hasHumanCommitInSegment; rw [List.any_eq_true]
            exact ⟨c, (mem_reachSet ht.dagWf).mpr hcq, by simp only [hcNotMb, hhc, Bool.not_false, Bool.true_and]⟩
          rw [hany] at hno; cases hno
      have hsubLoc : ∀ c ∈ localOnlyLiveLandings d' sh rbId (s.machines m).knownVersions, c ∈ locals := by
        intro c hc
        unfold localOnlyLiveLandings at hc; rw [List.mem_filter] at hc
        have hcAncRb := (mem_reachSet hwf').mp hc.1
        have hneRb : c ≠ rbId := fun heq => by
          have hcl : commitLanding d' rbId = none := by unfold commitLanding; rw [internCommit_node s.dag node]
          rw [heq, hcl] at hc; simp at hc
        have hcAncM : isAncestor s.dag c (s.machines m).main = true := by
          rcases isAncestor_cases hwf' hcAncRb with rfl | ⟨q, hq, hcq⟩
          · exact absurd rfl hneRb
          · rw [hparRb, List.mem_singleton] at hq; subst hq
            rw [isAncestor_prefix ht.dagWf hp hmLt] at hcq; exact hcq
        have hcLt := Nat.lt_of_le_of_lt (isAncestor_le ht.dagWf hcAncM) hmLt
        unfold locals localOnlyLiveLandings; rw [List.mem_filter]
        refine ⟨(mem_reachSet ht.dagWf).mpr hcAncM, ?_⟩
        have hc2 := hc.2; rw [Bool.and_eq_true, Bool.and_eq_true] at hc2 ⊢
        refine ⟨⟨?_, ?_⟩, ?_⟩
        · rw [isAncestor_prefix ht.dagWf hp hshLt] at hc2; exact hc2.1.1
        · unfold isCommitLive at hc2 ⊢; rw [Bool.and_eq_true] at hc2 ⊢
          refine ⟨hcAncM, ?_⟩
          cases h0 : (reachSet s.dag (s.machines m).main).any (fun r => (commitRevertTargets s.dag r).contains c)
          · rfl
          · exfalso; rw [List.any_eq_true] at h0; rcases h0 with ⟨r0, hr0M, hr0C⟩
            have hr0AncM := (mem_reachSet ht.dagWf).mp hr0M
            have hr0Lt := Nat.lt_of_le_of_lt (isAncestor_le ht.dagWf hr0AncM) hmLt
            have hr0AncRb : isAncestor d' r0 rbId = true :=
              isAncestor_step hwf' (by rw [hparRb]; exact List.Mem.head _) (by rw [isAncestor_prefix ht.dagWf hp hmLt]; exact hr0AncM)
            have hany : (reachSet d' rbId).any (fun r => (commitRevertTargets d' r).contains c) = true :=
              List.any_eq_true.mpr ⟨r0, (mem_reachSet hwf').mpr hr0AncRb, by
                rw [commitRevertTargets_prefix hp hr0Lt]; exact hr0C⟩
            rw [hany] at hc2; simp at hc2
        · rw [commitLanding_prefix hp hcLt] at hc2; exact hc2.2
      have hnd' : (localOnlyLiveLandings d' sh rbId (s.machines m).knownVersions).Nodup :=
        nodup_filter _ (reachSet_nodup d' rbId)
      have hworkLt : machineWork d' sh rbId (s.machines m).knownVersions <
          machineWork s.dag sh (s.machines m).main (s.machines m).knownVersions := by
        unfold machineWork; rw [hmbEq']
        change (localOnlyLiveLandings d' sh rbId (s.machines m).knownVersions).length +
            (if (treeOf d' rbId == treeOf d' mb) = true then 0 else 1) <
          locals.length + (if (treeOf s.dag (s.machines m).main == treeOf s.dag mb) = true then 0 else 1)
        rw [htreeNeB]; simp only [Bool.false_eq_true, ↓reduceIte]
        have hlenLe := nodup_length_le _ _ hnd' hsubLoc
        rcases htCase with rfl | ⟨earliest, hmemLoc, hfpEq⟩
        · have htrMb : treeOf d' mb = treeOf s.dag mb := by unfold treeOf; rw [hp.2 mb hmbLt]
          rw [htreeRb, htrMb, beq_self_eq_true]
          simp only [↓reduceIte]
          exact Nat.lt_succ_of_le hlenLe
        · have hearlIn : earliest ∈ reverts := by
            unfold locals localOnlyLiveLandings at hmemLoc; rw [List.mem_filter] at hmemLoc
            have hcond := hmemLoc.2; rw [Bool.and_eq_true, Bool.and_eq_true] at hcond
            have hnotAnc : isAncestor s.dag earliest target = false := by
              cases h0 : isAncestor s.dag earliest target; rfl
              exact absurd (isAncestor_le ht.dagWf h0) (Nat.not_le_of_gt (firstParent_lt ht.dagWf hfpEq))
            unfold reverts rollbackTargets; rw [List.mem_filter]
            exact ⟨hmemLoc.1, by simp only [hnotAnc, hcond.1.2, hcond.2, Bool.not_false, Bool.true_and]⟩
          have hnotIn : earliest ∉ localOnlyLiveLandings d' sh rbId (s.machines m).knownVersions := by
            intro hbad; unfold localOnlyLiveLandings at hbad; rw [List.mem_filter] at hbad
            have hc2 := hbad.2; rw [Bool.and_eq_true, Bool.and_eq_true] at hc2
            have hcl := hc2.1.2; unfold isCommitLive at hcl; rw [Bool.and_eq_true] at hcl
            have hany : (reachSet d' rbId).any (fun r => (commitRevertTargets d' r).contains earliest) = true :=
              List.any_eq_true.mpr ⟨rbId, (mem_reachSet hwf').mpr (isAncestor_refl d' rbId), by
                unfold commitRevertTargets; rw [internCommit_node s.dag node]
                exact List.contains_iff_mem.mpr hearlIn⟩
            rw [hany] at hcl; simp at hcl
          have hlenLt : (localOnlyLiveLandings d' sh rbId (s.machines m).knownVersions).length < locals.length :=
            nodup_length_lt hnd' hsubLoc hmemLoc hnotIn
          split
          · exact Nat.lt_trans hlenLt (Nat.lt_succ_self _)
          · exact Nat.succ_lt_succ hlenLt
      simp only [updMachine_same, reconcileChangesOnMain]
      refine ⟨trivial, fun m' hne => by rw [updMachine_other hne, updMachine_other hne],
        trivial, trivial, trivial, trivial, hplb, trivial, hls, trivial,
        Or.inr (Or.inr ⟨trivial, trivial, hparRb, hshNotRb, hrbNotSh, hmbEq', hnoHum', hworkLt⟩)⟩

theorem hasHumanCommitInSegment_prefix {d d' : Dag} (hwf : DagWf d) (hwf' : DagWf d')
    (hp : DagPrefix d d') {mb main : CommitId} (hmbLt : mb < d.length) (hmLt : main < d.length) :
    hasHumanCommitInSegment d' mb main = hasHumanCommitInSegment d mb main := by
  cases h0 : hasHumanCommitInSegment d mb main
  · cases h1 : hasHumanCommitInSegment d' mb main
    · rfl
    · exfalso; unfold hasHumanCommitInSegment at h1; rw [List.any_eq_true] at h1
      rcases h1 with ⟨c, hcR, hcond⟩; rw [Bool.and_eq_true] at hcond
      have hcAnc' := (mem_reachSet hwf').mp hcR
      have hcAnc : isAncestor d c main = true := by rwa [isAncestor_prefix hwf hp hmLt] at hcAnc'
      have hcLt := Nat.lt_of_le_of_lt (isAncestor_le hwf hcAnc) hmLt
      have hcNotMb : isAncestor d c mb = false := by
        rw [← isAncestor_prefix hwf hp hmbLt]; cases h2 : isAncestor d' c mb; rfl; simp [h2] at hcond
      have hhc : isHumanCommit d c = true := by
        unfold isHumanCommit at hcond ⊢; rw [hp.2 c hcLt] at hcond; exact hcond.2
      have hany : hasHumanCommitInSegment d mb main = true := by
        unfold hasHumanCommitInSegment; rw [List.any_eq_true]
        exact ⟨c, (mem_reachSet hwf).mpr hcAnc, by simp [hcNotMb, hhc]⟩
      rw [hany] at h0; cases h0
  · unfold hasHumanCommitInSegment at h0 ⊢; rw [List.any_eq_true] at h0 ⊢
    rcases h0 with ⟨c, hcR, hcond⟩; rw [Bool.and_eq_true] at hcond
    have hcAnc := (mem_reachSet hwf).mp hcR
    have hcLt := Nat.lt_of_le_of_lt (isAncestor_le hwf hcAnc) hmLt
    have hcAnc' : isAncestor d' c main = true := by rwa [isAncestor_prefix hwf hp hmLt]
    have hcNotMb' : isAncestor d' c mb = false := by
      rw [isAncestor_prefix hwf hp hmbLt]; cases h2 : isAncestor d c mb; rfl; simp [h2] at hcond
    have hhc' : isHumanCommit d' c = true := by
      unfold isHumanCommit at hcond ⊢; rw [hp.2 c hcLt]; exact hcond.2
    exact ⟨c, (mem_reachSet hwf').mpr hcAnc', by simp [hcNotMb', hhc']⟩

/-- Advancing `remote.shared` append-only never introduces a human commit into `(mergeBase..main]`
for any machine whose `main` did not change. -/
theorem hasHumanCommitInSegment_preserved_on_shared_advance
    {s s' : State} (ht : TrunkInv s) (ht' : TrunkInv s') (hp : DagPrefix s.dag s'.dag)
    {m : MachineId} {sh sh' : CommitId}
    (hrem : s.remote.shared = some sh) (hrem' : s'.remote.shared = some sh')
    (hshAnc : isAncestor s'.dag sh sh' = true)
    (hmain : (s'.machines m).main = (s.machines m).main)
    (hno : hasHumanCommitInSegment s.dag (mergeBase s.dag sh (s.machines m).main) (s.machines m).main = false) :
    hasHumanCommitInSegment s'.dag (mergeBase s'.dag sh' (s'.machines m).main) (s'.machines m).main = false := by
  let mb := mergeBase s.dag sh (s.machines m).main
  let mb' := mergeBase s'.dag sh' (s'.machines m).main
  have hshLt := ht.sharedLt sh hrem
  have hmLt := ht.mainLt m
  have hsh'Lt := ht'.sharedLt sh' hrem'
  have hm'Lt := ht'.mainLt m
  have hsp := singleParent_mergeBase ht.dagWf (s.machines m).main
    (ht.zeroAnc sh hshLt) (ht.zeroAnc _ hmLt)
    (fun c h1 h2 => ht.unsharedMainSingleParent m c sh hrem h1 h2)
  have hsp' := singleParent_mergeBase ht'.dagWf (s'.machines m).main
    (ht'.zeroAnc sh' hsh'Lt) (ht'.zeroAnc _ hm'Lt)
    (fun c h1 h2 => ht'.unsharedMainSingleParent m c sh' hrem' h1 h2)
  have hmbSh : isAncestor s.dag mb sh = true := hsp.2.1
  have hmbM : isAncestor s.dag mb (s.machines m).main = true := hsp.2.2.1
  have hmbLt : mb < s.dag.length := Nat.lt_of_le_of_lt (isAncestor_le ht.dagWf hmbSh) hshLt
  have hmbSh' : isAncestor s'.dag mb sh' = true :=
    isAncestor_trans ht'.dagWf (by rwa [isAncestor_prefix ht.dagWf hp hshLt]) hshAnc
  have hmbM' : isAncestor s'.dag mb (s'.machines m).main = true := by
    rw [hmain, isAncestor_prefix ht.dagWf hp hmLt]; exact hmbM
  have hmbMb' : isAncestor s'.dag mb mb' = true := (hsp'.2.2.2.1 mb hmbM').mp hmbSh'
  cases h0 : hasHumanCommitInSegment s'.dag mb' (s'.machines m).main
  · rfl
  · exfalso
    have h1 := hasHumanCommitInSegment_mono ht'.dagWf hmbMb' h0
    rw [hmain, hasHumanCommitInSegment_prefix ht.dagWf ht'.dagWf hp hmbLt hmLt] at h1
    rw [h1] at hno; cases hno

end Multi
