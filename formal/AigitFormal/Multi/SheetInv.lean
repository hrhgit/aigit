import AigitFormal.Multi.ChangeInv

/-!
# Multi-machine protocol: Status-sheet `seq` / `site` invariants (`SheetInv`, F-04, F-06, F-16)

Proves `reach_sheetInv` under `cfg = {}` and `Act.isNormalNoFake` (all `Act.isNormal` actions
except forged stale-sheet injection, INCLUDING `loseSelfSeq`, `forgetMachine`, `reinstallMachine`,
`killSync`, `setOnline`, `setPreLandBlock`):
* Every machine has `site = m` and `dupMachine = false`.
* `remote.sheets` has unique machine keys and active sheets carry `site = m`.
* Every peer sheet in `acceptedSheets` has `seq ≤ remote.sheets[other].seq`, guaranteeing that
  an owner's fresh push (`seq = max local rem + 1`) is ALWAYS strictly newer and accepted.
-/

namespace Multi

/-- Normal actions without forged stale-sheet injection (allows `loseSelfSeq`, `forgetMachine`,
`reinstallMachine`, `killSync`, `setOnline`, `setPreLandBlock`, and all local/sync actions). -/
def Act.isNormalNoFake : Act → Bool
  | .deliverStaleSheet _ _ _ => false
  | a                        => a.isNormal

/-- Inductive invariant on machine identities, remote status sheets, and peer `acceptedSheets`
under `cfg = {}` and `Act.isNormalNoFake`. -/
structure SheetInv (s : State) : Prop where
  siteEq        : ∀ m, (s.machines m).site = m
  noDup         : ∀ m, (s.machines m).dupMachine = false
  remoteUnique  : List.Pairwise (fun a b => a.1 ≠ b.1) s.remote.sheets
  remoteSite    : ∀ m sh, findRemoteSheet s.remote.sheets m = some (.active sh) → sh.site = m
  acceptedSeqLe : ∀ m other rs,
    findRemoteSheet (s.machines m).acceptedSheets other = some rs →
    ∃ rRem, findRemoteSheet s.remote.sheets other = some rRem ∧ rs.seq ≤ rRem.seq

theorem initState_sheetInv : SheetInv initState where
  siteEq        := fun _ => rfl
  noDup         := fun _ => rfl
  remoteUnique  := List.Pairwise.nil
  remoteSite    := fun _ _ h => by cases h
  acceptedSeqLe := fun _ _ _ h => by cases h

