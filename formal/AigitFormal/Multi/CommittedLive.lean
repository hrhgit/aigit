import AigitFormal.Multi.Committed

/-!
# Multi-machine protocol: Property 4 part 2 (`定局不动` — committed versions stay live)

Proves `committed_version_stays_live_step` and `committed_version_stays_live_run`: once a
version `(ch, ver)` is live-landed on `remote.shared` (with no prior human revert of `(ch, ver)`),
no sequence of `Act.isNormal` steps (excluding human `localRevert` targeting `(ch, ver)`) can
ever flip `liveVersion false s.dag shared ch ver` back to `false` — even when another machine
lands the same version, loses a race (`抢输`), sync-reverts its duplicate copy, and merges that
revert into `remote.shared`.
-/

namespace Multi

/-- No non-sync (human or forged) revert commit targeting any landing of `(ch, ver)` exists in `d`. -/
def noHumanRevertOf (d : Dag) (ch : ChangeId) (ver : CommitId) : Prop :=
  ∀ r t, commitRevertTarget d r = some t → commitLanding d t = some (ch, ver) →
    ∃ cr, commitSyncRevertInfo d r = some (t, cr)

/-- Action predicate permitting all `Act.isNormal` actions except a human `localRevert` targeting
a landing of `(ch, ver)` (human reverts of OTHER changes and sync-reverts of `(ch, ver)` during
`抢输` remain permitted). -/
def noHumanRevertAct (s : State) (ch : ChangeId) (ver : CommitId) (a : Act) : Prop :=
  a.isNormal = true ∧ ∀ m lc, a = .localRevert m lc → commitLanding s.dag lc ≠ some (ch, ver)

private theorem noHumanRevertOf_intern {d : Dag} {node : CommitNode} {ch : ChangeId} {ver : CommitId}
    (hrt : RevertTargetsLt d)
    (hnhr : noHumanRevertOf d ch ver)
    (hnode : ∀ t, (node.kind = .revert t none ∨ ∃ m tag, node.kind = .git m tag (some (.revert t))) →
      t < d.length ∧ commitLanding d t ≠ some (ch, ver)) :
    noHumanRevertOf (internCommit d node).1 ch ver := by
  have hp := internCommit_prefix d node
  intro r t hrev hland
  have hrev' : ∃ n : CommitNode, (internCommit d node).1[r]? = some n ∧
      (n.kind = .revert t none ∨ (∃ cr, n.kind = .revert t (some cr)) ∨
       ∃ m tag, n.kind = .git m tag (some (.revert t))) := by
    unfold commitRevertTarget at hrev
    cases hg : (internCommit d node).1[r]? with
    | none => rw [hg] at hrev; cases hrev
    | some n =>
      rw [hg] at hrev; dsimp only at hrev
      cases hk : n.kind with
      | revert t0 sb =>
        rw [hk] at hrev; injection hrev with heq; subst heq
        cases sb with
        | none => exact ⟨n, rfl, Or.inl hk⟩
        | some cr => exact ⟨n, rfl, Or.inr (Or.inl ⟨cr, hk⟩)⟩
      | git m tag frg =>
        rw [hk] at hrev
        cases frg with
        | none => cases hrev
        | some f => cases f with
          | land _ _ => cases hrev
          | revert t0 =>
            injection hrev with heq; subst heq
            exact ⟨n, rfl, Or.inr (Or.inr ⟨m, tag, hk⟩)⟩
      | _ => rw [hk] at hrev; cases hrev
  rcases hrev' with ⟨n, hn, hcases⟩
  have hnNode : ¬ r < d.length → n = node := fun hge => by
    unfold internCommit at hn
    cases hf : d.findIdx? (· == node) with
    | some _ => rw [hf] at hn; dsimp only at hn; exact absurd (List.getElem?_eq_some_iff.mp hn).1 hge
    | none =>
      rw [hf] at hn; dsimp only at hn
      rw [List.getElem?_append_right (Nat.le_of_not_lt hge)] at hn
      cases hd : r - d.length with
      | zero => rw [hd] at hn; simp at hn; exact hn.symm
      | succ _ => rw [hd] at hn; simp at hn
  rcases hcases with h1 | ⟨cr, h2⟩ | ⟨m, tag, h3⟩
  · by_cases hlt : r < d.length
    · rw [hp.2 r hlt] at hn
      have hrOld : commitRevertTarget d r = some t := by unfold commitRevertTarget; rw [hn]; dsimp only; rw [h1]
      have htLt : t < d.length := hrt r t hlt hrOld
      rw [commitLanding_prefix hp htLt] at hland
      have ⟨cr, hsr⟩ := hnhr r t hrOld hland
      exact ⟨cr, by rw [commitSyncRevertInfo_prefix hp hlt]; exact hsr⟩
    · exfalso
      have hnEq := hnNode hlt; subst hnEq
      have ⟨htLt, hne⟩ := hnode t (Or.inl h1)
      rw [commitLanding_prefix hp htLt] at hland
      exact hne hland
  · exact ⟨cr, by unfold commitSyncRevertInfo; rw [hn]; dsimp only; rw [h2]⟩
  · by_cases hlt : r < d.length
    · rw [hp.2 r hlt] at hn
      have hrOld : commitRevertTarget d r = some t := by unfold commitRevertTarget; rw [hn]; dsimp only; rw [h3]
      have htLt : t < d.length := hrt r t hlt hrOld
      rw [commitLanding_prefix hp htLt] at hland
      have ⟨cr, hsr⟩ := hnhr r t hrOld hland
      exact ⟨cr, by rw [commitSyncRevertInfo_prefix hp hlt]; exact hsr⟩
    · exfalso
      have hnEq := hnNode hlt; subst hnEq
      have ⟨htLt, hne⟩ := hnode t (Or.inr ⟨m, tag, h3⟩)
      rw [commitLanding_prefix hp htLt] at hland
      exact hne hland

