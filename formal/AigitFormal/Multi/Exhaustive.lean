import AigitFormal.Multi.Converge

/-!
# Multi-machine protocol: Small-scale exhaustive verification (`decide` + `#guard`)

Supplements the general theorems in `Safety.lean`, `Committed*.lean`, `NoLoss.lean`,
`Restart.lean`, `Owner.lean`, `Live.lean`, and `Converge.lean` with exhaustive finite-state
exploration for 2 machines and ≤2 landings each (501 traces total, zero `native_decide`,
zero custom axioms):

1. **Micro-step interleavings (`350` traces = `5 scenarios × C(8,4)=70` interleavings)**:
   disjoint 2×2 merge, direct 1×1 conflict, 1×2 stacked collateral revert, double-landing
   of the same version, and mixed 2×2 conflict + disjoint. Checks step-by-step append-only
   `remote.shared`, convergence (`m0.main = m1.main = sh`), identical trunk trees, no
   `mainConflict`, agreed landing records on every version, and no lost landings.
2. **Kill at every step (`75` crash traces = `25 positions × {kill 0, kill 1, kill both}`)**:
   injecting `killSync` at every single point `0..24` of a stacked 2-revert `抢输` trace,
   then draining to quiescence: verifies identical final trunk tree, convergence, and no
   lost landings for every crash point.
3. **Push races (`40` traces = `5 scenarios × 2 orders × 4 lostAnswer pairs`)**:
   verifies `remote.shared` strictly advances in every race and both machines converge.
4. **All landing-count combinations (`36` traces = `(n0, n1) ∈ {0,1,2}² × {disjoint, conflict}
   × {M0-first, M1-first}`)**: verifies convergence, identical trees, agreed landing records,
   and no lost landings.

Representative checks are kernel-proved via `by decide` (zero extra axioms), while the full
501-trace sweep is enforced on every `lake build` via `#guard` (fails the build if any trace
returns `false`).
-/

namespace Multi

/-- Structural-recursion generator for all interleavings of `xs` and `ys` (`C(|xs|+|ys|, |xs|)`). -/
def allInterleavingsGo {α : Type} : Nat → List α → List α → List (List α)
  | 0, _, _ => []
  | _ + 1, [], ys => [ys]
  | _ + 1, xs, [] => [xs]
  | fuel + 1, x :: xs, y :: ys =>
    (allInterleavingsGo fuel xs (y :: ys)).map (x :: ·) ++
    (allInterleavingsGo fuel (x :: xs) ys).map (y :: ·)

def allInterleavings {α : Type} (xs ys : List α) : List (List α) :=
  allInterleavingsGo (xs.length + ys.length + 1) xs ys

/-- Check that `remote.shared` advances monotonically across every step of `acts`. -/
def sharedAppendOnlyTrace (s : State) : List Act → Bool
  | [] => true
  | a :: rest =>
    let s' := step {} s a
    let ok := match s.remote.shared, s'.remote.shared with
      | none, _ => true
      | some _, none => false
      | some sh, some sh' => isAncestor s'.dag sh sh'
    ok && sharedAppendOnlyTrace s' rest

/-- Compact sync round (trunk sync + version receive + sync-revert re-enqueue). -/
def compactRound (m : MachineId) : List Act :=
  [.syncPull m, .syncComputeMerge m, .syncPush m false, .syncAdvanceLocal m,
   .syncReceiveVersions m, .syncReenqueueReverted m]

def trunksEqualShared (s : State) : Bool :=
  match s.remote.shared with
  | none => false
  | some sh => (s.machines 0).main == sh && (s.machines 1).main == sh

/-- Run trunk sync rounds on `0` and `1` with early exit once both trunks equal `remote.shared`. -/
def drainTrunks : Nat → State → State
  | 0, s => s
  | n + 1, s =>
    if trunksEqualShared s then s
    else
      let s1 := run {} s (trunkSyncRound 0)
      if trunksEqualShared s1 then s1
      else drainTrunks n (run {} s1 (trunkSyncRound 1))

