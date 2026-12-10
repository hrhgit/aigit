import AigitFormal.Multi.Committed

/-!
# Multi-machine protocol: Property 4 part 2 (`定局不动` — committed versions stay live)

Addresses Review F-19 and F-27:
* `noUnsharedHumanRevertOf d sh ch ver`: weakens Round 1's global `noHumanRevertOf` so that
  versions previously human-reverted and later re-landed onto `sh` STILL satisfy Property 4 (F-27).
* `NoHumanRevertOfVerInRun s ch ver acts`: relaxes `committed_version_stays_live_run` to only
  forbid human `localRevert` / `localRollback` targeting **this** version `(ch, ver)` while
  freely allowing human reverts/rollbacks of all OTHER versions and sync rollbacks of `(ch, ver)`
  during `抢输` (F-19).
-/

namespace Multi

/-- Every non-sync revert/rollback commit in `d` targeting any landing of `(ch, ver)` is ALREADY
in `sh`'s history (so earlier human-reverted-then-re-landed versions stay live, F-27). -/
def noUnsharedHumanRevertOf (d : Dag) (sh : CommitId) (ch : ChangeId) (ver : CommitId) : Prop :=
  ∀ r t, t ∈ commitRevertTargets d r → commitLanding d t = some (ch, ver) →
    isAncestor d r sh = true ∨ ∃ ts cr, commitSyncRevertTargets d r = some (ts, cr) ∧ t ∈ ts

/-- Action predicate permitting ALL `Act.isNormal` actions except a human `localRevert` or
human `localRollback` targeting a landing of `(ch, ver)` (F-19: human reverts/rollbacks of
OTHER versions and sync rollbacks of `(ch, ver)` during `抢输` remain permitted). -/
def noHumanRevertAct (s : State) (ch : ChangeId) (ver : CommitId) (a : Act) : Prop :=
  a.isNormal = true ∧
  (∀ m lc, a = .localRevert m lc → commitLanding s.dag lc ≠ some (ch, ver)) ∧
  (∀ m target, a = .localRollback m target →
    ∀ t ∈ rollbackTargets s.dag (s.machines m).main (s.machines m).knownVersions target,
      commitLanding s.dag t ≠ some (ch, ver))

/-- Trace predicate permitting arbitrary `Act.isNormal` traces that do not human-revert or
human-rollback `(ch, ver)` at any step (F-19). -/
def NoHumanRevertOfVerInRun (s : State) (ch : ChangeId) (ver : CommitId) : List Act → Prop
  | []        => True
  | a :: rest => noHumanRevertAct s ch ver a ∧ NoHumanRevertOfVerInRun (step {} s a) ch ver rest

private theorem noUnsharedHumanRevertOf_mono_sh {d : Dag} (hwf : DagWf d)
    {sh1 sh2 : CommitId} {ch : ChangeId} {ver : CommitId}
    (hanc : isAncestor d sh1 sh2 = true) (h : noUnsharedHumanRevertOf d sh1 ch ver) :
    noUnsharedHumanRevertOf d sh2 ch ver := fun r t hrt hland =>
  match h r t hrt hland with
  | Or.inl h1 => Or.inl (isAncestor_trans hwf h1 hanc)
  | Or.inr h2 => Or.inr h2