private theorem noHumanRevertOf_kernelLand {s : State} (hi : FullBasicInv {} s)
    {ch : ChangeId} {ver : CommitId} (hnhr : noHumanRevertOf s.dag ch ver)
    (m : MachineId) (v : CommitId) :
    noHumanRevertOf (kernelLandVersion {} s m v).dag ch ver := by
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
        dsimp only
        split
        · exact hnhr
        · exact noHumanRevertOf_intern hi.revertTargets hnhr
            (fun _ h => by rcases h with h | ⟨_, _, h⟩ <;> cases h)

theorem noHumanRevertOf_step {s : State} (ht : TrunkInv s) {ch : ChangeId} {ver : CommitId}
    (hnhr : noHumanRevertOf s.dag ch ver) {a : Act} (ha : noHumanRevertAct s ch ver a) :
    noHumanRevertOf (step {} s a).dag ch ver := by
  cases a with
  | resetRemote => simp [noHumanRevertAct, Act.isNormal] at ha
  | forcePushRemote _ => simp [noHumanRevertAct, Act.isNormal] at ha
  | remoteDirectCommit p tag edits frg =>
    cases frg with
    | some _ => simp [noHumanRevertAct, Act.isNormal] at ha
    | none =>
      unfold step doRemoteDirectCommit; dsimp only
      split
      · exact noHumanRevertOf_intern ht.revertTargets hnhr
          (fun _ h => by rcases h with h | ⟨_, _, h⟩ <;> cases h)
      · exact hnhr
  | localPublish m ch0 base edits =>
    unfold step doLocalPublish; dsimp only
    split
    · exact hnhr
    · cases findChange (s.machines m).changes ch0 with
      | none =>
        exact noHumanRevertOf_intern ht.revertTargets hnhr
          (fun _ h => by rcases h with h | ⟨_, _, h⟩ <;> cases h)
      | some _ =>
        dsimp only
        split
        · exact hnhr
        · exact noHumanRevertOf_intern ht.revertTargets hnhr
            (fun _ h => by rcases h with h | ⟨_, _, h⟩ <;> cases h)
  | localClose m ch0 =>
    unfold step doLocalClose; dsimp only
    cases findChange (s.machines m).changes ch0 with
    | none => exact hnhr
    | some _ => dsimp only; split <;> exact hnhr
  | localLand m v => exact noHumanRevertOf_kernelLand ht.toFullBasicInv hnhr m v
  | localRevert m lc =>
    have hnot : commitLanding s.dag lc ≠ some (ch, ver) := ha.2 m lc rfl
    unfold step kernelRevertLanding; dsimp only
    cases hcl : commitLanding s.dag lc with
    | none => exact hnhr
    | some p =>
      cases hfp : firstParent s.dag lc with
      | none => exact hnhr
      | some lp =>
        dsimp only
        split
        · exact hnhr
        · split
          · exact hnhr
          · rename_i hclive
            split
            · exact hnhr
            · cases merge3Tree (treeOf s.dag lc) (treeOf s.dag lp) (treeOf s.dag (s.machines m).main) with
              | conflict _ => exact hnhr
              | ok _ =>
                have hlcLt : lc < s.dag.length := by
                  have hanc : isAncestor s.dag lc (s.machines m).main = true := by
                    cases h0 : isAncestor s.dag lc (s.machines m).main
                    · simp [isCommitLive, h0] at hclive
                    · rfl
                  exact Nat.lt_of_le_of_lt (isAncestor_le ht.dagWf hanc) (ht.mainLt m)
                exact noHumanRevertOf_intern ht.revertTargets hnhr (fun t h => by
                  rcases h with h1 | ⟨_, _, h2⟩
                  · injection h1 with heq _; subst heq; exact ⟨hlcLt, hnot⟩
                  · cases h2)
  | localGitCommit m tag edits =>
    unfold step doLocalGitCommit; dsimp only
    exact noHumanRevertOf_intern ht.revertTargets hnhr
      (fun _ h => by rcases h with h | ⟨_, _, h⟩ <;> cases h)
  | syncAsk m =>
    unfold step doSyncAsk; dsimp only
    split
    · exact hnhr
    · split <;> exact hnhr
  | syncPull m =>
    unfold step doSyncPull; dsimp only
    split
    · exact hnhr
    · split <;> exact hnhr
  | syncComputeMerge m =>
    have hrb : ∀ locals fuel target, noHumanRevertOf (revertWithBlockers {} s m locals fuel target).dag ch ver := by
      intro locals fuel
      induction fuel with
      | zero => intro _; exact hnhr
      | succ k ih =>
        intro target
        unfold revertWithBlockers; dsimp only
        cases hk : kernelRevertLanding {} s m target (some m) with
        | mk s1 opt =>
          cases opt with
          | some bf =>
            dsimp only
            split
            · exact ih _
            · exact hnhr
          | none =>
            dsimp only
            unfold kernelRevertLanding at hk; dsimp only at hk
            cases hcl : commitLanding s.dag target with
            | none => rw [hcl] at hk; injection hk with heq _; rw [← heq]; exact hnhr
            | some p =>
              cases hfp : firstParent s.dag target with
              | none => rw [hcl, hfp] at hk; injection hk with heq _; rw [← heq]; exact hnhr
              | some lp =>
                rw [hcl, hfp] at hk; dsimp only at hk
                split at hk
                · injection hk with heq _; rw [← heq]; exact hnhr
                · split at hk
                  · injection hk with heq _; rw [← heq]; exact hnhr
                  · split at hk
                    · injection hk with heq _; rw [← heq]; exact hnhr
                    · cases hm : merge3Tree (treeOf s.dag target) (treeOf s.dag lp) (treeOf s.dag (s.machines m).main) with
                      | conflict _ => rw [hm] at hk; cases hk
                      | ok _ =>
                        rw [hm] at hk; dsimp only at hk; injection hk with heq _; rw [← heq]
                        exact noHumanRevertOf_intern ht.revertTargets hnhr
                          (fun _ h => by rcases h with h | ⟨_, _, h⟩ <;> cases h)
    unfold step doSyncComputeMerge; dsimp only
    split
    · exact hnhr
    · cases (s.machines m).sync.lastShared with
      | none => exact hnhr
      | some sh =>
        dsimp only
        split
        · exact hnhr
        · split
          · exact hnhr
          · split
            · simp only [Bool.false_and, Bool.false_eq_true, ↓reduceIte]; exact hnhr
            · cases merge3Tree (treeOf s.dag (mergeBase s.dag sh (s.machines m).main))
                  (treeOf s.dag sh) (treeOf s.dag (s.machines m).main) with
              | ok _ =>
                simp only [Bool.false_eq_true, ↓reduceIte]
                exact noHumanRevertOf_intern ht.revertTargets hnhr
                  (fun _ h => by rcases h with h | ⟨_, _, h⟩ <;> cases h)
              | conflict _ =>
                dsimp only
                split
                · exact hrb _ _ _
                · exact hnhr
  | syncPush m la =>
    unfold step doSyncPush; dsimp only
    split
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
  | syncReceiveVersions m =>
    unfold step doSyncReceiveVersions; dsimp only; split <;> exact hnhr
  | syncCloseRemote m =>
    unfold step doSyncCloseRemote; dsimp only; split <;> exact hnhr
  | syncReenqueueReverted m =>
    unfold step doSyncReenqueueReverted; dsimp only
    simp only [Bool.not_false, Bool.false_eq_true, ↓reduceIte]
    split
    · exact hnhr
    · generalize pendingSyncReverts false true s.dag (s.machines m).sync.lastShared (s.machines m).main m = revs
      have hfold : ∀ (rs : List (CommitId × CommitId × CommitId × CommitId)) (acc : State),
          FullBasicInv {} acc → noHumanRevertOf acc.dag ch ver →
          noHumanRevertOf (rs.foldl (fun acc (_, targetL, ver0, entryC) =>
            let mcur := acc.machines m
            let alreadyLive := match commitLanding acc.dag targetL with
              | some (ch0, _) => liveVersion false acc.dag mcur.main ch0 ver0
              | none          => false
            let alreadyAsked := mcur.reqLog.any (fun r => r.ver == ver0 && isAncestor acc.dag entryC r.mainAt)
            if alreadyLive || alreadyAsked then acc
            else kernelLandVersion {} acc m ver0) acc).dag ch ver := by
        intro rs; induction rs with
        | nil => intro _ _ h; exact h
        | cons r rest ih =>
          intro acc hacc haccNhr; simp only [List.foldl_cons]
          by_cases hcond : ((match commitLanding acc.dag r.2.1 with
            | some (ch0, _) => liveVersion false acc.dag (acc.machines m).main ch0 r.2.2.1
            | none => false) ||
            (acc.machines m).reqLog.any (fun r_1 => r_1.ver == r.2.2.1 && isAncestor acc.dag r.2.2.2 r_1.mainAt)) = true
          · simp only [hcond, ↓reduceIte]; exact ih acc hacc haccNhr
          · simp only [hcond]
            exact ih _ (kernelLandVersion_fullBasicInv hacc m r.2.2.1)
              (noHumanRevertOf_kernelLand hacc haccNhr m r.2.2.1)
      exact hfold revs s ht.toFullBasicInv hnhr
  | killSync _ => exact hnhr
  | setOnline _ _ => exact hnhr
  | forgetMachine _ => exact hnhr
  | deliverStaleSheet m _ _ =>
    unfold step doDeliverStaleSheet; dsimp only; split <;> exact hnhr

