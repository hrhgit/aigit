/-!
# What each scheduling design would cost on a recorded day

`lean --run TestScheduleRun.lean ../docs/plan-native/trials/test-queue-linux.csv 2 10`
(trace, cores, tenths of a core one job uses). See `docs/plan-native/test-scheduling-designs.md`.

Time goes in seconds, CPU in tenths of a core. Every second the design orders the jobs that are
present, `fill` hands out the CPU in that order, and what a job was given is added up until it has
its work. `fill` never gives out more than there is (`fill_sum`), never more than a job can use
(`fill_le`), and leaves nothing idle that a job could use (`fill_sum` again). A job that is given
less than it could use sees all CPU go to jobs at or before its place (`fill_append`, `fill_sum`).
`audit` rechecks each run: all work done, nothing before arrival, never above the core or permit
limit.
-/

namespace TestScheduleRun

/-- Hand out `cap` in list order, each at most what it wants. -/
def fill : Nat → List Nat → List Nat
  | _, [] => []
  | cap, w :: ws => min cap w :: fill (cap - w) ws

theorem fill_length (cap : Nat) (ws : List Nat) : (fill cap ws).length = ws.length := by
  induction ws generalizing cap with
  | nil => rfl
  | cons w ws ih => simp [fill, ih]

/-- Exactly the smaller of what there is and what is wanted is handed out. -/
theorem fill_sum (cap : Nat) (ws : List Nat) : (fill cap ws).sum = min cap ws.sum := by
  induction ws generalizing cap with
  | nil => simp [fill]
  | cons w ws ih => simp only [fill, List.sum_cons, ih]; omega

theorem fill_le (cap : Nat) (ws : List Nat) (i : Nat) :
    (fill cap ws).getD i 0 ≤ ws.getD i 0 := by
  induction ws generalizing cap i with
  | nil => simp [fill]
  | cons w ws ih =>
    cases i with
    | zero => simp [fill]; omega
    | succ i => simpa [fill] using ih (cap - w) i

/-- What later jobs want does not change what earlier ones get. -/
theorem fill_append (cap : Nat) (a b : List Nat) :
    fill cap (a ++ b) = fill cap a ++ fill (cap - a.sum) b := by
  induction a generalizing cap with
  | nil => simp [fill]
  | cons w a ih => simp [fill, ih, Nat.sub_sub]

structure Job where
  arrive : Nat
  run : Nat
  est : Nat
  compile : Nat
  packages : Nat
  again : Bool
  deriving Inhabited

/-- A job while it is in the system. `held` is set once it has been let in. -/
structure Live where
  id : Nat
  job : Job
  work : Nat
  got : Nat
  held : Bool
  deriving Inhabited

structure Design where
  name : String
  /-- how many may be in at once -/
  places : Option Nat := none
  /-- of those, how many are only for jobs of at most a minute -/
  keep : Nat := 0
  /-- who is let in next, smallest first -/
  next : Live → Nat := fun x => x.job.arrive
  /-- who gets CPU first, smallest first; `none` takes turns -/
  first : Option (Live → Nat) := none
  /-- tenths of a core that go to the last in line first, so that nobody starves -/
  back : Nat := 0
  /-- how many may compile at once -/
  permits : Option Nat := none

def sortBy (key : Live → Nat × Nat) (l : List Live) : List Live :=
  l.mergeSort fun a b =>
    let x := key a; let y := key b
    x.1 < y.1 || (x.1 == y.1 && x.2 ≤ y.2)

/-- Let waiting jobs in while there is room. Whoever is in stays in. -/
def admit (d : Design) (l : List Live) : List Live :=
  match d.places with
  | none => l.map ({ · with held := true })
  | some k => Id.run do
    let mut inside := (l.filter (·.held)).length
    let mut long := (l.filter fun x => x.held && x.job.run > 60).length
    let mut out := l.filter (·.held)
    for x in sortBy (fun x => (d.next x, x.id)) (l.filter (!·.held)) do
      let isLong := x.job.run > 60
      if inside < k && (!isLong || long < k - d.keep) then
        inside := inside + 1
        if isLong then long := long + 1
        out := { x with held := true } :: out
      else
        out := x :: out
    return out

/-- Is this job still compiling? The first `compile` percent of its work is. -/
def compiling (x : Live) : Bool := x.got * 100 < x.work * x.job.compile

structure Result where
  finish : Array Nat
  audit : Bool

/-- One second: returns the jobs with what they were given. -/
def second (d : Design) (cap use t : Nat) (l : List Live) : List (Live × Nat) :=
  let ins := l.filter (·.held)
  let byId := sortBy (fun x => (0, x.id)) ins
  let turns := byId.rotateLeft (if byId.isEmpty then 0 else t % byId.length)
  -- the sort is stable, so jobs with equal keys take turns
  let line : List Live := match d.first with
    | some key => turns.mergeSort fun a b => key a ≤ key b
    | none => turns
  -- a job that is compiling needs a permit, given out in line order
  let line : List Live := match d.permits with
    | none => line
    | some p =>
      let comp := (line.filter compiling).take p |>.map (·.id)
      line.filter fun x => !compiling x || comp.contains x.id
  let want := line.map fun x => min use (x.work - x.got)
  let low := (fill (min d.back cap) want.reverse).reverse
  let rest := fill (cap - low.sum) (List.zipWith (· - ·) want low)
  line.zip (List.zipWith (· + ·) low rest)