private theorem noUnsharedHumanRevertOf_intern {d : Dag} (hwf : DagWf d) (hrt : RevertTargetsLt d)
    {node : CommitNode} {sh : CommitId} {ch : ChangeId} {ver : CommitId}
    (hshLt : sh < d.length)
    (hnhr : noUnsharedHumanRevertOf d sh ch ver)
    (hnode : ∀ t, t ∈ (match node.kind with
      | .revert t none => [t]
      | .rollback _ ts none => ts
      | .git _ _ (some (.revert t)) => [t]
      | _ => []) → t < d.length ∧ commitLanding d t ≠ some (ch, ver)) :
    noUnsharedHumanRevertOf (internCommit d node).1 sh ch ver := by
  have hp := internCommit_prefix d node
  intro r t hrev hland
  by_cases hlt : r < d.length
  · rw [commitRevertTargets_prefix hp hlt] at hrev
    have htLt := hrt r t hlt hrev
    rw [commitLanding_prefix hp htLt] at hland
    rcases hnhr r t hrev hland with hanc | ⟨ts, cr, hsr, hmem⟩
    · left; rw [isAncestor_prefix hwf hp hshLt]; exact hanc
    · right; exact ⟨ts, cr, by rw [commitSyncRevertTargets_prefix hp hlt]; exact hsr, hmem⟩
  · have hget : (internCommit d node).1[r]? = some node := by
      unfold commitRevertTargets internCommit at hrev
      cases hf : d.findIdx? (· == node) with
      | some _ =>
        rw [hf] at hrev; dsimp only at hrev
        cases hg : d[r]? with
        | none => rw [hg] at hrev; cases hrev
        | some _ => exact absurd (List.getElem?_eq_some_iff.mp hg).1 hlt
      | none =>
        rw [hf] at hrev; dsimp only at hrev
        rw [List.getElem?_append_right (Nat.le_of_not_lt hlt)] at hrev
        cases hd : r - d.length with
        | succ _ => rw [hd] at hrev; simp at hrev
        | zero =>
          unfold internCommit; rw [hf]; dsimp only
          rw [List.getElem?_append_right (Nat.le_of_not_lt hlt), hd]; rfl
    unfold commitRevertTargets at hrev; rw [hget] at hrev; dsimp only at hrev
    cases hnk : node.kind with
    | revert t0 sb =>
      rw [hnk] at hrev
      cases sb with
      | some cr =>
        right; exact ⟨[t0], cr, by unfold commitSyncRevertTargets; rw [hget]; dsimp only; rw [hnk], hrev⟩
      | none =>
        exfalso
        have ⟨htLt, hne⟩ := hnode t (by rw [hnk]; exact hrev)
        rw [commitLanding_prefix hp htLt] at hland; exact hne hland
    | rollback tgt ts sb =>
      rw [hnk] at hrev
      cases sb with
      | some cr =>
        right; exact ⟨ts, cr, by unfold commitSyncRevertTargets; rw [hget]; dsimp only; rw [hnk], hrev⟩
      | none =>
        exfalso
        have ⟨htLt, hne⟩ := hnode t (by rw [hnk]; exact hrev)
        rw [commitLanding_prefix hp htLt] at hland; exact hne hland
    | git _ _ frg =>
      rw [hnk] at hrev
      cases frg with
      | none => cases hrev
      | some f => cases f with
        | land _ _ => cases hrev
        | revert t0 =>
          exfalso
          have ⟨htLt, hne⟩ := hnode t (by rw [hnk]; exact hrev)
          rw [commitLanding_prefix hp htLt] at hland; exact hne hland
    | _ => rw [hnk] at hrev; cases hrev

private theorem noUnsharedHumanRevertOf_kernelLand {s : State} (hi : FullBasicInv {} s)
    {sh : CommitId} {ch : ChangeId} {ver : CommitId} (hshLt : sh < s.dag.length)
    (hnhr : noUnsharedHumanRevertOf s.dag sh ch ver) (m : MachineId) (v : CommitId) :
    noUnsharedHumanRevertOf (kernelLandVersion {} s m v).dag sh ch ver := by
  unfold kernelLandVersion; dsimp only
  split; · exact hnhr
  cases commitVersionInfo s.dag v with
  | none => exact hnhr
  | some info =>
    dsimp only
    cases findChange (s.machines m).changes info.1 with
    | none => exact hnhr
    | some _ =>
      dsimp only
      split; · exact hnhr
      split; · exact hnhr
      split; · exact hnhr
      split; · exact hnhr
      cases merge3Tree (treeOf s.dag info.2.2.2) (treeOf s.dag v) (treeOf s.dag (s.machines m).main) with
      | conflict _ => exact hnhr
      | ok _ =>
        dsimp only; split
        · exact hnhr
        · exact noUnsharedHumanRevertOf_intern hi.dagWf hi.revertTargets hshLt hnhr (fun _ h => by cases h)

