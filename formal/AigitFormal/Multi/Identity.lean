import AigitFormal.Multi.Owner

/-!
# Multi-machine protocol: Machine-ID collision, CAS, and lost `seq` (F-06)

Formalizes and proves the F-06 identity-protection properties:
* `dup_machine_stops_all_sync`: once `dupMachine = true`, every sync step (`syncAsk`, `syncPull`,
  `syncComputeMerge`, `syncPush`, `syncAdvanceLocal`, `syncReceiveVersions`, `syncCloseRemote`,
  `syncReenqueueReverted`, `reinstallMachine`, `deliverStaleSheet`) is an exact no-op.
* `dup_machine_detected_no_overwrite`: when `remote.sheets` already holds an `.active` sheet for
  `m` with a different `site ≠ (s.machines m).site`, `syncAsk`, `syncPull`, and `syncPush` all
  flag `dupMachine = true` on `m` and leave `s.remote` (and every other machine) completely
  untouched — preventing the colliding machine from overwriting `remote.sheets` or causing peers
  to misclose changes.
* `dupSitePush_rejected_by_cas`: a colliding site (`site ≠ (s.machines m).site`) attempting
  `dupSitePush` while `remote.sheets[m]` already holds `m`'s sheet is rejected (`= s`).
* `loseSelfSeq_cas_protects_and_pull_recovers`: losing local `sheetSeq`/`selfSheetSeen`
  (`loseSelfSeq`) causes a direct `syncPush` to fail CAS (leaving `remote.sheets` and
  `remote.versionRefs` untouched when `remote.sheets[m] = some _`), and a subsequent `syncPull`
  recovers `sheetSeq ≥ sh.seq` and `selfSheetSeen = some (.active sh)` so the next `syncPush`
  succeeds with strictly larger `seq = sh.seq + 1`.
-/

namespace Multi

/-- Predicate for actions belonging to machine `m`'s sync program (or re-install/stale-sheet
delivery on `m`). -/
def Act.isSyncOf (m : MachineId) : Act → Bool
  | .syncAsk m'              => m' == m
  | .syncPull m'             => m' == m
  | .syncComputeMerge m'     => m' == m
  | .syncPush m' _           => m' == m
  | .syncAdvanceLocal m'     => m' == m
  | .syncReceiveVersions m'  => m' == m
  | .syncCloseRemote m'      => m' == m
  | .syncReenqueueReverted m' => m' == m
  | .reinstallMachine m'     => m' == m
  | .deliverStaleSheet m' _ _ => m' == m
  | _                        => false

/-- **F-06 (stopped colliding machine)**: Once `(s.machines m).dupMachine = true`, EVERY sync
action of `m` is an exact no-op (`step {} s a = s`), so the colliding machine stays stopped and
cannot push sheets, advance remote, or overwrite anything. -/
theorem dup_machine_stops_all_sync {s : State} {m : MachineId}
    (hdup : (s.machines m).dupMachine = true) {a : Act} (hsync : a.isSyncOf m = true) :
    step {} s a = s := by
  cases a with
  | syncAsk m' =>
    have heq : m' = m := beq_iff_eq.mp hsync; subst heq
    unfold step doSyncAsk; simp [hdup]
  | syncPull m' =>
    have heq : m' = m := beq_iff_eq.mp hsync; subst heq
    unfold step doSyncPull; simp [hdup]
  | syncComputeMerge m' =>
    have heq : m' = m := beq_iff_eq.mp hsync; subst heq
    unfold step doSyncComputeMerge; simp [hdup]
  | syncPush m' la =>
    have heq : m' = m := beq_iff_eq.mp hsync; subst heq
    unfold step doSyncPush; simp [hdup]
  | syncAdvanceLocal m' =>
    have heq : m' = m := beq_iff_eq.mp hsync; subst heq
    unfold step doSyncAdvanceLocal; simp [hdup]
  | syncReceiveVersions m' =>
    have heq : m' = m := beq_iff_eq.mp hsync; subst heq
    unfold step doSyncReceiveVersions; simp [hdup]
  | syncCloseRemote m' =>
    have heq : m' = m := beq_iff_eq.mp hsync; subst heq
    unfold step doSyncCloseRemote; simp [hdup]
  | syncReenqueueReverted m' =>
    have heq : m' = m := beq_iff_eq.mp hsync; subst heq
    unfold step doSyncReenqueueReverted; simp [hdup]
  | reinstallMachine m' =>
    have heq : m' = m := beq_iff_eq.mp hsync; subst heq
    unfold step doReinstallMachine; simp [hdup]
  | deliverStaleSheet m' _ _ =>
    have heq : m' = m := beq_iff_eq.mp hsync; subst heq
    unfold step doDeliverStaleSheet; simp [hdup]
  | _ => simp [Act.isSyncOf] at hsync

