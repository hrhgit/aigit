import AigitFormal.QueueV2.Trace

/-!
Writes `queue-v2-golden.jsonl`: targeted and seeded scripts for `QueueV2` together with the
model's observation after every step. Replayed step-by-step against the real `aigit` binary by
`crates/aigit/tests/queue_golden/`.
-/

open QueueV2

/-! ## JSON formatting -/

def boolJson (b : Bool) : String := if b then "true" else "false"

def natListJson (xs : List Nat) : String :=
  "[" ++ ",".intercalate (xs.map toString) ++ "]"

def pairListJson (xs : List (Nat × Nat)) : String :=
  "[" ++ ",".intercalate (xs.map fun (a, b) => "[" ++ toString a ++ "," ++ toString b ++ "]") ++ "]"

def ansName : Ans → String
  | .allow   => "allow"
  | .deny    => "deny"
  | .pending => "pending"
  | .drop    => "drop"

def cfgJson (c : Cfg) : String :=
  "{\"R\":" ++ toString c.R ++ ",\"T\":" ++ toString c.T ++
  ",\"MAX\":" ++ toString c.MAX ++ ",\"reask\":" ++ boolJson c.reask ++ "}"

def actJson (a : StepAct) : String :=
  "{\"cancels\":" ++ natListJson a.cancels ++
  ",\"retries\":" ++ natListJson a.retries ++
  ",\"replaces\":" ++ natListJson a.replaces ++
  ",\"arrivals\":" ++ toString a.arrivals ++
  ",\"ans\":\"" ++ ansName a.ans ++ "\"" ++
  ",\"moved\":" ++ boolJson a.moved ++ "}"

def entryObsJson (e : E) : String :=
  let st := if e.t == 0 then "queued" else "waiting"
  "{\"id\":" ++ toString e.id ++ ",\"state\":\"" ++ st ++ "\"" ++
  ",\"attempts\":" ++ toString e.a ++
  ",\"alarmed\":" ++ boolJson (e.al > 0) ++
  ",\"p\":" ++ toString e.p ++ "}"

def obsJson (s : LState) : String :=
  "{\"q\":[" ++ ",".intercalate (s.q.map entryObsJson) ++ "]" ++
  ",\"landed\":" ++ natListJson s.landed ++
  ",\"rejected_hook\":" ++ natListJson s.rejectedHook ++
  ",\"rejected_moved\":" ++ natListJson s.rejectedMoved ++
  ",\"dropped\":" ++ natListJson s.dropped ++
  ",\"canceled\":" ++ natListJson s.canceled ++
  ",\"done_attempts\":" ++ pairListJson s.doneAttempts ++
  ",\"alarmed\":" ++ natListJson s.alarmed ++
  ",\"reasked\":" ++ natListJson s.reasked ++
  ",\"waited\":" ++ natListJson s.waited ++ "}"

/-! ## Running and encoding a scenario -/

def runScenario (name : String) (seed : Nat) (c : Cfg) (init : Nat) (steps : List StepAct) :
    String := Id.run do
  let mut s : LState := { q := freshEntries 1 init }
  let mut fresh : Nat := init + 1
  let mut out : Array String := #[]
  for act in steps do
    let (s', fresh') := stepL c act s fresh
    s := s'
    fresh := fresh'
    out := out.push (obsJson s)
  return "{\"seed\":" ++ toString seed ++
    ",\"name\":\"" ++ name ++ "\"" ++
    ",\"cfg\":" ++ cfgJson c ++
    ",\"init\":" ++ toString init ++
    ",\"steps\":[" ++ ",".intercalate (steps.map actJson) ++ "]" ++
    ",\"obs\":[" ++ ",".intercalate out.toList ++ "]}"

/-! ## Targeted scenarios covering every QueueV2 rule -/

/-- 0. Reask fallback expires after `R + 1` ticks; also reasks an entry behind another queued
entry without asking it immediately. -/
def scReaskFallback : String :=
  let c : Cfg := { R := 2, T := 5, MAX := 20, reask := true }
  let steps : List StepAct := [
    { ans := .pending },                       -- step 0: #1 pending (t=3, a=1, age=1)
    { ans := .allow },                         -- step 1: #1 waiting (t=2, age=2)
    { ans := .allow },                         -- step 2: #1 waiting (t=1, age=3)
    { ans := .pending },                       -- step 3: #1 reask (t=0, age=4) -> pending (t=3, a=2)
    { ans := .allow },                         -- step 4: #1 waiting (t=2, age=5 -> alarm!)
    { arrivals := 1, ans := .pending },        -- step 5: #2 arrives, #1 waiting (t=1, age=6); #2 pending (t=3, a=1)
    { arrivals := 1, ans := .allow },          -- step 6: #3 arrives, #1 reask (t=0) -> #1 lands! (#2 t=2, #3 queued)
    { ans := .allow },                         -- step 7: #2 waiting (t=1), #3 lands!
    { ans := .allow }                          -- step 8: #2 reask (t=0) -> #2 lands!
  ]
  runScenario "reask_fallback" 0 c 1 steps

