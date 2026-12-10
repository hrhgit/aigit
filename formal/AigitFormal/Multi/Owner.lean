import AigitFormal.Multi.Restart
import AigitFormal.Multi.SheetInv

/-!
# Multi-machine protocol: Property 7 (`改动开关跟归属走`, Safety & Rules 5–6)

Proves all safety facets of Property 7 (`docs/multi/versions.md`, `remote.md`, Rules 5–6,
F-03, F-04, F-21):
* `closeOneChange_missing_seen`, `missing_sheet_keeps_open`, and `resetRemote_keeps_open` (without
  `killSync`!): missing remote sheets or an empty reset remote never close any change.
* `stale_sheet_ignored`, `acceptRemoteSheet_seq_mono`, and `reinstall_overrides_forgotten` (F-04):
  unified monotonic `seq` over BOTH `.active` and `.forgotten` sheets; stale sheets never overwrite,
  and re-install supersedes `.forgotten`.
* `forgotten_closes_all`: a `.forgotten` sheet closes open changes of that owner.
* `landing_entry_closes_when_live`, `landing_entry_unseen_or_unsettled_stays_open`, and
  `unseen_revert_blocks_close`: Rule 6 bullet 3 & bullet 4 safety.
* `f03_live_landing_never_misclosed_plain` (F-03 / Review 1.7): whenever a change has ANY live
  landing on `ms.main` (even if `m` has not received its version commit yet and even if
  `sheet.landed` is empty!), `closeOneChange {}` NEVER miscloses it as `.closed`.
-/

namespace Multi

/-! ## Missing sheet & empty remote reset -/

/-- When `m` did not see `e.owner`'s sheet on the remote in its last pull (`seenSheets`),
`closeOneChange {}` leaves `e` unchanged. -/
theorem closeOneChange_missing_seen (s : State) (m : MachineId) (ms : MachineState)
    (e : ChangeEntry) (hnone : findRemoteSheet ms.seenSheets e.owner = none) :
    closeOneChange {} s m ms e = e := by
  unfold closeOneChange
  by_cases h1 : (e.owner == m || e.closed.isSome) = true
  · simp [h1]
  · simp only [h1, Bool.false_eq_true, ↓reduceIte, hnone]

/-- When `m` has no accepted sheet for `e.owner`, `closeOneChange {}` leaves `e` unchanged. -/
theorem closeOneChange_missing_accepted (s : State) (m : MachineId) (ms : MachineState)
    (e : ChangeEntry) (hnone : findRemoteSheet ms.acceptedSheets e.owner = none) :
    closeOneChange {} s m ms e = e := by
  unfold closeOneChange
  by_cases h1 : (e.owner == m || e.closed.isSome) = true
  · simp [h1]
  · simp only [h1, Bool.false_eq_true, ↓reduceIte]
    cases findRemoteSheet ms.seenSheets e.owner <;> simp [hnone]

private theorem reconcile_preserves_open_mem (cfg : Cfg) (d : Dag) (ms : MachineState)
    {e : ChangeEntry} (he : e ∈ ms.changes) (hopen : e.closed = none) :
    e ∈ (reconcileChangesOnMain cfg d ms).changes := by
  unfold reconcileChangesOnMain; dsimp only
  rw [List.mem_map]; exact ⟨e, he, by rw [hopen]⟩

