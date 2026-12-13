import AigitFormal.QueueV3.Trace

/-!
QueueV3 with a changeable merge rule. A separate, executable one-file model keeps the
fixed-oracle theorems intact. `f` starts at 0. Version v writes the line v on that
initial base, except for a designated change which empties f. A conflicting hunk
under union puts our lines before main's.
-/

namespace QueueV3.Rules

abbrev Lines := List Nat

inductive Result where
  | clean (lines : Lines)
  | conflict
  | noop
deriving DecidableEq, Repr

structure Build where
  commit : Commit
  lines : Lines
deriving DecidableEq, Repr

structure World where
  db : State
  union : Bool := false
  emptyChange : Option ChangeId := none
  /-- Immutable contents, including old candidates. Each build counts as one attempt. -/
  builds : List Build := []

def contents (w : World) (c : Commit) : Lines :=
  if c == .init then [0]
  else ((w.builds.find? (·.commit == c)).map (·.lines)).getD []

def merge (union always : Bool) (base ours theirs : Lines) : Result :=
  let clean := fun lines => if !always && lines == theirs then Result.noop else .clean lines
  if ours == base then clean theirs
  else if theirs == base || ours == theirs then clean ours
  else if union then clean (ours ++ theirs)
  else .conflict

/-- Read past commits from their recorded trees, even when today's rule would reject them. -/
def evaluate (w : World) (k : EntryKind) : Result :=
  let s := w.db
  let main := contents w (dbMain s)
  match k with
  | .land ch v =>
    let prev := (liveLandings s).reverse.find? fun l => l.change == ch && l.ver ≤ v
    let version := fun n => if w.emptyChange == some ch then [] else [n]
    let base := (prev.map fun l => version l.ver).getD [0]
    merge w.union false base (version v) main
  | .revert l =>
    if s.reverted.contains l then .noop
    else merge w.union true (contents w l) (contents w ((commitParent l).getD .init)) main
  | .rollback to upto =>
    let seg := commitsBetween to upto s.dbChain
    let live := (liveLandings s).any fun l => seg.contains l.commit
    merge w.union live (contents w upto) (contents w to) main

/-- For this fixture a conflict has exactly one path, f. `hasMatchingEnded` also checks
the kind, main and any still-required version failure. Only the lookup sees this filter. -/
def applicable (w : World) (o : EndedEntry) : Bool :=
  match o.outcome with
  | .noop => evaluate w o.kind == .noop
  | .rejected .conflict => evaluate w o.kind == .conflict
  | _ => true

def requestKind : EnqReq → EntryKind
  | .land c v => .land c v
  | .revert l => .revert l
  | .rollback to upto => .rollback to upto

def lookupState (w : World) (req : EnqReq) : State :=
  let eligible := w.db.outcomes.filter fun o =>
    o.kind == requestKind req && o.mainAt == dbMain w.db && applicable w o
  { w.db with outcomes := eligible }

def enqueue (w : World) (req : EnqReq) (at_ : Nat) : World × String :=
  let lookup := lookupState w req
  let next := mutateEnqueue req at_ lookup
  ({ w with db := { next with outcomes := w.db.outcomes } }, enqueueNote lookup req)

/-- A matching live entry triggers a pass even on a retry. Rollback also needs its
original upper bound to match main before an existing entry can be returned. -/
def postEnqueue (s : State) (req : EnqReq) : Bool :=
  s.wanted.any (·.kind == requestKind req) &&
    match req with
    | .rollback _ upto => dbMain s == upto
    | _ => true

def finish (w : World) (e : Entry) (outcome : Outcome) : World :=
  let s := w.db
  let cand := match outcome with
    | .noop | .rejected .conflict => none
    | _ => e.cand
  let ended : EndedEntry := {
    id := e.id, kind := e.kind, enqueuedAt := e.enqueuedAt, mainAt := dbMain s,
    cand, outcome := outcome }
  { w with db := { s with
      wanted := s.wanted.erase e
      verdicts := delOptCandVerdicts s.verdicts (e.cand.map (·.commit))
      outcomes := s.outcomes ++ [ended] } }