/-- 1. Fallback off (`reask = false`) and alarm off (`T = 0`): mirrors `Counter.stuck_without_reask`,
then an external `queue retry` unblocks it. -/
def scNoReaskAlarmOff : String :=
  let c : Cfg := { R := 1, T := 0, MAX := 20, reask := false }
  let steps : List StepAct := [
    { ans := .pending },                       -- step 0: #1 pending, stays waiting
    { ans := .allow },                         -- step 1: stuck
    { ans := .allow },                         -- step 2: stuck (no reask, no alarm)
    { ans := .allow },                         -- step 3: stuck
    { retries := [1], ans := .allow }          -- step 4: external retry -> lands!
  ]
  runScenario "no_reask_and_alarm_off" 1 c 1 steps

/-- 2. Alarm fires once per entry at `T`, including an entry stuck behind a front entry that keeps
getting reasked (`R = 0`), and clears from `status.queue_alarms` on cancel / land. -/
def scAlarmOnceAndBehind : String :=
  let c : Cfg := { R := 0, T := 3, MAX := 20, reask := true }
  let steps : List StepAct := [
    { ans := .pending },                       -- step 0: #1 pending (a=1, age=1, t=1)
    { arrivals := 1, ans := .pending },        -- step 1: #2 arrives (age=1); #1 reask -> pending (a=2, age=2)
    { ans := .pending },                       -- step 2: #1 age=3 -> alarm #1! #1 reask -> pending (#2 age=2, queued)
    { ans := .pending },                       -- step 3: #2 age=3 -> alarm #2! #1 already alarmed (no dup) -> pending
    { ans := .pending },                       -- step 4: neither alarms again
    { cancels := [1], ans := .allow }          -- step 5: #1 canceled; #2 asked and lands!
  ]
  runScenario "alarm_once_and_behind" 2 c 1 steps

/-- 3. In-place version replacement (both while `waiting` and while `queued`) keeps `attempts`,
`enqueued` age, and `alarmed`. -/
def scReplaceKeeps : String :=
  let c : Cfg := { R := 3, T := 4, MAX := 20, reask := true }
  let steps : List StepAct := [
    { ans := .pending },                       -- step 0: #1 pending (a=1, age=1, t=4); #2 queued (a=0, age=1)
    { ans := .pending },                       -- step 1: #1 waiting (t=3, age=2); #2 pending (a=1, age=2, t=4)
    { replaces := [1], ans := .pending },      -- step 2: #1 replaced while waiting -> queued, a=1, age=3 -> pending (a=2, t=4)
    { replaces := [1], ans := .allow },        -- step 3: #1 replaced again -> queued; tick: #1 & #2 age=4 -> BOTH alarm! #1 lands (a=3)
    { retries := [2], ans := .pending },       -- step 4: #2 retried -> pending (a=2, already alarmed -> no 2nd alarm)
    { replaces := [2], ans := .allow }         -- step 5: #2 replaced while waiting (still alarmed, a=2) -> lands (a=3)!
  ]
  runScenario "replace_keeps_attempts_age_alarm" 3 c 2 steps

/-- 4. External `queue retry` on `waiting` and no-op `retry` on `queued`; `cancel` on both
`waiting` and `queued`; `deny` by hook. -/
def scRetryAndCancel : String :=
  let c : Cfg := { R := 4, T := 6, MAX := 20, reask := true }
  let steps : List StepAct := [
    { ans := .pending },                       -- step 0: #1 pending; #2 queued
    { arrivals := 1, ans := .pending },        -- step 1: #3 arrives; #2 pending
    { retries := [2, 3], ans := .deny },       -- step 2: #2 retried (waiting->queued), #3 retry no-op (queued); #2 denied!
    { cancels := [1, 3], ans := .allow }       -- step 3: #1 canceled (waiting), #3 canceled (queued); queue empty
  ]
  runScenario "retry_and_cancel_mix" 4 c 2 steps

