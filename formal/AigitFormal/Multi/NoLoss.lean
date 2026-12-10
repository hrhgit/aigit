import AigitFormal.Multi.ReenqueueAux

/-!
# Multi-machine protocol: Property 3 (`落地不丢`)

Proves:
* `local_landing_stays_in_history`: every landing commit created by `m` stays reachable from
  `m.main` forever (and hence enters `remote.shared` once `m` converges).
* `commit_live_or_reverted` & `landing_live_or_reverted`: for any landing commit `L` of `(ch, ver)`
  reachable from `tip`, either `liveVersion false d tip ch ver = true` or a revert commit of
  `(ch, ver)` is reachable from `tip`.
* `sync_revert_reenqueued_on_converged`: on a converged machine, `doSyncReenqueueReverted`
  guarantees every eligible own sync-marked revert either is already live-landed or has a
  `ReqRecord` recorded in `reqLog` at or after the revert's first-parent entry commit.
-/

namespace Multi

/-- A landing commit created by machine `m` remains in `m.main`'s history forever under
`Act.isNormal` (and hence in `remote.shared` once `m` converges to `remote.shared`). -/
theorem local_landing_stays_in_history {s : State}
    (hr : Reach {} (fun a => a.isNormal = true) s)
    {L : CommitId} {ch : ChangeId} {ver : CommitId} {m : MachineId}
    (hland : isLandKind s.dag L ch ver m) :
    isAncestor s.dag L (s.machines m).main = true :=
  (reach_trunkInv hr).landCreatorMain L ch ver m hland

