import AigitFormal.QueueV3.Trace

/-!
# Concrete file-content model (`contentMergeFn`) for `QueueV3` trace generation

Implements a deterministic per-file 3-way merge oracle `contentMergeFn : MergeFn` used by
`Golden.lean` so every generated trace is faithfully replayable on real git (`aigit-core`):
* Each commit's content is a `FileKey → Option Nat` map (`Tree`):
  - `land c v` sets `FileKey.change c := some v` (using the same `effectiveBase` rule as
    `docs/core/merge.md` / `merges/base.rs`: latest live landing of `c` with `ver ≤ v` if any).
  - `ext eid` sets `FileKey.ext eid := some eid`.
  - `revert l` performs 3-way merge `(base := tree l, ours := tree (parent l), theirs := tree main)`;
    already-reverted returns `.noop`, conflict returns `.conflict`, otherwise `.ok` (unreverted
    reverts always record a revert commit, per `docs/core/merge.md`).
  - `rollback to upto` performs 3-way merge `(base := tree upto, ours := tree to, theirs := tree main)`;
    conflict returns `.conflict`; if the merged tree equals `tree main` AND there are no live
    landings in `(to, upto]`, returns `.noop` (per `docs/core/merge.md`); otherwise `.ok`.
* Intentional conflict/noop test scenarios declare `MergeRule`s, which are realized directly in
  the content model via `FileKey.conflict c` (pre-init vs init, or init vs `ext`) and empty-diff
  versions (`vOurs = initTree`).
* Because every `Commit` embeds its first-parent history, `contentMergeFn rules` is a pure
  `Commit → EntryKind → MergeOutcome`, satisfying `QueueV3.MergeFn` with no extra assumptions.
-/

namespace QueueV3

/-- One declarative content override in a scenario (for intentional conflict / noop tests). -/
structure MergeRule where
  main    : Option Commit := none
  kind    : EntryKind
  outcome : MergeOutcome
deriving Repr, DecidableEq

/-- File paths tracked by the concrete content model. -/
inductive FileKey where
  | change (c : ChangeId)
  | ext (eid : ExtId)
  | conflict (c : ChangeId)
deriving Repr, DecidableEq

/-- Finite file map `FileKey ↦ Nat` (absent keys map to `none`). -/
abbrev Tree := List (FileKey × Nat)

def treeGet (t : Tree) (k : FileKey) : Option Nat :=
  (t.find? fun p => p.1 == k).map (·.2)

def treeDel (t : Tree) (k : FileKey) : Tree :=
  t.filter fun p => p.1 != k

def treeSet (t : Tree) (k : FileKey) : Option Nat → Tree
  | none   => treeDel t k
  | some v => (k, v) :: treeDel t k

def treeEq (t1 t2 : Tree) : Bool :=
  (t1.all fun p => treeGet t2 p.1 == some p.2) &&
  (t2.all fun p => treeGet t1 p.1 == some p.2)

/-- Per-file 3-way merge (`none` = conflict, `some v?` = clean merged value). -/
def merge3Val (b o t : Option Nat) : Option (Option Nat) :=
  if o == b then some t
  else if t == b then some o
  else if o == t then some o
  else none

/-- Whole-tree 3-way merge (`none` = conflict, `some mergedTree` = clean). -/
def merge3Tree (base ours theirs : Tree) : Option Tree := Id.run do
  let mut keys : List FileKey := []
  for (k, _) in base do
    if !keys.contains k then keys := k :: keys
  for (k, _) in ours do
    if !keys.contains k then keys := k :: keys
  for (k, _) in theirs do
    if !keys.contains k then keys := k :: keys
  let mut out : Tree := []
  for k in keys do
    match merge3Val (treeGet base k) (treeGet ours k) (treeGet theirs k) with
    | none => return none
    | some v? =>
      if let some v := v? then
        out := (k, v) :: out
  return some out

/-- Tree at `.init`, seeding any conflict files declared by `rules`. -/
def initTree (rules : List MergeRule) : Tree :=
  rules.foldl (fun t r =>
    match r.outcome, r.kind, r.main with
    | .conflict, .land c _, none   => treeSet t (.conflict c) (some 1)
    | .conflict, .land c _, some _ => treeSet t (.conflict c) (some 0)
    | _, _, _                      => t) []