theorem noUnsharedHumanRevertOf_step {s : State} (ht : TrunkInv s) {sh : CommitId}
    (hshLt : sh < s.dag.length) {ch : ChangeId} {ver : CommitId}
    (hnhr : noUnsharedHumanRevertOf s.dag sh ch ver)
    {a : Act} (ha : noHumanRevertAct s ch ver a) :
    noUnsharedHumanRevertOf (step {} s a).dag sh ch ver := by
  cases a with
  | resetRemote => simp [noHumanRevertAct, Act.isNormal] at ha
  | forcePushRemote _ => simp [noHumanRevertAct, Act.isNormal] at ha
  | dupSitePush _ _ _ _ => simp [noHumanRevertAct, Act.isNormal] at ha
  | remoteDirectCommit p tag edits frg =>
    cases frg with
    | some _ => simp [noHumanRevertAct, Act.isNormal] at ha
    | none =>
      unfold step doRemoteDirectCommit; dsimp only; split
      · exact noUnsharedHumanRevertOf_intern ht.dagWf ht.revertTargets hshLt hnhr (fun _ h => by cases h)
      · exact hnhr
  | localPublish m ch0 base edits =>
    unfold step doLocalPublish; dsimp only; split; · exact hnhr
    cases findChange (s.machines m).changes ch0 with
    | none => exact noUnsharedHumanRevertOf_intern ht.dagWf ht.revertTargets hshLt hnhr (fun _ h => by cases h)
    | some _ =>
      dsimp only; split; · exact hnhr
      exact noUnsharedHumanRevertOf_intern ht.dagWf ht.revertTargets hshLt hnhr (fun _ h => by cases h)
  | localClose m ch0 reason =>
    unfold step doLocalClose; dsimp only
    cases findChange (s.machines m).changes ch0 with
    | none => exact hnhr
    | some _ =>
      dsimp only
      split
      · exact hnhr
      · split <;> exact hnhr
  | localLand m v => exact noUnsharedHumanRevertOf_kernelLand ht.toFullBasicInv hshLt hnhr m v
  | localRevert m lc =>
    have hnot := ha.2.1 m lc rfl
    dsimp only [step]
    cases hok : kernelRevertLanding {} s m lc none with
    | preLandBlocked => exact hnhr
    | noop => exact hnhr
    | conflict _ => exact hnhr
    | ok s' =>
      unfold kernelRevertLanding at hok; dsimp only at hok
      split at hok
      · split at hok; · cases hok
        split at hok; · cases hok
        rename_i hclive
        split at hok; · cases hok
        split at hok; · cases hok
        injection hok with heq; subst heq
        have hlcLt : lc < s.dag.length := by
          have hanc : isAncestor s.dag lc (s.machines m).main = true := by
            cases h0 : isAncestor s.dag lc (s.machines m).main; simp [isCommitLive, h0] at hclive; rfl
          exact Nat.lt_of_le_of_lt (isAncestor_le ht.dagWf hanc) (ht.mainLt m)
        exact noUnsharedHumanRevertOf_intern ht.dagWf ht.revertTargets hshLt hnhr (fun t htMem => by
          simp only [List.mem_singleton] at htMem; subst htMem; exact ⟨hlcLt, hnot⟩)
      · cases hok
  | localRollback m target =>
    have hnot := ha.2.2 m target rfl
    dsimp only [step]
    cases hok : kernelRollback {} s m target none with
    | preLandBlocked => exact hnhr
    | noop => exact hnhr
    | ok s' =>
      unfold kernelRollback at hok; dsimp only at hok
      split at hok; · cases hok
      split at hok; · cases hok
      split at hok; · cases hok
      injection hok with heq; subst heq
      exact noUnsharedHumanRevertOf_intern ht.dagWf ht.revertTargets hshLt hnhr (fun t htMem =>
        ⟨mem_rollbackTargets_lt ht.dagWf (ht.mainLt m) htMem, hnot t htMem⟩)
  | localGitCommit m tag edits =>
    unfold step doLocalGitCommit; dsimp only
    exact noUnsharedHumanRevertOf_intern ht.dagWf ht.revertTargets hshLt hnhr (fun _ h => by cases h)
  | syncAsk m => unfold step doSyncAsk; dsimp only; split <;> exact hnhr
  | syncPull m =>
    unfold step doSyncPull; dsimp only
    split
    · exact hnhr
    · split <;> exact hnhr
  | syncComputeMerge m =>
    unfold step doSyncComputeMerge; dsimp only; split; · exact hnhr
    cases (s.machines m).sync.lastShared with
    | none => exact hnhr
    | some sh0 =>
      dsimp only
      split; · exact hnhr
      split; · exact hnhr
      split
      · simp only [Bool.false_and, Bool.false_eq_true, ↓reduceIte]; exact hnhr
      · cases merge3Tree (treeOf s.dag (mergeBase s.dag sh0 (s.machines m).main))
            (treeOf s.dag sh0) (treeOf s.dag (s.machines m).main) with
        | ok _ =>
          simp only [Bool.false_eq_true, ↓reduceIte]
          exact noUnsharedHumanRevertOf_intern ht.dagWf ht.revertTargets hshLt hnhr (fun _ h => by cases h)
        | conflict cfiles =>
          simp only [Bool.false_eq_true, ↓reduceIte]
          unfold rollbackLostRace; dsimp only
          split; · exact hnhr
          split; · exact hnhr
          rename_i target _ _
          cases hrb : kernelRollback {} s m target (some m) with
          | preLandBlocked => exact hnhr
          | noop => exact hnhr
          | ok s' =>
            dsimp only
            unfold kernelRollback at hrb; dsimp only at hrb
            split at hrb; · cases hrb
            split at hrb; · cases hrb
            split at hrb; · cases hrb
            injection hrb with heq; subst heq
            exact noUnsharedHumanRevertOf_intern ht.dagWf ht.revertTargets hshLt hnhr (fun _ h => by cases h)
  | syncPush m la =>
    unfold step doSyncPush; dsimp only
    split
    · exact hnhr
    · split
      · exact hnhr
      · split <;> exact hnhr
  | syncAdvanceLocal m =>
    unfold step doSyncAdvanceLocal; dsimp only
    split
    · exact hnhr
    · cases (s.machines m).sync.lastShared with
      | none => exact hnhr
      | some _ =>
        dsimp only
        split
        · exact hnhr
        · unfold kernelAdvanceShared; dsimp only; split <;> exact hnhr
  | syncReceiveVersions m => unfold step doSyncReceiveVersions; dsimp only; split <;> exact hnhr
  | syncCloseRemote m => unfold step doSyncCloseRemote; dsimp only; split <;> exact hnhr
  | syncReenqueueReverted m =>
    unfold step doSyncReenqueueReverted; dsimp only
    simp only [Bool.not_false, Bool.and_self, Bool.false_eq_true, ↓reduceIte]
    split; · exact hnhr
    generalize pendingSyncReverts false true true s.dag (s.machines m).sync.lastShared (s.machines m).main m = revs
    have hfold : ∀ (rs : List (CommitId × CommitId × CommitId × CommitId)) (acc : State),
        FullBasicInv {} acc → sh < acc.dag.length → noUnsharedHumanRevertOf acc.dag sh ch ver →
        noUnsharedHumanRevertOf (rs.foldl (fun acc (_, targetL, ver0, entryC) =>
          let mcur := acc.machines m
          let alreadyLive := match commitLanding acc.dag targetL with
            | some (ch0, _) => liveVersion false acc.dag mcur.main ch0 ver0
            | none          => false
          let alreadyAsked := mcur.reqLog.any (fun r => r.ver == ver0 && isAncestor acc.dag entryC r.mainAt)
          if alreadyLive || alreadyAsked then acc
          else kernelLandVersion {} acc m ver0) acc).dag sh ch ver := by
      intro rs; induction rs with
      | nil => intro _ _ _ h; exact h
      | cons r rest ih =>
        intro acc hacc hshA haccNhr; simp only [List.foldl_cons]
        by_cases hcond : ((match commitLanding acc.dag r.2.1 with
          | some (ch0, _) => liveVersion false acc.dag (acc.machines m).main ch0 r.2.2.1
          | none => false) ||
          (acc.machines m).reqLog.any (fun r_1 => r_1.ver == r.2.2.1 && isAncestor acc.dag r.2.2.2 r_1.mainAt)) = true
        · simp only [hcond, ↓reduceIte]; exact ih acc hacc hshA haccNhr
        · simp only [hcond, Bool.false_eq_true, ↓reduceIte]
          exact ih _ (kernelLandVersion_fullBasicInv hacc m r.2.2.1)
            (Nat.lt_of_lt_of_le hshA (kernelLandVersion_dagPrefix {} acc m r.2.2.1).1)
            (noUnsharedHumanRevertOf_kernelLand hacc hshA haccNhr m r.2.2.1)
    exact hfold revs s ht.toFullBasicInv hshLt hnhr
  | killSync _ => exact hnhr
  | setOnline _ _ => exact hnhr
  | setPreLandBlock _ _ => exact hnhr
  | forgetMachine _ => exact hnhr
  | reinstallMachine m => unfold step doReinstallMachine; dsimp only; split <;> exact hnhr
  | deliverStaleSheet m _ _ => unfold step doDeliverStaleSheet; dsimp only; split <;> exact hnhr
  | loseSelfSeq _ => exact hnhr

