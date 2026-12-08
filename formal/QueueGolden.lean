import AigitFormal.QueueTrace

/-!
Writes `queue-golden.jsonl`: generated scripts and what the model observes after each step.

A script fixes the environment-timeout budget, how many changes start queued, and for every
step whether one new change arrives, the verdict for the head and whether a pending landing's
recovery succeeds. `L = 2`: the server notifies once a landing has been stalled for
`LANDING_STALL_NOTIFY_MS`; the stall clock starts when the first landing attempt fails (the
replay always fails it, since in the model a pass only starts a landing) and the replay moves
it back half the limit before each recovery, so the second failed recovery notifies.
-/

open Queue QueueTrace

def L : Nat := 2

def next (x : Nat) : Nat := (x * 6364136223846793005 + 1442695040888963407) % 2 ^ 64

def pick (x m : Nat) : Nat := (x / 2 ^ 33) % m

structure StepSpec where
  arrive : Bool
  v      : Verdict
  ok     : Bool

def verdictName : Verdict → String
  | .pass => "pass"
  | .fail => "fail"
  | .envTimeout => "env"

def natList (xs : List Nat) : String := "[" ++ ",".intercalate (xs.map toString) ++ "]"

def boolStr (b : Bool) : String := if b then "true" else "false"

def obs (s : LQ) : String :=
  "{\"q\":" ++ natList (s.q.map Prod.fst) ++ ",\"pending\":" ++ boolStr s.landing.isSome ++
  ",\"told\":" ++ boolStr s.told ++ ",\"landed\":" ++ natList s.landed ++
  ",\"rejected\":" ++ natList s.rejected ++ "}"

def stepStr (st : StepSpec) : String :=
  "{\"arrive\":" ++ boolStr st.arrive ++ ",\"v\":\"" ++ verdictName st.v ++
  "\",\"ok\":" ++ boolStr st.ok ++ "}"

/-- Generate a script from a seed. -/
def script (seed : Nat) : Nat × Nat × List StepSpec := Id.run do
  let mut x := next (seed + 1)
  let budget := pick x 3
  x := next x
  let init := 1 + pick x 3
  x := next x
  let n := 8 + pick x 10
  x := next x
  -- out of 4: how often a recovery succeeds; low rates reach the owner notification
  let okRate := 1 + pick x 3
  let mut steps : Array StepSpec := #[]
  for _ in [0:n] do
    x := next x
    let arrive := pick x 4 == 0
    x := next x
    let v := match pick x 5 with
      | 0 | 1 | 4 => Verdict.pass
      | 2 => Verdict.fail
      | _ => Verdict.envTimeout
    x := next x
    let ok := pick x 4 < okRate
    steps := steps.push ⟨arrive, v, ok⟩
  return (budget, init, steps.toList)

/-- Run a script through `stepL`, returning the observation after every step. -/
def runScript (budget init : Nat) (steps : List StepSpec) : List String := Id.run do
  let mut s : LQ := ⟨(List.range init).map (fun i => (i + 1, ⟨false, budget⟩)), none, false, 0, [], []⟩
  let mut fresh := init + 1
  let mut out : Array String := #[]
  for st in steps do
    if st.arrive then
      s := arriveL s [(fresh, ⟨false, budget⟩)]
      fresh := fresh + 1
    s := stepL L st.v st.ok s
    out := out.push (obs s)
  return out.toList

def scenario (seed : Nat) : String :=
  let (budget, init, steps) := script seed
  "{\"seed\":" ++ toString seed ++ ",\"budget\":" ++ toString budget ++ ",\"init\":" ++
  toString init ++ ",\"steps\":[" ++ ",".intercalate (steps.map stepStr) ++ "],\"obs\":[" ++
  ",".intercalate (runScript budget init steps) ++ "]}"

def main : IO Unit := do
  for seed in [0:20] do
    IO.println (scenario seed)