/-- Folding `liveVersionStep false` over any suffix of `firstParentChain d newSh` never flips
`isLive` from `true` to `false` when `noHumanRevertOf d ch ver` and `TrunkInv s'` hold. -/
private theorem foldl_liveVersionStep_stays_true {s' : State} (ht' : TrunkInv s')
    {newSh : CommitId} (hnew : s'.remote.shared = some newSh)
    {ch : ChangeId} {ver : CommitId} (hnhr' : noHumanRevertOf s'.dag ch ver) :
    ∀ (suf : List CommitId) (prev : CommitId),
      prev ∈ firstParentChain s'.dag newSh →
      (∀ x ∈ suf, x ∈ firstParentChain s'.dag newSh) →
      (suf.foldl (liveVersionStep false s'.dag ch ver) (some prev, true)).2 = true := by
  intro suf
  induction suf with
  | nil => intro _ _ _; rfl
  | cons cur rest ih =>
    intro prev hprev hmem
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
          cases hrt : commitRevertTarget s'.dag r with
          | none => rw [hrt] at hcond; cases hcond
          | some t =>
            rw [hrt] at hcond
            rw [Bool.and_eq_true] at hcond
            have hland : commitLanding s'.dag t = some (ch, ver) := beq_iff_eq.mp hcond.1
            have ⟨cr, hsr⟩ := hnhr' r t hrt hland
            have ⟨_, htAncR, _, _, hfpImp, _⟩ := ht'.syncRevertInv r t cr newSh hnew hsr
            unfold stepNewCommits at hrMem
            rw [List.mem_filter] at hrMem
            have hrAncCur : isAncestor s'.dag r cur = true := (mem_reachSet ht'.dagWf).mp hrMem.1
            have hrNotPrev : isAncestor s'.dag r prev = false := by
              cases h1 : isAncestor s'.dag r prev
              · rfl
              · rw [h1] at hrMem; simp at hrMem
            have htAncCur : isAncestor s'.dag t cur = true := isAncestor_trans ht'.dagWf htAncR hrAncCur
            have htNotPrev : isAncestor s'.dag t prev = false := by
              cases h1 : isAncestor s'.dag t prev
              · rfl
              · have := hfpImp prev hprev h1
                rw [this] at hrNotPrev; cases hrNotPrev
            have htInNew : t ∈ stepNewCommits s'.dag (some prev) cur := by
              unfold stepNewCommits
              rw [List.mem_filter]
              exact ⟨(mem_reachSet ht'.dagWf).mpr htAncCur, by rw [htNotPrev]; rfl⟩
            have hcont : (stepNewCommits s'.dag (some prev) cur).contains t = true :=
              List.contains_iff_mem.mpr htInNew
            rw [hcont] at hcond; simp at hcond
        · rfl
    rw [hstep]
    exact ih cur (hmem cur (List.Mem.head _)) (fun x hx => hmem x (List.Mem.tail _ hx))

/-- **Property 4 (`定局不动`, single step)**: Once `(ch, ver)` is live-landed on `remote.shared`,
any `Act.isNormal` step (other than a human `localRevert` targeting `(ch, ver)`) preserves both
`noHumanRevertOf` and `liveVersion false s'.dag newSh ch ver = true`. -/
theorem committed_version_stays_live_step {s : State} (ht : TrunkInv s)
    {oldSh : CommitId} (hsh : s.remote.shared = some oldSh)
    {ch : ChangeId} {ver : CommitId}
    (hlive : liveVersion false s.dag oldSh ch ver = true)
    (hnhr : noHumanRevertOf s.dag ch ver)
    {a : Act} (ha : noHumanRevertAct s ch ver a) :
    noHumanRevertOf (step {} s a).dag ch ver ∧
    ∃ newSh, (step {} s a).remote.shared = some newSh ∧
      liveVersion false (step {} s a).dag newSh ch ver = true := by
  have ht' := step_trunkInv ht ha.1
  have hnhr' := noHumanRevertOf_step ht hnhr ha
  have ⟨newSh, suf, hnewSh, hchain⟩ := shared_firstParentChain_extends ht ha.1 hsh
  have hp := step_dagPrefix {} s a
  have hshLt := ht.sharedLt oldSh hsh
  refine ⟨hnhr', newSh, hnewSh, ?_⟩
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
    rw [liveVersion_prefix ht.dagWf ht.revertTargets hp false ch ver hshLt]
    exact hlive
  have hpreEq : (firstParentChain s.dag oldSh).foldl
      (liveVersionStep false (step {} s a).dag ch ver) (none, false) = (some oldSh, true) :=
    Prod.ext hpreFst hpreSnd
  rw [hpreEq]
  exact foldl_liveVersionStep_stays_true ht' hnewSh hnhr' suf oldSh
    (by rw [hchain, List.mem_append]; exact Or.inl (firstParentChain_self_mem s.dag oldSh))
    (fun x hx => by rw [hchain, List.mem_append]; exact Or.inr hx)

/-- **Property 4 (`定局不动`, multi-step)**: Once `(ch, ver)` is live-landed on `remote.shared`
in a reachable state with no prior human revert of `(ch, ver)`, any sequence of normal steps
(excluding human `localRevert` on `(ch, ver)`, while freely allowing double-landings, `抢输`
sync-reverts of duplicate copies, merges, crashes, and lost push answers) keeps `(ch, ver)`
live-landed on `remote.shared`. -/
theorem committed_version_stays_live_run {s : State}
    (hr : Reach {} (fun a => a.isNormal = true) s)
    {oldSh : CommitId} (hsh : s.remote.shared = some oldSh)
    {ch : ChangeId} {ver : CommitId}
    (hlive : liveVersion false s.dag oldSh ch ver = true)
    (hnhr : noHumanRevertOf s.dag ch ver)
    (acts : List Act)
    (hacts : ∀ a ∈ acts, a.isNormal = true ∧ ∀ m lc, a ≠ .localRevert m lc) :
    ∃ newSh, (run {} s acts).remote.shared = some newSh ∧
      liveVersion false (run {} s acts).dag newSh ch ver = true := by
  have hgen : ∀ (xs : List Act) (st : State) (sh : CommitId),
      TrunkInv st → st.remote.shared = some sh →
      liveVersion false st.dag sh ch ver = true →
      noHumanRevertOf st.dag ch ver →
      (∀ a ∈ xs, a.isNormal = true ∧ ∀ m lc, a ≠ .localRevert m lc) →
      ∃ newSh, (run {} st xs).remote.shared = some newSh ∧
        liveVersion false (run {} st xs).dag newSh ch ver = true := by
    intro xs
    induction xs with
    | nil => intro st sh _ hsh0 hl0 _ _; exact ⟨sh, hsh0, hl0⟩
    | cons a rest ih =>
      intro st sh hts hsh0 hl0 hnhr0 halls
      have ha0 := halls a (List.Mem.head _)
      have ha : noHumanRevertAct st ch ver a := ⟨ha0.1, fun m lc h => absurd h (ha0.2 m lc)⟩
      have ⟨hnhr1, sh1, hsh1, hl1⟩ := committed_version_stays_live_step hts hsh0 hl0 hnhr0 ha
      exact ih (step {} st a) sh1 (step_trunkInv hts ha0.1) hsh1 hl1 hnhr1
        (fun x hx => halls x (List.Mem.tail _ hx))
  exact hgen acts s oldSh (reach_trunkInv hr) hsh hlive hnhr hacts

end Multi
