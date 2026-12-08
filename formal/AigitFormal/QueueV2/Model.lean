/-!
# The new core's queue (`crates/aigit-core/src/queue.rs`): the model

What decides whether a queued request can wait for ever, and nothing else:

* entries are kept in request order; one runner takes the first entry that is queued (not
  waiting) and asks about it, one at a time;
* asking ends (hooks have a timeout: a timeout, crash or flood counts as "deny") in one of:
  - leaves the queue: landed, denied by a hook, timed out, conflict, nothing to land, an
    error (`Ans.deny`, or `Ans.allow` with main still where it was);
  - main moved under the candidate (`Ans.allow` and `moved`): asked again, unless this was ask
    number `MAX` (core: `MAX_ATTEMPTS = 20`, counting every ask), then rejected
    (`main_moved`);
  - "pending": the entry waits `R + 1` ticks and is then asked again by itself (`reask`);
* every pending answer is counted; the `A`-th one raises an alarm on that entry;
* around it, at every step: new requests arrive behind, requests other than the target are
  cancelled, waiting entries are retried from outside (`aigit queue retry`).

Answers, main moving, arrivals, cancels and retries are chosen by an adversary (`Env`).

Premises:

* the runner runs whenever there is work: some command ends and starts it, or it is alive;
* asking is one step: a runner that dies while landing is followed by one that reads main
  first (core: reconcile), which ends the ask either way;
* an entry's version is not replaced in place while it is queued (the core does that, and
  then sets its count of asks back to 0);
* cancelling the target is not needed: it is leaving the queue.
-/

namespace QueueV2

structure Cfg where
  /-- ticks a pending entry waits, minus one, before it is asked again -/
  R     : Nat
  /-- pending answers before the alarm -/
  A     : Nat
  /-- asks before "main moved" gives up -/
  MAX   : Nat
  /-- a pending entry is asked again by itself after `R + 1` ticks -/
  reask : Bool

structure E where
  target : Bool
  /-- pending answers so far -/
  p      : Nat
  /-- asks so far -/
  a      : Nat
  /-- `0`: queued; otherwise waiting, ticks left -/
  t      : Nat
  alarm  : Bool
deriving Repr, DecidableEq

inductive Ans where
  | allow | deny | pending
deriving Repr, DecidableEq

/-- What asking about `e` leaves in its place. -/
def outcome (c : Cfg) (ans : Ans) (moved : Bool) (e : E) : List E :=
  match ans with
  | .deny => []
  | .allow =>
    if moved then (if c.MAX ≤ e.a + 1 then [] else [{ e with a := e.a + 1 }]) else []
  | .pending =>
    [{ e with p := e.p + 1, a := e.a + 1, t := c.R + 1, alarm := e.alarm || decide (c.A ≤ e.p + 1) }]

/-- The runner asks about the first queued entry. -/
def ask (c : Cfg) (ans : Ans) (moved : Bool) : List E → List E
  | [] => []
  | e :: es => if e.t = 0 then outcome c ans moved e ++ es else e :: ask c ans moved es

/-- One tick passes for a waiting entry. -/
def tk (c : Cfg) (e : E) : E := if c.reask && decide (0 < e.t) then { e with t := e.t - 1 } else e

/-- One tick passes for the waiting entries. -/
def tick (c : Cfg) (q : List E) : List E := q.map (tk c)

structure Env where
  ans      : Nat → Ans
  moved    : Nat → Bool
  cancel   : Nat → E → Bool
  retry    : Nat → E → Bool
  arrivals : Nat → List E

def EnvOk (env : Env) : Prop :=
  (∀ i, ∀ e ∈ env.arrivals i, e.target = false) ∧ (∀ i e, env.cancel i e = true → e.target = false)

def retried (b : Bool) (e : E) : E := if b then { e with t := 0 } else e

/-- Step `i` of the world: cancels, retries and arrivals, a tick, then one ask. -/
def world (c : Cfg) (env : Env) (i : Nat) (q : List E) : List E :=
  let q1 := (q.filter (fun e => !env.cancel i e)).map (fun e => retried (env.retry i e) e)
    ++ env.arrivals i
  ask c (env.ans i) (env.moved i) (tick c q1)

def run (c : Cfg) (env : Env) : Nat → Nat → List E → List E
  | _, 0, q => q
  | i, n + 1, q => run c env (i + 1) n (world c env i q)

/-- Whether the target is in the queue. -/
def tb (q : List E) : Bool := q.any (·.target)

/-- How many entries are the target. -/
def nt : List E → Nat
  | [] => 0
  | e :: es => (if e.target then 1 else 0) + nt es

/-- Some entry up to the target (the target included) has raised the alarm. -/
def aa : List E → Bool
  | [] => false
  | e :: es => e.alarm || (!e.target && aa es)

/-- The target has left the queue, or an alarm is up on it or on an entry ahead of it. -/
def Settled (q : List E) : Prop := tb q = false ∨ aa q = true

end QueueV2
