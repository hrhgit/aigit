import AigitFormal.Multi.ReenqueueAux

/-!
# Multi-machine protocol: Property 3 (`落地不丢`, F-17 strengthened)

Proves:
* `local_landing_stays_in_history`: every landing commit created by `m` stays reachable from
  `m.main` forever (and hence enters `remote.shared` once `m` converges).
* `commit_live_or_reverted` & `landing_live_or_reverted`: for any landing commit `L` of `(ch, ver)`
  reachable from `tip`, either `liveVersion false d tip ch ver = true` or a revert/rollback commit
  targeting `(ch, ver)` is reachable from `tip`.
* `sync_revert_reenqueued_on_converged` (F-17 fixed!): on a machine whose `main` includes `sh`,
  running `doSyncReenqueueReverted {} s m` ensures strictly in the **post-step state `s'`** (with
  no unconstrained existential `st`!) that every eligible own sync-marked rollback/revert ends up
  either live-landed, recorded in `s'.machines m`'s `reqLog` at or after the entry commit, or
  superseded by a strictly newer live version of `ch` in `s'`.
-/

namespace Multi

/-- A landing commit created by machine `m` remains in `m.main`'s history forever under
`Act.isNormal`. -/
theorem local_landing_stays_in_history {s : State}
    (hr : Reach {} (fun a => a.isNormal = true) s)
    {L : CommitId} {ch : ChangeId} {ver : CommitId} {m : MachineId}
    (hland : isLandKind s.dag L ch ver m) :
    isAncestor s.dag L (s.machines m).main = true :=
  (reach_trunkInv hr).landCreatorMain L ch ver m hland

/-- Commit-level dichotomy: any landing commit `L` reachable from `tip` is either still
`isCommitLive` or has a revert/rollback commit targeting `L` reachable from `tip`. -/
theorem commit_live_or_reverted {d : Dag} {tip L : CommitId}
    (hanc : isAncestor d L tip = true) :
    isCommitLive d tip L = true ∨ ∃ r ∈ reachSet d tip, L ∈ commitRevertTargets d r := by
  unfold isCommitLive
  cases h : (reachSet d tip).any (fun r => (commitRevertTargets d r).contains L) with
  | false => left; simp [hanc]
  | true =>
    right
    rw [List.any_eq_true] at h
    rcases h with ⟨r, hrMem, hrt⟩
    exact ⟨r, hrMem, List.contains_iff_mem.mp hrt⟩

private theorem stepNewCommits_subset_reachSet {d : Dag} (hwf : DagWf d)
    {prev? : Option CommitId} {cur tip x : CommitId}
    (hcur : isAncestor d cur tip = true)
    (hx : x ∈ stepNewCommits d prev? cur) : x ∈ reachSet d tip := by
  have hxCur : isAncestor d x cur = true := by
    unfold stepNewCommits at hx
    cases prev? with
    | none => exact (mem_reachSet hwf).mp hx
    | some _ => rw [List.mem_filter] at hx; exact (mem_reachSet hwf).mp hx.1
  exact (mem_reachSet hwf).mpr (isAncestor_trans hwf hxCur hcur)

