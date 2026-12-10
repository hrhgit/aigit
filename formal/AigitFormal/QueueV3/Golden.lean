import AigitFormal.QueueV3.GoldenJson

/-!
Writes `queue-v3-golden.jsonl`: 19 targeted scenarios covering every QueueV3 rule plus 12
fixed-seed random scenarios, each driven by the concrete file-content 3-way merge model
(`contentMergeFn`) and recording every action and post-step observation (`queue`, `ended`,
`landings`, `reverted`, `closed`, `checks`, `rebuilt`, `main`, `ref_main`, `step_note`, `used`).
-/

open QueueV3

/-! ## Helpers for concise scenario scripts -/

private def ok (a : Act) : Act × Option CrashPoint := (a, none)
private def cr (a : Act) (cp : CrashPoint) : Act × Option CrashPoint := (a, some cp)

/-! ## 19 Targeted scenarios covering every QueueV3 rule -/

/-- 0. No required checks: `enqueue` lands immediately; repeating `enqueue` is idempotent. -/
def sc0NoChecks : String :=
  runScenario "no_checks_immediate_land" 0 [] [] [
    ok (.enqueue (.land 1 1) 0),
    ok (.enqueue (.land 1 1) 0)
  ]

/-- 1. Single required check: stays `queued` until check passes candidate, then lands. -/
def sc1OneCheckPass : String :=
  let cand1 := mkCand .init 1 (.land 1 1)
  runScenario "one_check_pass_lands" 1 ["ci"] [] [
    ok (.enqueue (.land 1 1) 0),
    ok (.verdict "ci" cand1 (some .pass))
  ]

/-- 2. Check fails candidate: entry rejected with `reason = "hook"`, `detail = "ci"`; repeat verdict ignored. -/
def sc2CheckFailRejects : String :=
  let cand1 := mkCand .init 1 (.land 1 1)
  runScenario "check_fail_rejects" 2 ["ci"] [] [
    ok (.enqueue (.land 1 1) 0),
    ok (.verdict "ci" cand1 (some .fail)),
    ok (.verdict "ci" cand1 (some .fail))
  ]

/-- 3. `pending` puts entry in `waiting`, then overwriting with `pass` lands it. -/
def sc3PendingThenPass : String :=
  let cand1 := mkCand .init 1 (.land 1 1)
  runScenario "pending_then_pass_lands" 3 ["ci"] [] [
    ok (.enqueue (.land 1 1) 0),
    ok (.verdict "ci" cand1 (some .pending)),
    ok (.verdict "ci" cand1 (some .pass))
  ]

/-- 4. Version `pass` survives main moving; candidate `pass` is invalidated on candidate rebuild. -/
def sc4VersionVsCand : String :=
  let cand1 := mkCand .init 1 (.land 1 1)
  let ext1  := Commit.ext 1 .init
  let cand2 := mkCand ext1 1 (.land 1 1)
  runScenario "version_pass_survives_main_move" 4 ["lint", "test", "sec"] [] [
    ok (.enqueue (.land 1 1) 0),
    ok (.verdict "lint" (.ver 1 1) (some .pass)),
    ok (.verdict "test" cand1 (some .pass)),
    ok (.advance 1 none),
    ok (.verdict "test" cand2 (some .pass)),
    ok (.verdict "sec" cand2 (some .pass))
  ]

/-- 5. Late verdicts on obsolete candidate (both `pass` and `fail`) and nonexistent commit are ignored (`used = false`). -/
def sc5LateOldCandIgnored : String :=
  let cand1 := mkCand .init 1 (.land 1 1)
  let ext1  := Commit.ext 1 .init
  let cand2 := mkCand ext1 1 (.land 1 1)
  runScenario "late_old_cand_verdict_ignored" 5 ["ci"] [] [
    ok (.enqueue (.land 1 1) 0),
    ok (.advance 1 none),
    ok (.verdict "ci" cand1 (some .pass)),
    ok (.verdict "ci" cand1 (some .fail)),
    ok (.verdict "ci" (.bogus 99) (some .pass)),
    ok (.verdict "ci" cand2 (some .pass))
  ]