/-- 5. Main moved under candidate retries without leaving queue; alarm + land on same tick;
`moved = true` during `deny` / `pending` is ignored. -/
def scMainMoved : String :=
  let c : Cfg := { R := 1, T := 4, MAX := 20, reask := true }
  let steps : List StepAct := [
    { ans := .allow, moved := true },          -- step 0: #1 a=1, stays queued (age=1)
    { ans := .allow, moved := true },          -- step 1: #1 a=2, stays queued (age=2)
    { arrivals := 1, ans := .allow, moved := true }, -- step 2: #2 arrives; #1 a=3 (age=3)
    { ans := .allow, moved := false },         -- step 3: #1 age=4 -> ALARM + LANDS same step! (a=4)
    { ans := .pending, moved := true },        -- step 4: #2 pending even with moved=true (a=1, t=2)
    { arrivals := 1, ans := .deny, moved := true }, -- step 5: #3 arrives; #2 t=1; #3 denied even with moved=true
    { ans := .allow, moved := false }          -- step 6: #2 reask (t=0, age=5 >= 4 -> already alarmed at step 5!) -> lands
  ]
  runScenario "main_moved_retry_and_land" 5 c 1 steps

/-- 6. Hitting `MAX_ATTEMPTS = 20` rejects with `main_moved`; mixes `pending`, `reask`,
in-place `replace` (proving `attempts` is not reset toward `MAX`), and trailing entry #2. -/
def scMaxAttempts : String :=
  let c : Cfg := { R := 0, T := 5, MAX := 20, reask := true }
  let head : List StepAct := [
    { ans := .pending },                       -- 1: #1 pending (a=1, t=1)
    { ans := .allow, moved := true },          -- 2: #1 reask -> moved (a=2)
    { replaces := [1], ans := .pending },      -- 3: #1 replaced while queued -> pending (a=3)
    { replaces := [1], ans := .allow, moved := true } -- 4: #1 replaced while waiting -> moved (a=4)
  ]
  -- 16 more `allow + moved = true` steps take #1 from a=4 to a=20 (rejected on 20th ask).
  let moves : List StepAct := List.replicate 16 { ans := .allow, moved := true }
  let tail : List StepAct := [
    { ans := .allow, moved := false }          -- #2 finally asked and lands!
  ]
  runScenario "max_attempts_reject" 6 c 2 (head ++ moves ++ tail)