/-- `most` is what one job can use at once, normally `use`. -/
partial def simulate (d : Design) (cores use most : Nat) (jobs : Array Job) : Result := Id.run do
  let cap := cores * 10
  let mut fin := Array.replicate jobs.size 0
  let mut ok := true
  let mut live : List Live := []
  let mut n := 0
  let mut t := 0
  let mut used := 0
  while n < jobs.size || !live.isEmpty do
    if live.isEmpty then t := max t jobs[n]!.arrive
    while n < jobs.size && jobs[n]!.arrive ≤ t do
      let j := jobs[n]!
      live := live ++ [{ id := n, job := j, work := j.run * use, got := 0, held := false }]
      n := n + 1
    live := admit d live
    let given := second d cap most t live
    let total := (given.map (·.2)).sum
    used := used + total
    ok := ok && total ≤ cap && given.all fun (x, g) => g ≤ most && x.got + g ≤ x.work
    ok := ok && given.all fun (x, _) => x.job.arrive ≤ t
    if let some p := d.permits then
      ok := ok && (given.filter fun (x, g) => compiling x && g > 0).length ≤ p
    t := t + 1
    let mut keep : List Live := []
    for x in live do
      let g := ((given.find? (·.1.id == x.id)).map (·.2)).getD 0
      let y : Live := { x with got := x.got + g }
      if y.got ≥ y.work then fin := fin.set! y.id t else keep := y :: keep
    live := keep.reverse
  return { finish := fin, audit := ok && used == jobs.foldl (fun s j => s + j.run * use) 0 }

def quantile (l : List Nat) (p : Nat) : Nat :=
  let s := (l.mergeSort (· ≤ ·)).toArray
  if s.isEmpty then 0 else s[(s.size - 1) * p / 100]!

def mean (l : List Nat) : Nat := if l.isEmpty then 0 else (l.sum + l.length / 2) / l.length

/-- Sum of the times to a result, in minutes; its mean; for jobs up to a minute the extra wait (mean, 95%, worst); mean slowdown
in hundredths of the jobs over ten minutes; time when all is done. Which jobs are short or long,
and the slowdown, go by the length in `was`, before the scope was cut. -/
def report (name : String) (was jobs : Array Job) (r : Result) : String :=
  let all := (List.range jobs.size).map fun i =>
    (was[i]!, jobs[i]!.run, r.finish[i]! - jobs[i]!.arrive)
  let short := all.filterMap fun (j, now, f) => if j.run ≤ 60 then some (f - now) else none
  let long := all.filterMap fun (j, _, f) => if j.run > 600 then some (f * 100 / j.run) else none
  let cols := [((all.map (·.2.2)).sum + 30) / 60, mean (all.map (·.2.2)), mean short, quantile short 95, quantile short 100, mean long,
    r.finish.foldl max 0]
  s!"{name},{",".intercalate (cols.map toString)},{if r.audit then "ok" else "BAD"}"

def level (x : Live) (use : Nat) : Nat :=
  let s := x.got / use
  if s < 20 then 0 else if s < 60 then 1 else if s < 300 then 2 else 3

/-- One level down each time the used CPU time doubles, from ten seconds on. -/
def doubling (x : Live) (use : Nat) : Nat := Nat.log2 (x.got / use / 10 + 1)

def designs (typical cores use : Nat) : List Design :=
  let guess := fun (x : Live) => x.job.arrive + (if x.job.est == 0 then typical else x.job.est)
  [ { name := "A places, today's order", places := some 2, next := guess },
    { name := "B places, shortest first, perfect guess", places := some 2, next := (·.job.run) },
    { name := "C three places, one kept for short", places := some 3, keep := 1 },
    { name := "D no places, equal shares" },
    { name := "E no places, least used first", first := some (·.got) },
    { name := "F no places, four levels, a tenth to the back", first := some (level · use),
      back := cores },
    { name := "G as F, a level for every doubling", first := some (doubling · use), back := cores },
    { name := "H as G, one compile per core", first := some (doubling · use), back := cores,
      permits := some cores } ]

def parse (line : String) : Option Job :=
  match (line.splitOn ",").map (·.trimAscii.toString.toNat?) with
  | some a :: some r :: _ :: some e :: some c :: some p :: some g :: _ =>
    some { arrive := a, run := r, est := e, compile := c, packages := p, again := g == 1 }
  | _ => none

end TestScheduleRun

open TestScheduleRun in
def main (args : List String) : IO Unit := do
  let [file, cores, use] := args | throw (IO.userError "trace cores tenths")
  let cores := cores.toNat!
  let use := use.toNat!
  let jobs := ((← IO.FS.lines file).toList.drop 1 |>.filterMap parse).toArray
  let known := jobs.toList.filterMap fun j => if j.est == 0 then none else some j.est
  let ds := designs (quantile known 50) cores use
  for d in ds do
    IO.println (report d.name jobs jobs (simulate d cores use use jobs))
  -- No order can beat this mean: every job may use the whole machine, least work left first
  -- (Schrage 1968, not proved here). The mean of the lengths is the other lower bound.
  let relaxed := simulate { name := "", first := some fun x => x.work - x.got } cores use
    (cores * 10) jobs
  let flow := mean ((List.range jobs.size).map fun i => relaxed.finish[i]! - jobs[i]!.arrive)
  IO.println s!"lower bound of the mean,{max flow (mean (jobs.toList.map (·.run)))}"
  let some g := ds.getLast? | return
  let merged := jobs.filter (!·.again)
  IO.println (report "I as H, repeats merged" merged merged (simulate g cores use use merged))
  let cut := merged.map fun j => { j with run := (j.run + j.packages - 1) / j.packages }
  IO.println (report "J as I, one package each" merged cut (simulate g cores use use cut))