/-- Commit-level dichotomy: any landing commit `L` reachable from `tip` is either still
`isCommitLive` or has a direct revert commit reachable from `tip`. -/
theorem commit_live_or_reverted {d : Dag} {tip L : CommitId}
    (hanc : isAncestor d L tip = true) :
    isCommitLive d tip L = true ∨ ∃ r ∈ reachSet d tip, commitRevertTarget d r = some L := by
  unfold isCommitLive
  cases h : (reachSet d tip).any (fun r => commitRevertTarget d r == some L) with
  | false => left; simp [hanc]
  | true =>
    right
    rw [List.any_eq_true] at h
    rcases h with ⟨r, hrMem, hrt⟩
    exact ⟨r, hrMem, beq_iff_eq.mp hrt⟩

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
from `tip`, either `liveVersion false d tip ch ver = true` OR there is a revert commit of
`(ch, ver)` reachable from `tip`. -/
theorem landing_live_or_reverted {d : Dag} (hwf : DagWf d) {tip L : CommitId}
    {ch : ChangeId} {ver : CommitId}
    (hanc : isAncestor d L tip = true)
    (hland : commitLanding d L = some (ch, ver)) :
    liveVersion false d tip ch ver = true ∨
    ∃ r ∈ reachSet d tip, commitRevertVersion d r = some (ch, ver) := by
  by_cases hlive : liveVersion false d tip ch ver = true
  · exact Or.inl hlive
  · right
    have hfold : ∀ (xs : List CommitId) (st : Option CommitId × Bool),
        (∀ c ∈ xs, isAncestor d c tip = true) →
        (∀ p, st.1 = some p → isAncestor d L p = false) →
        (∃ c ∈ xs, isAncestor d L c = true) →
        (xs.foldl (liveVersionStep false d ch ver) st).2 = false →
        ∃ r ∈ reachSet d tip, commitRevertVersion d r = some (ch, ver) := by
      intro xs
      induction xs with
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
            rcases hc0 with rfl | hrest
            · exact absurd rfl hne
            · exact hrest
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
              rw [List.mem_filter]
              exact ⟨(mem_reachSet hwf).mpr hLcur, by rw [hnot prev hst1]; rfl⟩
          cases hstepLive : (liveVersionStep false d ch ver st cur).2 with
          | false =>
            unfold liveVersionStep at hstepLive
            dsimp only at hstepLive
            have hnetFalse : ((stepNewCommits d st.1 cur).any fun l =>
                commitLanding d l == some (ch, ver) &&
                !(stepNewCommits d st.1 cur).any (fun r =>
                  commitRevertTarget d r == some l ||
                  (commitRevertVersion d r == some (ch, ver) && isAncestor d l r))) = false := by
              cases h0 : (stepNewCommits d st.1 cur).any fun l =>
                  commitLanding d l == some (ch, ver) &&
                  !(stepNewCommits d st.1 cur).any (fun r =>
                    commitRevertTarget d r == some l ||
                    (commitRevertVersion d r == some (ch, ver) && isAncestor d l r))
              · rfl
              · rw [h0] at hstepLive; simp at hstepLive
            have hLcond : (commitLanding d L == some (ch, ver) &&
                !(stepNewCommits d st.1 cur).any (fun r =>
                  commitRevertTarget d r == some L ||
                  (commitRevertVersion d r == some (ch, ver) && isAncestor d L r))) = false := by
              cases h0 : (commitLanding d L == some (ch, ver) &&
                  !(stepNewCommits d st.1 cur).any (fun r =>
                    commitRevertTarget d r == some L ||
                    (commitRevertVersion d r == some (ch, ver) && isAncestor d L r)))
              · rfl
              · exfalso
                have htrue : ((stepNewCommits d st.1 cur).any fun l =>
                    commitLanding d l == some (ch, ver) &&
                    !(stepNewCommits d st.1 cur).any (fun r =>
                      commitRevertTarget d r == some l ||
                      (commitRevertVersion d r == some (ch, ver) && isAncestor d l r))) = true :=
                  List.any_eq_true.mpr ⟨L, hLinNew, h0⟩
                rw [htrue] at hnetFalse; cases hnetFalse
            rw [hland, beq_self_eq_true, Bool.true_and, Bool.not_eq_false'] at hLcond
            rw [List.any_eq_true] at hLcond
            rcases hLcond with ⟨r, hrNew, hrCond⟩
            refine ⟨r, stepNewCommits_subset_reachSet hwf hcurTip hrNew, ?_⟩
            rw [Bool.or_eq_true] at hrCond
            rcases hrCond with hrt | hrv
            · unfold commitRevertVersion; rw [beq_iff_eq.mp hrt]; exact hland
            · rw [Bool.and_eq_true] at hrv; exact beq_iff_eq.mp hrv.1
          | true =>
            have hflip : ∀ (ys : List CommitId) (st0 : Option CommitId × Bool),
                (∀ c ∈ ys, isAncestor d c tip = true) →
                st0.2 = true →
                (ys.foldl (liveVersionStep false d ch ver) st0).2 = false →
                ∃ r ∈ reachSet d tip, commitRevertVersion d r = some (ch, ver) := by
              intro ys
              induction ys with
              | nil => intro st0 _ ht hf; simp only [List.foldl_nil] at hf; rw [ht] at hf; cases hf
              | cons y yrest ihy =>
                intro st0 hys ht hf
                simp only [List.foldl_cons] at hf
                cases h1 : (liveVersionStep false d ch ver st0 y).2 with
                | true => exact ihy _ (fun x hx => hys x (List.Mem.tail _ hx)) h1 hf
                | false =>
                  unfold liveVersionStep at h1
                  simp only [Bool.false_eq_true, ↓reduceIte, ht] at h1
                  split at h1
                  · cases h1
                  · split at h1
                    · rename_i hrev
                      rw [List.any_eq_true] at hrev
                      rcases hrev with ⟨r, hrNew, hrc⟩
                      cases hrt : commitRevertTarget d r with
                      | none => rw [hrt] at hrc; cases hrc
                      | some t =>
                        rw [hrt] at hrc; rw [Bool.and_eq_true] at hrc
                        refine ⟨r, stepNewCommits_subset_reachSet hwf (hys y (List.Mem.head _)) hrNew, ?_⟩
                        unfold commitRevertVersion; rw [hrt]; exact beq_iff_eq.mp hrc.1
                    · cases h1
            exact hflip rest (liveVersionStep false d ch ver st cur)
              (fun x hx => hxs x (List.Mem.tail _ hx)) hstepLive hfin
    have hfalse : liveVersion false d tip ch ver = false := by
      cases h0 : liveVersion false d tip ch ver
      · rfl
      · exact absurd h0 hlive
    exact hfold (firstParentChain d tip) (none, false)
      (fun c hc => firstParentChain_mem_isAncestor hwf hc)
      (fun _ h => by cases h)
      ⟨tip, firstParentChain_self_mem d tip, hanc⟩
      hfalse

/-- **Property 3 (`落地不丢`, re-enqueue guarantee)**: On a converged machine `m`, running
`doSyncReenqueueReverted {} s m` ensures that every own sync-marked revert `r` in shared trunk
(whose landing is `(ch, ver)` with valid version metadata) ends up with either `(ch, ver)`
live-landed, a `ReqRecord` for `ver` at some `mainAt` descending from `r`'s first-parent entry
commit, or `ver` no longer eligible at re-enqueue time (unknown, closed, or superseded). -/
theorem sync_revert_reenqueued_on_converged {s : State} (hi : FullBasicInv {} s)
    {m : MachineId} {sh r targetL : CommitId} {ch : ChangeId} {ver : CommitId}
    {vs : Nat} {ow : MachineId} {base : CommitId}
    (hnotf : (s.machines m).forgotten = false)
    (hls : (s.machines m).sync.lastShared = some sh)
    (hmain : (s.machines m).main = sh)
    (hsr : commitSyncRevertInfo s.dag r = some (targetL, m))
    (hrAnc : isAncestor s.dag r sh = true)
    (hland : commitLanding s.dag targetL = some (ch, ver))
    (hverInfo : commitVersionInfo s.dag ver = some (ch, vs, ow, base)) :
    ∃ entryC, entryCommitOnFirstParent s.dag sh r = some entryC ∧
      let s' := doSyncReenqueueReverted {} s m
      (liveVersion false s'.dag (s'.machines m).main ch ver = true ∨
       (∃ req ∈ (s'.machines m).reqLog, req.ver = ver ∧ isAncestor s'.dag entryC req.mainAt = true) ∨
       (∃ st : State, isAncestor st.dag sh (st.machines m).main = true ∧
         (¬ (st.machines m).knownVersions.contains ver = true ∨
          (∀ e, findChange (st.machines m).changes ch = some e → e.closed.isSome = true) ∨
          findChange (st.machines m).changes ch = none ∨
          ∃ rRec ∈ computeLandings false st.dag (st.machines m).main (st.machines m).knownVersions,
            rRec.change = ch ∧ rRec.live = true))) := by
  have hentry : ∃ entryC, entryCommitOnFirstParent s.dag sh r = some entryC := by
    unfold entryCommitOnFirstParent
    cases hfind : (firstParentChain s.dag sh).find? (fun fp => isAncestor s.dag r fp) with
    | some ec => exact ⟨ec, rfl⟩
    | none =>
      exfalso
      exact List.find?_eq_none.mp hfind sh (firstParentChain_self_mem s.dag sh) hrAnc
  rcases hentry with ⟨entryC, hentryEq⟩
  refine ⟨entryC, hentryEq, ?_⟩
  have hentryAncSh : isAncestor s.dag entryC sh = true :=
    firstParentChain_mem_isAncestor hi.dagWf (List.mem_of_find?_eq_some hentryEq)
  have hshLt : sh < s.dag.length := hi.lastSharedLt m sh hls
  have hverLt : ver < s.dag.length := by
    unfold commitVersionInfo at hverInfo
    cases hg : s.dag[ver]? with
    | none => rw [hg] at hverInfo; cases hverInfo
    | some _ => exact (List.getElem?_eq_some_iff.mp hg).1
  have htlLt : targetL < s.dag.length := by
    have hrLt : r < s.dag.length := Nat.lt_of_le_of_lt (isAncestor_le hi.dagWf hrAnc) hshLt
    have hrt : commitRevertTarget s.dag r = some targetL := by
      unfold commitSyncRevertInfo at hsr; unfold commitRevertTarget
      cases hg : s.dag[r]? with
      | none => rw [hg] at hsr; cases hsr
      | some n =>
        rw [hg] at hsr; dsimp only at hsr ⊢
        cases hk : n.kind with
        | revert t0 sb =>
          rw [hk] at hsr; cases sb with
          | none => cases hsr
          | some _ => injection hsr with heq; injection heq with h1 _; rw [h1]
        | _ => rw [hk] at hsr; cases hsr
    exact hi.revertTargets r targetL hrLt hrt
  have hitemMem : (r, targetL, ver, entryC) ∈ pendingSyncReverts false true s.dag (some sh) sh m := by
    rw [mem_pendingSyncReverts_iff, List.mem_filterMap]
    refine ⟨r, (mem_reachSet hi.dagWf).mpr hrAnc, ?_⟩
    simp only [hsr, Bool.not_false, bne_self_eq_false, Bool.and_false, Bool.false_eq_true, ↓reduceIte,
               hland, hrAnc, hentryEq]
  unfold doSyncReenqueueReverted
  simp only [hnotf, Bool.or_false, Bool.false_eq_true, ↓reduceIte, Bool.not_false, hls, hmain]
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
    (∃ st : State, isAncestor st.dag sh (st.machines m).main = true ∧
      (¬ (st.machines m).knownVersions.contains ver = true ∨
       (∀ e, findChange (st.machines m).changes ch = some e → e.closed.isSome = true) ∨
       findChange (st.machines m).changes ch = none ∨
       ∃ rRec ∈ computeLandings false st.dag (st.machines m).main (st.machines m).knownVersions,
         rRec.change = ch ∧ rRec.live = true))
  have hstepMono : ∀ (acc : State) (it : CommitId × CommitId × CommitId × CommitId),
      FullBasicInv {} acc →
      FullBasicInv {} (stepFn acc it) ∧
      DagPrefix acc.dag (stepFn acc it).dag ∧
      isAncestor (stepFn acc it).dag (acc.machines m).main ((stepFn acc it).machines m).main = true ∧
      (∀ req ∈ (acc.machines m).reqLog, req ∈ ((stepFn acc it).machines m).reqLog) := by
    intro acc it hacc
    dsimp only [stepFn]
    by_cases hc : ((match commitLanding acc.dag it.2.1 with
        | some (ch0, _) => liveVersion false acc.dag (acc.machines m).main ch0 it.2.2.1
        | none => false) ||
        (acc.machines m).reqLog.any (fun r0 => r0.ver == it.2.2.1 && isAncestor acc.dag it.2.2.2 r0.mainAt)) = true
    · simp only [hc, ↓reduceIte]
      exact ⟨hacc, DagPrefix.refl _, isAncestor_refl acc.dag _, fun _ h => h⟩
    · simp only [hc]
      exact ⟨kernelLandVersion_fullBasicInv hacc m it.2.2.1,
             kernelLandVersion_dagPrefix {} acc m it.2.2.1,
             kernelLandVersion_main_mono hacc m it.2.2.1,
             fun _ h => kernelLandVersion_reqLog_mono {} acc m it.2.2.1 h⟩
  have hgoodMono : ∀ (acc : State) (it : CommitId × CommitId × CommitId × CommitId),
      FullBasicInv {} acc → Good acc → Good (stepFn acc it) := by
    intro acc it hacc hg
    rcases hg with h1 | ⟨req, hreq, hrv, hra⟩ | h3
    · left; dsimp only [stepFn]
      by_cases hc : ((match commitLanding acc.dag it.2.1 with
          | some (ch0, _) => liveVersion false acc.dag (acc.machines m).main ch0 it.2.2.1
          | none => false) ||
          (acc.machines m).reqLog.any (fun r0 => r0.ver == it.2.2.1 && isAncestor acc.dag it.2.2.2 r0.mainAt)) = true
      · simp only [hc, ↓reduceIte]; exact h1
      · simp only [hc]; exact kernelLandVersion_keeps_live hacc m it.2.2.1 h1
    · right; left
      have ⟨_, hp, _, hreqM⟩ := hstepMono acc it hacc
      exact ⟨req, hreqM req hreq, hrv, isAncestor_mono_prefix hacc.dagWf hp hra⟩
    · exact Or.inr (Or.inr h3)
  have hgoodAtItem : ∀ (acc : State), FullBasicInv {} acc → DagPrefix s.dag acc.dag →
      isAncestor acc.dag sh (acc.machines m).main = true →
      Good (stepFn acc (r, targetL, ver, entryC)) := by
    intro acc hacc hpAcc hshMain
    have hlandAcc : commitLanding acc.dag targetL = some (ch, ver) := by
      rw [commitLanding_prefix hpAcc htlLt]; exact hland
    have hverAcc : commitVersionInfo acc.dag ver = some (ch, vs, ow, base) := by
      rw [commitVersionInfo_prefix hpAcc hverLt]; exact hverInfo
    have hentryAcc : isAncestor acc.dag entryC (acc.machines m).main = true :=
      isAncestor_trans hacc.dagWf (isAncestor_mono_prefix hi.dagWf hpAcc hentryAncSh) hshMain
    dsimp only [stepFn]
    rw [hlandAcc]
    by_cases hskip : (liveVersion false acc.dag (acc.machines m).main ch ver ||
        (acc.machines m).reqLog.any (fun r0 => r0.ver == ver && isAncestor acc.dag entryC r0.mainAt)) = true
    · simp only [hskip]
      rw [Bool.or_eq_true] at hskip
      rcases hskip with hlv | hask
      · exact Or.inl hlv
      · right; left
        rw [List.any_eq_true] at hask
        rcases hask with ⟨req, hreq, hc⟩
        rw [Bool.and_eq_true] at hc
        exact ⟨req, hreq, beq_iff_eq.mp hc.1, hc.2⟩
    · simp only [hskip]
      by_cases hkv : (acc.machines m).knownVersions.contains ver = true
      · cases hfc : findChange (acc.machines m).changes ch with
        | none => exact Or.inr (Or.inr ⟨acc, hshMain, Or.inr (Or.inr (Or.inl hfc))⟩)
        | some e =>
          cases hcl : e.closed with
          | some _ =>
            refine Or.inr (Or.inr ⟨acc, hshMain, Or.inr (Or.inl ?_)⟩)
            intro e' he'; rw [hfc] at he'; injection he' with heq; subst heq; simp [hcl]
          | none =>
            cases hnew : ((computeLandings false acc.dag (acc.machines m).main (acc.machines m).knownVersions).any fun rRec =>
                rRec.change == ch && rRec.live &&
                match commitVersionInfo acc.dag rRec.ver with
                | some (_, rSeq, _, _) => decide (vs < rSeq)
                | none => false) with
            | true =>
              rw [List.any_eq_true] at hnew
              rcases hnew with ⟨rRec, hrMem, hrCond⟩
              rw [Bool.and_eq_true, Bool.and_eq_true] at hrCond
              exact Or.inr (Or.inr ⟨acc, hshMain, Or.inr (Or.inr (Or.inr ⟨rRec, hrMem, beq_iff_eq.mp hrCond.1.1, hrCond.1.2⟩))⟩)
            | false =>
              rcases kernelLandVersion_records_req hkv hverAcc hfc hcl hnew with hlv | ⟨req, hreq, hrv, hrm⟩
              · exact Or.inl (kernelLandVersion_keeps_live hacc m ver hlv)
              · right; left
                have hp1 := kernelLandVersion_dagPrefix {} acc m ver
                exact ⟨req, hreq, hrv, by rw [hrm]; exact isAncestor_mono_prefix hacc.dagWf hp1 hentryAcc⟩
      · exact Or.inr (Or.inr ⟨acc, hshMain, Or.inl hkv⟩)
  have hfold : ∀ (rs : List (CommitId × CommitId × CommitId × CommitId)) (acc : State),
      FullBasicInv {} acc → DagPrefix s.dag acc.dag →
      isAncestor acc.dag sh (acc.machines m).main = true →
      ((r, targetL, ver, entryC) ∈ rs ∨ Good acc) →
      Good (rs.foldl stepFn acc) := by
    intro rs
    induction rs with
    | nil =>
      intro acc _ _ _ h
      rcases h with hmem | hg
      · cases hmem
      · exact hg
    | cons it rest ih =>
      intro acc hacc hpAcc hshMain h
      simp only [List.foldl_cons]
      have ⟨hacc1, hp1, hmain1, _⟩ := hstepMono acc it hacc
      have hpAcc1 := DagPrefix.trans hpAcc hp1
      have hshMain1 : isAncestor (stepFn acc it).dag sh ((stepFn acc it).machines m).main = true :=
        isAncestor_trans hacc1.dagWf (isAncestor_mono_prefix hacc.dagWf hp1 hshMain) hmain1
      apply ih (stepFn acc it) hacc1 hpAcc1 hshMain1
      rcases h with hmem | hg
      · simp only [List.mem_cons] at hmem
        rcases hmem with heq | hrest
        · right; rw [← heq]; exact hgoodAtItem acc hacc hpAcc hshMain
        · left; exact hrest
      · right; exact hgoodMono acc it hacc hg
  exact hfold (pendingSyncReverts false true s.dag (some sh) sh m) s hi (DagPrefix.refl _)
    (by rw [hmain]; exact isAncestor_refl s.dag sh) (Or.inl hitemMem)

end Multi