/-- 7. Same-tick `reask` + `alarm` + `land`; then entry #2 reaches `a = 20` via `pending`
(still waits, not rejected) and is rejected on ask 21 (`allow + moved`). -/
def scReaskAlarmAndOverMax : String :=
  let c : Cfg := { R := 2, T := 4, MAX := 20, reask := true }
  let part1 : List StepAct := [
    { ans := .pending },                       -- step 0: #1 pending (t=3, age=1, a=1)
    { ans := .allow },                         -- step 1: t=2, age=2
    { ans := .allow },                         -- step 2: t=1, age=3
    { ans := .allow }                          -- step 3: tick -> reask + alarm (#1 age=4) -> #1 lands!
  ]
  let part2 : List StepAct :=
    [{ arrivals := 1, ans := .allow, moved := true }] ++  -- #2 a=1
    List.replicate 18 { ans := .allow, moved := true } ++ -- #2 a=2..19
    [
      { ans := .pending },                                -- #2 a=20 (stays waiting!)
      { retries := [2], ans := .allow, moved := true }    -- #2 a=21 >= 20 -> rejected main_moved!
    ]
  runScenario "reask_alarm_and_over_max" 7 c 1 (part1 ++ part2)

/-- 8. Leaving before any hook is asked (`drop`: a conflict, nothing to land, a newer version
of the change landed) is not an ask: `attempts` stays, also after a pending answer and a
reask. -/
def scDropIsNotAnAsk : String :=
  let c : Cfg := { R := 0, T := 0, MAX := 20, reask := true }
  let steps : List StepAct := [
    { ans := .drop },                          -- step 0: #1 dropped with a=0; #2 queued
    { ans := .pending },                       -- step 1: #2 pending (a=1, t=1)
    { arrivals := 1, ans := .drop },           -- step 2: #3 arrives; #2 reask (t=0) -> dropped with a=1
    { ans := .allow }                          -- step 3: #3 lands (a=1)
  ]
  runScenario "drop_is_not_an_ask" 8 c 2 steps

/-! ## Seeded pseudo-random scenarios -/

def nextRng (x : Nat) : Nat := (x * 6364136223846793005 + 1442695040888963407) % 2 ^ 64

def pick (x m : Nat) : Nat := (x / 2 ^ 33) % m

def nthId (xs : List Nat) (idx : Nat) : List Nat :=
  match xs[idx]? with
  | some id => [id]
  | none    => []

/-- Generate a seeded scenario dynamically using current active ids so cancels / retries /
replaces always target real active entries. -/
def seededScenario (seed : Nat) : String := Id.run do
  let mut x := nextRng (nextRng ((seed + 1) * 2654435761))
  let r := pick x 3
  x := nextRng x
  let t := pick x 6  -- 0 (off), 1, 2, 3, 4, 5
  x := nextRng x
  let reask := pick x 4 != 0  -- 75% true, 25% false
  x := nextRng x
  let init := 1 + pick x 3
  x := nextRng x
  let nSteps := 10 + pick x 7  -- 10..16 steps
  let c : Cfg := { R := r, T := t, MAX := 20, reask := reask }

  let mut s : LState := { q := freshEntries 1 init }
  let mut fresh : Nat := init + 1
  let mut acts : Array StepAct := #[]
  let mut obs : Array String := #[]

  for _ in [0:nSteps] do
    let activeIds := s.q.map (·.id)
    let waitingIds := (s.q.filter fun e => e.t > 0).map (·.id)
    let mut cancels : List Nat := []
    let mut retries : List Nat := []
    let mut replaces : List Nat := []

    -- Possibly cancel one active entry (leaving queue non-empty more often).
    x := nextRng x
    if activeIds.length > 1 && pick x 5 == 0 then
      x := nextRng x
      cancels := nthId activeIds (pick x activeIds.length)

    let remIds := activeIds.filter fun id => !cancels.contains id
    let remWaiting := waitingIds.filter fun id => !cancels.contains id

    -- Possibly retry a waiting entry (or occasionally any active entry).
    x := nextRng x
    if !remWaiting.isEmpty && pick x 3 == 0 then
      x := nextRng x
      retries := nthId remWaiting (pick x remWaiting.length)
    else if !remIds.isEmpty && pick x 10 == 0 then
      x := nextRng x
      retries := nthId remIds (pick x remIds.length)

    -- Possibly replace an active entry in place (excluding already-canceled ids).
    x := nextRng x
    if !remIds.isEmpty && pick x 4 == 0 then
      x := nextRng x
      replaces := nthId remIds (pick x remIds.length)

    -- Arrivals: 0, 1, or occasionally 2.
    x := nextRng x
    let arrivals := match pick x 6 with
      | 0 | 1 => 1
      | 2     => if remIds.isEmpty then 2 else 0
      | _     => 0

    -- Hook answer: weighted towards pending & allow so queues stay rich.
    x := nextRng x
    let ans : Ans := match pick x 8 with
      | 0 | 1 | 2 => .pending
      | 3 | 4 | 5 => .allow
      | 6         => .deny
      | _         => .drop

    -- Whether main moved during the ask.
    x := nextRng x
    let moved := pick x 4 == 0

    let act : StepAct := {
      cancels := cancels, retries := retries, replaces := replaces,
      arrivals := arrivals, ans := ans, moved := moved
    }
    let (s', fresh') := stepL c act s fresh
    s := s'
    fresh := fresh'
    acts := acts.push act
    obs := obs.push (obsJson s)

  return "{\"seed\":" ++ toString seed ++
    ",\"name\":\"seeded_" ++ toString seed ++ "\"" ++
    ",\"cfg\":" ++ cfgJson c ++
    ",\"init\":" ++ toString init ++
    ",\"steps\":[" ++ ",".intercalate (acts.toList.map actJson) ++ "]" ++
    ",\"obs\":[" ++ ",".intercalate obs.toList ++ "]}"

def main : IO Unit := do
  for line in [
    scReaskFallback,
    scNoReaskAlarmOff,
    scAlarmOnceAndBehind,
    scReplaceKeeps,
    scRetryAndCancel,
    scMainMoved,
    scMaxAttempts,
    scReaskAlarmAndOverMax,
    scDropIsNotAnAsk
  ] do
    IO.println line
  for seed in [100:112] do
    IO.println (seededScenario seed)