/-- Entry id, parent and kind determine the fixed trailers here. For fixed inputs the
two rules cannot give two different clean trees (`clean_unique`). -/
def install (w : World) (e : Entry) (lines : Lines) : World × Entry :=
  let s := w.db
  let main := dbMain s
  let c := mkCand main e.id e.kind
  let next := { e with cand := some ⟨c, main⟩ }
  if e == next && contents w c == lines then (w, e)
  else
    let db := { s with
      wanted := s.wanted.replace e next
      verdicts := delOptCandVerdicts s.verdicts (e.cand.map (·.commit)) }
    ({ w with db, builds := w.builds ++ [⟨c, lines⟩] }, next)

/-- Recheck just one entry's material. No decision or landing at this stage. -/
def prepare (w : World) (e : Entry) : World × Option Entry :=
  match evaluate w e.kind with
  | .conflict => (finish w e (.rejected .conflict), none)
  | .noop => (finish w e .noop, none)
  | .clean lines =>
    let (w', e') := install w e lines
    (w', some e')

/-- Whether an active entry is addressed by a verdict for commit `c`: either its current
candidate or its `land` version commit (matching `pass.rs::recheck_target` and `isUsedCommit`). -/
def matchesCommit (c : Commit) (e : Entry) : Bool :=
  e.cand.map (·.commit) == some c || entryVersion e.kind == some c

/-- Revalidate every active entry addressed by `c` (by candidate or `land` version) before
evaluating `used` or writing the verdict. -/
def target (w : World) (c : Commit) : World :=
  (w.db.wanted.filter (matchesCommit c)).foldl (fun acc e => (prepare acc e).1) w

def writeVerdict (w : World) (by_ : CheckName) (c : Commit) (d : Option Decision) :
    World × Bool :=
  let checked := target w c
  ({ checked with db := mutateVerdict by_ c d checked.db }, isUsedCommit checked.db c)

/-- The only move of the reference. The database records it in a separate step. -/
def review (w : World) (e : Entry) : World × Bool :=
  let s := w.db
  match firstFail s.required s.verdicts e with
  | some b => (finish w e (.rejected (.hook b)), false)
  | none =>
    match e.cand with
    | none => (w, false)
    | some c =>
      if c.base == dbMain s && allPass s.required s.verdicts e then
        ({ w with db := { s with refChain := c.commit :: s.refChain } }, true)
      else (w, false)

def scan (w : World) : List Entry → World × Bool
  | [] => (w, false)
  | e :: rest =>
    match prepare w e with
    | (next, none) => scan next rest
    | (next, some ready) =>
      let (checked, moved) := review next ready
      if moved then (checked, true) else scan checked rest

def sync (w : World) : World := { w with db := syncDbFromRef w.db }

/-- Each successful round removes one entry. A crash stops after the first ref update. -/
def rounds (crash : Bool) : Nat → World → World
  | 0, w => w
  | n + 1, w =>
    let (next, moved) := scan w w.db.wanted
    if moved && !crash then rounds crash n (sync next) else next

def runPass (w : World) (crash := false) : World :=
  rounds crash (w.db.wanted.length + 1) w

def reconcile (w : World) : World :=
  if w.db.refChain == w.db.dbChain then w else runPass (sync w)

inductive Action where
  | setUnion (on : Bool)
  | setChecks (checks : List CheckName)
  | main
  | queue
  | enqueue (req : EnqReq) (at_ : Nat)
  | cancel (id : EntryId)
  | verdict (by_ : CheckName) (c : Commit) (d : Option Decision) (crash : Bool := false)
deriving Repr

structure Reply where
  world : World
  note : String := "ok"
  used : Option Bool := none

def step (before : World) (a : Action) : Reply :=
  match a with
  | .setUnion on => { world := { before with union := on } }
  | .setChecks checks => { world := { before with db := { before.db with required := checks } } }
  | .main =>
    { world := reconcile before,
      note := if before.db.refChain == before.db.dbChain then "noop" else "reconciled" }
  | .queue => { world := runPass (reconcile before) }
  | .enqueue req at_ =>
    let (next, note) := enqueue (reconcile before) req at_
    { world := if postEnqueue next.db req then runPass next else next, note }
  | .cancel id =>
    let w := reconcile before
    match w.db.wanted.find? (·.id == id) with
    | some e => { world := finish w e .canceled, note := "canceled" }
    | none => { world := w, note := "not_found" }
  | .verdict by_ c d crash =>
    let (next, used) := writeVerdict (reconcile before) by_ c d
    { world := runPass next crash, note := if crash then "crashed:verdict" else "ok",
      used := some used }

def run (w : World) (actions : List Action) : World :=
  actions.foldl (fun acc a => (step acc a).world) w

end QueueV3.Rules