/-- Folding `liveVersionStep false` over any suffix of `firstParentChain d newSh` starting at
`oldSh` never flips `isLive` from `true` to `false` when `noUnsharedHumanRevertOf d oldSh ch ver`
and `TrunkInv s'` hold (supports human-reverted-then-re-landed versions!). -/
private theorem foldl_liveVersionStep_stays_true {s' : State} (ht' : TrunkInv s')
    {oldSh newSh : CommitId} (hnew : s'.remote.shared = some newSh)
    {ch : ChangeId} {ver : CommitId} (hnhr' : noUnsharedHumanRevertOf s'.dag oldSh ch ver) :
    ∀ (suf : List CommitId) (prev : CommitId),
      prev ∈ firstParentChain s'.dag newSh →
      isAncestor s'.dag oldSh prev = true →
      (∀ x ∈ suf, x ∈ firstParentChain s'.dag newSh ∧ isAncestor s'.dag oldSh x = true) →
      (suf.foldl (liveVersionStep false s'.dag ch ver) (some prev, true)).2 = true := by
  intro suf; induction suf with
  | nil => intro _ _ _ _; rfl
  | cons cur rest ih =>
    intro prev hprev holdPrev hmem
    simp only [List.foldl_cons]
    have hstep : liveVersionStep false s'.dag ch ver (some prev, true) cur = (some cur, true) := by
      unfold liveVersionStep
      simp only [Bool.false_eq_true, ↓reduceIte]
      split
      · rfl
      · split
        · exfalso
          rename_i h0
          rw [List.any_eq_true] at h0
          rcases h0 with ⟨r, hrMem, hcond⟩
          rw [List.any_eq_true] at hcond
          rcases hcond with ⟨t, htMem, htCond⟩
          rw [Bool.and_eq_true, Bool.and_eq_true] at htCond
          have hland : commitLanding s'.dag t = some (ch, ver) := beq_iff_eq.mp htCond.1.1
          unfold stepNewCommits at hrMem; rw [List.mem_filter] at hrMem
          have hrAncCur : isAncestor s'.dag r cur = true := (mem_reachSet ht'.dagWf).mp hrMem.1
          have hrNotPrev : isAncestor s'.dag r prev = false := by
            cases h1 : isAncestor s'.dag r prev; rfl; rw [h1] at hrMem; simp at hrMem
          have hsr : ∃ ts cr, commitSyncRevertTargets s'.dag r = some (ts, cr) ∧ t ∈ ts := by
            rcases hnhr' r t htMem hland with hrOld | hsync
            · exfalso
              have := isAncestor_trans ht'.dagWf hrOld holdPrev
              rw [this] at hrNotPrev; cases hrNotPrev
            · exact hsync
          rcases hsr with ⟨ts, cr, hsrEq, htInTs⟩
          have ⟨_, hall⟩ := ht'.syncRevertInv r ts cr newSh hnew hsrEq
          have ⟨htAncR, _, _, hfpImp, _⟩ := hall t htInTs
          have htAncCur : isAncestor s'.dag t cur = true := isAncestor_trans ht'.dagWf htAncR hrAncCur
          have htNotPrev : isAncestor s'.dag t prev = false := by
            cases h1 : isAncestor s'.dag t prev
            · rfl
            · have := hfpImp prev hprev h1; rw [this] at hrNotPrev; cases hrNotPrev
          have htInNew : t ∈ stepNewCommits s'.dag (some prev) cur := by
            unfold stepNewCommits; rw [List.mem_filter]
            exact ⟨(mem_reachSet ht'.dagWf).mpr htAncCur, by rw [htNotPrev]; rfl⟩
          have hcont : (stepNewCommits s'.dag (some prev) cur).contains t = true :=
            List.contains_iff_mem.mpr htInNew
          rw [hcont] at htCond; simp at htCond
        · rfl
    rw [hstep]
    have hcur := hmem cur (List.Mem.head _)
    exact ih cur hcur.1 hcur.2 (fun x hx => hmem x (List.Mem.tail _ hx))

private theorem list_snoc {α : Type} : ∀ (l : List α), l = [] ∨ ∃ init last, l = init ++ [last]
  | [] => Or.inl rfl
  | [x] => Or.inr ⟨[], x, rfl⟩
  | x :: y :: rest =>
    match list_snoc (y :: rest) with
    | Or.inl h => by cases h
    | Or.inr ⟨init, last, heq⟩ => Or.inr ⟨x :: init, last, by rw [heq]; rfl⟩

private theorem getLast?_snoc {α : Type} (xs : List α) (y : α) : (xs ++ [y]).getLast? = some y := by
  induction xs with
  | nil => rfl
  | cons a rest ih =>
    cases rest with
    | nil => rfl
    | cons b rest' => simpa [List.getLast?] using ih

private theorem firstParentChain_append_anc {d : Dag} (hwf : DagWf d) {a : CommitId} :
    ∀ (pre suf : List CommitId) (tip : CommitId),
      firstParentChain d tip = pre ++ suf →
      pre.getLast? = some a →
      ∀ x ∈ suf, isAncestor d a x = true := by
  intro pre suf
  have hgen : ∀ (n : Nat) (suf : List CommitId) (tip : CommitId),
      suf.length = n →
      firstParentChain d tip = pre ++ suf →
      pre.getLast? = some a →
      ∀ x ∈ suf, isAncestor d a x = true := by
    intro n; induction n with
    | zero =>
      intro suf _ hlen _ _ _ hx
      cases suf with
      | nil => cases hx
      | cons _ _ => simp at hlen
    | succ k ih =>
      intro suf tip hlen hchain hlast x hx
      rcases list_snoc suf with rfl | ⟨init, last, rfl⟩
      · simp at hlen
      · have hinitLen : init.length = k := by simp at hlen; omega
        have hlastEq : last = tip := by
          have h1 := firstParentChain_last d tip
          rw [hchain, ← List.append_assoc, getLast?_snoc] at h1
          exact Option.some.inj h1
        subst last
        have hchain' : firstParentChain d tip = (pre ++ init) ++ [tip] := by
          rw [hchain, List.append_assoc]
        have hne : pre ++ init ≠ [] := by
          intro hemp; cases pre with
          | nil => simp at hlast
          | cons _ _ => simp at hemp
        have hfp : ∃ p, firstParent d tip = some p ∧ firstParentChain d p = pre ++ init := by
          unfold firstParentChain at hchain'
          cases tip with
          | zero =>
            have hlen0 := congrArg List.length hchain'
            simp [firstParentChainFuel] at hlen0
            have hpos := List.length_pos_iff.mpr hne; simp at hpos; omega
          | succ m0 =>
            unfold firstParentChainFuel at hchain'
            cases hfp0 : firstParent d (m0 + 1) with
            | none =>
              rw [hfp0] at hchain'
              have hlen0 := congrArg List.length hchain'; simp at hlen0
              have hpos := List.length_pos_iff.mpr hne; simp at hpos; omega
            | some p =>
              rw [hfp0] at hchain'; dsimp only at hchain'
              have hpreEq : firstParentChainFuel d m0 p = pre ++ init := List.append_inj_left' hchain' rfl
              have hplt : p < m0 + 1 := firstParent_lt hwf hfp0
              rw [firstParentChainFuel_eq_of_ge hwf p m0 p (Nat.le_of_lt_succ hplt) (Nat.le_refl _)] at hpreEq
              exact ⟨p, rfl, hpreEq⟩
        rcases hfp with ⟨p, hfpEq, hpChain⟩
        simp only [List.mem_append, List.mem_singleton] at hx
        rcases hx with hxInit | rfl
        · exact ih init p hinitLen hpChain hlast x hxInit
        · have haP : isAncestor d a p = true := by
            have haMem : a ∈ firstParentChain d p := by
              rw [hpChain, List.mem_append]; exact Or.inl (List.mem_of_getLast? hlast)
            exact firstParentChain_mem_isAncestor hwf haMem
          exact isAncestor_step hwf (List.mem_of_head? hfpEq) haP
  intro tip hchain hlast x hx
  exact hgen suf.length suf tip rfl hchain hlast x hx

/-- **Property 4 (`定局不动`, single step)**: Once `(ch, ver)` is live-landed on `remote.shared`
(even if it was previously human-reverted and re-landed!), any `Act.isNormal` step (other than a
human `localRevert` or `localRollback` targeting `(ch, ver)`) preserves both
`noUnsharedHumanRevertOf` and `liveVersion false s'.dag newSh ch ver = true`. -/
theorem committed_version_stays_live_step {s : State} (ht : TrunkInv s)
    {oldSh : CommitId} (hsh : s.remote.shared = some oldSh)
    {ch : ChangeId} {ver : CommitId}
    (hlive : liveVersion false s.dag oldSh ch ver = true)
    (hnhr : noUnsharedHumanRevertOf s.dag oldSh ch ver)
    {a : Act} (ha : noHumanRevertAct s ch ver a) :
    ∃ newSh, (step {} s a).remote.shared = some newSh ∧
      noUnsharedHumanRevertOf (step {} s a).dag newSh ch ver ∧
      liveVersion false (step {} s a).dag newSh ch ver = true := by
  have ht' := step_trunkInv ht ha.1
  have hshLt := ht.sharedLt oldSh hsh
  have hnhrOld := noUnsharedHumanRevertOf_step ht hshLt hnhr ha
  have ⟨newSh, suf, hnewSh, hchain⟩ := shared_firstParentChain_extends ht ha.1 hsh
  have hp := step_dagPrefix {} s a
  have holdAncNew : isAncestor (step {} s a).dag oldSh newSh = true := by
    have hmem : oldSh ∈ firstParentChain (step {} s a).dag newSh := by
      rw [hchain, List.mem_append]; exact Or.inl (firstParentChain_self_mem s.dag oldSh)
    exact firstParentChain_mem_isAncestor ht'.dagWf hmem
  refine ⟨newSh, hnewSh, noUnsharedHumanRevertOf_mono_sh ht'.dagWf holdAncNew hnhrOld, ?_⟩
  unfold liveVersion
  rw [hchain, List.foldl_append]
  have hpreFst : ((firstParentChain s.dag oldSh).foldl
      (liveVersionStep false (step {} s a).dag ch ver) (none, false)).1 = some oldSh :=
    foldl_liveVersionStep_fst false (step {} s a).dag ch ver (none, false)
      (firstParentChain s.dag oldSh) oldSh (firstParentChain_last s.dag oldSh)
  have hpreSnd : ((firstParentChain s.dag oldSh).foldl
      (liveVersionStep false (step {} s a).dag ch ver) (none, false)).2 = true := by
    rw [← firstParentChain_prefix ht.dagWf hp hshLt]
    change liveVersion false (step {} s a).dag oldSh ch ver = true
    rw [liveVersion_prefix ht.dagWf ht.revertTargets hp false ch ver hshLt]; exact hlive
  have hpair : (firstParentChain s.dag oldSh).foldl
      (liveVersionStep false (step {} s a).dag ch ver) (none, false) = (some oldSh, true) :=
    Prod.ext hpreFst hpreSnd
  rw [hpair]
  exact foldl_liveVersionStep_stays_true ht' hnewSh hnhrOld suf oldSh
    (by rw [hchain, List.mem_append]; exact Or.inl (firstParentChain_self_mem s.dag oldSh))
    (isAncestor_refl _ oldSh)
    (fun x hx => ⟨by rw [hchain, List.mem_append]; exact Or.inr hx,
      firstParentChain_append_anc ht'.dagWf (firstParentChain s.dag oldSh) suf newSh
        hchain (firstParentChain_last s.dag oldSh) x hx⟩)

/-- **Property 4 (`定局不动`, multi-step, F-19 & F-27)**: Once `(ch, ver)` is live-landed on
`remote.shared` with `noUnsharedHumanRevertOf s.dag oldSh ch ver` (allowing versions that were
earlier human-reverted and re-landed!), ANY sequence of normal steps satisfying
`NoHumanRevertOfVerInRun s ch ver acts` (allowing human `localRevert` and `localRollback` on all
OTHER versions, plus sync rollbacks of `(ch, ver)` during `抢输`, double-landings, merges,
crashes, and lost answers) keeps `(ch, ver)` live-landed on `remote.shared`. -/
theorem committed_version_stays_live_run {s : State}
    (hr : Reach {} (fun a => a.isNormal = true) s)
    {oldSh : CommitId} (hsh : s.remote.shared = some oldSh)
    {ch : ChangeId} {ver : CommitId}
    (hlive : liveVersion false s.dag oldSh ch ver = true)
    (hnhr : noUnsharedHumanRevertOf s.dag oldSh ch ver)
    (acts : List Act)
    (hacts : NoHumanRevertOfVerInRun s ch ver acts) :
    ∃ newSh, (run {} s acts).remote.shared = some newSh ∧
      liveVersion false (run {} s acts).dag newSh ch ver = true := by
  have hgen : ∀ (xs : List Act) (st : State) (sh : CommitId),
      TrunkInv st → st.remote.shared = some sh →
      liveVersion false st.dag sh ch ver = true →
      noUnsharedHumanRevertOf st.dag sh ch ver →
      NoHumanRevertOfVerInRun st ch ver xs →
      ∃ newSh, (run {} st xs).remote.shared = some newSh ∧
        liveVersion false (run {} st xs).dag newSh ch ver = true := by
    intro xs; induction xs with
    | nil => intro st sh _ hsh0 hl0 _ _; exact ⟨sh, hsh0, hl0⟩
    | cons a rest ih =>
      intro st sh hts hsh0 hl0 hnhr0 hrun
      have ⟨sh1, hsh1, hnhr1, hl1⟩ := committed_version_stays_live_step hts hsh0 hl0 hnhr0 hrun.1
      exact ih (step {} st a) sh1 (step_trunkInv hts hrun.1.1) hsh1 hl1 hnhr1 hrun.2
  exact hgen acts s oldSh (reach_trunkInv hr) hsh hlive hnhr hacts

end Multi