private theorem inspectSelfSheet_site_mismatch {s : State} {m : MachineId} {sh : StatusSheet}
    (hrem : findRemoteSheet s.remote.sheets m = some (.active sh))
    (hne : sh.site ≠ (s.machines m).site) :
    (inspectSelfSheet {} s m (s.machines m)).2 = false ∧
    (inspectSelfSheet {} s m (s.machines m)).1.dupMachine = true := by
  unfold inspectSelfSheet
  simp [hrem, bne_iff_ne.mpr hne]

/-- **F-06 (detection without overwrite)**: If `remote.sheets[m]` already holds an active sheet
from a different physical site (`sh.site ≠ (s.machines m).site`), then `syncAsk`, `syncPull`, and
`syncPush` all detect the collision, mark `dupMachine = true`, and leave `s.remote` and every
other machine untouched. -/
theorem dup_machine_detected_no_overwrite {s : State} {m : MachineId} {sh : StatusSheet}
    (hon : (s.machines m).online = true)
    (hnotf : (s.machines m).forgotten = false)
    (hrem : findRemoteSheet s.remote.sheets m = some (.active sh))
    (hne : sh.site ≠ (s.machines m).site) :
    ((doSyncAsk {} s m).remote = s.remote ∧ ((doSyncAsk {} s m).machines m).dupMachine = true) ∧
    ((doSyncPull {} s m).remote = s.remote ∧ ((doSyncPull {} s m).machines m).dupMachine = true) ∧
    (∀ la, (doSyncPush {} s m la).remote = s.remote ∧ ((doSyncPush {} s m la).machines m).dupMachine = true) := by
  have ⟨hokF, hdupT⟩ := inspectSelfSheet_site_mismatch hrem hne
  by_cases hdup : (s.machines m).dupMachine = true
  · refine ⟨?_, ?_, fun la => ?_⟩
    · unfold doSyncAsk; simp [hdup]
    · unfold doSyncPull; simp [hdup]
    · unfold doSyncPush; simp [hdup]
  · have hdupF : (s.machines m).dupMachine = false := by
      cases h0 : (s.machines m).dupMachine; rfl; exact absurd h0 hdup
    refine ⟨?_, ?_, fun la => ?_⟩
    · unfold doSyncAsk
      simp [hon, hnotf, hdupF, updMachine_same, hdupT]
    · unfold doSyncPull
      simp [hon, hnotf, hdupF, hokF, updMachine_same, hdupT]
    · unfold doSyncPush
      simp [hon, hnotf, hdupF, hokF, updMachine_same, hdupT]

/-- **F-06 (remote CAS protects against colliding site push)**: When `remote.sheets[target]` already
holds an active sheet with `site ≠ otherSite`, `doDupSitePush {}` is rejected (`= s`), so no peer
can observe a overwritten sheet or misclose changes. -/
theorem dupSitePush_rejected_by_cas {s : State} {target otherSite : MachineId}
    {sh : StatusSheet} {chs : List (ChangeId × CommitId)} {exp : Option RemoteSheet}
    (hrem : findRemoteSheet s.remote.sheets target = some (.active sh))
    (hne : sh.site ≠ otherSite) :
    doDupSitePush {} s target otherSite chs exp = s := by
  unfold doDupSitePush
  simp [hrem, hne]