/-- `(baseTree, oursTree)` of version `(c, v)` under `rules`. -/
def versionBaseAndOurs (rules : List MergeRule) (c : ChangeId) (v : VerSeq) : Tree × Tree :=
  let t0 := initTree rules
  match rules.find? (fun r => r.kind == .land c v) with
  | some r =>
    match r.outcome, r.main with
    | .conflict, none =>
      let vBase := treeSet t0 (.conflict c) (some 0)
      let vOurs := treeSet (treeSet vBase (.change c) (some v)) (.conflict c) (some 2)
      (vBase, vOurs)
    | .conflict, some _ =>
      let vOurs := treeSet (treeSet t0 (.change c) (some v)) (.conflict c) (some 2)
      (t0, vOurs)
    | .noop, _ =>
      (t0, t0)
    | .ok, _ =>
      (t0, treeSet t0 (.change c) (some v))
  | none =>
    (t0, treeSet t0 (.change c) (some v))

/-- Linearized first-parent history of `m` (newest first). -/
def commitChain : Commit → List Commit
  | .init                      => [.init]
  | c@(.ext _ p)               => c :: commitChain p
  | c@(.candLand p _ _ _)      => c :: commitChain p
  | c@(.candRevert p _ _)      => c :: commitChain p
  | c@(.candRollback p _ _ _)  => c :: commitChain p
  | c                          => [c]

/-- History state reconstructed linearly from a single main commit `m`. -/
structure ChainState where
  trees    : List (Commit × Tree)
  chain    : List Commit
  landings : List LandingRec
  reverted : List Commit
  curTree  : Tree

private def lookupTree (trees : List (Commit × Tree)) (c : Commit) (fallback : Tree) : Tree :=
  match trees.find? (fun p => p.1 == c) with
  | some p => p.2
  | none   => fallback

/-- Effective base tree for landing `(c, v)` on `cs` (`docs/core/merge.md` / `merges/base.rs`). -/
def effectiveBase (rules : List MergeRule) (cs : ChainState) (c : ChangeId) (v : VerSeq)
    (vBase : Tree) : Tree :=
  let livePrev := cs.landings.filter fun l =>
    l.change == c && decide (l.ver ≤ v) && !cs.reverted.contains l.commit
  match livePrev.getLast? with
  | none => vBase
  | some prev =>
    let (lBase, lOurs) := versionBaseAndOurs rules prev.change prev.ver
    if treeEq lBase vBase then lOurs
    else (merge3Tree lBase lOurs vBase).getD vBase

/-- 3-way merge of version `(c, v)` onto `cs.curTree`. -/
def mergeLandTree (rules : List MergeRule) (cs : ChainState) (c : ChangeId) (v : VerSeq) :
    Option Tree :=
  let (vBase, vOurs) := versionBaseAndOurs rules c v
  let effBase := effectiveBase rules cs c v vBase
  merge3Tree effBase vOurs cs.curTree