/-- Version-level dichotomy (`落地不丢`): for any landing commit `L` of `(ch, ver)` reachable
from `tip`, either `liveVersion false d tip ch ver = true` OR there is a revert/rollback commit
in `reachSet d tip` targeting a landing of `(ch, ver)`. -/
theorem landing_live_or_reverted {d : Dag} (hwf : DagWf d) {tip L : CommitId}
    {ch : ChangeId} {ver : CommitId}
    (hanc : isAncestor d L tip = true)
    (hland : commitLanding d L = some (ch, ver)) :
    liveVersion false d tip ch ver = true ∨
    ∃ r ∈ reachSet d tip, ∃ t ∈ commitRevertTargets d r, commitLanding d t = some (ch, ver) := by
  by_cases hlive : liveVersion false d tip ch ver = true
  · exact Or.inl hlive
  · right
    have hfold : ∀ (xs : List CommitId) (st : Option CommitId × Bool),
        (∀ c ∈ xs, isAncestor d c tip = true) →
        (∀ p, st.1 = some p → isAncestor d L p = false) →
        (∃ c ∈ xs, isAncestor d L c = true) →
        (xs.foldl (liveVersionStep false d ch ver) st).2 = false →
        ∃ r ∈ reachSet d tip, ∃ t ∈ commitRevertTargets d r, commitLanding d t = some (ch, ver) := by
      intro xs; induction xs with
      | nil => intro _ _ _ ⟨_, h, _⟩ _; cases h
      | cons cur rest ih =>
        intro st hxs hnot ⟨c0, hc0, hLc0⟩ hfin
        simp only [List.foldl_cons] at hfin
        have hcurTip : isAncestor d cur tip = true := hxs cur (List.Mem.head _)
        cases hLcur : isAncestor d L cur with
        | false =>
          have hne : c0 ≠ cur := by intro h; subst h; rw [hLcur] at hLc0; cases hLc0
          have hc0Rest : c0 ∈ rest := by
            simp only [List.mem_cons] at hc0
            rcases hc0 with rfl | hrest; exact absurd rfl hne; exact hrest
          exact ih (liveVersionStep false d ch ver st cur)
            (fun x hx => hxs x (List.Mem.tail _ hx))
            (fun p hp => by simp [liveVersionStep] at hp; subst hp; exact hLcur)
            ⟨c0, hc0Rest, hLc0⟩ hfin
        | true =>
          have hLinNew : L ∈ stepNewCommits d st.1 cur := by
            unfold stepNewCommits
            cases hst1 : st.1 with
            | none => exact (mem_reachSet hwf).mpr hLcur
            | some prev =>
              rw [List.mem_filter]; exact ⟨(mem_reachSet hwf).mpr hLcur, by rw [hnot prev hst1]; rfl⟩
          cases hstepLive : (liveVersionStep false d ch ver st cur).2 with
          | false =>
            unfold liveVersionStep at hstepLive; dsimp only at hstepLive
            have hnetFalse : ((stepNewCommits d st.1 cur).any fun l =>
                commitLanding d l == some (ch, ver) &&
                !(stepNewCommits d st.1 cur).any (fun r =>
                  (commitRevertTargets d r).any fun t =>
                    validBatchRevertTarget d st.1 (stepNewCommits d st.1 cur) ch ver t &&
                      (t == l || isAncestor d l r))) = false := by
              cases h0 : (stepNewCommits d st.1 cur).any fun l =>
                  commitLanding d l == some (ch, ver) &&
                  !(stepNewCommits d st.1 cur).any (fun r =>
                    (commitRevertTargets d r).any fun t =>
                      validBatchRevertTarget d st.1 (stepNewCommits d st.1 cur) ch ver t &&
                        (t == l || isAncestor d l r))
              · rfl
              · rw [h0] at hstepLive; simp at hstepLive
            have hLcond : (commitLanding d L == some (ch, ver) &&
                !(stepNewCommits d st.1 cur).any (fun r =>
                  (commitRevertTargets d r).any fun t =>
                    validBatchRevertTarget d st.1 (stepNewCommits d st.1 cur) ch ver t &&
                      (t == L || isAncestor d L r))) = false := by
              cases h0 : (commitLanding d L == some (ch, ver) &&
                  !(stepNewCommits d st.1 cur).any (fun r =>
                    (commitRevertTargets d r).any fun t =>
                      validBatchRevertTarget d st.1 (stepNewCommits d st.1 cur) ch ver t &&
                        (t == L || isAncestor d L r)))
              · rfl
              · exfalso
                have htrue : ((stepNewCommits d st.1 cur).any fun l =>
                    commitLanding d l == some (ch, ver) &&
                    !(stepNewCommits d st.1 cur).any (fun r =>
                      (commitRevertTargets d r).any fun t =>
                        validBatchRevertTarget d st.1 (stepNewCommits d st.1 cur) ch ver t &&
                          (t == l || isAncestor d l r))) = true :=
                  List.any_eq_true.mpr ⟨L, hLinNew, h0⟩
                rw [htrue] at hnetFalse; cases hnetFalse
            rw [hland, beq_self_eq_true, Bool.true_and, Bool.not_eq_false'] at hLcond
            rw [List.any_eq_true] at hLcond
            rcases hLcond with ⟨r, hrNew, hrCond⟩
            rw [List.any_eq_true] at hrCond
            rcases hrCond with ⟨t, htMem, htCond⟩
            refine ⟨r, stepNewCommits_subset_reachSet hwf hcurTip hrNew, t, htMem, ?_⟩
            rw [Bool.and_eq_true] at htCond
            unfold validBatchRevertTarget at htCond
            rw [Bool.and_eq_true] at htCond; exact beq_iff_eq.mp htCond.1.1
          | true =>
            have hflip : ∀ (ys : List CommitId) (st0 : Option CommitId × Bool),
                (∀ c ∈ ys, isAncestor d c tip = true) →
                st0.2 = true →
                (ys.foldl (liveVersionStep false d ch ver) st0).2 = false →
                ∃ r ∈ reachSet d tip, ∃ t ∈ commitRevertTargets d r, commitLanding d t = some (ch, ver) := by
              intro ys; induction ys with
              | nil => intro st0 _ ht hf; simp only [List.foldl_nil] at hf; rw [ht] at hf; cases hf
              | cons y yrest ihy =>
                intro st0 hys ht hf; simp only [List.foldl_cons] at hf
                cases h1 : (liveVersionStep false d ch ver st0 y).2 with
                | true => exact ihy _ (fun x hx => hys x (List.Mem.tail _ hx)) h1 hf
                | false =>
                  unfold liveVersionStep at h1
                  simp only [Bool.false_eq_true, ↓reduceIte, ht] at h1
                  split at h1; · cases h1
                  split at h1
                  · rename_i hrev
                    rw [List.any_eq_true] at hrev
                    rcases hrev with ⟨r, hrNew, hrc⟩
                    rw [List.any_eq_true] at hrc
                    rcases hrc with ⟨t, htMem, htCond⟩
                    rw [Bool.and_eq_true, Bool.and_eq_true] at htCond
                    exact ⟨r, stepNewCommits_subset_reachSet hwf (hys y (List.Mem.head _)) hrNew,
                           t, htMem, beq_iff_eq.mp htCond.1.1⟩
                  · cases h1
            exact hflip rest (liveVersionStep false d ch ver st cur)
              (fun x hx => hxs x (List.Mem.tail _ hx)) hstepLive hfin
    have hfalse : liveVersion false d tip ch ver = false := by
      cases h0 : liveVersion false d tip ch ver; rfl; exact absurd h0 hlive
    exact hfold (firstParentChain d tip) (none, false)
      (fun c hc => firstParentChain_mem_isAncestor hwf hc)
      (fun _ h => by cases h) ⟨tip, firstParentChain_self_mem d tip, hanc⟩ hfalse

/-- **Property 3 (`落地不丢`, F-17 strengthened re-enqueue guarantee)**: On any machine `m` whose
`main` already includes `sh` (`isAncestor s.dag sh m.main = true`), running
`doSyncReenqueueReverted {} s m` ensures strictly in the **post-step state `s'`** that every
eligible own sync-marked rollback/revert `r` of `(ch, ver)` ends up with:
1. `(ch, ver)` live-landed on `s'.machines m`'s `main`, OR
2. a `ReqRecord` for `ver` in `s'.machines m`'s `reqLog` at or after `r`'s entry commit, OR
3. a strictly newer version `v2` (`vs < rSeq`) of `ch` already live-landed on `s'.machines m`'s
   `main`.
Replacing re-enqueue by a no-op breaks this theorem (`Witnesses.lean`). -/
theorem sync_revert_reenqueued_on_converged {s : State} (hi : FullBasicInv {} s)
    {m : MachineId} {sh r targetL : CommitId} {ts : List CommitId} {ch : ChangeId} {ver : CommitId}
    {vs : Nat} {ow : MachineId} {base : CommitId} {e : ChangeEntry}
    (hnotf : (s.machines m).forgotten = false)
    (hnotd : (s.machines m).dupMachine = false)
    (hls : (s.machines m).sync.lastShared = some sh)
    (hcaught : isAncestor s.dag sh (s.machines m).main = true)
    (hsr : commitSyncRevertTargets s.dag r = some (ts, m))
    (htMem : targetL ∈ ts)
    (hrAnc : isAncestor s.dag r sh = true)
    (hland : commitLanding s.dag targetL = some (ch, ver))
    (hverInfo : commitVersionInfo s.dag ver = some (ch, vs, ow, base))
    (hkv : ver ∈ (s.machines m).knownVersions)
    (hfc : findChange (s.machines m).changes ch = some e)
    (hopen : e.closed = none) :
    ∃ entryC, entryCommitOnFirstParent s.dag (s.machines m).main r = some entryC ∧
      let s' := doSyncReenqueueReverted {} s m
      liveVersion false s'.dag (s'.machines m).main ch ver = true ∨
      (∃ req ∈ (s'.machines m).reqLog, req.ver = ver ∧ isAncestor s'.dag entryC req.mainAt = true) ∨
      (∃ v2 ∈ (s'.machines m).knownVersions,
        liveVersion false s'.dag (s'.machines m).main ch v2 = true ∧
        ∃ rSeq ow' b', commitVersionInfo s'.dag v2 = some (ch, rSeq, ow', b') ∧ vs < rSeq) := by
  have hrMain : isAncestor s.dag r (s.machines m).main = true :=
    isAncestor_trans hi.dagWf hrAnc hcaught
  have hentry : ∃ entryC, entryCommitOnFirstParent s.dag (s.machines m).main r = some entryC := by
    unfold entryCommitOnFirstParent
    cases hfind : (firstParentChain s.dag (s.machines m).main).find? (fun fp => isAncestor s.dag r fp) with
    | some ec => exact ⟨ec, rfl⟩
    | none =>
      exfalso
      exact List.find?_eq_none.mp hfind (s.machines m).main (firstParentChain_self_mem _ _) hrMain
  rcases hentry with ⟨entryC, hentryEq⟩
  refine ⟨entryC, hentryEq, ?_⟩
  have hentryAncMain : isAncestor s.dag entryC (s.machines m).main = true :=
    firstParentChain_mem_isAncestor hi.dagWf (List.mem_of_find?_eq_some hentryEq)
  have hshLt : sh < s.dag.length := hi.lastSharedLt m sh hls
  have hverLt : ver < s.dag.length := hi.knownVerLt m ver hkv
  have htlLt : targetL < s.dag.length := by
    have hrLt : r < s.dag.length := Nat.lt_of_le_of_lt (isAncestor_le hi.dagWf hrAnc) hshLt
    have hrt : targetL ∈ commitRevertTargets s.dag r := by
      unfold commitSyncRevertTargets at hsr; unfold commitRevertTargets
      cases hg : s.dag[r]? with
      | none => rw [hg] at hsr; cases hsr
      | some n =>
        rw [hg] at hsr; dsimp only at hsr ⊢
        cases hk : n.kind with
        | revert t0 sb =>
          rw [hk] at hsr; cases sb with
          | none => cases hsr
          | some _ => injection hsr with h1; injection h1 with hts _; dsimp only; rw [hts]; exact htMem
        | rollback _ rs sb =>
          rw [hk] at hsr; cases sb with
          | none => cases hsr
          | some _ => injection hsr with h1; injection h1 with hts _; dsimp only; rw [hts]; exact htMem
        | _ => rw [hk] at hsr; cases hsr
    exact hi.revertTargets r targetL hrLt hrt
  have hitemMem : (r, targetL, ver, entryC) ∈
      pendingSyncReverts false true true s.dag (some sh) (s.machines m).main m := by
    rw [mem_pendingSyncReverts_iff]
    refine ⟨hcaught, ?_⟩
    rw [List.mem_flatMap]
    refine ⟨r, (mem_reachSet hi.dagWf).mpr hrMain, ?_⟩
    rw [hsr]; dsimp only
    simp only [Bool.not_false, bne_self_eq_false, Bool.and_false, Bool.false_eq_true, ↓reduceIte]
    rw [List.mem_filterMap]
    refine ⟨targetL, htMem, ?_⟩
    simp only [hland, hrAnc, hentryEq, ↓reduceIte]
  unfold doSyncReenqueueReverted
  simp only [hnotf, hnotd, Bool.or_false, Bool.false_eq_true, ↓reduceIte, Bool.not_false, Bool.and_self, hls]
  let stepFn (acc : State) (it : CommitId × CommitId × CommitId × CommitId) : State :=
    let mcur := acc.machines m
    let alreadyLive := match commitLanding acc.dag it.2.1 with
      | some (ch0, _) => liveVersion false acc.dag mcur.main ch0 it.2.2.1
      | none          => false
    let alreadyAsked := mcur.reqLog.any (fun r0 => r0.ver == it.2.2.1 && isAncestor acc.dag it.2.2.2 r0.mainAt)
    if alreadyLive || alreadyAsked then acc
    else kernelLandVersion {} acc m it.2.2.1
  let Good (acc : State) : Prop :=
    liveVersion false acc.dag (acc.machines m).main ch ver = true ∨
    (∃ req ∈ (acc.machines m).reqLog, req.ver = ver ∧ isAncestor acc.dag entryC req.mainAt = true) ∨
    (∃ v2 ∈ (acc.machines m).knownVersions,
      liveVersion false acc.dag (acc.machines m).main ch v2 = true ∧
      ∃ rSeq ow' b', commitVersionInfo acc.dag v2 = some (ch, rSeq, ow', b') ∧ vs < rSeq)
  have hstepMono : ∀ (acc : State) (it : CommitId × CommitId × CommitId × CommitId),
      FullBasicInv {} acc →
      FullBasicInv {} (stepFn acc it) ∧
      DagPrefix acc.dag (stepFn acc it).dag ∧
      isAncestor (stepFn acc it).dag (acc.machines m).main ((stepFn acc it).machines m).main = true ∧
      ((stepFn acc it).machines m).knownVersions = (acc.machines m).knownVersions ∧
      (findChange (acc.machines m).changes ch = some e →
        findChange ((stepFn acc it).machines m).changes ch = some e) ∧
      (∀ req ∈ (acc.machines m).reqLog, req ∈ ((stepFn acc it).machines m).reqLog) := by
    intro acc it hacc; dsimp only [stepFn]
    by_cases hc : ((match commitLanding acc.dag it.2.1 with
        | some (ch0, _) => liveVersion false acc.dag (acc.machines m).main ch0 it.2.2.1
        | none => false) ||
        (acc.machines m).reqLog.any (fun r0 => r0.ver == it.2.2.1 && isAncestor acc.dag it.2.2.2 r0.mainAt)) = true
    · simp only [hc, ↓reduceIte]
      exact ⟨hacc, DagPrefix.refl _, isAncestor_refl acc.dag _, trivial, (fun h => h), (fun _ h => h)⟩
    · simp only [hc, Bool.false_eq_true, ↓reduceIte]
      exact ⟨kernelLandVersion_fullBasicInv hacc m it.2.2.1,
             kernelLandVersion_dagPrefix {} acc m it.2.2.1,
             kernelLandVersion_main_mono hacc m it.2.2.1,
             kernelLandVersion_knownVersions_eq {} acc m it.2.2.1,
             (fun h => kernelLandVersion_preserves_open {} acc m it.2.2.1 h hopen),
             (fun _ h => kernelLandVersion_reqLog_mono {} acc m it.2.2.1 h)⟩
  have hgoodMono : ∀ (acc : State) (it : CommitId × CommitId × CommitId × CommitId),
      FullBasicInv {} acc → Good acc → Good (stepFn acc it) := by
    intro acc it hacc hg
    have ⟨_, hp, _, hkvEq, _, hreqM⟩ := hstepMono acc it hacc
    rcases hg with h1 | ⟨req, hreq, hrv, hra⟩ | ⟨v2, hv2k, hv2l, rSeq, ow', b', hv2i, hlt⟩
    · left; dsimp only [stepFn]
      by_cases hc : ((match commitLanding acc.dag it.2.1 with
          | some (ch0, _) => liveVersion false acc.dag (acc.machines m).main ch0 it.2.2.1
          | none => false) ||
          (acc.machines m).reqLog.any (fun r0 => r0.ver == it.2.2.1 && isAncestor acc.dag it.2.2.2 r0.mainAt)) = true
      · simp only [hc, ↓reduceIte]; exact h1
      · simp only [hc, Bool.false_eq_true, ↓reduceIte]; exact kernelLandVersion_keeps_live hacc m it.2.2.1 h1
    · right; left; exact ⟨req, hreqM req hreq, hrv, isAncestor_mono_prefix hacc.dagWf hp hra⟩
    · right; right
      refine ⟨v2, hkvEq.symm ▸ hv2k, ?_, rSeq, ow', b',
        by rw [commitVersionInfo_prefix hp (hacc.knownVerLt m v2 hv2k)]; exact hv2i, hlt⟩
      dsimp only [stepFn]
      by_cases hc : ((match commitLanding acc.dag it.2.1 with
          | some (ch0, _) => liveVersion false acc.dag (acc.machines m).main ch0 it.2.2.1
          | none => false) ||
          (acc.machines m).reqLog.any (fun r0 => r0.ver == it.2.2.1 && isAncestor acc.dag it.2.2.2 r0.mainAt)) = true
      · simp only [hc, ↓reduceIte]; exact hv2l
      · simp only [hc, Bool.false_eq_true, ↓reduceIte]; exact kernelLandVersion_keeps_live hacc m it.2.2.1 hv2l
  have hgoodAtItem : ∀ (acc : State), FullBasicInv {} acc → DagPrefix s.dag acc.dag →
      isAncestor acc.dag (s.machines m).main (acc.machines m).main = true →
      ver ∈ (acc.machines m).knownVersions →
      findChange (acc.machines m).changes ch = some e →
      Good (stepFn acc (r, targetL, ver, entryC)) := by
    intro acc hacc hpAcc hmMain hkvA hfcA
    have hlandAcc : commitLanding acc.dag targetL = some (ch, ver) := by
      rw [commitLanding_prefix hpAcc htlLt]; exact hland
    have hverAcc : commitVersionInfo acc.dag ver = some (ch, vs, ow, base) := by
      rw [commitVersionInfo_prefix hpAcc hverLt]; exact hverInfo
    have hentryAcc : isAncestor acc.dag entryC (acc.machines m).main = true :=
      isAncestor_trans hacc.dagWf (isAncestor_mono_prefix hi.dagWf hpAcc hentryAncMain) hmMain
    dsimp only [stepFn]; rw [hlandAcc]
    by_cases hskip : (liveVersion false acc.dag (acc.machines m).main ch ver ||
        (acc.machines m).reqLog.any (fun r0 => r0.ver == ver && isAncestor acc.dag entryC r0.mainAt)) = true
    · simp only [hskip, ↓reduceIte]
      rw [Bool.or_eq_true] at hskip
      rcases hskip with hlv | hask
      · exact Or.inl hlv
      · right; left; rw [List.any_eq_true] at hask
        rcases hask with ⟨req, hreq, hc⟩; rw [Bool.and_eq_true] at hc
        exact ⟨req, hreq, beq_iff_eq.mp hc.1, hc.2⟩
    · simp only [hskip, Bool.false_eq_true, ↓reduceIte]
      cases hnew : ((computeLandings false acc.dag (acc.machines m).main (acc.machines m).knownVersions).any fun rRec =>
          rRec.change == ch && rRec.live &&
          match commitVersionInfo acc.dag rRec.ver with
          | some (_, rSeq, _, _) => decide (vs < rSeq)
          | none => false) with
      | true =>
        rw [List.any_eq_true] at hnew
        rcases hnew with ⟨rRec, hrMem, hrCond⟩
        rw [Bool.and_eq_true, Bool.and_eq_true] at hrCond
        have hchEq : rRec.change = ch := beq_iff_eq.mp hrCond.1.1
        unfold computeLandings at hrMem; rw [List.mem_filterMap] at hrMem
        rcases hrMem with ⟨v2, hv2k, hv2res⟩
        cases hvi2 : commitVersionInfo acc.dag v2 with
        | none => rw [hvi2] at hv2res; cases hv2res
        | some info2 =>
          rcases info2 with ⟨ch2, rSeq, ow', b'⟩
          rw [hvi2] at hv2res; dsimp only at hv2res
          split at hv2res; · cases hv2res
          injection hv2res with hrEq; subst hrEq
          dsimp only at hchEq hrCond; subst hchEq
          rw [hvi2] at hrCond
          have hltSeq : vs < rSeq := of_decide_eq_true hrCond.2
          have hlive2 : liveVersion false acc.dag (acc.machines m).main ch2 v2 = true := hrCond.1.2
          have hkv2' : v2 ∈ ((kernelLandVersion {} acc m ver).machines m).knownVersions := by
            rw [kernelLandVersion_knownVersions_eq]; exact hv2k
          have hvi2' : commitVersionInfo (kernelLandVersion {} acc m ver).dag v2 = some (ch2, rSeq, ow', b') := by
            rw [commitVersionInfo_prefix (kernelLandVersion_dagPrefix {} acc m ver) (hacc.knownVerLt m v2 hv2k)]
            exact hvi2
          exact Or.inr (Or.inr ⟨v2, hkv2', kernelLandVersion_keeps_live hacc m ver hlive2, rSeq, ow', b', hvi2', hltSeq⟩)
      | false =>
        rcases kernelLandVersion_records_req (List.contains_iff_mem.mpr hkvA) hverAcc hfcA hopen hnew with hlv | ⟨req, hreq, hrv, hrm⟩
        · exact Or.inl (kernelLandVersion_keeps_live hacc m ver hlv)
        · right; left
          exact ⟨req, hreq, hrv, by rw [hrm]; exact isAncestor_mono_prefix hacc.dagWf (kernelLandVersion_dagPrefix {} acc m ver) hentryAcc⟩
  have hfold : ∀ (rs : List (CommitId × CommitId × CommitId × CommitId)) (acc : State),
      FullBasicInv {} acc → DagPrefix s.dag acc.dag →
      isAncestor acc.dag (s.machines m).main (acc.machines m).main = true →
      ver ∈ (acc.machines m).knownVersions →
      findChange (acc.machines m).changes ch = some e →
      ((r, targetL, ver, entryC) ∈ rs ∨ Good acc) →
      Good (rs.foldl stepFn acc) := by
    intro rs; induction rs with
    | nil => intro acc _ _ _ _ _ h; rcases h with hmem | hg; cases hmem; exact hg
    | cons it rest ih =>
      intro acc hacc hpAcc hmMain hkvA hfcA h; simp only [List.foldl_cons]
      have ⟨hacc1, hp1, hmain1, hkvEq1, hfc1, _⟩ := hstepMono acc it hacc
      apply ih (stepFn acc it) hacc1 (DagPrefix.trans hpAcc hp1)
        (isAncestor_trans hacc1.dagWf (isAncestor_mono_prefix hacc.dagWf hp1 hmMain) hmain1)
        (hkvEq1.symm ▸ hkvA) (hfc1 hfcA)
      rcases h with hmem | hg
      · simp only [List.mem_cons] at hmem
        rcases hmem with heq | hrest
        · right; rw [← heq]; exact hgoodAtItem acc hacc hpAcc hmMain hkvA hfcA
        · left; exact hrest
      · right; exact hgoodMono acc it hacc hg
  exact hfold (pendingSyncReverts false true true s.dag (some sh) (s.machines m).main m) s hi
    (DagPrefix.refl _) (isAncestor_refl s.dag _) hkv hfc (Or.inl hitemMem)

end Multi
