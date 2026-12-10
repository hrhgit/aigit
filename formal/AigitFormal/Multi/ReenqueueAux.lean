import AigitFormal.Multi.CommittedLive

/-!
# Multi-machine protocol: Helper lemmas for `kernelLandVersion` and re-enqueue proofs

Small monotonicity, open-change preservation, and recording lemmas used by `NoLoss.lean`
(Property 3, F-17) and `Restart.lean` (Property 5).
-/

namespace Multi

/-- Ancestry is monotonically preserved by `DagPrefix` without requiring `b < d1.length`. -/
theorem isAncestor_mono_prefix {d1 d2 : Dag} (hwf1 : DagWf d1) (hp : DagPrefix d1 d2)
    {a b : CommitId} (h : isAncestor d1 a b = true) :
    isAncestor d2 a b = true := by
  by_cases hlt : b < d1.length
  · rw [isAncestor_prefix hwf1 hp hlt]; exact h
  · have heq : a = b := by
      rcases isAncestor_cases hwf1 h with rfl | ⟨p, hp0, _⟩
      · rfl
      · unfold parentsOf at hp0
        rw [List.getElem?_eq_none (Nat.le_of_not_lt hlt)] at hp0; cases hp0
    subst heq; exact isAncestor_refl d2 a

theorem kernelLandVersion_knownVersions_eq (cfg : Cfg) (s : State) (m : MachineId)
    (ver : CommitId) :
    ((kernelLandVersion cfg s m ver).machines m).knownVersions = (s.machines m).knownVersions := by
  unfold kernelLandVersion; dsimp only
  split; · rfl
  cases commitVersionInfo s.dag ver with
  | none => rfl
  | some info =>
    dsimp only
    cases findChange (s.machines m).changes info.1 with
    | none => rfl
    | some _ =>
      dsimp only
      split; · rfl
      split; · rfl
      split; · rfl
      split; · rfl
      cases merge3Tree (treeOf s.dag info.2.2.2) (treeOf s.dag ver) (treeOf s.dag (s.machines m).main) with
      | conflict _ => dsimp only; rw [updMachine_same]
      | ok _ =>
        dsimp only
        split
        · dsimp only; rw [updMachine_same]
        · dsimp only; rw [updMachine_same]; rfl

theorem kernelLandVersion_preserves_open (cfg : Cfg) (s : State) (m : MachineId)
    (ver : CommitId) {ch : ChangeId} {e : ChangeEntry}
    (hfc : findChange (s.machines m).changes ch = some e) (hopen : e.closed = none) :
    findChange ((kernelLandVersion cfg s m ver).machines m).changes ch = some e := by
  have hrec : ∀ d (ms : MachineState),
      findChange ms.changes ch = some e → e.closed = none →
      findChange (reconcileChangesOnMain cfg d ms).changes ch = some e := by
    intro d ms hf ho
    unfold reconcileChangesOnMain findChange at hf ⊢; dsimp only
    let f : ChangeEntry → ChangeEntry := fun x =>
      match x.closed with
      | none => x
      | some .landed =>
        if !(if cfg.literalCloseOnlyKnown then (computeLandings cfg.naiveDoubleLandRevert d ms.main ms.knownVersions).any (fun r => r.change == x.id && r.live)
             else changeHasAnyTrunkLiveLanding cfg.naiveDoubleLandRevert d ms.main x.id) then { x with closed := none } else x
      | some .closed => x
    have hfid : ∀ x, (f x).id = x.id := fun x => by
      dsimp only [f]; cases x.closed with
      | none => rfl | some r => cases r with | closed => rfl | landed => dsimp only; split <;> (split <;> rfl)
    have haux : ∀ cs : List ChangeEntry,
        cs.find? (fun x => x.id == ch) = some e → (cs.map f).find? (fun x => x.id == ch) = some e := by
      intro cs; induction cs with
      | nil => intro h; cases h
      | cons x rest ih =>
        intro h; simp only [List.map_cons, List.find?_cons, hfid x] at h ⊢
        cases hx : (x.id == ch) with
        | true =>
          simp only [hx, Option.some.injEq] at h; subst h
          simp only [Option.some.injEq]; dsimp only [f]; rw [ho]
        | false => simp only [hx] at h ⊢; exact ih h
    exact haux ms.changes hf
  unfold kernelLandVersion; dsimp only
  split; · exact hfc
  cases commitVersionInfo s.dag ver with
  | none => exact hfc
  | some info =>
    dsimp only
    cases findChange (s.machines m).changes info.1 with
    | none => exact hfc
    | some _ =>
      dsimp only
      split; · exact hfc
      split; · exact hfc
      split; · exact hfc
      split; · exact hfc
      cases merge3Tree (treeOf s.dag info.2.2.2) (treeOf s.dag ver) (treeOf s.dag (s.machines m).main) with
      | conflict _ => dsimp only; rw [updMachine_same]; exact hfc
      | ok _ =>
        dsimp only; split
        · dsimp only; rw [updMachine_same]; exact hfc
        · dsimp only; rw [updMachine_same]; exact hrec _ _ hfc hopen

