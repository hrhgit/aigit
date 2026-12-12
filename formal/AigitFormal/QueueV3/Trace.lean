import AigitFormal.QueueV3.InvStep

/-!
# Labeled `QueueV3` traces for checking the real kernel against the model

Wraps `QueueV3.State` with per-step observable metadata (`StepMeta`: the action taken, optional
crash point, request disposition `note`, `verdict` `used` flag, and which active entries had
their candidate rebuilt during the step).

`stepL_model` proves that one labeled step advances the underlying `State` identically to
`QueueV3.step` (crash-free) or `QueueV3.stepCrash` (crash), and `runL_reachable` proves every
state reached by a labeled trace is `Reachable` in the model.
-/

namespace QueueV3

/-- Observable per-step metadata recorded alongside `State`. -/
structure StepMeta where
  act        : Act
  crash      : Option CrashPoint := none
  note       : String := "ok"
  used       : Option Bool := none
  rebuiltIds : List EntryId := []
deriving Repr, DecidableEq

/-- Labeled state: exact model `State` plus per-step history. -/
structure LState where
  state   : State
  history : List StepMeta := []

/-- Initial labeled state with initial required checks `req0`. -/
def initL (req0 : List CheckName) : LState :=
  { state := initState req0, history := [] }

/-- Whether `c` is currently the candidate or version commit of an active entry in `s.wanted`
(matches `docs/plugins/kernel-interface/README.md` `verdict` reply `used`). -/
def isActiveVerdictTarget (s : State) (c : Commit) : Bool :=
  s.wanted.any fun e =>
    e.cand.map (·.commit) == some c || entryVersion e.kind == some c

