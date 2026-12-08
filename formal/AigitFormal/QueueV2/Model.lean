/-!
# The new core's queue (`crates/aigit-core/src/queue/`, `overdue.rs`): the model

What decides whether a queued request can wait for ever, and nothing else:

* entries are kept in request order; one runner takes the first entry that is queued (not
  waiting) and asks about it, one at a time;
* taking it up ends (hooks have a timeout: a timeout, crash or flood counts as "deny") in one
  of:
  - leaves the queue before any hook is asked, not counted as an ask: conflict, nothing to
    land, replaced by a newer version of its change, its version missing (`Ans.drop`);
  - leaves the queue after the hooks were asked: landed, denied by a hook, timed out, an error
    (`Ans.deny`, or `Ans.allow` with main still where it was);
  - main moved under the candidate (`Ans.allow` and `moved`): asked again, unless this was ask
    number `MAX` (core: `MAX_ATTEMPTS = 20`, counting every ask), then rejected
    (`main_moved`);
  - "pending": the entry waits;
* the core's fallback: a waiting entry whose last answer is `R + 1` ticks old is put back in
  the queue and asked again from the first hook (`reask`; the runner does this before each
  request it takes up, a command that ends starts a runner for it; after a configured time,
  `0` meaning never);
* the alarm goes by time in the queue: every entry counts the ticks since it was queued
  (`age`); once `T` ticks have passed and it is still in the queue, it raises an alarm on
  itself, once (`al`; core: a configured time, `0` meaning no alarm);
* around it, at every step: new requests arrive behind, requests other than the target are
  cancelled, waiting entries are retried from outside (`aigit queue retry`), and an entry's
  version is replaced in place (the author asks to land a newer version of the same change:
  the core keeps one request in line per change). Replacing puts the entry back in the queue
  and keeps its count of asks, its age and its alarm. The outside picks entries by their
  number (`E.id`), as the core does.

Answers, main moving, arrivals, cancels, retries and replacements are chosen by an adversary
(`Env`). `p` counts pending answers: the core does not keep it, the proofs use it.

Premises:

* time passes only when a command ends, and commands keep ending while there is work (the
  core checks the fallback and the alarm when a command ends; with no command running,
  neither happens): one step of the model is one tick with a command ending;
* the runner runs whenever there is work: some command ends and starts it, or it is alive;
* asking is one step: a runner that dies while landing is followed by one that reads main
  first (core: reconcile), which ends the ask either way. So main can be read in the end: while
  it cannot, a runner that finds a request landing stops, and nothing moves;
* a request is not replaced between the runner reading it and claiming it (making its
  candidate) for ever: each time that happens the runner takes it up again without an ask
  (core: the claim fails), so the model's one ask per step needs it to stop at some point;