private theorem sheetInv_upd_meta_full {s : State} (hs : SheetInv s) {d' : Dag} {rem' : RemoteState}
    {m : MachineId} {ms' : MachineState}
    (hsh : rem'.sheets = s.remote.sheets)
    (hsite : ms'.site = (s.machines m).site) (hdup : ms'.dupMachine = (s.machines m).dupMachine)
    (hacc : ms'.acceptedSheets = (s.machines m).acceptedSheets) :
    SheetInv { dag := d', remote := rem', machines := updMachine s.machines m ms' } where
  siteEq := fun x => by
    dsimp only; by_cases h : x = m
    · subst h; rw [updMachine_same, hsite]; exact hs.siteEq x
    · rw [updMachine_other h]; exact hs.siteEq x
  noDup := fun x => by
    dsimp only; by_cases h : x = m
    · subst h; rw [updMachine_same, hdup]; exact hs.noDup x
    · rw [updMachine_other h]; exact hs.noDup x
  remoteUnique := hsh ▸ hs.remoteUnique
  remoteSite := fun x sh hf => hs.remoteSite x sh (hsh ▸ hf)
  acceptedSeqLe := fun x other rs hfind => by
    dsimp only at hfind ⊢; rw [hsh]
    by_cases h : x = m
    · subst h; rw [updMachine_same, hacc] at hfind; exact hs.acceptedSeqLe x other rs hfind
    · rw [updMachine_other h] at hfind; exact hs.acceptedSeqLe x other rs hfind

private theorem inspectSelfSheet_sheetInv {s : State} (hs : SheetInv s) (m : MachineId) :
    (inspectSelfSheet {} s m (s.machines m)).1.site = m ∧
    (inspectSelfSheet {} s m (s.machines m)).1.dupMachine = false ∧
    (inspectSelfSheet {} s m (s.machines m)).1.acceptedSheets = (s.machines m).acceptedSheets := by
  unfold inspectSelfSheet; dsimp only
  cases h : findRemoteSheet s.remote.sheets m with
  | none => exact ⟨hs.siteEq m, hs.noDup m, rfl⟩
  | some rs =>
    cases rs with
    | forgotten _ => exact ⟨hs.siteEq m, hs.noDup m, rfl⟩
    | active sh =>
      have hshSite : sh.site = m := hs.remoteSite m sh h
      have hmsSite : (s.machines m).site = m := hs.siteEq m
      dsimp only
      rw [hshSite, hmsSite]
      simp only [bne_self_eq_false, Bool.and_false, Bool.false_eq_true, ↓reduceIte]
      exact ⟨trivial, hs.noDup m, trivial⟩

private theorem sheetInv_upd_remote_bump {s : State} (hs : SheetInv s) {m : MachineId}
    {rsNew : RemoteSheet} {ms' : MachineState} {rem' : RemoteState}
    (hremSh : rem'.sheets = upsertRemoteSheet s.remote.sheets m rsNew)
    (hsiteNew : ∀ sh, rsNew = .active sh → sh.site = m)
    (hbump : ∀ rOld, findRemoteSheet s.remote.sheets m = some rOld → rOld.seq ≤ rsNew.seq)
    (hsite : ms'.site = m) (hdup : ms'.dupMachine = false)
    (hacc : ms'.acceptedSheets = (s.machines m).acceptedSheets) :
    SheetInv { s with remote := rem', machines := updMachine s.machines m ms' } where
  siteEq := fun x => by
    dsimp only; by_cases h : x = m
    · subst h; rw [updMachine_same]; exact hsite
    · rw [updMachine_other h]; exact hs.siteEq x
  noDup := fun x => by
    dsimp only; by_cases h : x = m
    · subst h; rw [updMachine_same]; exact hdup
    · rw [updMachine_other h]; exact hs.noDup x
  remoteUnique := by dsimp only; rw [hremSh]; exact upsertRemoteSheet_unique hs.remoteUnique m rsNew
  remoteSite := fun x sh hfind => by
    dsimp only at hfind; rw [hremSh] at hfind
    by_cases h : x = m
    · subst h; rw [findRemoteSheet_upsert_same] at hfind
      injection hfind with heq; exact hsiteNew sh heq
    · rw [findRemoteSheet_upsert_other _ _ h] at hfind; exact hs.remoteSite x sh hfind
  acceptedSeqLe := fun x other rs hfind => by
    dsimp only at hfind ⊢
    have hfind' : findRemoteSheet (s.machines x).acceptedSheets other = some rs := by
      by_cases h : x = m
      · subst h; rw [updMachine_same, hacc] at hfind; exact hfind
      · rw [updMachine_other h] at hfind; exact hfind
    rcases hs.acceptedSeqLe x other rs hfind' with ⟨rOld, hOld, hle⟩
    rw [hremSh]
    by_cases ho : other = m
    · subst ho; rw [findRemoteSheet_upsert_same]
      exact ⟨rsNew, rfl, Nat.le_trans hle (hbump rOld hOld)⟩
    · rw [findRemoteSheet_upsert_other _ _ ho]; exact ⟨rOld, hOld, hle⟩

private theorem receiveOneVersion_sheet_meta (cfg : Cfg) (d : Dag) (m : MachineId)
    (ms : MachineState) (ver : CommitId) (fl : Bool) :
    (receiveOneVersion cfg d m ms ver fl).site = ms.site ∧
    (receiveOneVersion cfg d m ms ver fl).dupMachine = ms.dupMachine ∧
    (receiveOneVersion cfg d m ms ver fl).acceptedSheets = ms.acceptedSheets := by
  unfold receiveOneVersion; dsimp only
  cases commitVersionInfo d ver with
  | none => exact ⟨rfl, rfl, rfl⟩
  | some info =>
    dsimp only; split
    · exact ⟨rfl, rfl, rfl⟩
    · cases findChange ms.changes info.1 with
      | none => exact ⟨rfl, rfl, rfl⟩
      | some _ =>
        dsimp only; split
        · exact ⟨rfl, rfl, rfl⟩
        · split
          · split <;> exact ⟨rfl, rfl, rfl⟩
          · split <;> exact ⟨rfl, rfl, rfl⟩

private theorem receiveLandedFromSheet_sheet_meta (cfg : Cfg) (d : Dag) (m : MachineId)
    (ms : MachineState) (sheet : StatusSheet) (allowNew : Bool) :
    (receiveLandedFromSheet cfg d m ms sheet allowNew).site = ms.site ∧
    (receiveLandedFromSheet cfg d m ms sheet allowNew).dupMachine = ms.dupMachine ∧
    (receiveLandedFromSheet cfg d m ms sheet allowNew).acceptedSheets = ms.acceptedSheets := by
  unfold receiveLandedFromSheet; generalize sheet.landed = les
  induction les generalizing ms with
  | nil => exact ⟨rfl, rfl, rfl⟩
  | cons le rest ih =>
    simp only [List.foldl_cons]
    let a := if (decide (le.ver < d.length) && !ms.knownVersions.contains le.ver) then
        if (match findChange ms.changes le.change with | some e => e.closed.isNone | none => allowNew) then
          receiveOneVersion cfg d m ms le.ver true else ms else ms
    have hs : a.site = ms.site ∧ a.dupMachine = ms.dupMachine ∧ a.acceptedSheets = ms.acceptedSheets := by
      dsimp only [a]; split
      · cases findChange ms.changes le.change <;> dsimp only <;>
          (split; exact receiveOneVersion_sheet_meta ..; exact ⟨rfl, rfl, rfl⟩)
      · exact ⟨rfl, rfl, rfl⟩
    have hr := ih a
    exact ⟨hr.1.trans hs.1, hr.2.1.trans hs.2.1, hr.2.2.trans hs.2.2⟩

private theorem kernelLandVersion_sheetInv {s : State} (hs : SheetInv s) (m : MachineId)
    (ver : CommitId) : SheetInv (kernelLandVersion {} s m ver) := by
  unfold kernelLandVersion; dsimp only
  split
  · exact hs
  · cases commitVersionInfo s.dag ver with
    | none => exact hs
    | some info =>
      dsimp only
      cases findChange (s.machines m).changes info.1 with
      | none => exact hs
      | some _ =>
        dsimp only
        split
        · exact hs
        · split
          · exact hs
          · split
            · exact hs
            · split
              · exact hs
              · cases merge3Tree (treeOf s.dag info.2.2.2) (treeOf s.dag ver) (treeOf s.dag (s.machines m).main) with
                | conflict _ => exact sheetInv_upd_meta_full hs rfl rfl rfl rfl
                | ok _ =>
                  dsimp only; split
                  · exact sheetInv_upd_meta_full hs rfl rfl rfl rfl
                  · exact sheetInv_upd_meta_full hs rfl rfl rfl rfl

private theorem kernelRollback_sheetInv {s : State} (hs : SheetInv s) (m : MachineId)
    (target : CommitId) (sb : Option MachineId) {s' : State}
    (hok : kernelRollback {} s m target sb = .ok s') : SheetInv s' := by
  unfold kernelRollback at hok; dsimp only at hok
  split at hok
  · cases hok
  · split at hok
    · cases hok
    · split at hok
      · cases hok
      · injection hok with heq; subst heq
        exact sheetInv_upd_meta_full hs rfl rfl rfl rfl

theorem step_sheetInv {s : State} (hs : SheetInv s) {a : Act} (hn : a.isNormalNoFake = true) :
    SheetInv (step {} s a) := by
  cases a with
  | resetRemote => simp [Act.isNormalNoFake, Act.isNormal] at hn
  | forcePushRemote _ => simp [Act.isNormalNoFake, Act.isNormal] at hn
  | dupSitePush _ _ _ _ => simp [Act.isNormalNoFake, Act.isNormal] at hn
  | deliverStaleSheet _ _ _ => simp [Act.isNormalNoFake] at hn
  | remoteDirectCommit p tag edits frg =>
    cases frg with
    | some _ => simp [Act.isNormalNoFake, Act.isNormal] at hn
    | none =>
      unfold step doRemoteDirectCommit; dsimp only; split
      · exact { hs with }
      · exact hs
  | localPublish m ch base edits =>
    unfold step doLocalPublish; dsimp only; split
    · exact hs
    · cases findChange (s.machines m).changes ch with
      | none => exact sheetInv_upd_meta_full hs rfl rfl rfl rfl
      | some _ =>
        dsimp only; split
        · exact hs
        · exact sheetInv_upd_meta_full hs rfl rfl rfl rfl
  | localClose m ch reason =>
    unfold step doLocalClose; dsimp only
    cases findChange (s.machines m).changes ch with
    | none => exact hs
    | some _ =>
      dsimp only; split
      · exact hs
      · split
        · exact hs
        · exact sheetInv_upd_meta_full hs rfl rfl rfl rfl
  | localLand m ver => exact kernelLandVersion_sheetInv hs m ver
  | localRevert m lc =>
    dsimp only [step]
    cases h : kernelRevertLanding {} s m lc none with
    | ok s' =>
      unfold kernelRevertLanding at h; dsimp only at h
      split at h
      · split at h
        · cases h
        · split at h
          · cases h
          · split at h
            · cases h
            · split at h
              · cases h
              · injection h with heq; subst heq
                exact sheetInv_upd_meta_full hs rfl rfl rfl rfl
      · cases h
    | _ => exact hs
  | localRollback m target =>
    dsimp only [step]
    cases h : kernelRollback {} s m target none with
    | ok s' => exact kernelRollback_sheetInv hs m target none h
    | _ => exact hs
  | localGitCommit m tag edits => exact sheetInv_upd_meta_full hs rfl rfl rfl rfl
  | syncAsk m =>
    unfold step doSyncAsk; dsimp only; split
    · exact hs
    · have hin := inspectSelfSheet_sheetInv hs m
      exact sheetInv_upd_meta_full hs rfl (hin.1.trans (hs.siteEq m).symm) (hin.2.1.trans (hs.noDup m).symm) hin.2.2
  | syncPull m =>
    unfold step doSyncPull; dsimp only; split
    · exact hs
    · have hin := inspectSelfSheet_sheetInv hs m
      split
      · exact sheetInv_upd_meta_full hs rfl (hin.1.trans (hs.siteEq m).symm) (hin.2.1.trans (hs.noDup m).symm) hin.2.2
      · have hfold : ∀ (ps : List (MachineId × RemoteSheet)) (acc : List (MachineId × RemoteSheet)),
            (∀ p ∈ ps, findRemoteSheet s.remote.sheets p.1 = some p.2) →
            (∀ o rs, findRemoteSheet acc o = some rs → ∃ rRem, findRemoteSheet s.remote.sheets o = some rRem ∧ rs.seq ≤ rRem.seq) →
            ∀ o rs, findRemoteSheet (ps.foldl (fun acc (other, rs) =>
              if other == m then acc else acceptRemoteSheet {} acc other rs) acc) o = some rs →
              ∃ rRem, findRemoteSheet s.remote.sheets o = some rRem ∧ rs.seq ≤ rRem.seq := by
          intro ps; induction ps with
          | nil => intro _ _ h; exact h
          | cons p rest ih =>
            intro acc hps hacc; simp only [List.foldl_cons]
            apply ih _ (fun q hq => hps q (List.Mem.tail _ hq))
            intro o rs hf; split at hf
            · exact hacc o rs hf
            · unfold acceptRemoteSheet at hf
              simp only [Bool.false_eq_true, ↓reduceIte] at hf
              cases hfind : findRemoteSheet acc p.1 with
              | none =>
                rw [hfind] at hf; dsimp only at hf
                by_cases ho : o = p.1
                · subst ho; rw [findRemoteSheet_upsert_same] at hf
                  injection hf with heq; subst heq
                  exact ⟨p.2, hps p (List.Mem.head _), Nat.le_refl _⟩
                · rw [findRemoteSheet_upsert_other _ _ ho] at hf; exact hacc o rs hf
              | some old =>
                rw [hfind] at hf; dsimp only at hf
                split at hf
                · by_cases ho : o = p.1
                  · subst ho; rw [findRemoteSheet_upsert_same] at hf
                    injection hf with heq; subst heq
                    exact ⟨p.2, hps p (List.Mem.head _), Nat.le_refl _⟩
                  · rw [findRemoteSheet_upsert_other _ _ ho] at hf; exact hacc o rs hf
                · exact hacc o rs hf
        exact {
          siteEq := fun x => by
            dsimp only; by_cases h : x = m
            · subst h; rw [updMachine_same]; exact hin.1
            · rw [updMachine_other h]; exact hs.siteEq x
          noDup := fun x => by
            dsimp only; by_cases h : x = m
            · subst h; rw [updMachine_same]; exact hin.2.1
            · rw [updMachine_other h]; exact hs.noDup x
          remoteUnique := hs.remoteUnique
          remoteSite := hs.remoteSite
          acceptedSeqLe := fun x o rs hf => by
            dsimp only at hf ⊢; by_cases h : x = m
            · subst h; rw [updMachine_same] at hf
              exact hfold s.remote.sheets _ (fun p hp => mem_findRemoteSheet_of_unique hs.remoteUnique hp)
                (fun o' rs' h' => hs.acceptedSeqLe x o' rs' (hin.2.2 ▸ h')) o rs hf
            · rw [updMachine_other h] at hf; exact hs.acceptedSeqLe x o rs hf
        }
  | syncComputeMerge m =>
    unfold step doSyncComputeMerge; dsimp only; split
    · exact hs
    · cases (s.machines m).sync.lastShared with
      | none => exact sheetInv_upd_meta_full hs rfl rfl rfl rfl
      | some sh =>
        dsimp only; split
        · exact sheetInv_upd_meta_full hs rfl rfl rfl rfl
        · split
          · exact sheetInv_upd_meta_full hs rfl rfl rfl rfl
          · split
            · simp only [Bool.false_and, Bool.false_eq_true, ↓reduceIte]
              exact sheetInv_upd_meta_full hs rfl rfl rfl rfl
            · cases merge3Tree (treeOf s.dag (mergeBase s.dag sh (s.machines m).main))
                  (treeOf s.dag sh) (treeOf s.dag (s.machines m).main) with
              | ok _ =>
                simp only [Bool.false_eq_true, ↓reduceIte]
                exact sheetInv_upd_meta_full hs rfl rfl rfl rfl
              | conflict cfiles =>
                simp only [Bool.false_eq_true, ↓reduceIte]
                unfold rollbackLostRace; dsimp only; split
                · exact sheetInv_upd_meta_full hs rfl rfl rfl rfl
                · split
                  · exact sheetInv_upd_meta_full hs rfl rfl rfl rfl
                  · rename_i target _ _
                    cases hrb : kernelRollback {} s m target (some m) with
                    | ok s' =>
                      dsimp only
                      exact sheetInv_upd_meta_full (kernelRollback_sheetInv hs m target (some m) hrb) rfl rfl rfl rfl
                    | preLandBlocked => exact sheetInv_upd_meta_full hs rfl rfl rfl rfl
                    | noop => exact sheetInv_upd_meta_full hs rfl rfl rfl rfl
  | syncPush m la =>
    unfold step doSyncPush; dsimp only; split
    · exact hs
    · have hin := inspectSelfSheet_sheetInv hs m
      split
      · exact sheetInv_upd_meta_full hs rfl (hin.1.trans (hs.siteEq m).symm) (hin.2.1.trans (hs.noDup m).symm) hin.2.2
      · rename_i hok
        have hnotf : ∀ fSeq, findRemoteSheet s.remote.sheets m ≠ some (.forgotten fSeq) := by
          intro fSeq heq; unfold inspectSelfSheet at hok; rw [heq] at hok; simp at hok
        have hseqGe : ∀ rOld, findRemoteSheet s.remote.sheets m = some rOld →
            rOld.seq ≤ (inspectSelfSheet {} s m (s.machines m)).1.sheetSeq := by
          intro rOld hrOld
          cases rOld with
          | forgotten fSeq => exact absurd hrOld (hnotf fSeq)
          | active sh =>
            unfold inspectSelfSheet; rw [hrOld]; dsimp only
            have hshS := hs.remoteSite m sh hrOld
            have hmsS := hs.siteEq m
            simp only [hshS, hmsS, bne_self_eq_false, Bool.and_false, Bool.false_eq_true, ↓reduceIte]
            exact Nat.le_max_right _ _
        split
        · exact sheetInv_upd_remote_bump hs rfl
            (fun sh h => by injection h with heq; rw [← heq]; exact hin.1)
            (fun rOld hrOld => Nat.le_trans (hseqGe rOld hrOld) (Nat.le_succ _))
            hin.1 hin.2.1 hin.2.2
        · exact sheetInv_upd_meta_full hs rfl (hin.1.trans (hs.siteEq m).symm) (hin.2.1.trans (hs.noDup m).symm) hin.2.2
  | syncAdvanceLocal m =>
    unfold step doSyncAdvanceLocal; dsimp only; split
    · exact hs
    · cases (s.machines m).sync.lastShared with
      | none => exact hs
      | some _ =>
        simp only [Bool.false_and, Bool.false_eq_true, ↓reduceIte]
        unfold kernelAdvanceShared; dsimp only; split
        · exact hs
        · exact sheetInv_upd_meta_full hs rfl rfl rfl rfl
  | syncReceiveVersions m =>
    unfold step doSyncReceiveVersions; dsimp only; split
    · exact hs
    · have h1 : ∀ (ps : List (MachineId × RemoteSheet)) (acc : MachineState),
          let a1 := ps.foldl (fun acc p =>
            if p.1 == m then acc
            else match p.2 with
              | .forgotten _ => acc
              | .active sheet =>
                let accA := sheet.changes.foldl (fun acc2 c =>
                  if c.2 < s.dag.length then receiveOneVersion {} s.dag m acc2 c.2 false else acc2) acc
                receiveLandedFromSheet {} s.dag m accA sheet true) acc
          a1.site = acc.site ∧ a1.dupMachine = acc.dupMachine ∧ a1.acceptedSheets = acc.acceptedSheets := by
        intro ps; induction ps with
        | nil => intro _; exact ⟨rfl, rfl, rfl⟩
        | cons p rest ih =>
          intro acc; simp only [List.foldl_cons]
          let a0 := if p.1 == m then acc else match p.2 with
              | .forgotten _ => acc
              | .active sheet =>
                let accA := sheet.changes.foldl (fun acc2 c =>
                  if c.2 < s.dag.length then receiveOneVersion {} s.dag m acc2 c.2 false else acc2) acc
                receiveLandedFromSheet {} s.dag m accA sheet true
          have hp : a0.site = acc.site ∧ a0.dupMachine = acc.dupMachine ∧ a0.acceptedSheets = acc.acceptedSheets := by
            dsimp only [a0]; split
            · exact ⟨rfl, rfl, rfl⟩
            · cases p.2 with
              | forgotten _ => exact ⟨rfl, rfl, rfl⟩
              | active sheet =>
                have hA : ∀ (cs : List (ChangeId × CommitId)) (a0 : MachineState),
                    let b := cs.foldl (fun acc2 c =>
                      if c.2 < s.dag.length then receiveOneVersion {} s.dag m acc2 c.2 false else acc2) a0
                    b.site = a0.site ∧ b.dupMachine = a0.dupMachine ∧ b.acceptedSheets = a0.acceptedSheets := by
                  intro cs; induction cs with
                  | nil => intro _; exact ⟨rfl, rfl, rfl⟩
                  | cons c crest ih2 =>
                    intro a0; simp only [List.foldl_cons]
                    let b0 := if c.2 < s.dag.length then receiveOneVersion {} s.dag m a0 c.2 false else a0
                    have hc : b0.site = a0.site ∧ b0.dupMachine = a0.dupMachine ∧ b0.acceptedSheets = a0.acceptedSheets := by
                      dsimp only [b0]; split
                      · exact receiveOneVersion_sheet_meta ..
                      · exact ⟨rfl, rfl, rfl⟩
                    have hr := ih2 b0
                    exact ⟨hr.1.trans hc.1, hr.2.1.trans hc.2.1, hr.2.2.trans hc.2.2⟩
                have ha := hA sheet.changes acc
                have hb := receiveLandedFromSheet_sheet_meta {} s.dag m
                  (sheet.changes.foldl (fun acc2 c =>
                    if c.2 < s.dag.length then receiveOneVersion {} s.dag m acc2 c.2 false else acc2) acc)
                  sheet true
                exact ⟨hb.1.trans ha.1, hb.2.1.trans ha.2.1, hb.2.2.trans ha.2.2⟩
          have hr := ih a0
          exact ⟨hr.1.trans hp.1, hr.2.1.trans hp.2.1, hr.2.2.trans hp.2.2⟩
      have h2 : ∀ (vrs : List VersionRef) (acc : MachineState),
          let b := vrs.foldl (fun acc vr =>
            if vr.owner == m then acc
            else if !(landingCommitsFor s.dag acc.main vr.change vr.ver).isEmpty then
              receiveOneVersion {} s.dag m acc vr.ver true
            else acc) acc
          b.site = acc.site ∧ b.dupMachine = acc.dupMachine ∧ b.acceptedSheets = acc.acceptedSheets := by
        intro vrs; induction vrs with
        | nil => intro _; exact ⟨rfl, rfl, rfl⟩
        | cons vr rest ih =>
          intro acc; simp only [List.foldl_cons]
          let b0 := if vr.owner == m then acc
              else if !(landingCommitsFor s.dag acc.main vr.change vr.ver).isEmpty then
                receiveOneVersion {} s.dag m acc vr.ver true else acc
          have hv : b0.site = acc.site ∧ b0.dupMachine = acc.dupMachine ∧ b0.acceptedSheets = acc.acceptedSheets := by
            dsimp only [b0]; split
            · exact ⟨rfl, rfl, rfl⟩
            · split
              · exact receiveOneVersion_sheet_meta ..
              · exact ⟨rfl, rfl, rfl⟩
          have hr := ih b0
          exact ⟨hr.1.trans hv.1, hr.2.1.trans hv.2.1, hr.2.2.trans hv.2.2⟩
      let ms1 := (s.machines m).acceptedSheets.foldl (fun acc p =>
        if p.1 == m then acc
        else match p.2 with
          | .forgotten _ => acc
          | .active sheet =>
            let accA := sheet.changes.foldl (fun acc2 c =>
              if c.2 < s.dag.length then receiveOneVersion {} s.dag m acc2 c.2 false else acc2) acc
            receiveLandedFromSheet {} s.dag m accA sheet true) (s.machines m)
      have ha : ms1.site = (s.machines m).site ∧ ms1.dupMachine = (s.machines m).dupMachine ∧ ms1.acceptedSheets = (s.machines m).acceptedSheets :=
        h1 (s.machines m).acceptedSheets (s.machines m)
      have hb := h2 s.remote.versionRefs ms1
      apply sheetInv_upd_meta_full hs rfl
      · cases ms1.online
        · simp only [Bool.false_eq_true, ↓reduceIte]; exact ha.1
        · simp only [↓reduceIte]; exact hb.1.trans ha.1
      · cases ms1.online
        · simp only [Bool.false_eq_true, ↓reduceIte]; exact ha.2.1
        · simp only [↓reduceIte]; exact hb.2.1.trans ha.2.1
      · cases ms1.online
        · simp only [Bool.false_eq_true, ↓reduceIte]; exact ha.2.2
        · simp only [↓reduceIte]; exact hb.2.2.trans ha.2.2
  | syncCloseRemote m =>
    unfold step doSyncCloseRemote; dsimp only; split
    · exact hs
    · have hpre : ∀ (ps : List (MachineId × RemoteSheet)) (acc : MachineState),
          let b := ps.foldl (fun acc p =>
            if p.1 == m || (findRemoteSheet acc.seenSheets p.1).isNone then acc
            else match p.2 with
              | .forgotten _ => acc
              | .active sheet => receiveLandedFromSheet {} s.dag m acc sheet false) acc
          b.site = acc.site ∧ b.dupMachine = acc.dupMachine ∧ b.acceptedSheets = acc.acceptedSheets := by
        intro ps; induction ps with
        | nil => intro _; exact ⟨rfl, rfl, rfl⟩
        | cons p rest ih =>
          intro acc; simp only [List.foldl_cons]
          let b0 := if p.1 == m || (findRemoteSheet acc.seenSheets p.1).isNone then acc
              else match p.2 with | .forgotten _ => acc | .active sheet => receiveLandedFromSheet {} s.dag m acc sheet false
          have hp : b0.site = acc.site ∧ b0.dupMachine = acc.dupMachine ∧ b0.acceptedSheets = acc.acceptedSheets := by
            dsimp only [b0]; split
            · exact ⟨rfl, rfl, rfl⟩
            · cases p.2 with | forgotten _ => exact ⟨rfl, rfl, rfl⟩ | active _ => exact receiveLandedFromSheet_sheet_meta ..
          have hr := ih b0
          exact ⟨hr.1.trans hp.1, hr.2.1.trans hp.2.1, hr.2.2.trans hp.2.2⟩
      have hp := hpre (s.machines m).acceptedSheets (s.machines m)
      apply sheetInv_upd_meta_full hs rfl
      · cases (s.machines m).online
        · simp only [Bool.false_eq_true, ↓reduceIte]
        · simp only [↓reduceIte]; exact hp.1
      · cases (s.machines m).online
        · simp only [Bool.false_eq_true, ↓reduceIte]
        · simp only [↓reduceIte]; exact hp.2.1
      · cases (s.machines m).online
        · simp only [Bool.false_eq_true, ↓reduceIte]
        · simp only [↓reduceIte]; exact hp.2.2
  | syncReenqueueReverted m =>
    unfold step doSyncReenqueueReverted; dsimp only
    simp only [Bool.not_false, Bool.and_self, Bool.false_eq_true, ↓reduceIte]
    split
    · exact hs
    · generalize pendingSyncReverts false true true s.dag (s.machines m).sync.lastShared (s.machines m).main m = revs
      have hfold : ∀ (rs : List (CommitId × CommitId × CommitId × CommitId)) (acc : State),
          SheetInv acc →
          SheetInv (rs.foldl (fun acc (_, targetL, ver, entryC) =>
            let mcur := acc.machines m
            let alreadyLive := match commitLanding acc.dag targetL with
              | some (ch, _) => liveVersion false acc.dag mcur.main ch ver
              | none         => false
            let alreadyAsked := mcur.reqLog.any (fun r => r.ver == ver && isAncestor acc.dag entryC r.mainAt)
            if alreadyLive || alreadyAsked then acc
            else kernelLandVersion {} acc m ver) acc) := by
        intro rs; induction rs with
        | nil => intro _ h; exact h
        | cons r rest ih =>
          intro acc hacc; simp only [List.foldl_cons]; apply ih
          by_cases hcond : ((match commitLanding acc.dag r.2.1 with
            | some (ch, _) => liveVersion false acc.dag (acc.machines m).main ch r.2.2.1
            | none => false) ||
            (acc.machines m).reqLog.any (fun r_1 => r_1.ver == r.2.2.1 && isAncestor acc.dag r.2.2.2 r_1.mainAt)) = true
          · simp only [hcond, ↓reduceIte]; exact hacc
          · simp only [hcond, Bool.false_eq_true, ↓reduceIte]; exact kernelLandVersion_sheetInv hacc m r.2.2.1
      exact hfold revs s hs
  | killSync m => exact sheetInv_upd_meta_full hs rfl rfl rfl rfl
  | setOnline m _ => exact sheetInv_upd_meta_full hs rfl rfl rfl rfl
  | setPreLandBlock m _ => exact sheetInv_upd_meta_full hs rfl rfl rfl rfl
  | loseSelfSeq m => exact sheetInv_upd_meta_full hs rfl rfl rfl rfl
  | forgetMachine target =>
    unfold step doForgetMachine; dsimp only
    exact {
      siteEq := hs.siteEq
      noDup := hs.noDup
      remoteUnique := upsertRemoteSheet_unique hs.remoteUnique target _
      remoteSite := fun x sh hfind => by
        by_cases h : x = target
        · subst h; rw [findRemoteSheet_upsert_same] at hfind; cases hfind
        · rw [findRemoteSheet_upsert_other _ _ h] at hfind; exact hs.remoteSite x sh hfind
      acceptedSeqLe := fun x o rs hf => by
        rcases hs.acceptedSeqLe x o rs hf with ⟨rOld, hOld, hle⟩
        by_cases ho : o = target
        · subst ho; rw [findRemoteSheet_upsert_same, hOld]
          exact ⟨.forgotten (rOld.seq + 1), rfl, Nat.le_trans hle (Nat.le_succ _)⟩
        · rw [findRemoteSheet_upsert_other _ _ ho]; exact ⟨rOld, hOld, hle⟩
    }
  | reinstallMachine m =>
    unfold step doReinstallMachine; dsimp only; split
    · exact hs
    · exact sheetInv_upd_remote_bump hs rfl
        (fun sh h => by injection h with heq; rw [← heq]; exact hs.siteEq m)
        (fun rOld hrOld => by rw [hrOld]; exact Nat.le_trans (Nat.le_max_right _ _) (Nat.le_succ _))
        (hs.siteEq m) (hs.noDup m) rfl

theorem reach_sheetInv {s : State} (hr : Reach {} (fun a => a.isNormalNoFake = true) s) :
    SheetInv s := by
  induction hr with
  | init => exact initState_sheetInv
  | step a ha _ ih => exact step_sheetInv ih ha

end Multi