/-- **F-06 (lost local `seq` / `selfSheetSeen` — CAS protection + pull recovery)**:
When machine `m` already has an active sheet `sh` on remote (`sh.site = m.site`, `sh.seq > 0`),
losing local `sheetSeq` and `selfSheetSeen` (`doLoseSelfSeq s m`):
1. causes an immediate `syncPush` to fail CAS and leave `remote.sheets` and `remote.versionRefs`
   untouched (never downgrading `sh.seq`!), and
2. running `syncPull` recovers `sheetSeq ≥ sh.seq` and `selfSheetSeen = some (.active sh)`, so
   the following `syncPush` succeeds CAS and writes a fresh sheet with `seq = sh.seq + 1 > sh.seq`
   (when `sheetSeq` was reset to 0). -/
theorem loseSelfSeq_cas_protects_and_pull_recovers {s : State} {m : MachineId}
    {sh : StatusSheet}
    (hon : (s.machines m).online = true)
    (hnotf : (s.machines m).forgotten = false)
    (hnotd : (s.machines m).dupMachine = false)
    (hrem : findRemoteSheet s.remote.sheets m = some (.active sh))
    (hsite : sh.site = (s.machines m).site) :
    let s1 := doLoseSelfSeq s m
    (∀ la, (doSyncPush {} s1 m la).remote.sheets = s.remote.sheets ∧
           (doSyncPush {} s1 m la).remote.versionRefs = s.remote.versionRefs) ∧
    (let s2 := doSyncPull {} s1 m
     (s2.machines m).sheetSeq = sh.seq ∧
     (s2.machines m).selfSheetSeen = some (.active sh) ∧
     ∃ sh', findRemoteSheet (doSyncPush {} s2 m false).remote.sheets m = some (.active sh') ∧
       sh'.seq = sh.seq + 1) := by
  let s1 := doLoseSelfSeq s m
  have hs1g : (!(s1.machines m).online || (s1.machines m).forgotten || (s1.machines m).dupMachine) = false := by
    dsimp only [s1, doLoseSelfSeq]; simp [updMachine_same, hon, hnotf, hnotd]
  have hs1Site : (s1.machines m).site = (s.machines m).site := by
    dsimp only [s1, doLoseSelfSeq]; rw [updMachine_same]
  have hs1Seen : (s1.machines m).selfSheetSeen = none := by
    dsimp only [s1, doLoseSelfSeq]; rw [updMachine_same]
  have hs1Seq : (s1.machines m).sheetSeq = 0 := by
    dsimp only [s1, doLoseSelfSeq]; rw [updMachine_same]
  have hin1 : (inspectSelfSheet {} s1 m (s1.machines m)).2 = true ∧
      (inspectSelfSheet {} s1 m (s1.machines m)).1.sheetSeq = sh.seq ∧
      (inspectSelfSheet {} s1 m (s1.machines m)).1.selfSheetSeen = some (.active sh) ∧
      (inspectSelfSheet {} s1 m (s1.machines m)).1.online = true ∧
      (inspectSelfSheet {} s1 m (s1.machines m)).1.forgotten = false ∧
      (inspectSelfSheet {} s1 m (s1.machines m)).1.dupMachine = false ∧
      (inspectSelfSheet {} s1 m (s1.machines m)).1.site = (s.machines m).site := by
    unfold inspectSelfSheet
    have hrem1 : findRemoteSheet s1.remote.sheets m = some (.active sh) := hrem
    rw [hrem1]; dsimp only
    rw [hs1Site, hsite, bne_self_eq_false]
    simp only [Bool.and_false, Bool.false_eq_true, ↓reduceIte]
    refine ⟨trivial, ?_, trivial, ?_, ?_, ?_, trivial⟩
    · rw [hs1Seq]; exact Nat.zero_max sh.seq
    · dsimp only [s1, doLoseSelfSeq]; rw [updMachine_same]; exact hon
    · dsimp only [s1, doLoseSelfSeq]; rw [updMachine_same]; exact hnotf
    · dsimp only [s1, doLoseSelfSeq]; rw [updMachine_same]; exact hnotd
  constructor
  · intro la
    change (doSyncPush {} s1 m la).remote.sheets = s.remote.sheets ∧
      (doSyncPush {} s1 m la).remote.versionRefs = s.remote.versionRefs
    unfold doSyncPush
    simp only [hs1g, Bool.false_eq_true, ↓reduceIte, hin1.1, Bool.not_true]
    have hcasF : (findRemoteSheet s1.remote.sheets m == (s1.machines m).selfSheetSeen) = false := by
      have hrem1 : findRemoteSheet s1.remote.sheets m = some (.active sh) := hrem
      rw [hrem1, hs1Seen]; rfl
    simp only [Bool.false_or, hcasF, Bool.false_eq_true, ↓reduceIte]
    exact ⟨rfl, rfl⟩
  · let s2 := doSyncPull {} s1 m
    have hs2Seq : (s2.machines m).sheetSeq = sh.seq := by
      dsimp only [s2]; unfold doSyncPull
      simp only [hs1g, Bool.false_eq_true, ↓reduceIte, hin1.1, Bool.not_true, updMachine_same, hin1.2.1]
    have hs2Seen : (s2.machines m).selfSheetSeen = some (.active sh) := by
      dsimp only [s2]; unfold doSyncPull
      simp only [hs1g, Bool.false_eq_true, ↓reduceIte, hin1.1, Bool.not_true, updMachine_same, hin1.2.2.1]
    have hs2Rem : s2.remote.sheets = s.remote.sheets := by
      dsimp only [s2]; unfold doSyncPull
      simp only [hs1g, Bool.false_eq_true, ↓reduceIte, hin1.1, Bool.not_true]; rfl
    have hs2g : (!(s2.machines m).online || (s2.machines m).forgotten || (s2.machines m).dupMachine) = false := by
      dsimp only [s2]; unfold doSyncPull
      simp only [hs1g, Bool.false_eq_true, ↓reduceIte, hin1.1, Bool.not_true, updMachine_same,
        hin1.2.2.2.1, hin1.2.2.2.2.1, hin1.2.2.2.2.2.1, Bool.not_true, Bool.false_or]
    have hs2Site : (s2.machines m).site = (s.machines m).site := by
      dsimp only [s2]; unfold doSyncPull
      simp only [hs1g, Bool.false_eq_true, ↓reduceIte, hin1.1, Bool.not_true, updMachine_same, hin1.2.2.2.2.2.2]
    have hin2 : (inspectSelfSheet {} s2 m (s2.machines m)).2 = true ∧
        (inspectSelfSheet {} s2 m (s2.machines m)).1.sheetSeq = sh.seq := by
      unfold inspectSelfSheet
      rw [hs2Rem, hrem]; dsimp only
      rw [hs2Site, hsite, bne_self_eq_false]
      simp only [Bool.and_false, Bool.false_eq_true, ↓reduceIte]
      exact ⟨trivial, by rw [hs2Seq]; exact Nat.max_self sh.seq⟩
    change (s2.machines m).sheetSeq = sh.seq ∧ (s2.machines m).selfSheetSeen = some (.active sh) ∧
      ∃ sh', findRemoteSheet (doSyncPush {} s2 m false).remote.sheets m = some (.active sh') ∧ sh'.seq = sh.seq + 1
    refine ⟨hs2Seq, hs2Seen, ?_⟩
    unfold doSyncPush
    simp only [hs2g, Bool.false_eq_true, ↓reduceIte, hin2.1, Bool.not_true]
    have hcasT : (findRemoteSheet s2.remote.sheets m == (s2.machines m).selfSheetSeen) = true := by
      rw [hs2Rem, hrem, hs2Seen, beq_self_eq_true]
    simp only [Bool.false_or, hcasT, ↓reduceIte]
    refine ⟨_, findRemoteSheet_upsert_same s2.remote.sheets m _, ?_⟩
    unfold buildStatusSheetAt; simp [hin2.2]

end Multi
