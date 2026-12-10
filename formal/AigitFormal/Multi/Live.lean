import AigitFormal.Multi.Owner

/-!
# Multi-machine protocol: Property 8 (`一直往前走`) and revert-progress lemma

Proves:
* **Property 8 (`一直往前走`, `push_race_progress`)**: When any list of machines races to push
  (`syncPush`) in any order with any `lostAnswer` flags, if at least one racer is online,
  non-forgotten, and ready to push a strict descendant of `remote.shared`, then `remote.shared`
  strictly advances (the race never stalls all machines).
* **Revert measure helper (`revertWithBlockers_progress`)**: Used by `Converge.lean` for
  Property 2 (`靠拢`). Each successful lost-race sync-revert strictly shrinks
  `(localOnlyLiveLandings ...).length` (or flags `mainConflict = true`).
-/

namespace Multi

/-! ## Property 8: Push race makes progress (`一直往前走`) -/

/-- The commit that machine `m` will attempt to push in `doSyncPush`. -/
def pushTargetOf (s : State) (m : MachineId) : Option CommitId :=
  let ms := s.machines m
  match ms.sync.pendingMerge with
  | some mc => some mc
  | none =>
    match ms.sync.lastShared with
    | none => some ms.main
    | some sh =>
      if isAncestor s.dag sh ms.main && ms.main != sh then some ms.main
      else none

/-- Machine `m` is ready to push a strict descendant of `sh`. -/
def readyToPush (s : State) (m : MachineId) (sh : CommitId) : Prop :=
  (s.machines m).online = true ∧
  (s.machines m).forgotten = false ∧
  findRemoteSheet s.remote.sheets m ≠ some .forgotten ∧
  ∃ t, pushTargetOf s m = some t ∧ isAncestor s.dag sh t = true ∧ t ≠ sh

private theorem doSyncPush_advances_of_ready {s : State} {m : MachineId} {sh : CommitId}
    (hrem : s.remote.shared = some sh) (hr : readyToPush s m sh) (la : Bool) :
    ∃ sh', (doSyncPush {} s m la).remote.shared = some sh' ∧
      isAncestor (doSyncPush {} s m la).dag sh sh' = true ∧ sh' ≠ sh := by
  rcases hr with ⟨hon, hnotf, hnotRemF, t, hpt, hanc, hne⟩
  have hnotFBeq : (findRemoteSheet s.remote.sheets m == some .forgotten) = false :=
    beq_false_of_ne hnotRemF
  unfold doSyncPush
  simp only [hon, hnotf, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte, hnotFBeq]
  change ∃ sh', (match pushTargetOf s m with
    | none => (s.remote.shared, (s.machines m).sync.lastShared)
    | some t0 =>
      if (match s.remote.shared with | none => true | some cur => isAncestor s.dag cur t0) then
        (some t0, if la then none else some t0)
      else (s.remote.shared, (s.machines m).sync.lastShared)).1 = some sh' ∧
    isAncestor s.dag sh sh' = true ∧ sh' ≠ sh
  rw [hpt, hrem]
  simp only [hanc, ↓reduceIte]
  exact ⟨t, rfl, hanc, hne⟩

theorem findRemoteSheet_upsert_other :
    ∀ (sheets : List (MachineId × RemoteSheet)) {m1 m2 : MachineId} (_hne : m1 ≠ m2)
      (rs : RemoteSheet),
      findRemoteSheet (upsertRemoteSheet sheets m2 rs) m1 = findRemoteSheet sheets m1
  | [], m1, m2, hne, _ => by
    unfold upsertRemoteSheet findRemoteSheet
    have hbeq : (m2 == m1) = false := beq_false_of_ne hne.symm
    simp [hbeq]
  | (k, v) :: rest, m1, m2, hne, rs => by
    unfold upsertRemoteSheet
    by_cases hkm : k == m2
    · simp only [hkm, ↓reduceIte]
      have hkEq : k = m2 := eq_of_beq hkm
      subst hkEq
      unfold findRemoteSheet
      have hbeq : (k == m1) = false := beq_false_of_ne hne.symm
      simp [hbeq]
    · simp only [hkm, Bool.false_eq_true, ↓reduceIte]
      unfold findRemoteSheet
      cases h1 : (k == m1) with
      | true => simp [h1]
      | false =>
        simp only [List.find?_cons, h1]
        exact findRemoteSheet_upsert_other rest hne rs

