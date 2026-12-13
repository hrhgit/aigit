import AigitFormal.QueueV3.Rules
import AigitFormal.QueueV3.GoldenJson

namespace QueueV3.Rules

def actionJson : Action → String
  | .setUnion on => "{\"op\":\"set_union\",\"on\":" ++ boolJson on ++ "}"
  | .setChecks checks => stepActJson (.setChecks checks, none)
  | .main => "{\"op\":\"main\"}"
  | .queue => "{\"op\":\"queue\"}"
  | .enqueue req at_ => stepActJson (.enqueue req at_, none)
  | .cancel id => stepActJson (.cancel id none, none)
  | .verdict b c d crash =>
    stepActJson (.verdict b c d, if crash then some (.passAt 0) else none)

private def buildJson (b : Build) : String :=
  "{\"commit\":" ++ strJson (commitLabel b.commit) ++ ",\"f\":" ++ natListJson b.lines ++ "}"

private def observe (prev : World) (reply : Reply) : String :=
  let w := reply.world
  let changed := computeRebuiltIds prev.db w.db
  let attempts := (List.range (w.db.nextId - 1)).map fun i =>
    w.builds.countP fun b => commitEntryId b.commit == some (i + 1)
  let built := (w.builds.drop prev.builds.length).map buildJson
  let extra := ",\"union\":" ++ boolJson w.union ++ ",\"attempts\":" ++ natListJson attempts ++
    ",\"built\":[" ++ ",".intercalate built ++ "]"
  observationJson w.db changed reply.note reply.used extra

private def scenario (seed : Nat) (name : String) (actions : List Action)
    (emptyChange : Option ChangeId := none) : String := Id.run do
  let mut w : World := { db := initState [], emptyChange }
  let mut obs := #[]
  for action in actions do
    let reply := step w action
    obs := obs.push (observe w reply)
    w := reply.world
  return "{\"seed\":" ++ toString seed ++ ",\"name\":" ++ strJson name ++
    ",\"required\":[],\"merge_rules\":[],\"file\":\"f\"" ++
    ((emptyChange.map fun ch => s!",\"empty_change\":{ch}").getD "") ++
    ",\"steps\":[" ++ ",".intercalate (actions.map actionJson) ++ "]" ++
    ",\"obs\":[" ++ ",".intercalate obs.toList ++ "]}"

def first := mkCand .init 1 (.land 1 1)
def peer := mkCand first 2 (.land 2 2)
def landFirst : Action := .enqueue (.land 1 1) 0
def landPeer : Action := .enqueue (.land 2 2) 1
def waiting : List Action := [landFirst, .setChecks ["ci"], .setUnion true, landPeer]

private def late (seed : Nat) (d : Decision) : String :=
  scenario seed ("rules_late_" ++ decisionName d) (waiting ++ [
    .setUnion false, .main, .verdict "ci" peer (some d), .queue,
    .verdict "ci" peer (some .pass), landPeer
  ])

def checkChange (d : Option Decision) : List Action := [
  .setChecks ["ci", "lint"], landFirst, .verdict "ci" first (some .pass),
  .setChecks ["ci"], .verdict "ci" first d, .queue
]

private def retryConflict : String :=
  let retry := mkCand first 3 (.land 2 2)
  scenario 200 "rules_retry_conflict" [
    landFirst, .setChecks ["ci"], landPeer, landPeer, .setUnion true, .main,
    landPeer, landPeer, .queue, .verdict "ci" retry (some .pass),
    .setUnion false, .main, landPeer
  ]

private def replaceVersion : String :=
  let newer := mkCand first 2 (.land 2 3)
  scenario 206 "rules_replace_version" [
    landFirst, .setChecks ["ci", "lint"], .setUnion true, landPeer,
    .verdict "ci" peer (some .pass), .verdict "lint" (.ver 2 3) (some .pass),
    .enqueue (.land 2 3) 2, .verdict "ci" peer (some .fail),
    .verdict "ci" peer (some .pending), .verdict "ci" peer (some .pass),
    .queue, .verdict "ci" newer (some .pass)
  ]

private def revertConflict : String :=
  let second := mkCand first 2 (.land 1 2)
  let rev := mkCand second 4 (.revert first)
  scenario 212 "rules_retry_revert" [
    landFirst, .enqueue (.land 1 2) 1, .setChecks ["ci"], .enqueue (.revert first) 2,
    .setUnion true, .main, .enqueue (.revert first) 3, .verdict "ci" rev (some .pass)
  ]

private def rollbackConflict : String :=
  let old := mkCand first 2 (.rollback .init first)
  scenario 213 "rules_rollback_after_landing" [
    landFirst, .setChecks ["ci"], .enqueue (.rollback .init first) 1,
    .setUnion true, .enqueue (.land 1 2) 2, .verdict "ci" (.ver 1 2) (some .pass),
    .verdict "ci" old (some .pass), .setUnion false, .main, .queue
  ]

/-- Reverting first makes the second entry merge cleanly. Reviewing the whole queue
before writing the verdict would reject the second entry on the old main. -/
private def targetOnly : String :=
  let rev := mkCand first 2 (.revert first)
  let after := mkCand rev 3 (.land 2 2)
  scenario 214 "rules_target_only" [
    landFirst, .setChecks ["ci"], .enqueue (.revert first) 1,
    .setUnion true, .enqueue (.land 2 2) 2, .setUnion false, .main,
    .verdict "ci" rev (some .pass), .queue, .verdict "ci" after (some .pass)
  ]