theorem kernelLandVersion_reqLog_mono (cfg : Cfg) (s : State) (m : MachineId)
    (ver : CommitId) {req : ReqRecord} (hr : req ∈ (s.machines m).reqLog) :
    req ∈ ((kernelLandVersion cfg s m ver).machines m).reqLog := by
  unfold kernelLandVersion; dsimp only
  split; · exact hr
  cases commitVersionInfo s.dag ver with
  | none => exact hr
  | some info =>
    dsimp only
    cases findChange (s.machines m).changes info.1 with
    | none => exact hr
    | some _ =>
      dsimp only
      split; · exact hr
      split; · exact hr
      split; · exact hr
      split; · exact hr
      cases merge3Tree (treeOf s.dag info.2.2.2) (treeOf s.dag ver) (treeOf s.dag (s.machines m).main) with
      | conflict _ => dsimp only; rw [updMachine_same]; exact List.mem_append_left _ hr
      | ok _ =>
        dsimp only; split
        · dsimp only; rw [updMachine_same]; exact List.mem_append_left _ hr
        · dsimp only; rw [updMachine_same]; exact List.mem_append_left _ hr

theorem kernelLandVersion_main_mono {cfg : Cfg} {s : State} (hi : FullBasicInv cfg s)
    (m : MachineId) (ver : CommitId) :
    isAncestor (kernelLandVersion cfg s m ver).dag (s.machines m).main
      ((kernelLandVersion cfg s m ver).machines m).main = true := by
  have hi' := kernelLandVersion_fullBasicInv hi m ver
  unfold kernelLandVersion at hi' ⊢; dsimp only at hi' ⊢
  cases h1 : !(s.machines m).knownVersions.contains ver with
  | true => simp only [↓reduceIte]; exact isAncestor_refl s.dag _
  | false =>
    simp only [h1, Bool.false_eq_true, ↓reduceIte] at hi' ⊢
    cases hvi : commitVersionInfo s.dag ver with
    | none => exact isAncestor_refl s.dag _
    | some info =>
      simp only [hvi] at hi' ⊢
      cases hfc : findChange (s.machines m).changes info.1 with
      | none => exact isAncestor_refl s.dag _
      | some e =>
        simp only [hfc] at hi' ⊢
        cases h2 : liveVersion cfg.naiveDoubleLandRevert s.dag (s.machines m).main info.1 ver with
        | true => simp only [↓reduceIte]; exact isAncestor_refl s.dag _
        | false =>
          simp only [h2, Bool.false_eq_true, ↓reduceIte] at hi' ⊢
          cases h3 : e.closed.isSome with
          | true => simp only [↓reduceIte]; exact isAncestor_refl s.dag _
          | false =>
            simp only [h3, Bool.false_eq_true, ↓reduceIte] at hi' ⊢
            split; · exact isAncestor_refl s.dag _
            rename_i h4; simp only [h4] at hi'
            cases h5 : (s.machines m).reqLog.any (fun r => r.ver == ver && r.mainAt == (s.machines m).main &&
                (r.outcome == .rejectedConflict || r.outcome == .noop)) with
            | true => simp only [↓reduceIte]; exact isAncestor_refl s.dag _
            | false =>
              simp only [h5, Bool.false_eq_true, ↓reduceIte] at hi' ⊢
              cases hm : merge3Tree (treeOf s.dag info.2.2.2) (treeOf s.dag ver) (treeOf s.dag (s.machines m).main) with
              | conflict _ => dsimp only; rw [updMachine_same]; exact isAncestor_refl s.dag _
              | ok mergedTree =>
                simp only [hm] at hi' ⊢
                cases h6 : (mergedTree == treeOf s.dag (s.machines m).main) with
                | true => simp only [↓reduceIte, updMachine_same]; exact isAncestor_refl s.dag _
                | false =>
                  simp only [h6, Bool.false_eq_true, ↓reduceIte] at hi' ⊢
                  rw [updMachine_same]
                  let node : CommitNode := { parents := [(s.machines m).main], kind := .land info.1 ver m, tree := mergedTree }
                  have hpar : (s.machines m).main ∈ parentsOf (internCommit s.dag node).1 (internCommit s.dag node).2 := by
                    unfold parentsOf; rw [internCommit_node s.dag node]; simp [node]
                  exact isAncestor_parent hi'.dagWf hpar