/-- Drain trunks to convergence, then receive versions and re-enqueue any sync-reverted versions
on both machines, and drain trunks again in case a re-enqueue landed cleanly. -/
def drainTwo (n : Nat) (s : State) : State :=
  let s1 := drainTrunks n s
  let s2 := run {} s1 [.syncPull 0, .syncReceiveVersions 0, .syncReenqueueReverted 0,
                       .syncPull 1, .syncReceiveVersions 1, .syncReenqueueReverted 1]
  drainTrunks n s2

/-- Check full post-drain convergence and agreement between machines `0` and `1`:
same `remote.shared` commit, same trunk tree, no `mainConflict`, same known versions, and
identical computed landing record for every version. -/
def twoMachinesConverged (s : State) : Bool :=
  match s.remote.shared with
  | none => false
  | some sh =>
    let m0 := s.machines 0
    let m1 := s.machines 1
    let l0 := computeLandings false s.dag m0.main m0.knownVersions
    let l1 := computeLandings false s.dag m1.main m1.knownVersions
    m0.main == sh &&
    m1.main == sh &&
    treeOf s.dag m0.main == treeOf s.dag m1.main &&
    !m0.sync.mainConflict &&
    !m1.sync.mainConflict &&
    m0.knownVersions.all (fun v => m1.knownVersions.contains v) &&
    m1.knownVersions.all (fun v => m0.knownVersions.contains v) &&
    m0.knownVersions.all (fun v => l0.find? (·.ver == v) == l1.find? (·.ver == v))

/-- Check that every version ever landed on `m` (in `reqLog` with `.landed`) is either currently
live on `sh`, or has a sync-revert on `sh` with a follow-up request in `m.reqLog` after the
revert's entry commit. -/
def noLostLandingsFor (s : State) (m : MachineId) : Bool :=
  let ms := s.machines m
  let landedVers := ms.reqLog.filterMap fun r =>
    match r.outcome with
    | .landed c => some (c, r.ver)
    | _ => none
  landedVers.all fun (lc, ver) =>
    match commitLanding s.dag lc with
    | none => false
    | some (ch, _) =>
      if liveVersion false s.dag ms.main ch ver then true
      else
        let syncRevs := (reachSet s.dag ms.main).filter fun r =>
          match commitSyncRevertInfo s.dag r with
          | some (t, who) => t == lc && who == m
          | none => false
        syncRevs.any fun r =>
          match entryCommitOnFirstParent s.dag ms.main r with
          | none => false
          | some ec =>
            ms.reqLog.any fun req =>
              req.ver == ver && isAncestor s.dag ec req.mainAt

/-! ## Representative 2-machine, ≤2-landings scenarios -/

/-- Scenario 1: Disjoint 2×2 landings (M0 modifies files 0,1; M1 modifies files 2,3). -/
def scenDisjoint : State :=
  run {} initState [
    .syncPush 0 false, .syncPull 1,
    .localPublish 0 1 0 [(0, 10)], .localLand 0 1,
    .localPublish 0 2 0 [(1, 20)], .localLand 0 3,
    .localPublish 1 3 0 [(2, 30)], .localLand 1 5,
    .localPublish 1 4 0 [(3, 40)], .localLand 1 7
  ]

/-- Scenario 2: Direct 1×1 conflict on file 0. -/
def scenConflict1 : State :=
  run {} initState [
    .syncPush 0 false, .syncPull 1,
    .localPublish 0 1 0 [(0, 10)], .localLand 0 1,
    .localPublish 1 2 0 [(0, 20)], .localLand 1 3
  ]

/-- Scenario 3: 1×2 stacked collateral conflict (M0 modifies file 0; M1 lands c2 on file 0
then c3 on files 0 and 1, so reverting c2 is blocked by c3 and must revert c3 first). -/
def scenStackedConflict : State :=
  run {} initState [
    .syncPush 0 false, .syncPull 1,
    .localPublish 0 1 0 [(0, 10)], .localLand 0 1,
    .localPublish 1 2 0 [(0, 20)], .localLand 1 3,
    .localPublish 1 3 4 [(0, 21), (1, 99)], .localLand 1 5
  ]

