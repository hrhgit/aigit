import AigitFormal.Multi.ChangeInv
import AigitFormal.Multi.TrunkInv

/-!
# Multi-machine protocol: five required counterexamples (`docs/multi/testing.md`)

Each counterexample runs the exact same minimal step sequence on a faulty variant (`Cfg` switch
on) and on the fixed protocol (`Cfg` default `{}`), verified by `decide` (plus an unbounded `∀ n`
induction theorem for Counterexample 2, closing F-27):

1. `advance_before_push_pollutes_local` / `advance_before_push_embeds_orphaned_merges` /
   `push_before_advance_converges` (`advanceBeforePush`):
   moving local `main` to the merge commit BEFORE pushing causes a rejected machine to keep an
   orphaned merge commit; with `k` racing machines, `k(k-1)/2` extra orphaned merge commits are
   permanently embedded in `shared` (`k(k+1)/2` total merges instead of `k`, F-22).
2. `keep_first_parent_diverges` / `keep_first_parent_never_converges` (`∀ n`) /
   `shared_first_parent_converges` (`keepOwnFirstParent`):
   each machine preserving its own first-parent line causes unbounded ping-pong merge commits for
   every round `n : Nat`.
3. `close_by_version_ref_wipes_on_reset` / `missing_sheet_keeps_open_on_reset` (`closeByVersionRef`):
   closing remote changes when their version ref disappears wipes all remote changes the instant
   the remote is replaced with an empty repository.
4. `sheet_without_seq_regresses` / `sheet_with_seq_keeps_newer` (`ignoreSheetSeq`):
   ignoring status-sheet `seq` lets a delayed older sheet from a second source regress a remote
   change back to an older version.
5. `no_reenqueue_loses_collateral` / `reenqueue_recovers_collateral` (`skipReenqueue`):
   skipping Step 5 re-enqueue after a lost-race rollback permanently loses a collaterally rolled-back
   landing that would otherwise automatically re-land cleanly.
-/

namespace Multi

/-! ## Helper queries for concrete trace assertions -/

def isMergeCommit (d : Dag) (c : CommitId) : Bool :=
  match d[c]? with
  | some n => match n.kind with | .merge _ => true | _ => false
  | none   => false

def countMergeCommits (d : Dag) : Nat :=
  (List.range d.length).countP (isMergeCommit d)

def changeIsOpen (s : State) (m : MachineId) (ch : ChangeId) : Bool :=
  match findChange (s.machines m).changes ch with
  | some e => e.closed.isNone
  | none   => false

def changeLatestVer (s : State) (m : MachineId) (ch : ChangeId) : Option CommitId :=
  (findChange (s.machines m).changes ch).map (·.latest)

/-! ## Counterexample 1: merge commit advances local main before push -/

/-- Machines 0, 1, 2 land disjoint files (`f1`, `f2`, `f3`). Machine 0 pushes `L0`; then
Machines 1 and 2 both pull `L0` and compute merges against `L0`. Machine 2 pushes first and
wins; Machine 1's push is rejected. Under `advanceBeforePush`, Machine 1 already moved its
local `main` to its orphaned merge commit (`merge(L0, L1)`). -/
def ce1Setup : List Act :=
  [ .localPublish 0 10 0 [(1, 1)], .localLand 0 1, .syncPush 0 false
  , .localPublish 1 20 0 [(2, 1)], .localLand 1 3
  , .localPublish 2 30 0 [(3, 1)], .localLand 2 5
  , .syncPull 1, .syncPull 2
  , .syncComputeMerge 1, .syncComputeMerge 2
  , .syncPush 2 false, .syncAdvanceLocal 2
  , .syncPush 1 false, .syncAdvanceLocal 1 ]

