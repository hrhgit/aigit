import AigitFormal.Multi.InvStep

/-!
# Multi-machine protocol: sync and fault step preservation (`step_fullBasicInv`, `reach_basicInv`)

Proves `FullBasicInv` preservation for every sync micro-step and fault action, and concludes
`reach_fullBasicInv`, `reach_basicInv`, and `run_dagPrefix`.
-/

namespace Multi

private theorem buildStatusSheetAt_ver_lt {cfg : Cfg} {d : Dag} {m : MachineId}
    {ms : MachineState} {seq : Nat}
    (hkv : ∀ v ∈ ms.knownVersions, v < d.length)
    (hcl : ∀ e ∈ ms.changes, e.latest < d.length) :
    (∀ p ∈ (buildStatusSheetAt cfg d m ms seq).changes, p.2 < d.length) ∧
    (∀ le ∈ (buildStatusSheetAt cfg d m ms seq).landed, le.ver < d.length) := by
  unfold buildStatusSheetAt; dsimp only; constructor
  · intro p hp; rw [List.mem_filterMap] at hp; rcases hp with ⟨e, he, hres⟩
    split at hres; · simp at hres; subst hres; exact hcl e he
    · cases hres
  · intro le hle; rw [List.mem_filterMap] at hle; rcases hle with ⟨c, _, hres⟩
    cases hclnd : commitLanding d c with
    | none => rw [hclnd] at hres; cases hres
    | some cv =>
      rcases cv with ⟨ch, ver⟩; rw [hclnd] at hres; dsimp only at hres
      cases hfc : findChange ms.changes ch with
      | none => rw [hfc] at hres; cases hres
      | some e =>
        rw [hfc] at hres; dsimp only at hres
        split at hres
        · rename_i hcond; simp only [Bool.and_eq_true, List.contains_eq_mem] at hcond
          generalize (isAncestor d c _) = inS at hres
          cases h1 : (cfg.optimisticOmitLanding && !inS)
          · simp only [h1, Bool.false_eq_true, ↓reduceIte] at hres
            cases h2 : (cfg.keepDaysZero && inS)
            · simp only [h2, Bool.false_eq_true, ↓reduceIte, Option.some.injEq] at hres
              subst hres; exact hkv ver (of_decide_eq_true hcond.2)
            · simp only [h2, ↓reduceIte] at hres; cases hres
          · simp only [h1, ↓reduceIte] at hres; cases hres
        · cases hres

private theorem rebuildMachineVersionRefs_lt {d : Dag} {m : MachineId} {sheet : StatusSheet}
    {existing : List VersionRef}
    (hex : ∀ vr ∈ existing, vr.ver < d.length)
    (hch : ∀ p ∈ sheet.changes, p.2 < d.length)
    (hlnd : ∀ le ∈ sheet.landed, le.ver < d.length) :
    ∀ vr ∈ rebuildMachineVersionRefs m sheet existing, vr.ver < d.length := by
  unfold rebuildMachineVersionRefs
  have hfold : ∀ (xs acc : List VersionRef),
      (∀ vr ∈ acc, vr.ver < d.length) → (∀ vr ∈ xs, vr.ver < d.length) →
      ∀ vr ∈ xs.foldl appendUnique acc, vr.ver < d.length := by
    intro xs; induction xs with
    | nil => intro acc hacc _ vr hvr; exact hacc vr hvr
    | cons x rest ih =>
      intro acc hacc hxs vr hvr; simp only [List.foldl_cons] at hvr
      refine ih _ ?_ (fun y hy => hxs y (List.Mem.tail _ hy)) vr hvr
      intro y hy; rcases mem_appendUnique hy with h1 | h2
      · exact hacc y h1
      · rw [h2]; exact hxs x (List.Mem.head _)
  apply hfold
  · intro vr hvr; rw [List.mem_filter] at hvr; exact hex vr hvr.1
  · intro vr hvr; rw [List.mem_append] at hvr; rcases hvr with hopen | hland
    · rw [List.mem_map] at hopen; rcases hopen with ⟨p, hp, rfl⟩; exact hch p hp
    · rw [List.mem_map] at hland; rcases hland with ⟨le, hle, rfl⟩; exact hlnd le hle

private theorem inspectSelfSheet_preserves {cfg : Cfg} {s : State} {m : MachineId}
    {ms : MachineState} :
    (inspectSelfSheet cfg s m ms).1.main = ms.main ∧
    (inspectSelfSheet cfg s m ms).1.sync = ms.sync ∧
    (inspectSelfSheet cfg s m ms).1.knownVersions = ms.knownVersions ∧
    (inspectSelfSheet cfg s m ms).1.cachedLandings = ms.cachedLandings ∧
    (inspectSelfSheet cfg s m ms).1.changes = ms.changes := by
  unfold inspectSelfSheet; dsimp only
  cases findRemoteSheet s.remote.sheets m with
  | none => exact ⟨rfl, rfl, rfl, rfl, rfl⟩
  | some rs =>
    cases rs with
    | forgotten _ => exact ⟨rfl, rfl, rfl, rfl, rfl⟩
    | active _ => dsimp only; split <;> exact ⟨rfl, rfl, rfl, rfl, rfl⟩