/-- 6. In-place version replacement keeps entry id, position, and `enqueued` time, rebuilds candidate, clears old candidate verdict. -/
def sc6ReplaceInPlace : String :=
  let cand1v1 := mkCand .init 1 (.land 1 1)
  let cand1v2 := mkCand .init 1 (.land 1 2)
  runScenario "replace_in_place_version" 6 ["ci"] [] [
    ok (.enqueue (.land 1 1) 0),
    ok (.enqueue (.land 2 1) 1),
    ok (.verdict "ci" cand1v1 (some .pending)),
    ok (.enqueue (.land 1 2) 2),
    ok (.verdict "ci" cand1v2 (some .pass))
  ]

/-- 7. Older version refused both while a newer version is queued and after a newer version landed; same landed version is idempotent. -/
def sc7OlderRefused : String :=
  let cand1 := mkCand .init 1 (.land 1 2)
  runScenario "older_version_refused" 7 ["ci"] [] [
    ok (.enqueue (.land 1 2) 0),
    ok (.enqueue (.land 1 1) 1),
    ok (.verdict "ci" cand1 (some .pass)),
    ok (.enqueue (.land 1 1) 2),
    ok (.enqueue (.land 1 2) 3)
  ]

/-- 8. Canceled entry never lands even after all checks pass on its old candidate and version; also covers `expect.version` mismatch and `close` (`cancelChange`). -/
def sc8CancelThenPass : String :=
  let cand1 := mkCand .init 1 (.land 1 1)
  runScenario "cancel_then_checks_pass" 8 ["ci"] [] [
    ok (.enqueue (.land 1 1) 0),
    ok (.cancel 1 (some 2)),
    ok (.cancel 1 (some 1)),
    ok (.verdict "ci" cand1 (some .pass)),
    ok (.verdict "ci" (.ver 1 1) (some .pass)),
    ok (.enqueue (.land 2 1) 1),
    ok (.cancelChange 2)
  ]

/-- 9. External `advance` rebuilds all active candidates (`rebuilt = true`); stale `expect.main` is rejected (`changed_expect`), while ancestor `expect.main` is accepted. -/
def sc9AdvanceRebuilds : String :=
  runScenario "advance_rebuilds_candidate" 9 ["ci"] [] [
    ok (.enqueue (.land 1 1) 0),
    ok (.enqueue (.land 2 1) 1),
    ok (.advance 1 (some .init)),
    ok (.advance 2 (some (.bogus 1))),
    ok (.advance 2 (some .init))
  ]

/-- 10. Merge conflict rejects immediately (and retry is idempotent); also rejects during `advance` when a previously clean entry conflicts on the new main. -/
def sc10MergeConflict : String :=
  let ext1 := Commit.ext 1 .init
  let rules : List MergeRule := [
    { main := none,      kind := .land 1 1, outcome := .conflict },
    { main := some ext1, kind := .land 2 1, outcome := .conflict }
  ]
  runScenario "merge_conflict_rejected" 10 ["ci"] rules [
    ok (.enqueue (.land 1 1) 0),
    ok (.enqueue (.land 1 1) 0),
    ok (.enqueue (.land 2 1) 1),
    ok (.advance 1 none)
  ]

/-- 11. Content already in main (`noop`) ends immediately as `noop`; repeat enqueue is idempotent. -/
def sc11MergeNoop : String :=
  let rules : List MergeRule := [
    { main := none, kind := .land 1 1, outcome := .noop }
  ]
  runScenario "merge_noop_already_in_main" 11 ["ci"] rules [
    ok (.enqueue (.land 1 1) 0),
    ok (.enqueue (.land 1 1) 0)
  ]