/-- Active entries in `after` whose candidate changed from a previously built candidate in `before`. -/
def computeRebuiltIds (before after : State) : List EntryId :=
  after.wanted.filterMap fun e' =>
    match before.wanted.find? (fun e => e.id == e'.id) with
    | some e =>
      match e.cand, e'.cand with
      | some cOld, some cNew => if cOld != cNew then some e'.id else none
      | _, _ => none
    | none => none

/-- Disposition at the instant the request is matched against the queue and eligible history. -/
def enqueueNote (s : State) : EnqReq → String
  | .land c v =>
    if s.closed.contains c then "closed"
    else if s.wanted.any (fun e => e.kind == .land c v) then "already_queued"
    else if isLiveLanded s c v then "already_landed"
    else if hasNewerActiveOrLive s c v then "rejected_older"
    else if (replaceInPlace c v s.verdicts s.wanted).1 then "replaced"
    else if hasMatchingEnded s (.land c v) then "already_ended"
    else "enqueued"
  | .revert l =>
    if !(s.landings.any fun r => r.commit == l) || s.reverted.contains l then "invalid_target"
    else if s.wanted.any (fun e => e.kind == .revert l) then "already_queued"
    else if hasMatchingEnded s (.revert l) then "already_ended"
    else "enqueued"
  | .rollback to expMain =>
    if dbMain s != expMain then "changed_expect"
    else if to == dbMain s || !s.dbChain.contains to then "invalid_target"
    else if s.wanted.any (fun e => e.kind == .rollback to expMain) then "already_queued"
    else if hasMatchingEnded s (.rollback to expMain) then "already_ended"
    else "enqueued"

/-- Compute the human/protocol disposition note for `act` starting from `s`. -/
def computeStepNote (mf : MergeFn) (s : State) (act : Act) (cp? : Option CrashPoint) :
    String × Option Bool :=
  match act with
  | .enqueue req _ =>
    let note := enqueueNote (pass mf (reconcile mf s)) req
    let note' := match cp? with | some _ => "crashed:" ++ note | none => note
    (note', none)
  | .cancel id expectVer =>
    let s1 := reconcile mf s
    let (ended, _, _) := cancelById id expectVer (dbMain s1) s1.verdicts s1.wanted
    let note := match ended with
      | some _ => "canceled"
      | none =>
        match s1.wanted.find? (fun e => e.id == id) with
        | some _ => "changed_expect"
        | none   => "not_found"
    (note, none)
  | .cancelChange ch =>
    let s1 := reconcile mf s
    let (ended, _, _) := cancelByChange ch (dbMain s1) s1.verdicts s1.wanted
    let note := match ended with
      | some _ => "canceled"
      | none   => if s1.closed.contains ch then "already_closed" else "closed"
    (note, none)
  | .verdict _ c _ =>
    let s1 := pass mf (reconcile mf s)
    let used := isActiveVerdictTarget s1 c
    let note := match cp? with | some _ => "crashed:verdict" | none => "ok"
    (note, some used)
  | .advance eid expMain =>
    let s1 := reconcile mf s
    let expOk := match expMain with | none => true | some m => s1.dbChain.contains m
    let note :=
      if !expOk then "changed_expect"
      else if hasExt s1.dbChain eid then "already_advanced"
      else match cp? with | some _ => "crashed:advance" | none => "advanced"
    (note, none)
  | .setChecks _ => ("ok", none)
  | .reconcile =>
    if s.refChain == s.dbChain then ("noop", none) else ("reconciled", none)

/-- One labeled step of `QueueV3`. -/
def stepL (mf : MergeFn) (ls : LState) (act : Act) (cp? : Option CrashPoint := none) : LState :=
  let sNext := match cp? with
    | none    => step mf ls.state act
    | some cp => stepCrash mf ls.state act cp
  let (note, used) := computeStepNote mf ls.state act cp?
  let sm : StepMeta := {
    act        := act
    crash      := cp?
    note       := note
    used       := used
    rebuiltIds := computeRebuiltIds ls.state sNext
  }
  { state := sNext, history := ls.history ++ [sm] }

/-- Run a sequence of labeled steps `(act, optionalCrash)`. -/
def runL (mf : MergeFn) : LState → List (Act × Option CrashPoint) → LState
  | ls, [] => ls
  | ls, (act, cp?) :: rest => runL mf (stepL mf ls act cp?) rest

/-! ## Soundness theorems: a labeled step is literally a step of the model -/

/-- Projection theorem: one labeled step produces the exact same `State` as `step` or `stepCrash`. -/
theorem stepL_model (mf : MergeFn) (ls : LState) (act : Act) (cp? : Option CrashPoint) :
    (stepL mf ls act cp?).state =
      match cp? with
      | none    => step mf ls.state act
      | some cp => stepCrash mf ls.state act cp := by
  cases cp? <;> rfl

/-- One labeled step is a valid adversary `Step` of the model. -/
theorem stepL_step (mf : MergeFn) (ls : LState) (act : Act) (cp? : Option CrashPoint) :
    Step mf ls.state (stepL mf ls act cp?).state := by
  cases cp? with
  | none    => exact Step.normal ls.state act
  | some cp => exact Step.crash ls.state act cp

/-- Every labeled step preserves `Inv`. -/
theorem stepL_inv (mf : MergeFn) {ls : LState} (h : Inv ls.state)
    (act : Act) (cp? : Option CrashPoint) :
    Inv (stepL mf ls act cp?).state :=
  Step_inv h (stepL_step mf ls act cp?)

/-- Any finite labeled trace from `initL req0` reaches a `Reachable` model state. -/
theorem runL_reachable (mf : MergeFn) (req0 : List CheckName) :
    ∀ (steps : List (Act × Option CrashPoint)) (ls : LState),
      Reachable mf req0 ls.state →
      Reachable mf req0 (runL mf ls steps).state
  | [], _, h => h
  | (act, cp?) :: rest, ls, h =>
    runL_reachable mf req0 rest (stepL mf ls act cp?) (Reachable.step h (stepL_step mf ls act cp?))

/-- Corollary: starting from `initL req0`, every labeled trace ends in a `Reachable` state
satisfying `Inv`. -/
theorem runL_init_inv (mf : MergeFn) (req0 : List CheckName)
    (steps : List (Act × Option CrashPoint)) :
    Inv (runL mf (initL req0) steps).state :=
  reachable_inv (runL_reachable mf req0 steps (initL req0) Reachable.init)

end QueueV3