/-- After `ce1Setup`, Machine 1 pulls `shared` (= Machine 2's merge `M2`), merges, and pushes:
under `advanceBeforePush`, Machine 1's orphaned merge commit `M1` is permanently embedded in
`shared`'s reachable history (3 total merges = 2 necessary + 1 extra orphaned merge, `k(k-1)/2`
for `k = 2`), whereas under the fixed protocol only 2 clean merge commits exist. -/
def ce1TwoRacers : List Act :=
  ce1Setup ++ [ .syncPull 1, .syncComputeMerge 1, .syncPush 1 false, .syncAdvanceLocal 1 ]

theorem advance_before_push_pollutes_local :
    let sBad := run { advanceBeforePush := true } initState ce1Setup
    let m1Main := (sBad.machines 1).main
    isMergeCommit sBad.dag m1Main = true ∧
    sBad.remote.shared ≠ some m1Main ∧
    sBad.remote.shared.any (fun sh => !isAncestor sBad.dag m1Main sh) = true := by
  decide

theorem advance_before_push_embeds_orphaned_merges :
    let sBad := run { advanceBeforePush := true } initState ce1TwoRacers
    let sOk  := run {} initState ce1TwoRacers
    sBad.remote.shared.any (fun sh =>
      (reachSet sBad.dag sh).countP (isMergeCommit sBad.dag) == 3) = true ∧
    sOk.remote.shared.any (fun sh =>
      (reachSet sOk.dag sh).countP (isMergeCommit sOk.dag) == 2) = true := by
  decide

theorem push_before_advance_converges :
    let s1 := run {} initState ce1Setup
    let s2 := run {} s1
      [ .syncPull 1, .syncComputeMerge 1, .syncPush 1 false, .syncAdvanceLocal 1
      , .syncPull 2, .syncAdvanceLocal 2
      , .syncPull 0, .syncAdvanceLocal 0 ]
    isMergeCommit s1.dag (s1.machines 1).main = false ∧
    (s2.machines 0).main = (s2.machines 1).main ∧
    (s2.machines 1).main = (s2.machines 2).main ∧
    s2.remote.shared = some (s2.machines 0).main := by
  decide

/-! ## Counterexample 2: each machine preserves its own first-parent line (bounded + `∀ n`) -/

def ce2Init : List Act :=
  [ .localPublish 0 10 0 [(1, 1)], .localLand 0 1, .syncPush 0 false
  , .localPublish 1 20 0 [(2, 1)], .localLand 1 3
  , .syncPull 1, .syncComputeMerge 1, .syncPush 1 false, .syncAdvanceLocal 1 ]

def ce2Sync (m : MachineId) : List Act :=
  [ .syncPull m, .syncComputeMerge m, .syncPush m false, .syncAdvanceLocal m ]

theorem keep_first_parent_diverges :
    let cfg : Cfg := { keepOwnFirstParent := true }
    let s0 := run cfg initState ce2Init
    let s1 := run cfg s0 (ce2Sync 0)
    let s2 := run cfg s1 (ce2Sync 1)
    let s3 := run cfg s2 (ce2Sync 0)
    countMergeCommits s0.dag < countMergeCommits s1.dag ∧
    countMergeCommits s1.dag < countMergeCommits s2.dag ∧
    countMergeCommits s2.dag < countMergeCommits s3.dag ∧
    (s3.machines 0).main ≠ (s3.machines 1).main := by
  decide

theorem shared_first_parent_converges :
    let s0 := run {} initState ce2Init
    let s1 := run {} s0 (ce2Sync 0)
    let s2 := run {} s1 (ce2Sync 1)
    (s1.machines 0).main = (s1.machines 1).main ∧
    countMergeCommits s1.dag = countMergeCommits s2.dag ∧
    s2.remote.shared = some (s2.machines 0).main := by
  decide

/-- Alternated sync trace under `keepOwnFirstParent := true` starting after `ce2Init`. -/
def pingPongCfg : Cfg := { keepOwnFirstParent := true }