/-- 12. Two queued entries: the second entry (#2) gets approved first and lands ahead of #1; #1 rebuilds on top of #2 and lands second. -/
def sc12BehindLandsFirst : String :=
  let cand2   := mkCand .init 2 (.land 2 1)
  let cand1b  := mkCand cand2 1 (.land 1 1)
  runScenario "behind_lands_first" 12 ["ci"] [] [
    ok (.enqueue (.land 1 1) 0),
    ok (.enqueue (.land 2 1) 1),
    ok (.verdict "ci" cand2 (some .pass)),
    ok (.verdict "ci" cand1b (some .pass))
  ]

/-- 13. Revert a landed commit: lands revert, marks original landing reverted, refuses duplicate revert, and allows re-landing the reverted version. -/
def sc13RevertLanding : String :=
  let l1      := mkCand .init 1 (.land 1 1)
  let revCand := mkCand l1 2 (.revert l1)
  runScenario "revert_landing" 13 [] [] [
    ok (.enqueue (.land 1 1) 0),
    ok (.setChecks ["ci"]),
    ok (.enqueue (.revert l1) 1),
    ok (.verdict "ci" revCand (some .pass)),
    ok (.enqueue (.revert l1) 2),
    ok (.setChecks []),
    ok (.enqueue (.land 1 1) 3)
  ]

/-- 14. Rollback to an earlier main commit: rejects stale `expect.main`, lands rollback on matching `expect.main`, marks all intervening landings reverted. -/
def sc14RollbackToCommit : String :=
  let l1     := mkCand .init 1 (.land 1 1)
  let l2     := mkCand l1 2 (.land 2 1)
  let rbCand := mkCand l2 3 (.rollback .init l2)
  runScenario "rollback_to_commit" 14 [] [] [
    ok (.enqueue (.land 1 1) 0),
    ok (.enqueue (.land 2 1) 1),
    ok (.setChecks ["ci"]),
    ok (.enqueue (.rollback .init l1) 2),
    ok (.enqueue (.rollback .init l2) 3),
    ok (.verdict "ci" rbCand (some .pass))
  ]

/-- 15. Crashes between `ref_main` update and SQLite commit: explicit `reconcile` recovers a crashed landing, retrying crashed `advance` and crashed `verdict` finishes idempotently. -/
def sc15CrashAndReconcile : String :=
  let cand1 := mkCand .init 1 (.land 1 1)
  let ext1  := Commit.ext 1 cand1
  let cand2 := mkCand ext1 2 (.land 2 1)
  runScenario "crash_between_ref_and_db" 15 ["ci"] [] [
    ok (.enqueue (.land 1 1) 0),
    cr (.verdict "ci" cand1 (some .pass)) (.passAt 0),
    ok .reconcile,
    cr (.advance 1 none) .advanceRef,
    ok (.advance 1 none),
    ok (.enqueue (.land 2 1) 1),
    cr (.verdict "ci" cand2 (some .pass)) (.passAt 0),
    ok (.verdict "ci" cand2 (some .pass))
  ]

/-- 16. Withdraw verdict (`decision = null`): `waiting` (pending) -> withdraw back to `queued`
(and repeat withdraw idempotently) -> `pass` -> lands. -/
def sc16PendingClearThenPass : String :=
  let cand1 := mkCand .init 1 (.land 1 1)
  runScenario "pending_clear_then_pass_lands" 16 ["ci"] [] [
    ok (.enqueue (.land 1 1) 0),
    ok (.verdict "ci" cand1 (some .pending)),
    ok (.verdict "ci" cand1 none),
    ok (.verdict "ci" cand1 none),
    ok (.verdict "ci" cand1 (some .pass))
  ]

/-- 17. Closed changes: `close` cancels active `land` and records change closed; further `land`
enqueues return `closed` without changing state; `close` is idempotent; `revert` of a closed
change's landing still succeeds and does not reopen the change. -/
def sc17ClosedChangeRefused : String :=
  let l1 := mkCand .init 1 (.land 1 1)
  runScenario "closed_change_refused" 17 [] [] [
    ok (.enqueue (.land 1 1) 0),
    ok (.setChecks ["ci"]),
    ok (.enqueue (.land 2 1) 1),
    ok (.cancelChange 2),
    ok (.enqueue (.land 2 1) 2),
    ok (.cancelChange 1),
    ok (.cancelChange 1),
    ok (.enqueue (.land 1 1) 3),
    ok (.setChecks []),
    ok (.enqueue (.revert l1) 4),
    ok (.enqueue (.land 1 1) 5)
  ]

/-- 18. Rollback whose range has matching content and no live landings (only a landing and its
revert) ends as `noop` (and repeat is idempotent); nonexistent `expect.main` returns `changed_expect`. -/
def sc18RollbackEmptyNoop : String :=
  let l1 := mkCand .init 1 (.land 1 1)
  let r1 := mkCand l1 2 (.revert l1)
  runScenario "rollback_empty_noop" 18 [] [] [
    ok (.enqueue (.land 1 1) 0),
    ok (.enqueue (.revert l1) 1),
    ok (.enqueue (.rollback .init r1) 2),
    ok (.enqueue (.rollback .init r1) 2),
    ok (.enqueue (.rollback .init (.bogus 1)) 3)
  ]

/-! ## Fixed-seed pseudo-random scenarios (12 traces) -/

private def nextRng (x : Nat) : Nat := (x * 6364136223846793005 + 1442695040888963407) % 2 ^ 64
private def pick (x m : Nat) : Nat := (x / 2 ^ 33) % m

private def checkPool : Array CheckName := #["ci", "lint", "sec"]

/-- Generate one seeded random trace dynamically using live state so actions target real
entries, commits, stale candidates, reverts, rollbacks, config changes, and crashes. -/
def seededScenario (seed : Nat) : String := Id.run do
  let mut x := nextRng (nextRng ((seed + 1) * 2654435761))
  let reqCount := pick x 3  -- 0, 1, or 2 initial required checks
  x := nextRng x
  let req0 : List CheckName := (List.range reqCount).map fun i => checkPool[i % checkPool.size]!
  -- Optional deterministic conflict/noop rules on change 4 (so changes 1..3 always merge cleanly).
  let hasConflict := pick x 3 == 0
  x := nextRng x
  let hasNoop := pick x 3 == 1
  x := nextRng x
  let mut rules : List MergeRule := []
  if hasConflict then
    rules := rules ++ [{ main := none, kind := .land 4 1, outcome := .conflict }]
  if hasNoop then
    let noopVer := if hasConflict then 2 else 1
    rules := rules ++ [{ main := none, kind := .land 4 noopVer, outcome := .noop }]
  let mf := contentMergeFn rules
  let nSteps := 12 + pick x 7  -- 12..18 steps
  x := nextRng x

  let mut ls := initL req0
  let mut steps : Array (Act × Option CrashPoint) := #[]
  let mut obs : Array String := #[]
  let mut seenCands : Array Commit := #[]
  let mut nextVer : Array Nat := #[0, 1, 1, 1, 1]  -- next version per change 1..4
  let mut nextExt : Nat := 1
  let mut lastCrashed : Option (Act × Option CrashPoint) := none

  for stepIdx in [0:nSteps] do
    -- Record any currently visible candidates so later steps can send stale verdicts.
    for e in ls.state.wanted do
      if let some ec := e.cand then
        if !seenCands.contains ec.commit then
          seenCands := seenCands.push ec.commit

    let (act, cp?) ← Id.run do
      -- If the previous step crashed, either reconcile or retry the exact same write!
      if let some (prevAct, _) := lastCrashed then
        let choice := pick x 2
        if choice == 0 then
          return (Act.reconcile, none)
        else
          return (prevAct, none)

      let roll := pick x 100
      if roll < 32 then
        -- Enqueue a land (fresh, in-place replace, or occasionally older/duplicate).
        let x1 := nextRng x
        let ch := 1 + pick x1 4
        let x2 := nextRng x1
        let curV := nextVer[ch]!
        let v :=
          if ls.state.closed.contains ch && curV > 1 then curV - 1  -- already-published version on closed change
          else if curV > 1 && pick x2 5 == 0 then curV - 1  -- duplicate or older!
          else curV
        return (Act.enqueue (.land ch v) stepIdx, none)
      else if roll < 64 && !ls.state.wanted.isEmpty && !ls.state.required.isEmpty then
        -- Verdict on active candidate, active version, or occasionally stale/bogus commit.
        let x1 := nextRng x
        match ls.state.wanted[pick x1 ls.state.wanted.length]? with
        | none => return (Act.reconcile, none)
        | some e =>
          let x2 := nextRng x1
          let by_ := (ls.state.required[pick x2 ls.state.required.length]?).getD "ci"
          let x3 := nextRng x2
          let dec : Option Decision := match pick x3 7 with
            | 0 | 1 | 2 => some .pass
            | 3 | 4     => some .pending
            | 5         => none
            | _         => some .fail
          let x4 := nextRng x3
          let targetRoll := pick x4 10
          let target : Commit :=
            if targetRoll < 5 then
              match e.cand with | some ec => ec.commit | none => .bogus stepIdx
            else if targetRoll < 8 then
              match entryVersion e.kind with
              | some vc => vc
              | none    => match e.cand with | some ec => ec.commit | none => .bogus stepIdx
            else
              match seenCands[pick (nextRng x4) (max 1 seenCands.size)]? with
              | some sc => sc
              | none    => .bogus stepIdx
          let x5 := nextRng x4
          let act := Act.verdict by_ target dec
          let cp? :=
            if dec == some .pass && pick x5 6 == 0 then
              let sCr := stepCrash mf ls.state act (.passAt 0)
              if sCr.refChain != sCr.dbChain then some (.passAt 0) else none
            else none
          return (act, cp?)
      else if roll < 74 then
        -- External advance (occasionally crashing at `advanceRef`).
        let x1 := nextRng x
        let useExp := pick x1 2 == 0
        let exp := if useExp then some (dbMain ls.state) else none
        let x2 := nextRng x1
        let act := Act.advance nextExt exp
        let cp? :=
          if pick x2 5 == 0 then
            let sCr := stepCrash mf ls.state act .advanceRef
            if sCr.refChain != sCr.dbChain then some .advanceRef else none
          else none
        return (act, cp?)
      else if roll < 82 && !ls.state.wanted.isEmpty then
        -- Cancel by entry id or close change.
        let x1 := nextRng x
        match ls.state.wanted[pick x1 ls.state.wanted.length]? with
        | none => return (Act.reconcile, none)
        | some e =>
          let x2 := nextRng x1
          match e.kind with
          | .land ch v =>
            if pick x2 2 == 0 then
              return (Act.cancel e.id (some v), none)
            else
              return (Act.cancelChange ch, none)
          | _ =>
            return (Act.cancel e.id none, none)
      else if roll < 89 && !(liveLandings ls.state).isEmpty then
        -- Enqueue a revert of a live landing.
        let lives := liveLandings ls.state
        let x1 := nextRng x
        match lives[pick x1 lives.length]? with
        | none => return (Act.reconcile, none)
        | some lr => return (Act.enqueue (.revert lr.commit) stepIdx, none)
      else if roll < 94 && ls.state.dbChain.length > 1 then
        -- Enqueue a rollback to an earlier commit on `dbChain`.
        let earlier := ls.state.dbChain.tail
        let x1 := nextRng x
        match earlier[pick x1 earlier.length]? with
        | none => return (Act.reconcile, none)
        | some target => return (Act.enqueue (.rollback target (dbMain ls.state)) stepIdx, none)
      else
        -- Change required checks.
        let x1 := nextRng x
        let nReq := pick x1 3
        let req' := (List.range nReq).map fun i => checkPool[i % checkPool.size]!
        return (Act.setChecks req', none)

    -- Advance RNG and counters based on chosen action.
    x := nextRng (nextRng (nextRng x))
    match act with
    | .enqueue (.land ch v) _ =>
      if !ls.state.closed.contains ch && ch < nextVer.size && v >= nextVer[ch]! then
        nextVer := nextVer.set! ch (v + 1)
    | .advance eid _ =>
      if eid >= nextExt then
        nextExt := eid + 1
    | _ => ()

    let ls' := stepL mf ls act cp?
    let sm := ls'.history.getLast?.getD { act := act }
    ls := ls'
    steps := steps.push (act, cp?)
    obs := obs.push (obsJson ls.state sm)
    lastCrashed := if ls.state.refChain != ls.state.dbChain then some (act, cp?) else none

  return "{\"seed\":" ++ toString seed ++
    ",\"name\":\"seeded_" ++ toString seed ++ "\"" ++
    ",\"required\":" ++ strListJson req0 ++
    ",\"merge_rules\":[" ++ ",".intercalate (rules.map mergeRuleJson) ++ "]" ++
    ",\"steps\":[" ++ ",".intercalate (steps.toList.map stepActJson) ++ "]" ++
    ",\"obs\":[" ++ ",".intercalate obs.toList ++ "]}"

def main : IO Unit := do
  for line in [
    sc0NoChecks,
    sc1OneCheckPass,
    sc2CheckFailRejects,
    sc3PendingThenPass,
    sc4VersionVsCand,
    sc5LateOldCandIgnored,
    sc6ReplaceInPlace,
    sc7OlderRefused,
    sc8CancelThenPass,
    sc9AdvanceRebuilds,
    sc10MergeConflict,
    sc11MergeNoop,
    sc12BehindLandsFirst,
    sc13RevertLanding,
    sc14RollbackToCommit,
    sc15CrashAndReconcile,
    sc16PendingClearThenPass,
    sc17ClosedChangeRefused,
    sc18RollbackEmptyNoop
  ] do
    IO.println line
  for seed in [100:112] do
    IO.println (seededScenario seed)