private def lateVersion (seed : Nat) (d : Decision) (tail : List Action) : String :=
  scenario seed ("rules_late_version_" ++ decisionName d) (waiting ++ [
    .setUnion false, .main, .verdict "ci" (.ver 2 2) (some d), .queue,
    .setUnion true, .main, landPeer
  ] ++ tail)

private def versionTargetPrefix : List Action :=
  let rev := mkCand first 2 (.revert first)
  [
    landFirst, .setChecks ["ci", "lint"], .enqueue (.revert first) 1,
    .verdict "ci" rev (some .pass), .setUnion true, .enqueue (.land 2 2) 2,
    .setChecks ["ci"], .setUnion false, .main
  ]

def scenarios : List String := [
  retryConflict,
  scenario 201 "rules_queue_after_read" (waiting ++ [
    .verdict "ci" peer (some .pending), .setUnion false, .main, .queue, .queue,
    .verdict "ci" peer (some .pass), landPeer
  ]),
  late 202 .pass, late 203 .fail, late 204 .pending,
  scenario 205 "rules_same_material" [
    .setChecks ["ci", "lint"], landFirst, .verdict "ci" first (some .pass),
    .setUnion true, .main, .queue, landFirst, .setUnion false, .queue, .queue,
    .verdict "lint" first (some .pass)
  ],
  replaceVersion,
  scenario 207 "rules_cancel" (waiting ++ [
    .setUnion false, .main, .cancel 2, .setUnion true, .main,
    .verdict "ci" peer (some .pass), .verdict "ci" (.ver 2 2) (some .pass), .queue
  ]),
  scenario 208 "rules_crash" (waiting ++ [
    .verdict "ci" peer (some .pass) true, .setUnion false, .main, .main, landPeer, .queue
  ]),
  scenario 209 "checks_fail_before_pass" (checkChange (some .fail)),
  scenario 210 "checks_clear_before_pass" (checkChange none ++ [.verdict "ci" first (some .pass)]),
  scenario 211 "rules_same_noop" [
    landFirst, .enqueue (.land 2 1) 1, .setUnion true, .main,
    .enqueue (.land 2 1) 2, .setUnion false, .enqueue (.land 2 1) 3
  ],
  revertConflict, rollbackConflict, targetOnly,
  scenario 215 "rules_enqueue_in_queue" (waiting ++ [.setUnion false, landPeer, .queue]),
  scenario 216 "rules_retry_empty" [
    landFirst, .setUnion true, .enqueue (.land 2 1) 1, .enqueue (.land 2 1) 2,
    .setUnion false, .main, .enqueue (.land 2 1) 3, .enqueue (.land 2 1) 4
  ] (some 2),
  scenario 217 "rules_conflict_to_empty" [
    landFirst, .enqueue (.land 2 1) 1, .setUnion true, .main,
    .enqueue (.land 2 1) 2, .enqueue (.land 2 1) 3
  ] (some 2),
  scenario 218 "rules_direct_verdict" (waiting ++ [
    .setUnion false, .verdict "ci" peer (some .pass), .queue
  ]),
  scenario 219 "rules_switch_back" (waiting ++ [
    .verdict "ci" peer (some .pending), .setUnion false, .main,
    .setUnion true, .queue, .verdict "ci" peer (some .pass)
  ]),
  lateVersion 220 .pass [],
  lateVersion 221 .fail [landPeer, .verdict "ci" (.ver 2 2) none, landPeer],
  lateVersion 222 .pending [.verdict "ci" (.ver 2 2) (some .pass)],
  scenario 223 "rules_late_version_clear" (waiting ++ [
    .verdict "ci" (.ver 2 2) (some .pending), .setUnion false, .main,
    .verdict "ci" (.ver 2 2) none, .setUnion true, .main, landPeer
  ]),
  scenario 224 "rules_target_version_before_pass" (versionTargetPrefix ++ [
    .verdict "lint" (.ver 2 2) (some .pass), .queue
  ]),
  scenario 225 "rules_target_other_version_control" (versionTargetPrefix ++ [
    .verdict "lint" (.ver 2 1) (some .pass), .queue, .verdict "ci" (.ver 2 2) (some .pass)
  ]),
  scenario 226 "rules_version_other_versions" (waiting ++ [
    .main, .verdict "ci" (.ver 2 1) (some .pass), .verdict "ci" (.ver 2 3) (some .pass),
    .verdict "ci" (.ver 3 1) (some .pass), .verdict "ci" (.ver 1 1) (some .pass),
    .verdict "ci" (.ver 2 2) (some .pass)
  ]),
  scenario 227 "rules_version_unchanged_rule" [
    landFirst, .setChecks ["ci", "lint"], .setUnion true, landPeer, .main,
    .verdict "ci" (.ver 2 2) (some .pending), .verdict "ci" (.ver 2 2) none,
    .verdict "ci" (.ver 2 2) (some .pass), .setChecks ["ci"],
    .verdict "ci" (.ver 2 2) (some .fail), .queue
  ],
  scenario 228 "rules_version_switch_back" (waiting ++ [
    .setUnion false, .main, .setUnion true, .main, .verdict "ci" (.ver 2 2) (some .pass)
  ]),
  scenario 229 "rules_revert_ignores_version_verdict" [
    landFirst, .enqueue (.land 1 2) 1, .setChecks ["ci"], .setUnion true,
    .enqueue (.revert first) 2, .main, .verdict "ci" (.ver 1 1) (some .pass),
    .setUnion false, .main, .verdict "ci" (.ver 1 1) (some .fail), .queue
  ]
]

end QueueV3.Rules