/-- Running `kernelLandVersion` on an eligible version guarantees either it is already live-landed
or `reqLog` records (or already holds) a `ReqRecord` for `ver` at the current `main`. -/
theorem kernelLandVersion_records_req {s : State}
    {m : MachineId} {ver : CommitId} {ch : ChangeId} {vs : Nat} {ow : MachineId} {base : CommitId}
    {e : ChangeEntry}
    (hkv : (s.machines m).knownVersions.contains ver = true)
    (hvi : commitVersionInfo s.dag ver = some (ch, vs, ow, base))
    (hfc : findChange (s.machines m).changes ch = some e)
    (hopen : e.closed = none)
    (hnoNewer : ((computeLandings false s.dag (s.machines m).main (s.machines m).knownVersions).any fun r =>
      r.change == ch && r.live &&
      match commitVersionInfo s.dag r.ver with
      | some (_, rSeq, _, _) => decide (vs < rSeq)
      | none => false) = false) :
    liveVersion false s.dag (s.machines m).main ch ver = true ∨
    ∃ req ∈ ((kernelLandVersion {} s m ver).machines m).reqLog,
      req.ver = ver ∧ req.mainAt = (s.machines m).main := by
  by_cases hlive : liveVersion false s.dag (s.machines m).main ch ver = true
  · exact Or.inl hlive
  · right
    have hliveF : liveVersion false s.dag (s.machines m).main ch ver = false := by
      cases h0 : liveVersion false s.dag (s.machines m).main ch ver; rfl; exact absurd h0 hlive
    unfold kernelLandVersion
    simp only [hkv, Bool.not_true, Bool.false_eq_true, ↓reduceIte, hvi, hfc, hliveF, hopen, Option.isSome_none]
    split
    · rename_i hbad; exfalso
      change ((computeLandings false s.dag (s.machines m).main (s.machines m).knownVersions).any fun r =>
        r.change == ch && r.live &&
        match commitVersionInfo s.dag r.ver with
        | some (_, rSeq, _, _) => decide (vs < rSeq)
        | none => false) = true at hbad
      rw [hnoNewer] at hbad; cases hbad
    · cases hdup : (s.machines m).reqLog.any (fun r => r.ver == ver && r.mainAt == (s.machines m).main &&
          (r.outcome == .rejectedConflict || r.outcome == .noop)) with
      | true =>
        simp only [↓reduceIte]; rw [List.any_eq_true] at hdup
        rcases hdup with ⟨req, hreq, hcond⟩
        rw [Bool.and_eq_true, Bool.and_eq_true] at hcond
        exact ⟨req, hreq, beq_iff_eq.mp hcond.1.1, beq_iff_eq.mp hcond.1.2⟩
      | false =>
        simp only [Bool.false_eq_true, ↓reduceIte]
        cases hm : merge3Tree (treeOf s.dag base) (treeOf s.dag ver) (treeOf s.dag (s.machines m).main) with
        | conflict _ =>
          dsimp only; rw [updMachine_same]
          exact ⟨_, List.mem_append_right _ (List.Mem.head _), rfl, rfl⟩
        | ok mergedTree =>
          dsimp only; split
          · dsimp only; rw [updMachine_same]; exact ⟨_, List.mem_append_right _ (List.Mem.head _), rfl, rfl⟩
          · dsimp only; rw [updMachine_same]; exact ⟨_, List.mem_append_right _ (List.Mem.head _), rfl, rfl⟩