def pingPongState : Nat → State
  | 0     => run pingPongCfg initState ce2Init
  | n + 1 => run pingPongCfg (pingPongState n) (ce2Sync (n % 2))

private def pingPongInv (s : State) (turn : MachineId) : Prop :=
  let other := 1 - turn
  (turn = 0 ∨ turn = 1) ∧
  DagWf s.dag ∧
  s.remote.shared = some (s.machines other).main ∧
  (s.machines other).main + 1 = s.dag.length ∧
  isAncestor s.dag (s.machines turn).main (s.machines other).main = true ∧
  (s.machines turn).main ≠ (s.machines other).main ∧
  (firstParentChain s.dag (s.machines other).main).contains (s.machines turn).main = false ∧
  (∀ m, m = 0 ∨ m = 1 →
    (s.machines m).online = true ∧ (s.machines m).forgotten = false ∧
    (s.machines m).dupMachine = false ∧
    ∀ rs, findRemoteSheet s.remote.sheets m = some rs →
      ∃ sh0, rs = .active sh0 ∧ sh0.site = (s.machines m).site)

private theorem pingPongInv_zero : pingPongInv (pingPongState 0) 0 := by
  have hbi : ∀ acts s, FullBasicInv pingPongCfg s → FullBasicInv pingPongCfg (run pingPongCfg s acts) := by
    intro acts; induction acts with
    | nil => intro _ h; exact h
    | cons a rest ih => intro s h; exact ih _ (step_fullBasicInv h a)
  refine ⟨Or.inl rfl, (hbi ce2Init initState (initState_fullBasicInv pingPongCfg)).dagWf,
    by decide, by decide, by decide, by decide, by decide, ?_⟩
  · intro m hm
    have hchk : ∀ k, (k = 0 ∨ k = 1) →
        (match findRemoteSheet (pingPongState 0).remote.sheets k with
         | none => true
         | some (.active sh0) => sh0.site == ((pingPongState 0).machines k).site
         | some (.forgotten _) => false) = true := by
      intro k hk; rcases hk with rfl | rfl <;> decide
    have hok := hchk m hm
    refine ⟨by rcases hm with rfl | rfl <;> decide, by rcases hm with rfl | rfl <;> decide,
      by rcases hm with rfl | rfl <;> decide, fun rs hrs => ?_⟩
    rw [hrs] at hok
    cases rs with
    | forgotten _ => cases hok
    | active sh0 => exact ⟨sh0, rfl, beq_iff_eq.mp hok⟩

private theorem internCommit_fresh_of_parent_last {d : Dag} (hwf : DagWf d) {a b : CommitId}
    (hb : b + 1 = d.length) (k : CommitKind) (t : Tree) :
    let node : CommitNode := { parents := [a, b], kind := k, tree := t }
    internCommit d node = (d ++ [node], d.length) := by
  unfold internCommit
  have hnone : d.findIdx? (fun n => n == { parents := [a, b], kind := k, tree := t }) = none := by
    rw [List.findIdx?_eq_none_iff]
    intro n hn; apply beq_false_of_ne; intro heq
    rcases List.getElem_of_mem hn with ⟨i, hi, rfl⟩
    have hpar : b ∈ d[i].parents := by rw [heq]; exact List.Mem.tail _ (List.Mem.head _)
    have hlt : b < i := hwf.parentsLt i d[i] (List.getElem?_eq_getElem hi) b hpar
    rw [← hb] at hi; exact Nat.lt_irrefl b (Nat.lt_of_lt_of_le hlt (Nat.le_of_lt_succ hi))
  simp [hnone]

