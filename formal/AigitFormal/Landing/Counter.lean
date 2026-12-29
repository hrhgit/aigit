import AigitFormal.Landing.Model
import AigitFormal.Multi.Model

/-! R-11. Keep the historical protocol executable as a counterexample.
    Feed the very commits from that run into the current batch model. -/

namespace Landing.Counter
open Multi

private def before := run {} initState [
  .localPublish 0 10 0 [(1, 1)], .localLand 0 1,
  .localPublish 0 10 0 [(2, 1)], .localLand 0 3,
  .localClose 0 10 .landed]

private def after := run {} before [.localRevert 0 2]

private def project (tip : CommitId) : Batch :=
  let d := after.dag
  let ids := stepNewCommits d (firstParent d tip) tip
  let landings := ids.filterMap fun id => do
    let (change, version) ← commitLanding d id
    guard (change == 10)
    return (⟨id, version⟩ : Entry)
  ⟨landings, ids.flatMap (commitRevertTargets d)⟩

private def atClose : Landing.State :=
  let history := (firstParentChain before.dag (before.machines 0).main).map project
  { history, index := rebuild history, known := (before.machines 0).knownVersions,
    closed := (findChange (before.machines 0).changes 10).bind (·.closed) }

theorem partial_revert :
    let now := accept atClose (project (after.machines 0).main)
    atClose.index.live = [⟨2, 1⟩, ⟨4, 3⟩] ∧ atClose.closed = some .landed ∧
    isCommitLive after.dag (after.machines 0).main 2 = false ∧
    isCommitLive after.dag (after.machines 0).main 4 = true ∧
    (findChange (after.machines 0).changes 10).bind (·.closed) = some .landed ∧
    now.index.live = [⟨4, 3⟩] ∧ now.closed = none := by decide

end Landing.Counter
