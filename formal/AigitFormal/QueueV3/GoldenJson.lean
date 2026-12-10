import AigitFormal.QueueV3.Trace

/-!
# JSON serialization and merge-rule helpers for `queue-v3-golden.jsonl`

Encodes `QueueV3` actions, merge rules, and post-step observations using the field names from
`docs/plan-interface.md` (`entry`, `kind`, `change`, `version`, `enqueued`, `state`, `candidate`,
`main`, `checks`, `by`, `decision`, `about`, `reason`, `detail`, `used`, `expect`, `op`).
-/

namespace QueueV3

/-- One declarative override in a scenario's `MergeFn` (default outcome is `.ok`). -/
structure MergeRule where
  main    : Option Commit := none
  kind    : EntryKind
  outcome : MergeOutcome
deriving Repr, DecidableEq

/-- Evaluate a finite list of `MergeRule`s into a deterministic `MergeFn`. -/
def evalMergeRules (rules : List MergeRule) : MergeFn := fun m k =>
  match rules.find? (fun r =>
      (match r.main with | none => true | some rm => rm == m) && r.kind == k) with
  | some r => r.outcome
  | none   => .ok

/-- Short, injective (on any linear main chain) symbolic label for a `Commit`. -/
def commitLabel : Commit → String
  | .init                  => "init"
  | .ver c v               => s!"v:{c}:{v}"
  | .ext eid _             => s!"ext:{eid}"
  | .bogus n               => s!"bogus:{n}"
  | .candLand base id c v  => s!"cand:{id}:land:{c}:{v}:d{commitDepth base + 1}"
  | .candRevert base id l  => s!"cand:{id}:revert:d{commitDepth l}:d{commitDepth base + 1}"
  | .candRollback base id to up =>
    s!"cand:{id}:rollback:d{commitDepth to}-d{commitDepth up}:d{commitDepth base + 1}"

/-! ## JSON primitive helpers -/

def strJson (s : String) : String := "\"" ++ s ++ "\""

def boolJson (b : Bool) : String := if b then "true" else "false"

def optStrJson : Option String → String
  | none   => "null"
  | some s => strJson s

def optBoolJson : Option Bool → String
  | none   => "null"
  | some b => boolJson b

def optCommitJson : Option Commit → String
  | none   => "null"
  | some c => strJson (commitLabel c)

def strListJson (xs : List String) : String :=
  "[" ++ ",".intercalate (xs.map strJson) ++ "]"

def decisionName : Decision → String
  | .pass    => "pass"
  | .fail    => "fail"
  | .pending => "pending"

def aboutName : VerdictAbout → String
  | .candidate => "candidate"
  | .version   => "version"

def activeStateName : ActiveState → String
  | .queued  => "queued"
  | .waiting => "waiting"

def mergeOutcomeName : MergeOutcome → String
  | .ok       => "ok"
  | .conflict => "conflict"
  | .noop     => "noop"

def crashPointName : CrashPoint → String
  | .passAt idx       => s!"pass_at:{idx}"
  | .passBeforeAt idx => s!"pass_before_at:{idx}"
  | .advanceRef       => "advance_ref"

/-- Kind-specific JSON fields (leading comma included). -/
def kindFieldsJson : EntryKind → String
  | .land c v         => s!",\"kind\":\"land\",\"change\":{c},\"version\":{v}"
  | .revert l         => ",\"kind\":\"revert\",\"reverts\":" ++ strJson (commitLabel l)
  | .rollback to up   =>
    ",\"kind\":\"rollback\",\"to\":" ++ strJson (commitLabel to) ++
    ",\"upto\":" ++ strJson (commitLabel up)

def mergeRuleJson (r : MergeRule) : String :=
  "{\"main\":" ++ optCommitJson r.main ++
  kindFieldsJson r.kind ++
  ",\"outcome\":" ++ strJson (mergeOutcomeName r.outcome) ++ "}"

/-! ## Action encoding (matches `docs/plan-interface.md` request syntax) -/

def actBodyJson : Act → String
  | .enqueue (.land c v) at_ =>
    s!"\"op\":\"enqueue\",\"change\":{c},\"version\":{v},\"at\":{at_}"
  | .enqueue (.revert l) at_ =>
    "\"op\":\"enqueue\",\"revert\":" ++ strJson (commitLabel l) ++ s!",\"at\":{at_}"
  | .enqueue (.rollback to expMain) at_ =>
    "\"op\":\"enqueue\",\"to\":" ++ strJson (commitLabel to) ++
    ",\"expect\":{\"main\":" ++ strJson (commitLabel expMain) ++ "}" ++ s!",\"at\":{at_}"
  | .cancel id none =>
    s!"\"op\":\"cancel\",\"entry\":{id}"
  | .cancel id (some v) =>
    s!"\"op\":\"cancel\",\"entry\":{id},\"expect\":\{\"version\":{v}}"
  | .cancelChange ch =>
    s!"\"op\":\"close\",\"change\":{ch}"
  | .verdict by_ c dec =>
    "\"op\":\"verdict\",\"by\":" ++ strJson by_ ++
    ",\"commit\":" ++ strJson (commitLabel c) ++
    ",\"decision\":" ++ strJson (decisionName dec)
  | .advance eid none =>
    s!"\"op\":\"advance\",\"ext_id\":{eid}"
  | .advance eid (some m) =>
    s!"\"op\":\"advance\",\"ext_id\":{eid},\"expect\":\{\"main\":" ++ strJson (commitLabel m) ++ "}"
  | .setChecks req =>
    "\"op\":\"set_checks\",\"required\":" ++ strListJson req
  | .reconcile =>
    "\"op\":\"reconcile\""