private theorem countMergeCommits_append_merge (d : Dag) (node : CommitNode)
    (hm : ∃ byM, node.kind = .merge byM) :
    countMergeCommits (d ++ [node]) = countMergeCommits d + 1 := by
  unfold countMergeCommits
  rw [List.length_append, List.length_singleton, List.range_succ, List.countP_append, List.countP_singleton]
  have hpre : (List.range d.length).countP (isMergeCommit (d ++ [node])) =
      (List.range d.length).countP (isMergeCommit d) := by
    apply List.countP_congr
    intro i hi; rw [List.mem_range] at hi
    unfold isMergeCommit; rw [List.getElem?_append_left hi]
  have hlast : isMergeCommit (d ++ [node]) d.length = true := by
    unfold isMergeCommit; rw [List.getElem?_append_right (Nat.le_refl _)]
    rcases hm with ⟨byM, hk⟩; simp [hk]
  rw [hpre, hlast]; simp

private theorem pingPong_step {s : State} {turn : MachineId} (hinv : pingPongInv s turn) :
    let s' := run pingPongCfg s (ce2Sync turn)
    pingPongInv s' (1 - turn) ∧
    countMergeCommits s'.dag = countMergeCommits s.dag + 1 := by
  rcases hinv with ⟨hturn, hwf, hrem, hlast, hanc, hne, hnotFp, hready⟩
  let other := 1 - turn
  have hto : turn ≠ other := by rcases hturn with h | h <;> (dsimp only [other]; rw [h]; decide)
  have hot : 1 - other = turn := by rcases hturn with h | h <;> (dsimp only [other]; rw [h])
  have hothMem : other = 0 ∨ other = 1 := by
    rcases hturn with h | h
    · right; dsimp only [other]; rw [h]
    · left; dsimp only [other]; rw [h]
  have ⟨hon, hnf, hnd, hself⟩ := hready turn hturn
  have hinOk : (inspectSelfSheet pingPongCfg s turn (s.machines turn)).2 = true ∧
      (inspectSelfSheet pingPongCfg s turn (s.machines turn)).1.main = (s.machines turn).main ∧
      (inspectSelfSheet pingPongCfg s turn (s.machines turn)).1.online = true ∧
      (inspectSelfSheet pingPongCfg s turn (s.machines turn)).1.forgotten = false ∧
      (inspectSelfSheet pingPongCfg s turn (s.machines turn)).1.dupMachine = false ∧
      (inspectSelfSheet pingPongCfg s turn (s.machines turn)).1.site = (s.machines turn).site := by
    unfold inspectSelfSheet
    cases hr : findRemoteSheet s.remote.sheets turn with
    | none => exact ⟨rfl, rfl, hon, hnf, hnd, rfl⟩
    | some rs => rcases hself rs hr with ⟨sh0, rfl, hsite⟩; simp [hsite, hon, hnf, hnd]
  rcases hinOk with ⟨h1ok, h1m, h1on, h1fg, h1dp, h1st⟩
  let sh := (s.machines other).main
  let mt := (s.machines turn).main
  let s1 := doSyncPull pingPongCfg s turn
  have hs1 : s1.dag = s.dag ∧ s1.remote = s.remote ∧ (s1.machines turn).main = mt ∧
      (s1.machines turn).online = true ∧ (s1.machines turn).forgotten = false ∧
      (s1.machines turn).dupMachine = false ∧ (s1.machines turn).site = (s.machines turn).site ∧
      (s1.machines turn).sync.lastShared = some sh ∧ s1.machines other = s.machines other := by
    dsimp only [s1]; unfold doSyncPull
    simp only [hon, hnf, hnd, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte,
      h1ok, updMachine_same, updMachine_other hto.symm, h1m, h1on, h1fg, h1dp, h1st, hrem]
    exact ⟨trivial, trivial, rfl, trivial, trivial, trivial, trivial, rfl, trivial⟩
  rcases hs1 with ⟨h1d, h1r, h1mt, h1on', h1fg', h1dp', h1st', h1ls, h1oth⟩
  have hnotShAnc : isAncestor s.dag sh mt = false := by
    cases h0 : isAncestor s.dag sh mt
    · rfl
    · exact absurd (isAncestor_antisymm hwf hanc h0) hne
  let node : CommitNode := { parents := [mt, sh], kind := .merge turn, tree := treeOf s.dag sh }
  have hint := internCommit_fresh_of_parent_last hwf (a := mt) hlast (.merge turn) (treeOf s.dag sh)
  let mc := s.dag.length
  let d' := s.dag ++ [node]
  have hne' : mt ≠ sh := hne
  have hanc' : isAncestor s.dag mt sh = true := hanc
  have hnotFp' : (firstParentChain s.dag sh).contains mt = false := hnotFp
  have hrem' : s.remote.shared = some sh := hrem
  have hlast' : sh + 1 = s.dag.length := hlast
  let s2 := doSyncComputeMerge pingPongCfg s1 turn
  have hs2 : s2.dag = d' ∧ s2.remote = s.remote ∧ (s2.machines turn).main = mt ∧
      (s2.machines turn).online = true ∧ (s2.machines turn).forgotten = false ∧
      (s2.machines turn).dupMachine = false ∧ (s2.machines turn).site = (s.machines turn).site ∧
      (s2.machines turn).sync.pendingMerge = some mc ∧ s2.machines other = s.machines other := by
    dsimp only [s2]; unfold doSyncComputeMerge
    simp only [h1fg', h1dp', h1ls, h1d, h1mt, beq_false_of_ne hne', hnotShAnc, hanc', hnotFp',
      Bool.or_false, Bool.false_eq_true, Bool.not_false, Bool.true_and, ↓reduceIte, pingPongCfg]
    have hint' : internCommit s.dag { parents := [mt, sh], kind := .merge turn, tree := treeOf s.dag sh } = (d', mc) := hint
    simp only [hint', updMachine_same, updMachine_other hto.symm, h1r, h1on', h1st', h1oth]
    exact ⟨trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial⟩
  rcases hs2 with ⟨h2d, h2r, h2mt, h2on, h2fg, h2dp, h2st, h2pm, h2oth⟩
  have hshLt : sh < s.dag.length := by rw [← hlast']; exact Nat.lt_succ_self sh
  have hmtLt : mt < s.dag.length := Nat.lt_of_le_of_lt (isAncestor_le hwf hanc') hshLt
  have hwf' : DagWf d' := by
    have h0 := internCommit_wf hwf (node := node) (fun p hp => by
      simp only [node, List.mem_cons, List.not_mem_nil, or_false] at hp
      rcases hp with rfl | rfl; exact hmtLt; exact hshLt)
    rwa [hint] at h0
  have hp : DagPrefix s.dag d' := ⟨by simp [d'], fun i hi => List.getElem?_append_left hi⟩
  have hparMc : parentsOf d' mc = [mt, sh] := by
    unfold parentsOf; simp [d', mc, node]
  have hshAncMc : isAncestor d' sh mc = true :=
    isAncestor_step hwf' (by rw [hparMc]; exact List.Mem.tail _ (List.Mem.head _)) (isAncestor_refl _ _)
  have hmtAncMc : isAncestor d' mt mc = true :=
    isAncestor_step hwf' (by rw [hparMc]; exact List.Mem.head _) (isAncestor_refl _ _)
  have hfpMc : firstParent d' mc = some mt := by unfold firstParent; rw [hparMc]; rfl
  have hchainMc : firstParentChain d' mc = firstParentChain d' mt ++ [mc] :=
    firstParentChain_step hwf' hfpMc
  have hmtInFp : (firstParentChain d' mc).contains mt = true := by
    rw [List.contains_iff_mem, hchainMc, List.mem_append]; left
    unfold firstParentChain
    cases mt with
    | zero => simp [firstParentChainFuel]
    | succ k => unfold firstParentChainFuel; cases firstParent d' (k + 1) <;> simp
  have hshNotFp : (firstParentChain d' mc).contains sh = false := by
    cases h0 : (firstParentChain d' mc).contains sh
    · rfl
    · exfalso; rw [List.contains_iff_mem, hchainMc, List.mem_append, List.mem_singleton] at h0
      rcases h0 with hIn | hEq
      · have hanc' : isAncestor d' sh mt = true := firstParentChain_mem_isAncestor hwf' hIn
        rw [isAncestor_prefix hwf hp hmtLt] at hanc'; rw [hanc'] at hnotShAnc; cases hnotShAnc
      · exact Nat.ne_of_lt hshLt hEq
  have hpt2 : pushTargetOf s2 turn = some mc := by unfold pushTargetOf; dsimp only; rw [h2pm]
  have hin2 : (inspectSelfSheet pingPongCfg s2 turn (s2.machines turn)).2 = true ∧
      (inspectSelfSheet pingPongCfg s2 turn (s2.machines turn)).1.main = mt ∧
      (inspectSelfSheet pingPongCfg s2 turn (s2.machines turn)).1.online = true ∧
      (inspectSelfSheet pingPongCfg s2 turn (s2.machines turn)).1.forgotten = false ∧
      (inspectSelfSheet pingPongCfg s2 turn (s2.machines turn)).1.dupMachine = false ∧
      (inspectSelfSheet pingPongCfg s2 turn (s2.machines turn)).1.site = (s.machines turn).site := by
    unfold inspectSelfSheet
    cases hr : findRemoteSheet s2.remote.sheets turn with
    | none => exact ⟨rfl, h2mt, h2on, h2fg, h2dp, h2st⟩
    | some rs =>
      rw [h2r] at hr; rcases hself rs hr with ⟨sh0, rfl, hsite⟩
      simp [hsite, h2mt, h2on, h2fg, h2dp, h2st]
  rcases hin2 with ⟨h2ok, h2m', h2on', h2fg', h2dp', h2st'⟩
  let s3 := doSyncPush pingPongCfg s2 turn false
  have hs3 : s3.dag = d' ∧ s3.remote.shared = some mc ∧ (s3.machines turn).main = mt ∧
      (s3.machines turn).online = true ∧ (s3.machines turn).forgotten = false ∧
      (s3.machines turn).dupMachine = false ∧ (s3.machines turn).site = (s.machines turn).site ∧
      (s3.machines turn).sync.lastShared = some mc ∧ s3.machines other = s.machines other ∧
      (∀ m, m = 0 ∨ m = 1 → ∀ rs, findRemoteSheet s3.remote.sheets m = some rs →
        ∃ sh0, rs = .active sh0 ∧ sh0.site = (s.machines m).site) := by
    dsimp only [s3]; unfold doSyncPush
    simp only [h2on, h2fg, h2dp, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte,
      h2ok, hpt2, h2r, hrem', h2d, hshAncMc]
    split
    · simp only [updMachine_same, updMachine_other hto.symm, h2m', h2on', h2fg', h2dp', h2st', h2oth]
      refine ⟨trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial, fun m hm rs hrs => ?_⟩
      by_cases heq : m = turn
      · subst heq; rw [findRemoteSheet_upsert_same] at hrs; injection hrs with hrs; subst hrs
        exact ⟨_, rfl, by simp [buildStatusSheetAt]⟩
      · rw [findRemoteSheet_upsert_other _ _ heq] at hrs; exact (hready m hm).2.2.2 rs hrs
    · simp only [updMachine_same, updMachine_other hto.symm, h2m', h2on', h2fg', h2dp', h2st', h2oth]
      exact ⟨trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial,
        fun m hm rs hrs => (hready m hm).2.2.2 rs hrs⟩
  rcases hs3 with ⟨h3d, h3r, h3mt, h3on, h3fg, h3dp, h3st, h3ls, h3oth, h3sh⟩
  let s4 := doSyncAdvanceLocal pingPongCfg s3 turn
  have hs4 : s4.dag = d' ∧ s4.remote = s3.remote ∧ (s4.machines turn).main = mc ∧
      (s4.machines turn).online = true ∧ (s4.machines turn).forgotten = false ∧
      (s4.machines turn).dupMachine = false ∧ (s4.machines turn).site = (s.machines turn).site ∧
      s4.machines other = s.machines other := by
    dsimp only [s4]; unfold doSyncAdvanceLocal kernelAdvanceShared
    have hmtNeMc : mt ≠ mc := Nat.ne_of_lt hmtLt
    simp only [h3fg, h3dp, h3ls, h3d, h3mt, hmtInFp, hmtAncMc, beq_false_of_ne hmtNeMc,
      Bool.or_false, Bool.not_true, Bool.and_false, Bool.false_eq_true, ↓reduceIte,
      updMachine_same, updMachine_other hto.symm, reconcileChangesOnMain, h3on, h3st, h3oth, pingPongCfg]
    exact ⟨trivial, trivial, trivial, trivial, trivial, trivial, trivial, trivial⟩
  rcases hs4 with ⟨h4d, h4r, h4m, h4on, h4fg, h4dp, h4st, h4oth⟩
  have hrunEq : run pingPongCfg s (ce2Sync turn) = s4 := rfl
  rw [hrunEq]
  refine ⟨⟨hothMem, by rw [h4d]; exact hwf', ?_, ?_, ?_, ?_, ?_, ?_⟩, ?_⟩
  · rw [h4r, h3r, hot, h4m]
  · rw [h4d, hot, h4m]; simp [d', mc]
  · rw [h4d, hot, h4m, h4oth]; exact hshAncMc
  · rw [hot, h4m, h4oth]; exact Nat.ne_of_lt hshLt
  · rw [h4d, hot, h4m, h4oth]; exact hshNotFp
  · intro m hm; by_cases heq : m = turn
    · subst heq; exact ⟨h4on, h4fg, h4dp, fun rs hrs => by rw [h4r] at hrs; rw [h4st]; exact h3sh m hm rs hrs⟩
    · have hmo : m = other := by
        rcases hm with rfl | rfl <;> rcases hturn with h | h <;> (dsimp only [other]; subst h; first | exact absurd rfl heq | decide)
      rw [hmo]
      exact ⟨by rw [h4oth]; exact (hready other hothMem).1, by rw [h4oth]; exact (hready other hothMem).2.1,
        by rw [h4oth]; exact (hready other hothMem).2.2.1,
        fun rs hrs => by rw [h4r] at hrs; rw [h4oth]; exact h3sh other hothMem rs hrs⟩
  · rw [h4d]; exact countMergeCommits_append_merge s.dag node ⟨turn, rfl⟩

/-- **Counterexample 2 (`∀ n` unbounded induction, F-27)**: under `keepOwnFirstParent := true`,
for EVERY `n : Nat`, alternating sync rounds NEVER converge and strictly add 1 new merge commit
per round forever (`countMergeCommits = base + n`, `m0.main ≠ m1.main`). -/
theorem keep_first_parent_never_converges :
    ∀ n : Nat,
      ((pingPongState n).machines 0).main ≠ ((pingPongState n).machines 1).main ∧
      countMergeCommits (pingPongState n).dag = countMergeCommits (pingPongState 0).dag + n := by
  have haux : ∀ n : Nat,
      pingPongInv (pingPongState n) (n % 2) ∧
      countMergeCommits (pingPongState n).dag = countMergeCommits (pingPongState 0).dag + n := by
    intro n; induction n with
    | zero => exact ⟨pingPongInv_zero, rfl⟩
    | succ k ih =>
      have ⟨hinv, hcnt⟩ := pingPong_step ih.1
      have hmod : 1 - k % 2 = (k + 1) % 2 := by omega
      rw [hmod] at hinv
      exact ⟨hinv, by change countMergeCommits (run pingPongCfg (pingPongState k) (ce2Sync (k % 2))).dag = _; omega⟩
  intro n
  have ⟨hinv, hcnt⟩ := haux n
  refine ⟨?_, hcnt⟩
  rcases hinv.1 with h0 | h1
  · have hne := hinv.2.2.2.2.2.1; rw [h0] at hne; exact hne
  · have hne := hinv.2.2.2.2.2.1; rw [h1] at hne; exact hne.symm

/-! ## Counterexample 3: closing remote changes by missing version ref -/

def ce3Acts : List Act :=
  [ .localPublish 0 10 0 [(1, 1)], .syncPush 0 false
  , .syncPull 1, .syncReceiveVersions 1
  , .resetRemote
  , .syncPull 1, .syncCloseRemote 1 ]

theorem close_by_version_ref_wipes_on_reset :
    let s := run { closeByVersionRef := true } initState ce3Acts
    changeIsOpen s 0 10 = true ∧
    changeIsOpen s 1 10 = false := by
  decide

theorem missing_sheet_keeps_open_on_reset :
    let s := run {} initState ce3Acts
    changeIsOpen s 0 10 = true ∧
    changeIsOpen s 1 10 = true := by
  decide

/-! ## Counterexample 4: status sheet without sequence number -/

def ce4Acts : List Act :=
  [ .localPublish 0 10 0 [(1, 1)], .syncPush 0 false
  , .localPublish 0 10 0 [(1, 2)], .syncPush 0 false
  , .syncPull 1, .syncReceiveVersions 1
  , .deliverStaleSheet 1 0 (.active { seq := 1, site := 0, syncedShared := 0, main := 0, changes := [(10, 1)], landed := [] })
  , .syncReceiveVersions 1 ]

theorem sheet_without_seq_regresses :
    let s := run { ignoreSheetSeq := true } initState ce4Acts
    changeLatestVer s 0 10 = some 2 ∧
    changeLatestVer s 1 10 = some 1 := by
  decide

theorem sheet_with_seq_keeps_newer :
    let s := run {} initState ce4Acts
    changeLatestVer s 0 10 = some 2 ∧
    changeLatestVer s 1 10 = some 2 := by
  decide

/-! ## Counterexample 5: skipping re-enqueue loses a collaterally rolled-back landing -/

def ce5Acts : List Act :=
  [ .localPublish 1 100 0 [(1, 9), (2, 1)], .localLand 1 1, .syncPush 1 false
  , .localPublish 0 10 0 [(1, 1), (2, 1)], .localLand 0 3
  , .localPublish 0 20 4 [(2, 2), (3, 1)], .localLand 0 5
  , .syncPull 0
  , .syncComputeMerge 0, .syncComputeMerge 0
  , .syncPush 0 false, .syncAdvanceLocal 0, .syncReenqueueReverted 0
  , .syncComputeMerge 0, .syncPush 0 false ]

theorem no_reenqueue_loses_collateral :
    let s := run { skipReenqueue := true } initState ce5Acts
    s.remote.shared.any (fun sh =>
      !liveVersion false s.dag sh 20 5 && treeGet (treeOf s.dag sh) 3 == 0) = true ∧
    (s.machines 0).reqLog.countP (fun r => r.ver == 5) = 1 := by
  decide

theorem reenqueue_recovers_collateral :
    let s := run {} initState ce5Acts
    s.remote.shared.any (fun sh =>
      liveVersion false s.dag sh 20 5 &&
      !liveVersion false s.dag sh 10 3 &&
      treeGet (treeOf s.dag sh) 1 == 9 &&
      treeGet (treeOf s.dag sh) 2 == 2 &&
      treeGet (treeOf s.dag sh) 3 == 1) = true ∧
    (s.machines 0).reqLog.any (fun r => r.ver == 3 && r.outcome == .rejectedConflict) = true := by
  decide

end Multi
