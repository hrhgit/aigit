import AigitFormal.Multi.OwnerLive
import AigitFormal.Multi.Identity

/-!
# Multi-machine protocol: Property 8 (`一直往前走`, Single Push Race) (`Live.lean`)

Defines `selfSheetOk`, `machineReady`, and `readyToPush`, and proves:
* `inspectSelfSheet_of_ready` & `doSyncPush_advances_of_ready`
* **Property 8 (`push_race_progress`)**: When any list of `(machine, lostAnswer)` racers executes
  `syncPush` in any order, if at least one racer is `readyToPush s m sh`, then `remote.shared`
  strictly advances to a strict descendant `sh' ≠ sh`.
(Multi-round progress and progress with `抢输` losers are proved in `ConvergeFair.lean`.)
-/

namespace Multi

/-- Remote holds no conflicting or forgotten self-sheet for machine `m`. -/
def selfSheetOk (s : State) (m : MachineId) : Prop :=
  ∀ rs, findRemoteSheet s.remote.sheets m = some rs →
    ∃ sh0, rs = .active sh0 ∧ sh0.site = (s.machines m).site

/-- Machine `m` is online, neither forgotten nor duplicate-ID, and has a non-conflicting remote
self-sheet. -/
def machineReady (s : State) (m : MachineId) : Prop :=
  (s.machines m).online = true ∧
  (s.machines m).forgotten = false ∧
  (s.machines m).dupMachine = false ∧
  selfSheetOk s m

/-- Machine `m` is ready to push a strict descendant of `sh`. -/
def readyToPush (s : State) (m : MachineId) (sh : CommitId) : Prop :=
  machineReady s m ∧
  ∃ t, pushTargetOf s m = some t ∧ isAncestor s.dag sh t = true ∧ t ≠ sh

theorem inspectSelfSheet_of_ready {s : State} {m : MachineId} (hself : selfSheetOk s m) :
    (inspectSelfSheet {} s m (s.machines m)).2 = true ∧
    (inspectSelfSheet {} s m (s.machines m)).1.main = (s.machines m).main ∧
    (inspectSelfSheet {} s m (s.machines m)).1.changes = (s.machines m).changes ∧
    (inspectSelfSheet {} s m (s.machines m)).1.knownVersions = (s.machines m).knownVersions ∧
    (inspectSelfSheet {} s m (s.machines m)).1.online = (s.machines m).online ∧
    (inspectSelfSheet {} s m (s.machines m)).1.forgotten = (s.machines m).forgotten ∧
    (inspectSelfSheet {} s m (s.machines m)).1.dupMachine = (s.machines m).dupMachine ∧
    (inspectSelfSheet {} s m (s.machines m)).1.site = (s.machines m).site ∧
    (inspectSelfSheet {} s m (s.machines m)).1.preLandBlocksRollback = (s.machines m).preLandBlocksRollback := by
  unfold inspectSelfSheet
  cases hr : findRemoteSheet s.remote.sheets m with
  | none => exact ⟨rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl, rfl⟩
  | some rs =>
    rcases hself rs hr with ⟨sh0, rfl, hsite⟩
    simp [hsite]

theorem doSyncPush_advances_of_ready {s : State} {m : MachineId} {sh : CommitId}
    (hrem : s.remote.shared = some sh) (hr : readyToPush s m sh) (la : Bool) :
    ∃ sh', (doSyncPush {} s m la).remote.shared = some sh' ∧
      isAncestor (doSyncPush {} s m la).dag sh sh' = true ∧ sh' ≠ sh := by
  rcases hr with ⟨⟨hon, hnf, hnd, hself⟩, t, hpt, hanc, hne⟩
  have hin := inspectSelfSheet_of_ready hself
  unfold doSyncPush
  simp only [hon, hnf, hnd, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte,
    hin.1, Bool.not_true]
  have hsh : (match pushTargetOf s m with
      | none => (s.remote.shared, (s.machines m).sync.lastShared)
      | some t0 =>
        if (match s.remote.shared with | none => true | some cur => isAncestor s.dag cur t0) = true then
          (some t0, if la = true then none else some t0)
        else (s.remote.shared, (s.machines m).sync.lastShared)).1 = some t := by
    rw [hpt, hrem]; simp [hanc]
  split <;> exact ⟨t, hsh, hanc, hne⟩

/-- **Property 8 (`一直往前走`, single push race)**: Whenever a list of `(machine, lostAnswer)`
racers executes `syncPush` in any order, if at least one racer is `readyToPush s m sh`, then
`remote.shared` strictly advances to a strict descendant `sh' ≠ sh`. -/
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
            · split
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
      · injection hhead with hmEq _; subst hmEq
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
            · split
              · rfl
              · split <;> rfl
          have hmach1 : (step {} s (.syncPush m0 la0)).machines mr = s.machines mr := by
            unfold step doSyncPush; dsimp only
            split
            · rfl
            · split
              · exact updMachine_other hneM
              · split <;> exact updMachine_other hneM
          have hshSheet1 : findRemoteSheet (step {} s (.syncPush m0 la0)).remote.sheets mr =
              findRemoteSheet s.remote.sheets mr := by
            unfold step doSyncPush; dsimp only
            split
            · rfl
            · split
              · rfl
              · split
                · exact findRemoteSheet_upsert_other s.remote.sheets _ hneM
                · rfl
          rcases hmrReady with ⟨⟨hon, hnf, hnd, hself⟩, t, hpt, hanc, hne⟩
          refine ⟨⟨by rw [hmach1]; exact hon, by rw [hmach1]; exact hnf,
            by rw [hmach1]; exact hnd, fun rs hrs => by rw [hshSheet1] at hrs; rw [hmach1]; exact hself rs hrs⟩,
            t, ?_, by rw [hdag1]; exact hanc, hne⟩
          unfold pushTargetOf at hpt ⊢; rw [hmach1, hdag1]; exact hpt
        exact ih hi1 hsh1 ⟨(mr, lar), htail, hmrReady1⟩

end Multi