/-- Apply any conflict-file modifications declared for external commit `eid`. -/
private def applyExtConflictRules (rules : List MergeRule) (eid : ExtId) (t : Tree) : Tree :=
  rules.foldl (fun acc r =>
    match r.outcome, r.kind, r.main with
    | .conflict, .land c _, some (.ext eid' _) =>
      if eid' == eid then treeSet acc (.conflict c) (some 1) else acc
    | _, _, _ => acc) t

/-- Reconstruct trees, landings, and reverted commits linearly along `m`'s first-parent chain. -/
def evalChainState (rules : List MergeRule) (m : Commit) : ChainState :=
  let t0 := initTree rules
  let initCs : ChainState := {
    trees := [], chain := [], landings := [], reverted := [], curTree := t0
  }
  (commitChain m).reverse.foldl (fun cs cm =>
    match cm with
    | .init =>
      { cs with trees := (.init, t0) :: cs.trees, chain := [.init], curTree := t0 }
    | .ext eid p =>
      let tP := lookupTree cs.trees p t0
      let t1 := treeSet tP (.ext eid) (some eid)
      let t2 := applyExtConflictRules rules eid t1
      { cs with trees := (cm, t2) :: cs.trees, chain := cm :: cs.chain, curTree := t2 }
    | .candLand _ _ c v =>
      let t := (mergeLandTree rules cs c v).getD cs.curTree
      { cs with
        trees    := (cm, t) :: cs.trees
        chain    := cm :: cs.chain
        landings := cs.landings ++ [{ commit := cm, change := c, ver := v }]
        curTree  := t }
    | .candRevert _ _ l =>
      let tLanded := lookupTree cs.trees l t0
      let tBefore := match commitParent l with
        | some lp => lookupTree cs.trees lp t0
        | none    => t0
      let t := (merge3Tree tLanded tBefore cs.curTree).getD cs.curTree
      { cs with
        trees    := (cm, t) :: cs.trees
        chain    := cm :: cs.chain
        reverted := appendUnique cs.reverted l
        curTree  := t }
    | .candRollback _ _ to upto =>
      let tUpto := lookupTree cs.trees upto t0
      let tTo := lookupTree cs.trees to t0
      let t := (merge3Tree tUpto tTo cs.curTree).getD cs.curTree
      let seg := commitsBetween to upto cs.chain
      let toRev := (cs.landings.filter fun l => seg.contains l.commit).map (·.commit)
      { cs with
        trees    := (cm, t) :: cs.trees
        chain    := cm :: cs.chain
        reverted := appendUniqueAll cs.reverted toRev
        curTree  := t }
    | _ => cs) initCs

/-- Pure concrete `MergeFn` driven by the file-content 3-way merge model. -/
def contentMergeFn (rules : List MergeRule) : MergeFn := fun m k =>
  let cs := evalChainState rules m
  let t0 := initTree rules
  match k with
  | .land c v =>
    match mergeLandTree rules cs c v with
    | none         => .conflict
    | some tMerged => if treeEq tMerged cs.curTree then .noop else .ok
  | .revert l =>
    if cs.reverted.contains l then .noop
    else
      let tLanded := lookupTree cs.trees l t0
      let tBefore := match commitParent l with
        | some lp => lookupTree cs.trees lp t0
        | none    => t0
      match merge3Tree tLanded tBefore cs.curTree with
      | none   => .conflict
      | some _ => .ok
  | .rollback to upto =>
    let tUpto := lookupTree cs.trees upto t0
    let tTo := lookupTree cs.trees to t0
    match merge3Tree tUpto tTo cs.curTree with
    | none => .conflict
    | some tMerged =>
      let seg := commitsBetween to upto cs.chain
      let hasLive := cs.landings.any fun l =>
        seg.contains l.commit && !cs.reverted.contains l.commit
      if treeEq tMerged cs.curTree && !hasLive then .noop else .ok

/-! ## Sanity checks verified by Lean -/

/-- A rollback spanning only a landing and its revert has unchanged content and zero live
landings in range, so `contentMergeFn` classifies it as `.noop`. -/
theorem contentMergeFn_empty_rollback_noop :
    let l1 := mkCand .init 1 (.land 1 1)
    let r1 := mkCand l1 2 (.revert l1)
    contentMergeFn [] r1 (.rollback .init r1) = .noop := by
  decide

/-- A rollback spanning an external commit changes content even with zero landings, so it is `.ok`. -/
theorem contentMergeFn_ext_rollback_ok :
    let e1 := Commit.ext 1 .init
    contentMergeFn [] e1 (.rollback .init e1) = .ok := by
  decide

/-- Reverting an earlier landing of a change after a newer version of the same change has landed
conflicts on that change's file, matching real git 3-way merge. -/
theorem contentMergeFn_revert_superseded_conflicts :
    let l1 := mkCand .init 1 (.land 1 1)
    let l2 := mkCand l1 2 (.land 1 2)
    contentMergeFn [] l2 (.revert l1) = .conflict := by
  decide

/-- Any labeled trace run with `contentMergeFn rules` satisfies `Inv` and `Reachable`. -/
theorem contentMergeFn_runL_inv (rules : List MergeRule) (req0 : List CheckName)
    (steps : List (Act × Option CrashPoint)) :
    Inv (runL (contentMergeFn rules) (initL req0) steps).state :=
  runL_init_inv (contentMergeFn rules) req0 steps

end QueueV3