private theorem receiveOneVersion_fromLanding_preserves_open (cfg : Cfg) (d : Dag)
    (m : MachineId) (ms : MachineState) (ver : CommitId)
    {e : ChangeEntry} (he : e ∈ ms.changes) (hopen : e.closed = none) :
    e ∈ (receiveOneVersion cfg d m ms ver true).changes ∧
    (receiveOneVersion cfg d m ms ver true).seenSheets = ms.seenSheets := by
  unfold receiveOneVersion; dsimp only
  cases commitVersionInfo d ver with
  | none => exact ⟨he, rfl⟩
  | some info =>
    dsimp only
    split
    · exact ⟨he, rfl⟩
    · cases hf : findChange ms.changes info.1 with
      | some e0 =>
        dsimp only
        split
        · exact ⟨he, rfl⟩
        · simp only [↓reduceIte]
          split
          · exact ⟨he, rfl⟩
          · exact ⟨reconcile_preserves_open_mem cfg d _ he hopen, rfl⟩
      | none =>
        have hne : e.id ≠ info.1 := by
          intro hid
          have hsome := List.find?_eq_none.mp hf e he
          simp [hid] at hsome
        have hmemUp : e ∈ upsertChange ms.changes
            { id := info.1, owner := info.2.2.1, closed := none, latest := ver, nextVerSeq := info.2.1 } := by
          have haux : ∀ cs : List ChangeEntry, e ∈ cs →
              e ∈ upsertChange cs { id := info.1, owner := info.2.2.1, closed := none, latest := ver, nextVerSeq := info.2.1 } := by
            intro cs; induction cs with
            | nil => intro h; cases h
            | cons x rest ih =>
              intro hx; unfold upsertChange; dsimp only
              split
              · rename_i hxid
                have hxeq : x.id = info.1 := beq_iff_eq.mp hxid
                simp only [List.mem_cons] at hx ⊢
                rcases hx with rfl | hrest
                · exact absurd hxeq hne
                · exact Or.inr hrest
              · simp only [List.mem_cons] at hx ⊢
                rcases hx with rfl | hrest
                · exact Or.inl rfl
                · exact Or.inr (ih hrest)
          exact haux ms.changes he
        exact ⟨reconcile_preserves_open_mem cfg d _ hmemUp hopen, rfl⟩

/-- When `m` did not see `owner`'s sheet on the remote (`seenSheets`), `doSyncCloseRemote {}`
never closes any open change owned by `owner`. -/
theorem missing_sheet_keeps_open {s : State} {m owner : MachineId}
    (hnone : findRemoteSheet (s.machines m).seenSheets owner = none)
    {e : ChangeEntry} (he : e ∈ (s.machines m).changes) (hown : e.owner = owner)
    (hopen : e.closed = none) :
    e ∈ ((doSyncCloseRemote {} s m).machines m).changes := by
  have hlandPres : ∀ (sheet : StatusSheet) (ms : MachineState),
      e ∈ ms.changes → ms.seenSheets = (s.machines m).seenSheets →
      e ∈ (receiveLandedFromSheet {} s.dag m ms sheet false).changes ∧
      (receiveLandedFromSheet {} s.dag m ms sheet false).seenSheets = (s.machines m).seenSheets := by
    intro sheet; unfold receiveLandedFromSheet; generalize sheet.landed = les
    induction les with
    | nil => intro ms h1 h2; exact ⟨h1, h2⟩
    | cons le rest ih =>
      intro ms h1 h2; simp only [List.foldl_cons]
      have hst : e ∈ (if decide (le.ver < s.dag.length) && !ms.knownVersions.contains le.ver then
            if (match findChange ms.changes le.change with | some e0 => e0.closed.isNone | none => false) then
              receiveOneVersion {} s.dag m ms le.ver true else ms else ms).changes ∧
          (if decide (le.ver < s.dag.length) && !ms.knownVersions.contains le.ver then
            if (match findChange ms.changes le.change with | some e0 => e0.closed.isNone | none => false) then
              receiveOneVersion {} s.dag m ms le.ver true else ms else ms).seenSheets = (s.machines m).seenSheets := by
        split
        · cases findChange ms.changes le.change with
          | none => exact ⟨h1, h2⟩
          | some e0 =>
            dsimp only; split
            · have hr := receiveOneVersion_fromLanding_preserves_open {} s.dag m ms le.ver h1 hopen
              exact ⟨hr.1, hr.2.trans h2⟩
            · exact ⟨h1, h2⟩
        · exact ⟨h1, h2⟩
      exact ih _ hst.1 hst.2
  have hfoldPres : ∀ (ps : List (MachineId × RemoteSheet)) (ms : MachineState),
      e ∈ ms.changes → ms.seenSheets = (s.machines m).seenSheets →
      let ms' := ps.foldl (fun acc (other, rs) =>
        if other == m || (findRemoteSheet acc.seenSheets other).isNone then acc
        else match rs with | .forgotten _ => acc | .active sheet => receiveLandedFromSheet {} s.dag m acc sheet false) ms
      e ∈ ms'.changes ∧ ms'.seenSheets = (s.machines m).seenSheets := by
    intro ps; induction ps with
    | nil => intro ms h1 h2; exact ⟨h1, h2⟩
    | cons p rest ih =>
      intro ms h1 h2; simp only [List.foldl_cons]
      have hst : e ∈ (if p.1 == m || (findRemoteSheet ms.seenSheets p.1).isNone then ms
            else match p.2 with | .forgotten _ => ms | .active sheet => receiveLandedFromSheet {} s.dag m ms sheet false).changes ∧
          (if p.1 == m || (findRemoteSheet ms.seenSheets p.1).isNone then ms
            else match p.2 with | .forgotten _ => ms | .active sheet => receiveLandedFromSheet {} s.dag m ms sheet false).seenSheets =
          (s.machines m).seenSheets := by
        split
        · exact ⟨h1, h2⟩
        · cases p.2 with
          | forgotten _ => exact ⟨h1, h2⟩
          | active sheet => exact hlandPres sheet ms h1 h2
      exact ih _ hst.1 hst.2
  unfold doSyncCloseRemote; dsimp only
  split
  · exact he
  · dsimp only; rw [updMachine_same, List.mem_map]
    let ms1 := if (s.machines m).online then
        (s.machines m).acceptedSheets.foldl (fun acc (other, rs) =>
          if other == m || (findRemoteSheet acc.seenSheets other).isNone then acc
          else match rs with | .forgotten _ => acc | .active sheet => receiveLandedFromSheet {} s.dag m acc sheet false) (s.machines m)
      else s.machines m
    have hms1 : e ∈ ms1.changes ∧ ms1.seenSheets = (s.machines m).seenSheets := by
      dsimp only [ms1]; cases (s.machines m).online
      · simp only [Bool.false_eq_true, ↓reduceIte]; exact ⟨he, trivial⟩
      · simp only [↓reduceIte]; exact hfoldPres _ (s.machines m) he rfl
    refine ⟨e, hms1.1, closeOneChange_missing_seen s m ms1 e ?_⟩
    rw [hms1.2, hown]; exact hnone