def stepActJson (stepPair : Act × Option CrashPoint) : String :=
  let (act, cp?) := stepPair
  let crashField := match cp? with
    | none    => ""
    | some cp => ",\"crash\":" ++ strJson (crashPointName cp)
  "{" ++ actBodyJson act ++ crashField ++ "}"

/-! ## Observation encoding (matches `docs/plan-interface.md` `queue` reply) -/

def checkObsJson (s : State) (e : Entry) (by_ : CheckName) : String :=
  let eff := effVerdictAbout s.verdicts by_ (e.cand.map (·.commit)) (entryVersion e.kind)
  let (decStr, aboutStr) := match eff with
    | none           => ("null", "null")
    | some (d, ab)   => (strJson (decisionName d), strJson (aboutName ab))
  "{\"by\":" ++ strJson by_ ++ ",\"decision\":" ++ decStr ++ ",\"about\":" ++ aboutStr ++ "}"

def activeEntryJson (s : State) (rebuiltIds : List EntryId) (e : Entry) : String :=
  let st := computeActiveState s.required s.verdicts e
  let checks := "[" ++ ",".intercalate (s.required.map (checkObsJson s e)) ++ "]"
  let rebuilt := rebuiltIds.contains e.id
  s!"\{\"entry\":{e.id}" ++
  kindFieldsJson e.kind ++
  s!",\"enqueued\":{e.enqueuedAt}" ++
  ",\"state\":" ++ strJson (activeStateName st) ++
  ",\"candidate\":" ++ optCommitJson (e.cand.map (·.commit)) ++
  ",\"main\":" ++ optCommitJson (e.cand.map (·.base)) ++
  ",\"rebuilt\":" ++ boolJson rebuilt ++
  ",\"checks\":" ++ checks ++ "}"

def endedEntryJson (o : EndedEntry) : String :=
  let (st, landedC, reason, detail) := match o.outcome with
    | .landed c              => ("landed", some c, none, none)
    | .rejected .conflict    => ("rejected", none, some "conflict", none)
    | .rejected (.hook by_)  => ("rejected", none, some "hook", some by_)
    | .noop                  => ("noop", none, none, none)
    | .canceled              => ("canceled", none, none, none)
  s!"\{\"entry\":{o.id}" ++
  kindFieldsJson o.kind ++
  s!",\"enqueued\":{o.enqueuedAt}" ++
  ",\"state\":" ++ strJson st ++
  ",\"candidate\":" ++ optCommitJson (o.cand.map (·.commit)) ++
  ",\"main\":" ++ strJson (commitLabel o.mainAt) ++
  ",\"landed_commit\":" ++ optCommitJson landedC ++
  ",\"reason\":" ++ optStrJson reason ++
  ",\"detail\":" ++ optStrJson detail ++ "}"

def landingRecJson (reverted : List Commit) (r : LandingRec) : String :=
  "{\"commit\":" ++ strJson (commitLabel r.commit) ++
  s!",\"change\":{r.change},\"version\":{r.ver}" ++
  ",\"reverted\":" ++ boolJson (reverted.contains r.commit) ++ "}"

def obsJson (s : State) (sm : StepMeta) : String :=
  let q := "[" ++ ",".intercalate (s.wanted.map (activeEntryJson s sm.rebuiltIds)) ++ "]"
  let ended := "[" ++ ",".intercalate (s.outcomes.map endedEntryJson) ++ "]"
  let lands := "[" ++ ",".intercalate (s.landings.map (landingRecJson s.reverted)) ++ "]"
  let revs := "[" ++ ",".intercalate (s.reverted.map (fun c => strJson (commitLabel c))) ++ "]"
  "{\"main\":" ++ strJson (commitLabel (dbMain s)) ++
  ",\"ref_main\":" ++ strJson (commitLabel (refMain s)) ++
  ",\"required\":" ++ strListJson s.required ++
  ",\"queue\":" ++ q ++
  ",\"ended\":" ++ ended ++
  ",\"landings\":" ++ lands ++
  ",\"reverted\":" ++ revs ++
  ",\"step_note\":" ++ strJson sm.note ++
  ",\"used\":" ++ optBoolJson sm.used ++ "}"

/-- Run a static script of steps through `stepL` and format the complete JSONL scenario record. -/
def runScenario (name : String) (seed : Nat) (req0 : List CheckName)
    (rules : List MergeRule) (steps : List (Act × Option CrashPoint)) : String := Id.run do
  let mf := evalMergeRules rules
  let mut ls := initL req0
  let mut obs : Array String := #[]
  for (act, cp?) in steps do
    ls := stepL mf ls act cp?
    let sm := ls.history.getLast?.getD { act := act }
    obs := obs.push (obsJson ls.state sm)
  return "{\"seed\":" ++ toString seed ++
    ",\"name\":" ++ strJson name ++
    ",\"required\":" ++ strListJson req0 ++
    ",\"merge_rules\":[" ++ ",".intercalate (rules.map mergeRuleJson) ++ "]" ++
    ",\"steps\":[" ++ ",".intercalate (steps.map stepActJson) ++ "]" ++
    ",\"obs\":[" ++ ",".intercalate obs.toList ++ "]}"

end QueueV3