* a newer version asked for while the target is being asked about or landing goes in line
  behind as a new request; if the target then comes back in line it leaves, replaced (the
  core's one request in line per change). In the model that is `Ans.drop` or `Ans.deny` at
  that step;
* cancelling the target is not needed: it is leaving the queue.
-/

namespace QueueV2

structure Cfg where
  /-- ticks a pending entry waits, minus one, before the fallback asks it again -/
  R     : Nat
  /-- ticks in the queue before the alarm; `0`: no alarm -/
  T     : Nat
  /-- asks before "main moved" gives up -/
  MAX   : Nat
  /-- the fallback is on: a pending entry is asked again by itself after `R + 1` ticks -/
  reask : Bool

structure E where
  /-- its number in the queue (only to pick it from outside) -/
  id     : Nat
  target : Bool
  /-- pending answers so far (only for the proofs) -/
  p      : Nat
  /-- asks so far; kept when the version is replaced -/
  a      : Nat
  /-- `0`: queued; otherwise waiting, ticks left before the fallback -/
  t      : Nat
  /-- ticks since it was queued; kept when the version is replaced -/
  age    : Nat
  /-- alarms raised on it -/
  al     : Nat
deriving Repr, DecidableEq

inductive Ans where
  | allow | deny | pending
  /-- leaves before any hook is asked: not an ask -/
  | drop
deriving Repr, DecidableEq

/-- What asking about `e` leaves in its place. -/
def outcome (c : Cfg) (ans : Ans) (moved : Bool) (e : E) : List E :=
  match ans with
  | .deny => []
  | .drop => []
  | .allow =>
    if moved then (if c.MAX ≤ e.a + 1 then [] else [{ e with a := e.a + 1 }]) else []
  | .pending => [{ e with p := e.p + 1, a := e.a + 1, t := c.R + 1 }]

/-- The runner asks about the first queued entry. -/
def ask (c : Cfg) (ans : Ans) (moved : Bool) : List E → List E
  | [] => []
  | e :: es => if e.t = 0 then outcome c ans moved e ++ es else e :: ask c ans moved es

/-- The alarms on an entry that has been in the queue `age` ticks: one is raised when there
is none yet and `T` ticks have passed. -/
def raise (c : Cfg) (al age : Nat) : Nat :=
  if al = 0 ∧ 0 < c.T ∧ c.T ≤ age then 1 else al

/-- One tick passes for an entry: it ages, the alarm is checked, and a waiting entry comes
one tick nearer to the fallback. -/
def tk (c : Cfg) (e : E) : E :=
  { e with t := if c.reask && decide (0 < e.t) then e.t - 1 else e.t,
           age := e.age + 1, al := raise c e.al (e.age + 1) }

/-- One tick passes for every entry. -/
def tick (c : Cfg) (q : List E) : List E := q.map (tk c)

structure Env where
  ans      : Nat → Ans
  moved    : Nat → Bool
  cancel   : Nat → E → Bool
  retry    : Nat → E → Bool
  replace  : Nat → E → Bool
  arrivals : Nat → List E

/-- Arrivals are new requests, not the target, queued just now with no alarm; the target is
not cancelled. -/
def EnvOk (env : Env) : Prop :=
  (∀ i, ∀ e ∈ env.arrivals i, e.target = false ∧ e.age = 0 ∧ e.al = 0) ∧
    (∀ i e, env.cancel i e = true → e.target = false)

/-- `aigit queue retry` from outside: a waiting entry is queued again. -/
def retried (b : Bool) (e : E) : E := if b then { e with t := 0 } else e

/-- The version is replaced in place: the entry is queued again (to be asked about the new
version); its asks, age and alarm stay. -/
def replaced (b : Bool) (e : E) : E := if b then { e with t := 0 } else e

/-- What the outside does to an entry at step `i`. -/
def adj (env : Env) (i : Nat) (e : E) : E :=
  replaced (env.replace i e) (retried (env.retry i e) e)

/-- Step `i` of the world: cancels, retries, replacements and arrivals, a tick, then one
ask. -/
def world (c : Cfg) (env : Env) (i : Nat) (q : List E) : List E :=
  let q1 := (q.filter (fun e => !env.cancel i e)).map (adj env i) ++ env.arrivals i
  ask c (env.ans i) (env.moved i) (tick c q1)

def run (c : Cfg) (env : Env) : Nat → Nat → List E → List E
  | _, 0, q => q
  | i, n + 1, q => run c env (i + 1) n (world c env i q)

/-- Whether the target is in the queue. -/
def tb (q : List E) : Bool := q.any (·.target)

/-- Whether the target has raised its alarm. -/
def ta (q : List E) : Bool := q.any (fun e => e.target && decide (0 < e.al))

/-- How many entries are the target. -/
def nt : List E → Nat
  | [] => 0
  | e :: es => (if e.target then 1 else 0) + nt es

/-- The target has left the queue, or has raised its alarm. -/
def Settled (q : List E) : Prop := tb q = false ∨ ta q = true

end QueueV2