private abbrev MachineBounds (cfg : Cfg) (d : Dag) (acc : MachineState) : Prop :=
  acc.main < d.length ∧
  (∀ sh, acc.sync.lastShared = some sh → sh < d.length) ∧
  (∀ mc, acc.sync.pendingMerge = some mc → mc < d.length) ∧
  (∀ v ∈ acc.knownVersions, v < d.length) ∧
  acc.cachedLandings = computeLandings cfg.naiveDoubleLandRevert d acc.main acc.knownVersions ∧
  (∀ e ∈ acc.changes, e.latest < d.length)

private theorem fullBasicInv_sameDag_upd {cfg : Cfg} {s : State} (hi : FullBasicInv cfg s)
    {m : MachineId} {ms' : MachineState} (hb : MachineBounds cfg s.dag ms') :
    FullBasicInv cfg { s with machines := updMachine s.machines m ms' } :=
  fullBasicInv_updMachine_dag hi (DagPrefix.refl _) hi.dagWf hi.revertTargets
    hb.1 hb.2.1 hb.2.2.1 hb.2.2.2.1 hb.2.2.2.2.1 hb.2.2.2.2.2

private theorem fullBasicInv_sameDag_upd_rem {cfg : Cfg} {s : State} (hi : FullBasicInv cfg s)
    {m : MachineId} {ms' : MachineState} {rem' : RemoteState}
    (hb : MachineBounds cfg s.dag ms')
    (hsh : ∀ sh, rem'.shared = some sh → sh < s.dag.length)
    (hvr : ∀ vr ∈ rem'.versionRefs, vr.ver < s.dag.length) :
    FullBasicInv cfg { s with remote := rem', machines := updMachine s.machines m ms' } := by
  have h0 := fullBasicInv_sameDag_upd (m := m) hi hb
  exact { toBasicInv := { h0.toBasicInv with sharedLt := hsh, vrefsLt := hvr }
          changeLatestLt := h0.changeLatestLt }

private theorem machineBounds_of_inv {cfg : Cfg} {s : State} (hi : FullBasicInv cfg s) (m : MachineId) :
    MachineBounds cfg s.dag (s.machines m) :=
  ⟨hi.mainLt m, hi.lastSharedLt m, hi.pendingMergeLt m,
   hi.knownVerLt m, hi.landingsMatch m, hi.changeLatestLt m⟩

private theorem machineBounds_inspect {cfg : Cfg} {s : State} (hi : FullBasicInv cfg s) (m : MachineId) :
    MachineBounds cfg s.dag (inspectSelfSheet cfg s m (s.machines m)).1 := by
  have hin := inspectSelfSheet_preserves (cfg := cfg) (s := s) (m := m) (ms := s.machines m)
  exact ⟨hin.1 ▸ hi.mainLt m, fun sh h => hi.lastSharedLt m sh (hin.2.1 ▸ h),
         fun mc h => hi.pendingMergeLt m mc (hin.2.1 ▸ h),
         fun v hv => hi.knownVerLt m v (hin.2.2.1 ▸ hv),
         by rw [hin.1, hin.2.2.1, hin.2.2.2.1]; exact hi.landingsMatch m,
         fun e he => hi.changeLatestLt m e (hin.2.2.2.2 ▸ he)⟩

private theorem receiveOneVersion_bounds {cfg : Cfg} {d : Dag} {m : MachineId}
    {ms : MachineState} {ver : CommitId} {fl : Bool}
    (hver : ver < d.length) (h0 : MachineBounds cfg d ms) :
    MachineBounds cfg d (receiveOneVersion cfg d m ms ver fl) := by
  have hb := receiveOneVersion_preserves (cfg := cfg) (m := m) (fl := fl)
    hver h0.2.2.2.1 h0.2.2.2.2.1
  refine ⟨hb.1 ▸ h0.1, hb.2.1 ▸ h0.2.1, hb.2.1 ▸ h0.2.2.1, hb.2.2.2.2.1, hb.2.2.2.2.2, ?_⟩
  unfold receiveOneVersion; dsimp only
  split; · exact h0.2.2.2.2.2
  split; · exact h0.2.2.2.2.2
  split
  · split; · exact h0.2.2.2.2.2
    split
    · split; · exact h0.2.2.2.2.2
      exact reconcileChangesOnMain_latestLt h0.2.2.2.2.2
    · split; · exact h0.2.2.2.2.2
      exact reconcileChangesOnMain_latestLt fun e he => by
        rcases mem_upsertChange he with h1 | rfl; exact h0.2.2.2.2.2 e h1; exact hver
  · exact reconcileChangesOnMain_latestLt fun e he => by
      rcases mem_upsertChange he with h1 | rfl; exact h0.2.2.2.2.2 e h1; exact hver

private theorem receiveLandedFromSheet_bounds {cfg : Cfg} {d : Dag} {m : MachineId}
    {sheet : StatusSheet} {allowNew : Bool} {acc : MachineState}
    (h0 : MachineBounds cfg d acc) :
    MachineBounds cfg d (receiveLandedFromSheet cfg d m acc sheet allowNew) := by
  unfold receiveLandedFromSheet; generalize sheet.landed = les
  induction les generalizing acc with
  | nil => exact h0
  | cons le rest ih =>
    simp only [List.foldl_cons]; apply ih
    by_cases hcond : (le.ver < d.length && !acc.knownVersions.contains le.ver) = true
    · simp only [hcond, ↓reduceIte]
      have hvlt : le.ver < d.length := by
        simp only [Bool.and_eq_true, decide_eq_true_eq] at hcond; exact hcond.1
      cases findChange acc.changes le.change <;> dsimp only <;>
        (split; exact receiveOneVersion_bounds hvlt h0; exact h0)
    · simp only [hcond, Bool.false_eq_true, ↓reduceIte]; exact h0

theorem doSyncComputeMerge_fullBasicInv {cfg : Cfg} {s : State} (hi : FullBasicInv cfg s)
    (m : MachineId) : FullBasicInv cfg (doSyncComputeMerge cfg s m) := by
  unfold doSyncComputeMerge; dsimp only
  split; · exact hi
  cases hls : (s.machines m).sync.lastShared with
  | none =>
    exact fullBasicInv_sameDag_upd hi ⟨hi.mainLt m, (fun _ h => by cases h),
      (fun mc h => by simp at h; subst h; exact hi.mainLt m),
      hi.knownVerLt m, hi.landingsMatch m, hi.changeLatestLt m⟩
  | some sh =>
    have hshLt : sh < s.dag.length := hi.lastSharedLt m sh hls
    have hls' : ∀ s0, some sh = some s0 → s0 < s.dag.length := fun s0 h => by
      injection h with heq; subst heq; exact hshLt
    dsimp only
    split
    · exact fullBasicInv_sameDag_upd hi ⟨hi.mainLt m, hls', (fun _ h => by cases h),
        hi.knownVerLt m, hi.landingsMatch m, hi.changeLatestLt m⟩
    · split
      · exact fullBasicInv_sameDag_upd hi ⟨hi.mainLt m, hls',
          (fun mc h => by simp at h; subst h; exact hi.mainLt m),
          hi.knownVerLt m, hi.landingsMatch m, hi.changeLatestLt m⟩
      · split
        · split
          · let node : CommitNode := { parents := [(s.machines m).main, sh], kind := .merge m, tree := treeOf s.dag sh }
            have hp := internCommit_prefix s.dag node
            have hwf' := internCommit_wf hi.dagWf (node := node) (fun p hpm => by
              simp only [node, List.mem_cons, List.not_mem_nil, or_false] at hpm
              rcases hpm with rfl | rfl; exact hi.mainLt m; exact hshLt)
            have hrt' := internCommit_revertTargets (node := node) hi.revertTargets (fun _ h => by cases h)
            exact fullBasicInv_updMachine_dag hi hp hwf' hrt'
              (Nat.lt_of_lt_of_le (hi.mainLt m) hp.1)
              (fun s0 h => Nat.lt_of_lt_of_le (hls' s0 h) hp.1)
              (fun mc h => by simp at h; subst h; exact internCommit_id_lt _ _)
              (fun v hv => Nat.lt_of_lt_of_le (hi.knownVerLt m v hv) hp.1)
              (by rw [computeLandings_prefix hi.dagWf hi.revertTargets hp _ (hi.mainLt m) (hi.knownVerLt m)]
                  exact hi.landingsMatch m)
              (fun e he => Nat.lt_of_lt_of_le (hi.changeLatestLt m e he) hp.1)
          · exact fullBasicInv_sameDag_upd hi ⟨hi.mainLt m, hls', (fun _ h => by cases h),
              hi.knownVerLt m, hi.landingsMatch m, hi.changeLatestLt m⟩
        · cases merge3Tree (treeOf s.dag (mergeBase s.dag sh (s.machines m).main))
              (treeOf s.dag sh) (treeOf s.dag (s.machines m).main) with
          | ok mergedTree =>
            dsimp only
            let ps := if cfg.keepOwnFirstParent then [(s.machines m).main, sh] else [sh, (s.machines m).main]
            let node : CommitNode := { parents := ps, kind := .merge m, tree := mergedTree }
            have hp := internCommit_prefix s.dag node
            have hwf' := internCommit_wf hi.dagWf (node := node) (fun p hpm => by
              dsimp only [node, ps] at hpm
              cases hkp : cfg.keepOwnFirstParent
              · simp only [hkp, Bool.false_eq_true, ↓reduceIte, List.mem_cons, List.not_mem_nil, or_false] at hpm
                rcases hpm with rfl | rfl; exact hshLt; exact hi.mainLt m
              · simp only [hkp, ↓reduceIte, List.mem_cons, List.not_mem_nil, or_false] at hpm
                rcases hpm with rfl | rfl; exact hi.mainLt m; exact hshLt)
            have hrt' := internCommit_revertTargets (node := node) hi.revertTargets (fun _ h => by cases h)
            split
            · exact fullBasicInv_updMachine_dag hi hp hwf' hrt'
                (internCommit_id_lt _ _)
                (fun s0 h => Nat.lt_of_lt_of_le (hls' s0 h) hp.1)
                (fun mc h => by
                  dsimp only [reconcileChangesOnMain] at h
                  simp only [Option.some.injEq] at h; subst h; exact internCommit_id_lt _ _)
                (fun v hv => Nat.lt_of_lt_of_le (hi.knownVerLt m v hv) hp.1)
                rfl
                (reconcileChangesOnMain_latestLt fun e he => Nat.lt_of_lt_of_le (hi.changeLatestLt m e he) hp.1)
            · exact fullBasicInv_updMachine_dag hi hp hwf' hrt'
                (Nat.lt_of_lt_of_le (hi.mainLt m) hp.1)
                (fun s0 h => Nat.lt_of_lt_of_le (hls' s0 h) hp.1)
                (fun mc h => by simp at h; subst h; exact internCommit_id_lt _ _)
                (fun v hv => Nat.lt_of_lt_of_le (hi.knownVerLt m v hv) hp.1)
                (by rw [computeLandings_prefix hi.dagWf hi.revertTargets hp _ (hi.mainLt m) (hi.knownVerLt m)]
                    exact hi.landingsMatch m)
                (fun e he => Nat.lt_of_lt_of_le (hi.changeLatestLt m e he) hp.1)
          | conflict cfiles =>
            dsimp only
            split
            · split
              · exact revertWithBlockers_fullBasicInv hi m _ _ _
              · exact fullBasicInv_sameDag_upd hi ⟨hi.mainLt m, hls', (fun _ h => by cases h),
                  hi.knownVerLt m, hi.landingsMatch m, hi.changeLatestLt m⟩
            · exact rollbackLostRace_fullBasicInv hi m sh (mergeBase s.dag sh (s.machines m).main) cfiles

theorem doSyncPush_fullBasicInv {cfg : Cfg} {s : State} (hi : FullBasicInv cfg s)
    (m : MachineId) (la : Bool) : FullBasicInv cfg (doSyncPush cfg s m la) := by
  unfold doSyncPush; dsimp only
  split; · exact hi
  have hin := machineBounds_inspect hi m
  split
  · exact fullBasicInv_sameDag_upd hi hin
  · have hptLt : ∀ t, pushTargetOf s m = some t → t < s.dag.length := by
      intro t ht; unfold pushTargetOf at ht; dsimp only at ht
      cases hpm : (s.machines m).sync.pendingMerge with
      | some mc => rw [hpm] at ht; simp at ht; subst ht; exact hi.pendingMergeLt m mc hpm
      | none =>
        rw [hpm] at ht
        cases hls : (s.machines m).sync.lastShared with
        | none => rw [hls] at ht; simp at ht; subst ht; exact hi.mainLt m
        | some sh =>
          rw [hls] at ht; dsimp only at ht
          split at ht; · simp at ht; subst ht; exact hi.mainLt m
          · cases ht
    have hpair :
        let p := match pushTargetOf s m with
          | none => (s.remote.shared, (s.machines m).sync.lastShared)
          | some t =>
            if (match s.remote.shared with | none => true | some cur => isAncestor s.dag cur t) then
              (some t, if la then none else some t)
            else (s.remote.shared, (s.machines m).sync.lastShared)
        (∀ sh, p.1 = some sh → sh < s.dag.length) ∧
        (∀ sh, p.2 = some sh → sh < s.dag.length) := by
      cases hpt : pushTargetOf s m with
      | none => exact ⟨hi.sharedLt, hi.lastSharedLt m⟩
      | some t =>
        dsimp only
        by_cases hok : (match s.remote.shared with | none => true | some cur => isAncestor s.dag cur t) = true
        · simp only [hok, ↓reduceIte]
          refine ⟨fun sh h => by simp at h; subst h; exact hptLt t hpt, fun sh h => ?_⟩
          cases la with | true => simp at h | false => simp at h; subst h; exact hptLt t hpt
        · simp only [hok, Bool.false_eq_true, ↓reduceIte]; exact ⟨hi.sharedLt, hi.lastSharedLt m⟩
    let msForSheet : MachineState :=
      { (inspectSelfSheet cfg s m (s.machines m)).1 with
        sync := { (s.machines m).sync with
          lastShared := (match pushTargetOf s m with
            | none => (s.remote.shared, (s.machines m).sync.lastShared)
            | some t =>
              if (match s.remote.shared with | none => true | some cur => isAncestor s.dag cur t) then
                (some t, if la then none else some t)
              else (s.remote.shared, (s.machines m).sync.lastShared)).2
          pendingMerge := none } }
    have hmb2 : MachineBounds cfg s.dag msForSheet :=
      ⟨hin.1, hpair.2, (fun _ h => by cases h), hin.2.2.2.1, hin.2.2.2.2.1, hin.2.2.2.2.2⟩
    split
    · have hshB := buildStatusSheetAt_ver_lt (cfg := cfg) (d := s.dag) (m := m)
        (ms := msForSheet) (seq := (inspectSelfSheet cfg s m (s.machines m)).1.sheetSeq + 1)
        hin.2.2.2.1 hin.2.2.2.2.2
      exact fullBasicInv_sameDag_upd_rem hi hmb2 hpair.1
        (rebuildMachineVersionRefs_lt hi.vrefsLt hshB.1 hshB.2)
    · exact fullBasicInv_sameDag_upd_rem hi hmb2 hpair.1 hi.vrefsLt

theorem doSyncReceiveVersions_fullBasicInv {cfg : Cfg} {s : State} (hi : FullBasicInv cfg s)
    (m : MachineId) : FullBasicInv cfg (doSyncReceiveVersions cfg s m) := by
  unfold doSyncReceiveVersions; dsimp only
  split; · exact hi
  have hstep1 : ∀ (ps : List (MachineId × RemoteSheet)) (acc : MachineState),
      MachineBounds cfg s.dag acc →
      MachineBounds cfg s.dag (ps.foldl (fun acc (other, rs) =>
        if other == m then acc
        else match rs with
          | .forgotten _ => acc
          | .active sheet =>
            let accA := sheet.changes.foldl (fun acc2 (_, ver) =>
              if ver < s.dag.length then receiveOneVersion cfg s.dag m acc2 ver false
              else acc2) acc
            receiveLandedFromSheet cfg s.dag m accA sheet true) acc) := by
    intro ps; induction ps with
    | nil => intro acc h; exact h
    | cons p rest ih =>
      intro acc h; rcases p with ⟨other, rs⟩
      simp only [List.foldl_cons]; apply ih
      split; · exact h
      cases rs with
      | forgotten _ => exact h
      | active sheet =>
        apply receiveLandedFromSheet_bounds
        generalize sheet.changes = cs
        induction cs generalizing acc with
        | nil => exact h
        | cons c crest ih2 =>
          simp only [List.foldl_cons]; apply ih2
          by_cases hvlt : c.2 < s.dag.length
          · simp only [hvlt, ↓reduceIte]; exact receiveOneVersion_bounds hvlt h
          · simp only [hvlt, ↓reduceIte]; exact h
  have hstep2 : ∀ (vrs : List VersionRef) (acc : MachineState),
      (∀ vr ∈ vrs, vr.ver < s.dag.length) → MachineBounds cfg s.dag acc →
      MachineBounds cfg s.dag (vrs.foldl (fun acc vr =>
        if vr.owner == m then acc
        else if !(landingCommitsFor s.dag acc.main vr.change vr.ver).isEmpty then
          receiveOneVersion cfg s.dag m acc vr.ver true
        else acc) acc) := by
    intro vrs; induction vrs with
    | nil => intro acc _ h; exact h
    | cons vr rest ih =>
      intro acc hvrs h; simp only [List.foldl_cons]
      apply ih _ (fun x hx => hvrs x (List.Mem.tail _ hx))
      split; · exact h
      split; · exact receiveOneVersion_bounds (hvrs vr (List.Mem.head _)) h
      exact h
  let ms1 := (s.machines m).acceptedSheets.foldl (fun acc (other, rs) =>
    if other == m then acc
    else match rs with
      | .forgotten _ => acc
      | .active sheet =>
        let accA := sheet.changes.foldl (fun acc2 (_, ver) =>
          if ver < s.dag.length then receiveOneVersion cfg s.dag m acc2 ver false
          else acc2) acc
        receiveLandedFromSheet cfg s.dag m accA sheet true) (s.machines m)
  have hm1 : MachineBounds cfg s.dag ms1 :=
    hstep1 (s.machines m).acceptedSheets (s.machines m) (machineBounds_of_inv hi m)
  have hm2 : MachineBounds cfg s.dag (if ms1.online then
      s.remote.versionRefs.foldl (fun acc vr =>
        if vr.owner == m then acc
        else if !(landingCommitsFor s.dag acc.main vr.change vr.ver).isEmpty then
          receiveOneVersion cfg s.dag m acc vr.ver true
        else acc) ms1
      else ms1) := by
    cases h_on : ms1.online
    · simp only [Bool.false_eq_true, ↓reduceIte]; exact hm1
    · simp only [↓reduceIte]; exact hstep2 s.remote.versionRefs ms1 hi.vrefsLt hm1
  exact fullBasicInv_sameDag_upd hi hm2

private theorem ite_latest {b : Bool} {e1 e2 : ChangeEntry} {l : CommitId}
    (h1 : e1.latest = l) (h2 : e2.latest = l) : (if b then e1 else e2).latest = l := by
  cases b <;> assumption

theorem closeOneChange_latest (cfg : Cfg) (s : State) (m : MachineId)
    (ms : MachineState) (e : ChangeEntry) :
    (closeOneChange cfg s m ms e).latest = e.latest := by
  unfold closeOneChange; dsimp only
  refine ite_latest rfl (ite_latest (ite_latest rfl rfl) ?_)
  cases findRemoteSheet ms.seenSheets e.owner; · rfl
  cases findRemoteSheet ms.acceptedSheets e.owner; · rfl
  rename_i rs; cases rs with
  | forgotten _ => rfl
  | active sheet =>
    dsimp only
    exact ite_latest rfl (ite_latest (ite_latest rfl (ite_latest rfl rfl)) (ite_latest rfl
      (ite_latest (ite_latest rfl rfl) (ite_latest rfl (ite_latest rfl (ite_latest rfl
        (ite_latest rfl (ite_latest rfl (ite_latest rfl rfl)))))))))

theorem doSyncCloseRemote_fullBasicInv {cfg : Cfg} {s : State} (hi : FullBasicInv cfg s)
    (m : MachineId) : FullBasicInv cfg (doSyncCloseRemote cfg s m) := by
  unfold doSyncCloseRemote; dsimp only
  split; · exact hi
  have hpre : ∀ (ps : List (MachineId × RemoteSheet)) (acc : MachineState),
      MachineBounds cfg s.dag acc →
      MachineBounds cfg s.dag (ps.foldl (fun acc (other, rs) =>
        if other == m || (findRemoteSheet acc.seenSheets other).isNone then acc
        else match rs with
          | .forgotten _ => acc
          | .active sheet => receiveLandedFromSheet cfg s.dag m acc sheet false) acc) := by
    intro ps; induction ps with
    | nil => intro acc h; exact h
    | cons p rest ih =>
      intro acc h; rcases p with ⟨other, rs⟩
      simp only [List.foldl_cons]; apply ih
      split; · exact h
      cases rs with | forgotten _ => exact h | active sheet => exact receiveLandedFromSheet_bounds h
  have hm1 : MachineBounds cfg s.dag (if (s.machines m).online then
      (s.machines m).acceptedSheets.foldl (fun acc (other, rs) =>
        if other == m || (findRemoteSheet acc.seenSheets other).isNone then acc
        else match rs with
          | .forgotten _ => acc
          | .active sheet => receiveLandedFromSheet cfg s.dag m acc sheet false) (s.machines m)
      else s.machines m) := by
    split; · exact hpre _ _ (machineBounds_of_inv hi m)
    exact machineBounds_of_inv hi m
  exact fullBasicInv_sameDag_upd hi ⟨hm1.1, hm1.2.1, hm1.2.2.1, hm1.2.2.2.1, hm1.2.2.2.2.1, fun e he => by
    rw [List.mem_map] at he; rcases he with ⟨e0, he0, rfl⟩
    rw [closeOneChange_latest]; exact hm1.2.2.2.2.2 e0 he0⟩

theorem doSyncReenqueueReverted_fullBasicInv {cfg : Cfg} {s : State} (hi : FullBasicInv cfg s)
    (m : MachineId) : FullBasicInv cfg (doSyncReenqueueReverted cfg s m) := by
  unfold doSyncReenqueueReverted; dsimp only
  split; · exact hi
  generalize pendingSyncReverts cfg.ignoreSyncOwner (!cfg.reenqueueBeforeShared)
    (!cfg.reenqueueBeforeShared && !cfg.reenqueueWithoutMainCatchup)
    s.dag (s.machines m).sync.lastShared (s.machines m).main m = revs
  have hfold : ∀ (rs : List (CommitId × CommitId × CommitId × CommitId)) (acc : State),
      FullBasicInv cfg acc →
      FullBasicInv cfg (rs.foldl (fun acc (_, targetL, ver, entryC) =>
        let mcur := acc.machines m
        let alreadyLive := match commitLanding acc.dag targetL with
          | some (ch, _) => liveVersion cfg.naiveDoubleLandRevert acc.dag mcur.main ch ver
          | none         => false
        let alreadyAsked :=
          if cfg.dedupOnlySameMain then false
          else mcur.reqLog.any (fun r => r.ver == ver && isAncestor acc.dag entryC r.mainAt)
        if alreadyLive || alreadyAsked then acc
        else kernelLandVersion cfg acc m ver) acc) := by
    intro rs; induction rs with
    | nil => intro acc hacc; exact hacc
    | cons r rest ih =>
      intro acc hacc; simp only [List.foldl_cons]; apply ih
      by_cases hcond : ((match commitLanding acc.dag r.2.1 with
        | some (ch, _) => liveVersion cfg.naiveDoubleLandRevert acc.dag (acc.machines m).main ch r.2.2.1
        | none => false) ||
        if cfg.dedupOnlySameMain then false
        else (acc.machines m).reqLog.any (fun r_1 => r_1.ver == r.2.2.1 && isAncestor acc.dag r.2.2.2 r_1.mainAt)) = true
      · simp only [hcond, ↓reduceIte]; exact hacc
      · simp only [hcond, Bool.false_eq_true, ↓reduceIte]; exact kernelLandVersion_fullBasicInv hacc m r.2.2.1
  exact hfold revs s hi

theorem doRemoteDirectCommit_fullBasicInv {cfg : Cfg} {s : State} (hi : FullBasicInv cfg s)
    (p : CommitId) (tag : Nat) (edits : List (FileId × Val)) (frg : Option ForgedTrailer) :
    FullBasicInv cfg (doRemoteDirectCommit s p tag edits frg) := by
  unfold doRemoteDirectCommit; dsimp only
  split
  · rename_i hcond; unfold remoteDirectOk at hcond; dsimp only at hcond
    rw [Bool.and_eq_true, Bool.and_eq_true] at hcond
    have hpLt : p < s.dag.length := of_decide_eq_true hcond.1.1
    let node : CommitNode := { parents := [p], kind := .git 999 tag frg, tree := applyEdits (treeOf s.dag p) edits }
    have hp := internCommit_prefix s.dag node
    exact {
      dagWf := internCommit_wf hi.dagWf (node := node) (fun x hx => by
        simp only [node, List.mem_singleton] at hx; subst hx; exact hpLt)
      revertTargets := internCommit_revertTargets (node := node) hi.revertTargets (fun t ht => by
        dsimp only [node] at ht; cases frg with
        | none => cases ht
        | some f => cases f with
          | land _ _ => cases ht
          | revert t0 => simp at ht; subst ht; exact of_decide_eq_true hcond.2)
      sharedLt := fun sh h => by simp at h; subst h; exact internCommit_id_lt _ _
      mainLt := fun x => Nat.lt_of_lt_of_le (hi.mainLt x) hp.1
      lastSharedLt := fun x s0 h => Nat.lt_of_lt_of_le (hi.lastSharedLt x s0 h) hp.1
      pendingMergeLt := fun x mc h => Nat.lt_of_lt_of_le (hi.pendingMergeLt x mc h) hp.1
      knownVerLt := fun x v hv => Nat.lt_of_lt_of_le (hi.knownVerLt x v hv) hp.1
      vrefsLt := fun vr h => Nat.lt_of_lt_of_le (hi.vrefsLt vr h) hp.1
      landingsMatch := fun x => by
        rw [computeLandings_prefix hi.dagWf hi.revertTargets hp _ (hi.mainLt x) (hi.knownVerLt x)]
        exact hi.landingsMatch x
      changeLatestLt := fun x e he => Nat.lt_of_lt_of_le (hi.changeLatestLt x e he) hp.1
    }
  · exact hi

/-- Every step preserves `FullBasicInv cfg` (and hence `BasicInv cfg`) unconditionally. -/
theorem step_fullBasicInv {cfg : Cfg} {s : State} (hi : FullBasicInv cfg s) (a : Act) :
    FullBasicInv cfg (step cfg s a) := by
  cases a with
  | localPublish m ch base edits => exact doLocalPublish_fullBasicInv hi m ch base edits
  | localClose m ch reason => exact doLocalClose_fullBasicInv hi m ch reason
  | localLand m ver => exact kernelLandVersion_fullBasicInv hi m ver
  | localRevert m lc =>
    dsimp only [step]
    cases h : kernelRevertLanding cfg s m lc none with
    | ok s' => exact kernelRevertLanding_fullBasicInv hi m lc none h
    | _ => exact hi
  | localRollback m target =>
    dsimp only [step]
    cases h : kernelRollback cfg s m target none with
    | ok s' => exact kernelRollback_fullBasicInv hi m target none h
    | _ => exact hi
  | localGitCommit m tag edits => exact doLocalGitCommit_fullBasicInv hi m tag edits
  | syncAsk m =>
    dsimp only [step, doSyncAsk]; split; · exact hi
    exact fullBasicInv_sameDag_upd hi (machineBounds_inspect hi m)
  | syncPull m =>
    dsimp only [step, doSyncPull]; split; · exact hi
    have hin := machineBounds_inspect hi m
    split; · exact fullBasicInv_sameDag_upd hi hin
    have hpm' : ∀ mc, (if ((inspectSelfSheet cfg s m (s.machines m)).1.sync.lastShared != s.remote.shared) then none else (inspectSelfSheet cfg s m (s.machines m)).1.sync.pendingMerge) = some mc → mc < s.dag.length := by
      intro mc h; split at h
      · cases h
      · exact hin.2.2.1 mc h
    exact fullBasicInv_sameDag_upd hi ⟨hin.1, (fun sh h => hi.sharedLt sh h), hpm',
      hin.2.2.2.1, hin.2.2.2.2.1, hin.2.2.2.2.2⟩
  | syncComputeMerge m => exact doSyncComputeMerge_fullBasicInv hi m
  | syncPush m la => exact doSyncPush_fullBasicInv hi m la
  | syncAdvanceLocal m =>
    dsimp only [step, doSyncAdvanceLocal]; split; · exact hi
    cases hls : (s.machines m).sync.lastShared with
    | none => exact hi
    | some sh =>
      dsimp only; split; · exact hi
      exact kernelAdvanceShared_fullBasicInv hi m sh (hi.lastSharedLt m sh hls)
  | syncReceiveVersions m => exact doSyncReceiveVersions_fullBasicInv hi m
  | syncCloseRemote m => exact doSyncCloseRemote_fullBasicInv hi m
  | syncReenqueueReverted m => exact doSyncReenqueueReverted_fullBasicInv hi m
  | killSync m =>
    exact fullBasicInv_sameDag_upd hi ⟨hi.mainLt m, (fun _ h => by cases h), (fun _ h => by cases h),
      hi.knownVerLt m, hi.landingsMatch m, hi.changeLatestLt m⟩
  | setOnline m _ => exact fullBasicInv_sameDag_upd hi (machineBounds_of_inv hi m)
  | setPreLandBlock m _ => exact fullBasicInv_sameDag_upd hi (machineBounds_of_inv hi m)
  | resetRemote =>
    exact { toBasicInv := { hi.toBasicInv with sharedLt := (fun _ h => by cases h), vrefsLt := (fun _ h => by cases h) }
            changeLatestLt := hi.changeLatestLt }
  | forcePushRemote target =>
    dsimp only [step, doForcePushRemote]; split
    · rename_i hlt
      exact { toBasicInv := { hi.toBasicInv with sharedLt := fun sh h => by simp at h; subst h; exact hlt }
              changeLatestLt := hi.changeLatestLt }
    · exact hi
  | remoteDirectCommit p tag edits frg => exact doRemoteDirectCommit_fullBasicInv hi p tag edits frg
  | forgetMachine target =>
    refine { toBasicInv := { hi.toBasicInv with vrefsLt := fun vr h => ?_ }
             changeLatestLt := hi.changeLatestLt }
    dsimp only [step, doForgetMachine] at h; rw [List.mem_filter] at h; exact hi.vrefsLt vr h.1
  | reinstallMachine m =>
    dsimp only [step, doReinstallMachine]; split; · exact hi
    have hshB := buildStatusSheetAt_ver_lt (cfg := cfg) (d := s.dag) (m := m) (ms := s.machines m)
      (seq := max (s.machines m).sheetSeq (match findRemoteSheet s.remote.sheets m with | some rs => rs.seq | none => 0) + 1)
      (hi.knownVerLt m) (hi.changeLatestLt m)
    exact fullBasicInv_sameDag_upd_rem hi (machineBounds_of_inv hi m) hi.sharedLt
      (rebuildMachineVersionRefs_lt hi.vrefsLt hshB.1 hshB.2)
  | deliverStaleSheet m _ _ =>
    dsimp only [step, doDeliverStaleSheet]; split; · exact hi
    exact fullBasicInv_sameDag_upd hi (machineBounds_of_inv hi m)
  | loseSelfSeq m => exact fullBasicInv_sameDag_upd hi (machineBounds_of_inv hi m)
  | dupSitePush _ _ _ _ =>
    unfold step doDupSitePush; dsimp only
    have hite : ∀ (b : Bool) (shs : List (MachineId × RemoteSheet)),
        FullBasicInv cfg (if b then s else { s with remote := { s.remote with sheets := shs } }) :=
      fun b shs => by cases b <;> exact { toBasicInv := { hi.toBasicInv with }, changeLatestLt := hi.changeLatestLt }
    exact hite _ _

/-- Every reachable state under ANY `cfg` and ANY action filter satisfies `FullBasicInv cfg`. -/
theorem reach_fullBasicInv {cfg : Cfg} {allowed : Act → Prop} {s : State}
    (hr : Reach cfg allowed s) : FullBasicInv cfg s := by
  induction hr with
  | init => exact initState_fullBasicInv cfg
  | step a _ _ ih => exact step_fullBasicInv ih a

theorem reach_basicInv {cfg : Cfg} {allowed : Act → Prop} {s : State}
    (hr : Reach cfg allowed s) : BasicInv cfg s :=
  (reach_fullBasicInv hr).toBasicInv

theorem run_dagPrefix (cfg : Cfg) (s : State) (acts : List Act) :
    DagPrefix s.dag (run cfg s acts).dag := by
  induction acts generalizing s with
  | nil => exact DagPrefix.refl _
  | cons a rest ih =>
    exact DagPrefix.trans (step_dagPrefix cfg s a) (ih (step cfg s a))

end Multi