/-- Scenario 4: Double-landing of the same version `v1` on both M0 and M1, plus follow-up `v2`
on M0 (tests the Q1 fix under all interleavings). -/
def scenDoubleLand : State :=
  run {} initState [
    .syncPush 0 false,
    .localPublish 0 1 0 [(0, 10)],
    .syncPush 0 false,
    .syncPull 1, .syncReceiveVersions 1,
    .localLand 0 1,
    .localPublish 0 2 2 [(0, 11)], .localLand 0 3,
    .localLand 1 1
  ]

/-- Scenario 5: Mixed 2×2 (M0 lands file 0 + file 1; M1 lands conflicting file 0 + disjoint file 2). -/
def scenMixed2x2 : State :=
  run {} initState [
    .syncPush 0 false, .syncPull 1,
    .localPublish 0 1 0 [(0, 10)], .localLand 0 1,
    .localPublish 0 2 0 [(1, 20)], .localLand 0 3,
    .localPublish 1 3 0 [(0, 30)], .localLand 1 5,
    .localPublish 1 4 0 [(2, 40)], .localLand 1 7
  ]

def allFiveScenarios : List State :=
  [scenDisjoint, scenConflict1, scenStackedConflict, scenDoubleLand, scenMixed2x2]

/-! ## Check 1: All 70 micro-step interleavings × 5 scenarios = 350 traces -/

def allTwoMachineMicroInterleavings : List (List Act) :=
  allInterleavings (trunkSyncRound 0) (trunkSyncRound 1)

theorem micro_interleavings_count :
    allTwoMachineMicroInterleavings.length = 70 := by decide

def checkInterleaving (s0 : State) (inter : List Act) : Bool :=
  sharedAppendOnlyTrace s0 inter &&
  let s1 := run {} s0 inter
  let sFin := drainTwo 4 s1
  twoMachinesConverged sFin &&
  noLostLandingsFor sFin 0 &&
  noLostLandingsFor sFin 1

def checkMicroInterleavingsOn (s0 : State) : Bool :=
  allTwoMachineMicroInterleavings.all (checkInterleaving s0)

/-- Alternating micro-step interleaving where both machines pull and merge concurrently,
then race on push before advancing. -/
def alternatingMicroInterleaving : List Act :=
  [.syncPull 0, .syncPull 1, .syncComputeMerge 0, .syncComputeMerge 1,
   .syncPush 0 false, .syncPush 1 false, .syncAdvanceLocal 0, .syncAdvanceLocal 1]

set_option maxRecDepth 4096 in
/-- Kernel-checked (`decide`): alternating concurrent micro-step interleaving on the direct
conflict scenario converges cleanly without loss. -/
theorem exhaustive_alternating_conflict1_decide :
    checkInterleaving scenConflict1 alternatingMicroInterleaving = true := by decide

-- Full 350-trace compiled check (`5 scenarios × 70 micro-step interleavings`).
#guard allFiveScenarios.all checkMicroInterleavingsOn

/-! ## Check 2: Kill at EVERY single point `0..24` of a multi-revert `抢输` trace (75 traces) -/

def stackedSyncTrace : List Act :=
  compactRound 0 ++ compactRound 1 ++ compactRound 1 ++ compactRound 1

def checkKillEveryPointOn (s0 : State) (trace0 : List Act) : Bool :=
  let sBase := drainTwo 4 (run {} s0 trace0)
  let baseTree := treeOf sBase.dag (sBase.machines 0).main
  let positions := List.range (trace0.length + 1)
  positions.all fun idx =>
    let checkOne (killActs : List Act) : Bool :=
      let trace := trace0.take idx ++ killActs ++ trace0.drop idx
      let sFin := drainTwo 4 (run {} s0 trace)
      twoMachinesConverged sFin &&
      treeOf sFin.dag (sFin.machines 0).main == baseTree &&
      noLostLandingsFor sFin 0 &&
      noLostLandingsFor sFin 1
    checkOne [.killSync 0] && checkOne [.killSync 1] && checkOne [.killSync 0, .killSync 1]

