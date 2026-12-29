/-!
One parking episode, viewed from the center issuing each operation. A number
identifies a position on its append-only main line. The candidate token stands
for the remaining Git identity (tree, message, etc.). Other work can append at
any time, including between the check, recording a repair, and the actual
advance. A new failure after restoration starts a separate episode.

Git's merge, the checker's verdict (including the authorized non-reproduction
case) and the participant list are inputs. Versions include immutable provenance.
The journal and submitted requests survive worker death. A delayed child may
finish even after another worker has resumed or rechecked the same operation.
-/
namespace Park

inductive Kind where
  | stop | restore
  deriving DecidableEq, Repr

structure Version where
  participant : Nat
  commit : Nat
  backfill : Bool
  deriving DecidableEq, Repr

structure Candidate where
  kind : Kind
  parent : Nat
  token : Nat
  inputs : List Version
  deriving DecidableEq, Repr

/-- The key used by restore::reconcile. The list represents a map in stable
    participant order. The diagnostic and the check token aren't part of it. -/
abbrev AttemptKey := Nat × List (Nat × Nat)

def attemptKey (parent : Nat) (versions : List Version) : AttemptKey :=
  (parent, versions.map fun v => (v.participant, v.commit))

/-- Newest first. An ordinary landing is represented by none. -/
abbrev Line := List (Option Candidate)

def operations (line : Line) : List Kind := line.filterMap (·.map Candidate.kind)

def next (line : Line) : Option Kind :=
  match operations line with
  | [] => some .stop
  | [.stop] => some .restore
  | _ => none

structure State where
  line : Line := []
  versions : List Version := []
  testing : Option Candidate := none
  journal : Option Candidate := none
  /-- Last unsuccessful restore, persisted alongside the saved repair. -/
  failed : Option AttemptKey := none
  /-- Requests remain available for late replies and duplicate delivery. -/
  sent : List Candidate := []
  /-- Observation only. The implementation never consults this list. -/
  judged : List Candidate := []
  deriving Repr

inductive Act where
  | versions (latest : List Version)
  | prepare (token : Nat)
  | judge (passed : Bool)
  | send
  | deliver (index : Nat)
  | crash
  | other
  deriving Repr

def explicitInputs (versions : List Version) : Bool := versions.all (!·.backfill)

def State.key (s : State) : AttemptKey := attemptKey s.line.length s.versions

/-- With no new repair, a restore can still be tried after main has moved. -/
def prepare (s : State) (token : Nat) : Option Candidate :=
  match next s.line with
  | none => none
  | some kind =>
    let inputs := if kind = .restore then s.versions else []
    if explicitInputs inputs ∧ (kind = .stop ∨ (s.failed ≠ some s.key ∧
        (inputs ≠ [] ∨ s.line.head? = some none))) then
      some ⟨kind, s.line.length, token, inputs⟩
    else none

def current (s : State) (c : Candidate) : Bool :=
  c.kind == .stop || c.inputs == s.versions

/-- A stale success is still an observed judgment, but cannot replace the
    saved repair after a participant published a different version. -/
def judge (s : State) (passed : Bool) : State :=
  match s.testing, passed with
  | some c, true =>
    { s with testing := none, judged := c :: s.judged,
             journal := if current s c then some c else none }
  | some c, false =>
    let recorded := some (attemptKey c.parent c.inputs)
    { s with testing := none, failed := if c.kind = .restore then recorded else s.failed }
  | none, _ => s

def send (s : State) : State :=
  match s.journal with
  | none => s
  | some c =>
    if c.parent = s.line.length ∧ current s c then { s with sent := c :: s.sent }
    else { s with journal := none }

/-- Plain advance of an immutable, single-parent commit. In particular, this
    doesn't ask the queue to re-merge it with the new tip on delivery. -/
def advance (s : State) (c : Candidate) : State :=
  if c.parent = s.line.length then { s with line := some c :: s.line } else s

def step (s : State) : Act → State
  | .versions vs => { s with versions := vs }
  | .prepare token =>
    let blocked := next s.line = some Kind.restore ∧ !explicitInputs s.versions
    { s with testing := prepare s token, journal := none,
             failed := if blocked then some s.key else s.failed }
  | .judge passed => judge s passed
  | .send => send s
  | .deliver index =>
    match s.sent[index]? with
    | some c => advance s c
    | none => s
  | .crash => { s with testing := none }
  | .other => { s with line := none :: s.line }

def run (s : State) (acts : List Act) : State := acts.foldl step s

def attempt (token : Nat) (passed : Bool) : List Act :=
  [.prepare token, .judge passed, .send, .deliver 0]

end Park