/-- After the remote is wiped (`resetRemote`), running `syncPull` + `syncCloseRemote` on an online
machine (WITHOUT needing `killSync`!) leaves every change of `m` completely untouched. -/
theorem resetRemote_keeps_open {s : State} {m : MachineId}
    (hon : (s.machines m).online = true) :
    let s' := run {} s [.resetRemote, .syncPull m, .syncCloseRemote m]
    (s'.machines m).changes = (s.machines m).changes := by
  have hmapEmpty : ∀ (s1 : State) (ms1 : MachineState), ms1.seenSheets = [] →
      ms1.changes.map (closeOneChange {} s1 m ms1) = ms1.changes := by
    intro s1 ms1 hse
    exact List.map_id'' (fun e => closeOneChange_missing_seen s1 m ms1 e (by simp [findRemoteSheet, hse])) ms1.changes
  have hcloseSeenEmpty : ∀ s1 : State, (s1.machines m).seenSheets = [] →
      ((doSyncCloseRemote {} s1 m).machines m).changes = (s1.machines m).changes := by
    intro s1 hse; unfold doSyncCloseRemote; dsimp only
    split
    · rfl
    · dsimp only; rw [updMachine_same]; dsimp only
      cases (s1.machines m).online
      · simp only [Bool.false_eq_true, ↓reduceIte]; exact hmapEmpty s1 (s1.machines m) hse
      · simp only [↓reduceIte]
        have hf : (s1.machines m).acceptedSheets.foldl (fun acc x =>
            if x.1 == m || (findRemoteSheet acc.seenSheets x.1).isNone then acc
            else match x.2 with | .forgotten _ => acc | .active sheet => receiveLandedFromSheet {} s1.dag m acc sheet false)
            (s1.machines m) = s1.machines m := by
          generalize (s1.machines m).acceptedSheets = ps
          induction ps with
          | nil => rfl
          | cons p rest ih =>
            simp only [List.foldl_cons, hse, findRemoteSheet, List.find?_nil, Option.map_none,
              Option.isNone_none, Bool.or_true, ↓reduceIte]; exact ih
        exact (congrArg (fun ms0 => ms0.changes.map (closeOneChange {} s1 m ms0)) hf).trans
          (hmapEmpty s1 (s1.machines m) hse)
  let s1 := doSyncPull {} (doResetRemote s) m
  change ((doSyncCloseRemote {} s1 m).machines m).changes = (s.machines m).changes
  cases hfg : (s.machines m).forgotten <;> cases hdp : (s.machines m).dupMachine
  · have hnil : findRemoteSheet [] m = none := rfl
    have hs1Se : (s1.machines m).seenSheets = [] := by
      dsimp only [s1, doSyncPull, doResetRemote, inspectSelfSheet]
      simp [hon, hfg, hdp, hnil, updMachine_same]
    have hs1Ch : (s1.machines m).changes = (s.machines m).changes := by
      dsimp only [s1, doSyncPull, doResetRemote, inspectSelfSheet]
      simp [hon, hfg, hdp, hnil, updMachine_same]
    rw [hcloseSeenEmpty s1 hs1Se, hs1Ch]
  · simp [s1, doSyncPull, doResetRemote, doSyncCloseRemote, hon, hfg, hdp]
  · simp [s1, doSyncPull, doResetRemote, doSyncCloseRemote, hon, hfg, hdp]
  · simp [s1, doSyncPull, doResetRemote, doSyncCloseRemote, hon, hfg, hdp]

/-! ## Unified monotonic `seq` over `.active` and `.forgotten` (F-04) -/

/-- **F-04**: Delivering ANY stale remote sheet (`rs.seq ≤ cur.seq`, whether `.active` or
`.forgotten`!) never overwrites `m`'s persistent `acceptedSheets`. -/
theorem stale_sheet_ignored {s : State} {m other : MachineId} {cur rs : RemoteSheet}
    (hcur : findRemoteSheet (s.machines m).acceptedSheets other = some cur)
    (hle : rs.seq ≤ cur.seq) :
    ((doDeliverStaleSheet {} s m other rs).machines m).acceptedSheets =
      (s.machines m).acceptedSheets := by
  unfold doDeliverStaleSheet; dsimp only
  split
  · rfl
  · dsimp only; rw [updMachine_same]
    unfold acceptRemoteSheet
    simp only [Bool.false_eq_true, ↓reduceIte, hcur]
    have hnotLt : ¬ cur.seq < rs.seq := Nat.not_lt.mpr hle
    simp [hnotLt]

/-- `acceptRemoteSheet {}` is monotonically non-decreasing in `RemoteSheet.seq` across BOTH
`.active` and `.forgotten` sheets. -/
theorem acceptRemoteSheet_seq_mono (accepted : List (MachineId × RemoteSheet))
    (other : MachineId) (rs : RemoteSheet) :
    ∀ cur, findRemoteSheet accepted other = some cur →
      ∃ nxt, findRemoteSheet (acceptRemoteSheet {} accepted other rs) other = some nxt ∧
        cur.seq ≤ nxt.seq := by
  intro cur hcur
  unfold acceptRemoteSheet
  simp only [Bool.false_eq_true, ↓reduceIte, hcur]
  by_cases hlt : cur.seq < rs.seq
  · simp only [hlt, ↓reduceIte]
    exact ⟨rs, findRemoteSheet_upsert_same accepted other rs, Nat.le_of_lt hlt⟩
  · simp only [hlt, ↓reduceIte]
    exact ⟨cur, hcur, Nat.le_refl _⟩

/-- **F-04 re-install supersedes `.forgotten`**: Forgetting `ow` writes `.forgotten fSeq`;
re-installing `ow` writes `.active sh` with `fSeq < sh.seq`, which `acceptRemoteSheet {}` accepts
over `.forgotten fSeq`. -/
theorem reinstall_overrides_forgotten {s : State} {ow : MachineId}
    (hon : (s.machines ow).online = true) (hnotd : (s.machines ow).dupMachine = false) :
    let s1 := doForgetMachine s ow
    let s2 := doReinstallMachine {} s1 ow
    ∃ fSeq sh,
      findRemoteSheet s1.remote.sheets ow = some (.forgotten fSeq) ∧
      findRemoteSheet s2.remote.sheets ow = some (.active sh) ∧
      fSeq < sh.seq ∧
      ∀ accepted, findRemoteSheet accepted ow = some (.forgotten fSeq) →
        findRemoteSheet (acceptRemoteSheet {} accepted ow (.active sh)) ow = some (.active sh) := by
  dsimp only
  let oldSeq := match findRemoteSheet s.remote.sheets ow with | some rs => rs.seq | none => 0
  let s1 := doForgetMachine s ow
  have hfg1 : findRemoteSheet s1.remote.sheets ow = some (.forgotten (oldSeq + 1)) := by
    dsimp only [s1, doForgetMachine]
    exact findRemoteSheet_upsert_same s.remote.sheets ow (.forgotten (oldSeq + 1))
  let s2 := doReinstallMachine {} s1 ow
  have hon1 : (s1.machines ow).online = true := hon
  have hnd1 : (s1.machines ow).dupMachine = false := hnotd
  have hrem2 : ∃ sh, findRemoteSheet s2.remote.sheets ow = some (.active sh) ∧ oldSeq + 1 < sh.seq := by
    dsimp only [s2]; unfold doReinstallMachine
    simp only [hon1, hnd1, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte, hfg1]
    refine ⟨_, findRemoteSheet_upsert_same s1.remote.sheets ow _, ?_⟩
    unfold buildStatusSheetAt; dsimp only [RemoteSheet.seq]
    exact Nat.lt_succ_of_le (Nat.le_max_right _ _)
  rcases hrem2 with ⟨sh, hsh2, hlt⟩
  refine ⟨oldSeq + 1, sh, hfg1, hsh2, hlt, fun accepted hacc => ?_⟩
  unfold acceptRemoteSheet
  simp only [Bool.false_eq_true, ↓reduceIte, hacc, RemoteSheet.seq, hlt]
  exact findRemoteSheet_upsert_same accepted ow (.active sh)

/-! ## Forgotten machine, Rule 6 `landed` entries, unseen reverts, and F-03 safety -/

/-- When `owner`'s sheet is seen on remote and accepted as `.forgotten _`, `closeOneChange {}`
closes every open change of `owner ≠ m`. -/
theorem forgotten_closes_all {s : State} {m : MachineId} {e : ChangeEntry}
    {seenRs : RemoteSheet} {fSeq : Nat}
    (hownNe : e.owner ≠ m) (hopen : e.closed = none)
    (hseen : findRemoteSheet (s.machines m).seenSheets e.owner = some seenRs)
    (hfg : findRemoteSheet (s.machines m).acceptedSheets e.owner = some (.forgotten fSeq)) :
    (closeOneChange {} s m (s.machines m) e).closed = some .closed := by
  unfold closeOneChange
  simp [beq_false_of_ne hownNe, hopen, hseen, hfg]

/-- **Rule 6 bullet 3**: If `ch` is absent from `sheet.changes`, all `sheet.landed` entries for
`ch` are on `m.main`, and at least one is commit-live with known live version, `closeOneChange {}`
closes `e` as `.landed`. -/
theorem landing_entry_closes_when_live {s : State} {m : MachineId} {e : ChangeEntry}
    {seenRs : RemoteSheet} {sheet : StatusSheet} {le : LandedSheetEntry}
    (hownNe : e.owner ≠ m) (hopen : e.closed = none)
    (hseen : findRemoteSheet (s.machines m).seenSheets e.owner = some seenRs)
    (hacc : findRemoteSheet (s.machines m).acceptedSheets e.owner = some (.active sheet))
    (hnotOpen : sheet.changes.any (fun p => p.1 == e.id) = false)
    (hallAnc : (sheet.landed.filter fun x => x.change == e.id).all
      (fun x => isAncestor s.dag x.landCommit (s.machines m).main) = true)
    (hleMem : le ∈ sheet.landed) (hleCh : le.change = e.id)
    (hliveC : isCommitLive s.dag (s.machines m).main le.landCommit = true)
    (hkv : (s.machines m).knownVersions.contains le.ver = true)
    (hliveV : liveVersion false s.dag (s.machines m).main e.id le.ver = true) :
    (closeOneChange {} s m (s.machines m) e).closed = some .landed := by
  have hmemF : le ∈ sheet.landed.filter (fun x => x.change == e.id) :=
    List.mem_filter.mpr ⟨hleMem, beq_iff_eq.mpr hleCh⟩
  have hne : (sheet.landed.filter (fun x => x.change == e.id)).isEmpty = false := by
    cases h0 : sheet.landed.filter (fun x => x.change == e.id)
    · rw [h0] at hmemF; cases hmemF
    · rfl
  have hany : (sheet.landed.filter (fun x => x.change == e.id)).any (fun x =>
      isCommitLive s.dag (s.machines m).main x.landCommit &&
      (s.machines m).knownVersions.contains x.ver &&
      liveVersion false s.dag (s.machines m).main e.id x.ver) = true :=
    List.any_eq_true.mpr ⟨le, hmemF, by simp only [hliveC, hkv, hliveV, Bool.and_true]⟩
  unfold closeOneChange
  simp only [beq_false_of_ne hownNe, hopen, Option.isSome_none, Bool.or_false,
    Bool.false_eq_true, ↓reduceIte, hseen, hacc, hnotOpen, hne, hallAnc, Bool.not_true, hany]

/-- **Rule 6 bullet 3 (fixes R6-3)**: If ANY `le ∈ sheet.landed` for `ch` has NOT yet reached
`m.main` (`isAncestor = false`), `closeOneChange {}` waits and leaves `e` open. -/
theorem landing_entry_unseen_or_unsettled_stays_open {s : State} {m : MachineId} {e : ChangeEntry}
    {seenRs : RemoteSheet} {sheet : StatusSheet} {le : LandedSheetEntry}
    (hownNe : e.owner ≠ m) (hopen : e.closed = none)
    (hseen : findRemoteSheet (s.machines m).seenSheets e.owner = some seenRs)
    (hacc : findRemoteSheet (s.machines m).acceptedSheets e.owner = some (.active sheet))
    (hnotOpen : sheet.changes.any (fun p => p.1 == e.id) = false)
    (hleMem : le ∈ sheet.landed) (hleCh : le.change = e.id)
    (hnotAnc : isAncestor s.dag le.landCommit (s.machines m).main = false) :
    closeOneChange {} s m (s.machines m) e = e := by
  have hmemF : le ∈ sheet.landed.filter (fun x => x.change == e.id) :=
    List.mem_filter.mpr ⟨hleMem, beq_iff_eq.mpr hleCh⟩
  have hne : (sheet.landed.filter (fun x => x.change == e.id)).isEmpty = false := by
    cases h0 : sheet.landed.filter (fun x => x.change == e.id)
    · rw [h0] at hmemF; cases hmemF
    · rfl
  have hallF : (sheet.landed.filter (fun x => x.change == e.id)).all
      (fun x => isAncestor s.dag x.landCommit (s.machines m).main) = false := by
    cases h0 : (sheet.landed.filter (fun x => x.change == e.id)).all
        (fun x => isAncestor s.dag x.landCommit (s.machines m).main)
    · rfl
    · have := List.all_eq_true.mp h0 le hmemF; rw [this] at hnotAnc; cases hnotAnc
  unfold closeOneChange
  simp [beq_false_of_ne hownNe, hopen, hseen, hacc, hnotOpen, hne, hallF]

/-- **Rule 6 bullet 4 (Q4 safety)**: If a revert of `ch` on `m.main` is NOT yet in
`sheet.syncedShared` and `ch` has no live landing in `sheet.landed`, `closeOneChange {}` refuses
to close `e`. -/
theorem unseen_revert_blocks_close {s : State} {m : MachineId} {e : ChangeEntry}
    {seenRs : RemoteSheet} {sheet : StatusSheet} {r : CommitId}
    (hownNe : e.owner ≠ m) (hopen : e.closed = none)
    (hseen : findRemoteSheet (s.machines m).seenSheets e.owner = some seenRs)
    (hacc : findRemoteSheet (s.machines m).acceptedSheets e.owner = some (.active sheet))
    (hnotLive : ∀ le ∈ sheet.landed, le.change = e.id → isCommitLive s.dag (s.machines m).main le.landCommit = false)
    (hrMem : r ∈ revertsOfChange s.dag (s.machines m).main e.id)
    (hrUnseen : isAncestor s.dag r sheet.syncedShared = false) :
    closeOneChange {} s m (s.machines m) e = e := by
  have hrevTrue : ((revertsOfChange s.dag (s.machines m).main e.id).any
      fun x => !isAncestor s.dag x sheet.syncedShared) = true :=
    List.any_eq_true.mpr ⟨r, hrMem, by simp [hrUnseen]⟩
  have hnoCLive : ((sheet.landed.filter (fun x => x.change == e.id)).any
      fun le => isCommitLive s.dag (s.machines m).main le.landCommit &&
        !(s.machines m).knownVersions.contains le.ver) = false := by
    cases h0 : (sheet.landed.filter (fun x => x.change == e.id)).any
        (fun le => isCommitLive s.dag (s.machines m).main le.landCommit &&
          !(s.machines m).knownVersions.contains le.ver)
    · rfl
    · rw [List.any_eq_true] at h0; rcases h0 with ⟨le, hm, hl⟩
      rw [List.mem_filter] at hm
      have := hnotLive le hm.1 (beq_iff_eq.mp hm.2); simp [this] at hl
  have hnoVLive : ((sheet.landed.filter (fun x => x.change == e.id)).any fun le =>
      isCommitLive s.dag (s.machines m).main le.landCommit &&
      (s.machines m).knownVersions.contains le.ver &&
      liveVersion false s.dag (s.machines m).main e.id le.ver) = false := by
    cases h0 : (sheet.landed.filter (fun x => x.change == e.id)).any (fun le =>
        isCommitLive s.dag (s.machines m).main le.landCommit &&
        (s.machines m).knownVersions.contains le.ver &&
        liveVersion false s.dag (s.machines m).main e.id le.ver)
    · rfl
    · rw [List.any_eq_true] at h0; rcases h0 with ⟨le, hm, hl⟩
      rw [List.mem_filter] at hm
      have := hnotLive le hm.1 (beq_iff_eq.mp hm.2); simp [this] at hl
  unfold closeOneChange
  simp only [beq_false_of_ne hownNe, hopen, Option.isSome_none, Bool.or_false,
    Bool.false_eq_true, ↓reduceIte, hseen, hacc, hrevTrue, Bool.or_true, hnoCLive, hnoVLive]
  split
  · rfl
  · split
    · rfl
    · split <;> rfl

/-- **F-03 & Review 1.7 general safety**: Whenever `ch` has ANY trunk-live landing on `ms.main`
(`changeHasAnyTrunkLiveLanding = true`) — even if `m` has NOT yet received its version commit AND
even if `sheet.landed` is already empty! — `closeOneChange {}` with an `.active` sheet NEVER
miscloses `e` as `some .closed`. -/
theorem f03_live_landing_never_misclosed_plain {s : State} {m : MachineId} {ms : MachineState}
    {e : ChangeEntry} {sheet : StatusSheet}
    (hopen : e.closed = none)
    (hacc : findRemoteSheet ms.acceptedSheets e.owner = some (.active sheet))
    (htrunkLive : changeHasAnyTrunkLiveLanding false s.dag ms.main e.id = true) :
    (closeOneChange {} s m ms e).closed ≠ some .closed := by
  unfold closeOneChange
  simp only [hopen, Option.isSome_none, Bool.or_false, Bool.false_eq_true, ↓reduceIte]
  split
  · simp [hopen]
  · cases findRemoteSheet ms.seenSheets e.owner with
    | none => simp [hopen]
    | some _ =>
      rw [hacc]; dsimp only
      split
      · simp [hopen]
      · repeat (first | split | simp [hopen] | simp [htrunkLive])

end Multi