/-- Landing any version via `kernelLandVersion` never flips an already-live version back to false. -/
theorem kernelLandVersion_keeps_live {s : State} (hi : FullBasicInv {} s)
    (m : MachineId) (v0 : CommitId) {ch : ChangeId} {ver : CommitId}
    (hlv : liveVersion false s.dag (s.machines m).main ch ver = true) :
    liveVersion false (kernelLandVersion {} s m v0).dag ((kernelLandVersion {} s m v0).machines m).main ch ver = true := by
  have hi' := kernelLandVersion_fullBasicInv hi m v0
  unfold kernelLandVersion at hi' ⊢; dsimp only at hi' ⊢
  cases h1 : !(s.machines m).knownVersions.contains v0 with
  | true => simp only [↓reduceIte]; exact hlv
  | false =>
    simp only [h1, Bool.false_eq_true, ↓reduceIte] at hi' ⊢
    cases hvi : commitVersionInfo s.dag v0 with
    | none => exact hlv
    | some info =>
      simp only [hvi] at hi' ⊢
      cases hfc : findChange (s.machines m).changes info.1 with
      | none => exact hlv
      | some e =>
        simp only [hfc] at hi' ⊢
        cases h2 : liveVersion false s.dag (s.machines m).main info.1 v0 with
        | true => simp only [↓reduceIte]; exact hlv
        | false =>
          simp only [h2, Bool.false_eq_true, ↓reduceIte] at hi' ⊢
          cases h3 : e.closed.isSome with
          | true => simp only [↓reduceIte]; exact hlv
          | false =>
            simp only [h3, Bool.false_eq_true, ↓reduceIte] at hi' ⊢
            split; · exact hlv
            rename_i h4; simp only [h4] at hi'
            cases h5 : (s.machines m).reqLog.any (fun r0 => r0.ver == v0 && r0.mainAt == (s.machines m).main &&
                (r0.outcome == .rejectedConflict || r0.outcome == .noop)) with
            | true => simp only [↓reduceIte]; exact hlv
            | false =>
              simp only [h5, Bool.false_eq_true, ↓reduceIte] at hi' ⊢
              cases hm : merge3Tree (treeOf s.dag info.2.2.2) (treeOf s.dag v0) (treeOf s.dag (s.machines m).main) with
              | conflict _ => simp only [updMachine_same]; exact hlv
              | ok mergedTree =>
                simp only [hm] at hi' ⊢
                cases h6 : (mergedTree == treeOf s.dag (s.machines m).main) with
                | true => simp only [↓reduceIte, updMachine_same]; exact hlv
                | false =>
                  simp only [h6, Bool.false_eq_true, ↓reduceIte] at hi' ⊢
                  rw [updMachine_same]
                  let node : CommitNode := { parents := [(s.machines m).main], kind := .land info.1 v0 m, tree := mergedTree }
                  let d' := (internCommit s.dag node).1
                  let cid := (internCommit s.dag node).2
                  have hp := internCommit_prefix s.dag node
                  have hfp : firstParent d' cid = some (s.machines m).main := by
                    unfold firstParent parentsOf; rw [internCommit_node s.dag node]; rfl
                  change liveVersion false d' cid ch ver = true
                  unfold liveVersion
                  rw [firstParentChain_step hi'.dagWf hfp, List.foldl_append]
                  have hpreFst := foldl_liveVersionStep_fst false d' ch ver (none, false)
                    (firstParentChain d' (s.machines m).main) (s.machines m).main
                    (firstParentChain_last d' (s.machines m).main)
                  have hpreSnd : ((firstParentChain d' (s.machines m).main).foldl
                      (liveVersionStep false d' ch ver) (none, false)).2 = true := by
                    change liveVersion false d' (s.machines m).main ch ver = true
                    rw [liveVersion_prefix hi.dagWf hi.revertTargets hp false ch ver (hi.mainLt m)]; exact hlv
                  have hpair : (firstParentChain d' (s.machines m).main).foldl
                      (liveVersionStep false d' ch ver) (none, false) = (some (s.machines m).main, true) :=
                    Prod.ext hpreFst hpreSnd
                  rw [hpair]
                  simp only [List.foldl_cons, List.foldl_nil]
                  unfold liveVersionStep; simp only [Bool.false_eq_true, ↓reduceIte]
                  split; · rfl
                  split
                  · exfalso
                    rename_i hrevAny
                    rw [List.any_eq_true] at hrevAny
                    rcases hrevAny with ⟨r0, hr0New, hr0Cond⟩
                    unfold stepNewCommits at hr0New; rw [List.mem_filter] at hr0New
                    have hr0Anc := (mem_reachSet hi'.dagWf).mp hr0New.1
                    have hr0NotM : isAncestor d' r0 (s.machines m).main = false := by
                      cases h0 : isAncestor d' r0 (s.machines m).main; rfl; rw [h0] at hr0New; simp at hr0New
                    have hr0Eq : r0 = cid := by
                      rcases isAncestor_cases hi'.dagWf hr0Anc with rfl | ⟨p, hp0, hcp⟩
                      · rfl
                      · unfold parentsOf at hp0; rw [internCommit_node s.dag node] at hp0
                        simp only [node, List.mem_singleton] at hp0; subst hp0
                        rw [hcp] at hr0NotM; cases hr0NotM
                    subst hr0Eq
                    have hnotRev : commitRevertTargets d' cid = [] := by
                      unfold commitRevertTargets; rw [internCommit_node s.dag node]
                    rw [hnotRev] at hr0Cond; cases hr0Cond
                  · rfl

end Multi