/-- **Property 8 (`一直往前走`)**: Whenever a list of `(machine, lostAnswer)` racers executes
`syncPush` in any order, if at least one racer is `readyToPush s m sh`, then `remote.shared`
strictly advances to a strict descendant `sh' ≠ sh`. -/
theorem push_race_progress {s : State} (hi : FullBasicInv {} s) {sh : CommitId}
    (hrem : s.remote.shared = some sh)
    (racers : List (MachineId × Bool))
    (hready : ∃ p ∈ racers, readyToPush s p.1 sh) :
    ∃ sh', (run {} s (racers.map fun p => Act.syncPush p.1 p.2)).remote.shared = some sh' ∧
      isAncestor (run {} s (racers.map fun p => Act.syncPush p.1 p.2)).dag sh sh' = true ∧
      sh' ≠ sh := by
  induction racers generalizing s with
  | nil => rcases hready with ⟨_, h, _⟩; cases h
  | cons p rest ih =>
    rcases p with ⟨m0, la0⟩
    simp only [List.map_cons, run, List.foldl_cons]
    have hi1 := step_fullBasicInv hi (.syncPush m0 la0)
    have hrem1 := step_shared_append_only hi.toBasicInv (a := .syncPush m0 la0) rfl hrem
    rcases hrem1 with ⟨sh1, hsh1, hanc1⟩
    by_cases hadv : sh1 ≠ sh
    · have ⟨sh2, hsh2, hanc2⟩ := run_shared_append_only hi1 (rest.map fun q => Act.syncPush q.1 q.2)
        (fun a ha => by rw [List.mem_map] at ha; rcases ha with ⟨_, _, rfl⟩; rfl) hsh1
      have hhi2 := run_fullBasicInv hi1 (rest.map fun q => Act.syncPush q.1 q.2)
      have hdagEq : (run {} (step {} s (.syncPush m0 la0)) (rest.map fun q => Act.syncPush q.1 q.2)).dag =
          (step {} s (.syncPush m0 la0)).dag := by
        have hkeep : ∀ (xs : List (MachineId × Bool)) (st : State),
            (run {} st (xs.map fun q => Act.syncPush q.1 q.2)).dag = st.dag := by
          intro xs; induction xs with
          | nil => intro _; rfl
          | cons q qs ihq =>
            intro st
            have hstep : run {} st ((q :: qs).map fun p => Act.syncPush p.1 p.2) =
                run {} (step {} st (.syncPush q.1 q.2)) (qs.map fun p => Act.syncPush p.1 p.2) := rfl
            rw [hstep, ihq]
            unfold step doSyncPush; dsimp only
            split
            · rfl
            · split <;> rfl
        exact hkeep rest _
      refine ⟨sh2, hsh2, isAncestor_trans hhi2.dagWf (hdagEq ▸ hanc1) hanc2, ?_⟩
      intro heq; subst heq
      exact hadv (isAncestor_antisymm hhi2.dagWf hanc2 (hdagEq ▸ hanc1))
    · have hsh1Eq : sh1 = sh := Classical.byContradiction hadv
      subst hsh1Eq
      rcases hready with ⟨⟨mr, lar⟩, hmrMem, hmrReady⟩
      simp only [List.mem_cons] at hmrMem
      rcases hmrMem with hhead | htail
      · injection hhead with hmEq _
        subst hmEq
        have ⟨sh', hsh', _, hne'⟩ := doSyncPush_advances_of_ready hrem hmrReady la0
        change (doSyncPush {} s mr la0).remote.shared = some sh1 at hsh1
        rw [hsh'] at hsh1; injection hsh1 with heq; exact absurd heq hne'
      · have hneM : mr ≠ m0 := by
          intro heq; subst heq
          have ⟨sh', hsh', _, hne'⟩ := doSyncPush_advances_of_ready hrem hmrReady la0
          change (doSyncPush {} s mr la0).remote.shared = some sh1 at hsh1
          rw [hsh'] at hsh1; injection hsh1 with heq; exact absurd heq hne'
        have hmrReady1 : readyToPush (step {} s (.syncPush m0 la0)) mr sh1 := by
          have hdag1 : (step {} s (.syncPush m0 la0)).dag = s.dag := by
            unfold step doSyncPush; dsimp only
            split
            · rfl
            · split <;> rfl
          have hmach1 : (step {} s (.syncPush m0 la0)).machines mr = s.machines mr := by
            unfold step doSyncPush; dsimp only
            split
            · rfl
            · split <;> exact updMachine_other hneM
          have hshSheet1 : findRemoteSheet (step {} s (.syncPush m0 la0)).remote.sheets mr =
              findRemoteSheet s.remote.sheets mr := by
            unfold step doSyncPush; dsimp only
            split
            · rfl
            · split
              · rfl
              · exact findRemoteSheet_upsert_other s.remote.sheets hneM _
          rcases hmrReady with ⟨hon, hnotf, hnotRF, t, hpt, hanc, hne⟩
          refine ⟨by rw [hmach1]; exact hon, by rw [hmach1]; exact hnotf,
            by rw [hshSheet1]; exact hnotRF, t, ?_, by rw [hdag1]; exact hanc, hne⟩
          unfold pushTargetOf at hpt ⊢; rw [hmach1, hdag1]; exact hpt
        exact ih hi1 hsh1 ⟨(mr, lar), htail, hmrReady1⟩

/-! ## Property 2: Finite-round convergence (`靠拢`) -/

private theorem reachSetGo_nodup (d : Dag) : ∀ k pending out,
    out.Nodup → (∀ x ∈ out, k ≤ x) → (reachSetGo d k pending out).Nodup := by
  intro k
  induction k with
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

private theorem nodup_length_le {α : Type} [BEq α] [LawfulBEq α] :
    ∀ (l1 l2 : List α), l1.Nodup → (∀ x ∈ l1, x ∈ l2) → l1.length ≤ l2.length := by
  intro l1
  induction l1 with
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
    simp only [List.length_cons]
    omega

private theorem nodup_filter {α : Type} (p : α → Bool) :
    ∀ {l : List α}, l.Nodup → (l.filter p).Nodup
  | [], _ => List.nodup_nil
  | a :: rest, hnd => by
    rw [List.nodup_cons] at hnd
    simp only [List.filter_cons]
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

/-- One successful sync-revert in `revertWithBlockers` strictly decreases
`(localOnlyLiveLandings ...).length` (or sets `mainConflict = true`). -/
theorem revertWithBlockers_progress {s : State} (ht : TrunkInv s) {m : MachineId}
    {sh : CommitId} {locals : List CommitId}
    (hrem : s.remote.shared = some sh)
    (hls : (s.machines m).sync.lastShared = some sh)
    (hdiv : isAncestor s.dag sh (s.machines m).main = false)
    (hloc : ∀ c ∈ locals, c ∈ localOnlyLiveLandings s.dag sh (s.machines m).main (s.machines m).knownVersions) :
    ∀ fuel target, target ∈ locals →
      let s1 := revertWithBlockers {} s m locals fuel target
      s1.remote.shared = some sh ∧
      (s1.machines m).sync.lastShared = some sh ∧
      (s1.machines m).sync.pendingMerge = none ∧
      ((s1.machines m).sync.mainConflict = true ∨
        (localOnlyLiveLandings s1.dag sh (s1.machines m).main (s1.machines m).knownVersions).length <
          (localOnlyLiveLandings s.dag sh (s.machines m).main (s.machines m).knownVersions).length) := by
  intro fuel
  induction fuel with
  | zero =>
    intro target _
    unfold revertWithBlockers; dsimp only
    exact ⟨hrem, by simp [updMachine_same, hls], by simp [updMachine_same], Or.inl (by simp [updMachine_same])⟩
  | succ k ih =>
    intro target hmem
    have ht1 := trunkInv_revertWithBlockers ht hls hdiv hloc (k + 1) target hmem
    unfold revertWithBlockers at ht1 ⊢; dsimp only at ht1 ⊢
    cases hk : kernelRevertLanding {} s m target (some m) with
    | mk s1 opt =>
      rw [hk] at ht1; cases opt with
      | some bf =>
        dsimp only at ht1 ⊢
        cases hgl : (locals.filter fun c => decide (target < c) && listsIntersect (commitChangedFiles s.dag c) bf).getLast? with
        | some nextTarget =>
          exact ih nextTarget (List.mem_filter.mp (List.mem_of_getLast? hgl)).1
        | none =>
          exact ⟨hrem, by simp [updMachine_same, hls], by simp [updMachine_same], Or.inl (by simp [updMachine_same])⟩
      | none =>
        dsimp only at ht1 ⊢
        have hlocMem := hloc target hmem
        have hlocUnf := hlocMem
        unfold localOnlyLiveLandings at hlocUnf
        rw [List.mem_filter] at hlocUnf
        have htAncM : isAncestor s.dag target (s.machines m).main = true := (mem_reachSet ht.dagWf).mp hlocUnf.1
        have hcond := hlocUnf.2
        rw [Bool.and_eq_true, Bool.and_eq_true] at hcond
        have hliveT : isCommitLive s.dag (s.machines m).main target = true := hcond.1.2
        unfold kernelRevertLanding at hk; dsimp only at hk
        cases hcl : commitLanding s.dag target with
        | none => rw [hcl] at hcond; simp at hcond
        | some p =>
          rcases p with ⟨ch, ver⟩
          rw [hcl] at hcond
          have hkv : (s.machines m).knownVersions.contains ver = true := hcond.2
          cases hfp : firstParent s.dag target with
          | none =>
            -- Every `.land` commit in `localOnlyLiveLandings` has a single parent (`unsharedMainSingleParent`)!
            exfalso
            have ⟨_, _, hunsh⟩ := localOnly_unshared_land ht hls hdiv hlocMem
            have hlen := ht.unsharedMainSingleParent m target sh hrem htAncM (hunsh sh hrem).1
            unfold firstParent at hfp
            cases hps : parentsOf s.dag target with
            | nil => rw [hps] at hlen; cases hlen
            | cons _ _ => rw [hps] at hfp; cases hfp
          | some lp =>
            rw [hcl, hfp] at hk; dsimp only at hk
            simp only [hkv, hliveT, Bool.not_true, Option.isNone_some, Bool.false_and,
              Bool.false_eq_true, ↓reduceIte] at hk
            cases hm : merge3Tree (treeOf s.dag target) (treeOf s.dag lp) (treeOf s.dag (s.machines m).main) with
            | conflict _ => rw [hm] at hk; cases hk
            | ok revTree =>
              rw [hm] at hk; dsimp only at hk
              injection hk with heq _; rw [← heq] at ht1 ⊢
              simp only [updMachine_same]
              refine ⟨hrem, hls, trivial, Or.inr ?_⟩
              let node : CommitNode := { parents := [(s.machines m).main], kind := .revert target (some m), tree := revTree }
              let d' := (internCommit s.dag node).1
              let revId := (internCommit s.dag node).2
              have hp := internCommit_prefix s.dag node
              have hshLt := ht.sharedLt sh hrem
              have hnd : (localOnlyLiveLandings d' sh revId (s.machines m).knownVersions).Nodup :=
                nodup_filter _ (reachSet_nodup d' revId)
              have hsub : ∀ c ∈ localOnlyLiveLandings d' sh revId (s.machines m).knownVersions,
                  c ∈ localOnlyLiveLandings s.dag sh (s.machines m).main (s.machines m).knownVersions := by
                intro c hc
                unfold localOnlyLiveLandings at hc ⊢
                rw [List.mem_filter] at hc ⊢
                have hcAncRev := (mem_reachSet ht1.dagWf).mp hc.1
                have hneRev : c ≠ revId := by
                  intro heq'; subst heq'
                  have hclRev : commitLanding d' revId = none := by
                    unfold commitLanding; rw [internCommit_node s.dag node]
                  rw [hclRev] at hc; simp at hc
                have hcAncM : isAncestor s.dag c (s.machines m).main = true := by
                  rcases isAncestor_cases ht1.dagWf hcAncRev with rfl | ⟨q, hq, hcq⟩
                  · exact absurd rfl hneRev
                  · unfold parentsOf at hq; rw [internCommit_node s.dag node] at hq
                    simp only [node, List.mem_singleton] at hq; subst hq
                    rw [isAncestor_prefix ht.dagWf hp (ht.mainLt m)] at hcq; exact hcq
                have hcLt := Nat.lt_of_le_of_lt (isAncestor_le ht.dagWf hcAncM) (ht.mainLt m)
                refine ⟨(mem_reachSet ht.dagWf).mpr hcAncM, ?_⟩
                have hc2 := hc.2
                rw [Bool.and_eq_true, Bool.and_eq_true] at hc2 ⊢
                refine ⟨⟨?_, ?_⟩, ?_⟩
                · rw [isAncestor_prefix ht.dagWf hp hshLt] at hc2; exact hc2.1.1
                · unfold isCommitLive at hc2 ⊢
                  rw [Bool.and_eq_true] at hc2 ⊢
                  refine ⟨hcAncM, ?_⟩
                  cases h0 : (reachSet s.dag (s.machines m).main).any (fun r => commitRevertTarget s.dag r == some c)
                  · rfl
                  · exfalso
                    rw [List.any_eq_true] at h0
                    rcases h0 with ⟨r0, hr0M, hr0C⟩
                    have hr0AncM := (mem_reachSet ht.dagWf).mp hr0M
                    have hr0Lt := Nat.lt_of_le_of_lt (isAncestor_le ht.dagWf hr0AncM) (ht.mainLt m)
                    have hparM : (s.machines m).main ∈ parentsOf d' revId := by
                      unfold parentsOf; rw [internCommit_node s.dag node]; simp [node]
                    have hr0AncRev : isAncestor d' r0 revId = true :=
                      isAncestor_step ht1.dagWf hparM (by rw [isAncestor_prefix ht.dagWf hp (ht.mainLt m)]; exact hr0AncM)
                    have hany : (reachSet d' revId).any (fun r => commitRevertTarget d' r == some c) = true :=
                      List.any_eq_true.mpr ⟨r0, (mem_reachSet ht1.dagWf).mpr hr0AncRev, by
                        rw [commitRevertTarget_prefix hp hr0Lt]; exact hr0C⟩
                    rw [hany] at hc2; simp at hc2
                · rw [commitLanding_prefix hp hcLt] at hc2; exact hc2.2
              have hnotIn : target ∉ localOnlyLiveLandings d' sh revId (s.machines m).knownVersions := by
                intro hbad
                unfold localOnlyLiveLandings at hbad
                rw [List.mem_filter] at hbad
                have hc2 := hbad.2; rw [Bool.and_eq_true, Bool.and_eq_true] at hc2
                have hclive := hc2.1.2
                unfold isCommitLive at hclive; rw [Bool.and_eq_true] at hclive
                have hany : (reachSet d' revId).any (fun r => commitRevertTarget d' r == some target) = true :=
                  List.any_eq_true.mpr ⟨revId, (mem_reachSet ht1.dagWf).mpr (isAncestor_refl d' revId), by
                    unfold commitRevertTarget; rw [internCommit_node s.dag node]; simp [node]⟩
                rw [hany] at hclive; simp at hclive
              exact nodup_length_lt hnd hsub hlocMem hnotIn

end Multi