-- Full 75-trace compiled check: `killSync 0`, `killSync 1`, and both at every index `0..24`
-- of the 2-revert stacked collateral `抢输` trace (`25 × 3 = 75` crash traces).
#guard checkKillEveryPointOn scenStackedConflict stackedSyncTrace

/-! ## Check 3: Exhaustive push-race orders × `lostAnswer` pairs (40 traces) -/

def pushRaceOrders : List (List (MachineId × Bool)) :=
  [ [(0, false), (1, false)], [(0, false), (1, true)],
    [(0, true),  (1, false)], [(0, true),  (1, true)],
    [(1, false), (0, false)], [(1, false), (0, true)],
    [(1, true),  (0, false)], [(1, true),  (0, true)] ]

def checkPushRacesOn (s0 : State) : Bool :=
  let sh0 := s0.remote.shared
  let sPre := run {} s0 [.syncPull 0, .syncComputeMerge 0, .syncPull 1, .syncComputeMerge 1]
  pushRaceOrders.all fun ord =>
    let pushActs := ord.map fun (m, la) => Act.syncPush m la
    let sAfter := run {} sPre pushActs
    let advanced := match sh0, sAfter.remote.shared with
      | some a, some b => isAncestor sAfter.dag a b && (b != a)
      | _, _ => false
    let sFin := drainTwo 4 sAfter
    advanced && twoMachinesConverged sFin

set_option maxRecDepth 4096 in
/-- Kernel-checked (`decide`): all 8 push-race orders × `lostAnswer` pairs on `scenConflict1`
strictly advance `remote.shared` and converge cleanly afterwards. -/
theorem exhaustive_push_race_conflict1 :
    checkPushRacesOn scenConflict1 = true := by decide

-- Full 40-trace compiled check across all 5 scenarios × 2 orders × 4 `lostAnswer` pairs.
#guard allFiveScenarios.all checkPushRacesOn

/-! ## Check 4: All landing counts `(n0, n1) ∈ {0,1,2}²` × conflict modes × orders (36 traces) -/

def makeCountScenario (n0 n1 : Nat) (conflict : Bool) : State :=
  let s0 := run {} initState [.syncPush 0 false, .syncPull 1]
  let addLands (s : State) (m : MachineId) (cnt : Nat) (chBase fileBase : Nat) : State :=
    (List.range cnt).foldl (fun st i =>
      let ch := chBase + i
      let f := if conflict then 0 else fileBase + i
      let base := (st.machines m).main
      let st1 := step {} st (.localPublish m ch base [(f, m * 100 + i + 1)])
      let vId := st1.dag.length - 1
      step {} st1 (.localLand m vId)) s
  let s1 := addLands s0 0 n0 1 0
  addLands s1 1 n1 10 10

def check2m2lCountsMode (conflict : Bool) : Bool :=
  let counts := [0, 1, 2]
  let roundOrders : List (List Act) :=
    [ compactRound 0 ++ compactRound 1,
      compactRound 1 ++ compactRound 0 ]
  counts.all fun n0 =>
    counts.all fun n1 =>
      let s0 := makeCountScenario n0 n1 conflict
      roundOrders.all fun ord =>
        let s1 := run {} s0 ord
        let sFin := drainTwo 4 s1
        twoMachinesConverged sFin &&
        noLostLandingsFor sFin 0 &&
        noLostLandingsFor sFin 1

-- Full 36-trace compiled check across all `(n0, n1) ∈ {0,1,2}² × {disjoint, conflict} ×
-- {M0-first, M1-first}` combinations.
#guard check2m2lCountsMode false && check2m2lCountsMode true

end Multi
