/-!
# Multi-machine sync (`docs/plus/upstream.md`): the model

One server center and any number of machines (`Nat`-numbered). Each machine has a local
center (on disk) and a local service (`aigit-upstream`, memory only). Between them a network
that loses, duplicates and reorders messages, and can drop everything at once (a disconnect).

What the model keeps of each side:

* server center: main (its history, as the list of commits in it), the queue, the request ids
  it has seen (the request table of `aigit request`), rejected requests, the mailbox of every
  machine, and the commits pushed by machines (their `main` branch);
* local center: its main, its queue entries (local entry id ↦ version and state), the mail
  numbers it has run (on disk);
* local service: mails it has run but not yet recorded (memory; only in the non-atomic
  variant, see `Cfg.atomicMail`).

Ghost fields record history and are never read by a step: `landings` (every landing commit
the server made), `enqLog` (every time a request was put into the server's queue), `posted`
(every mail put in a mailbox), `execd` (every run of a mail on a machine).

Every action is a total function: an action that is not enabled does nothing. The adversary
picks any sequence of actions, so any interleaving, loss, duplication, reordering,
disconnect and crash of the local service is covered.

Premises, as the design states them or as the model fixes them:

* the local center never lands by itself: `aigit-upstream` is registered last in
  `aigit.preLand` and answers "pending" (no local landing action exists);
* a local queue entry's version does not change once requested (no in-place replacement);
* the local center's queue and main are on disk; a crash of the local service loses only
  its memory (`ran`);
* the server center does not lose what it has answered for (core: a request id and event
  numbers are on disk before they are handed out), so a server crash is a pause;
* server main only grows: nobody rewrites it with git (`landed_dropped` is not modelled);
* things sent down (main, mails, rejections) are re-read from the server's current state,
  not only taken from an event stream; events are only a hint.
-/

namespace Upstream

/-- Update a function at one point. -/
def upd {α : Type} (f : Nat → α) (a : Nat) (b : α) : Nat → α :=
  fun x => if x = a then b else f x

@[simp] theorem upd_same {α : Type} (f : Nat → α) (a : Nat) (b : α) : upd f a b a = b := by
  simp [upd]

theorem upd_apply {α : Type} (f : Nat → α) (a : Nat) (b : α) (x : Nat) :
    upd f a b x = if x = a then b else f x := rfl

/-- A request id: the machine and the number of its local queue entry. -/
structure Rid where
  m : Nat
  e : Nat
deriving DecidableEq, Repr

inductive Commit where
  /-- a landing commit, made by the server center for request `r` and version `v` -/
  | land (r : Rid) (v : Nat)
  /-- a commit made with git on machine `m`'s `main` branch -/
  | git (m n : Nat)
deriving DecidableEq, Repr

/-- Whether a commit is a landing of version `v`. -/
def Commit.lands (v : Nat) : Commit → Bool
  | .land _ v' => v' == v
  | .git _ _ => false

def Commit.isLand : Commit → Bool
  | .land _ _ => true
  | .git _ _ => false

inductive EState where
  | waiting | landed | rejected
deriving DecidableEq, Repr

structure Entry where
  v  : Nat
  st : EState
deriving DecidableEq, Repr

/-- Machine to server. -/
inductive Up where
  | enq (r : Rid) (v : Nat)
  | done (m k : Nat)
  | push (c : Commit)
deriving DecidableEq, Repr

/-- Server to machine. -/
inductive Down where
  | main (m : Nat) (h : List Commit)
  | mail (m k : Nat)
  | rejected (r : Rid)
deriving DecidableEq, Repr

structure Cfg where
  /-- running a mail and recording its number on disk are one step -/
  atomicMail : Bool
  /-- the server remembers request ids for ever (no 7-day expiry) -/
  keepRids   : Bool

structure St where
  main     : List Commit
  queue    : List (Rid × Nat)
  rids     : List Rid
  rejected : List Rid
  pushed   : List Commit
  box      : Nat → List Nat
  up       : List Up
  down     : List Down
  lmain    : Nat → List Commit
  lq       : Nat → Nat → Option Entry
  done     : Nat → List Nat
  ran      : Nat → List Nat
  -- ghost
  landings : List Commit
  enqLog   : List Rid
  posted   : Nat → List Nat
  execd    : Nat → List Nat

def St.init : St where
  main := []; queue := []; rids := []; rejected := []; pushed := []
  box := fun _ => []; up := []; down := []
  lmain := fun _ => []; lq := fun _ _ => none; done := fun _ => []; ran := fun _ => []
  landings := []; enqLog := []; posted := fun _ => []; execd := fun _ => []

inductive Act where
  -- server center
  | land
  | reject
  | mergeGit (c : Commit)
  | post (m k : Nat)
  | sendMain (m : Nat)
  | sendMail (m k : Nat)
  | sendRejected (r : Rid)
  | expire (r : Rid)
  | recvUp (u : Up)
  -- network
  | dupUp (u : Up)
  | dupDown (d : Down)
  | dropUp (u : Up)
  | dropDown (d : Down)
  | disconnect
  -- machine `m`: local center and local service
  | request (m e v : Nat)
  | gitCommit (m n : Nat)
  | sendEnq (m e : Nat)
  | sendPush (m : Nat) (c : Commit)
  | recvDown (d : Down)
  | record (m k : Nat)
  | crash (m : Nat)
deriving DecidableEq, Repr

/-- The local center reads its new main: entries whose version landed are landed. -/
def recon (h : List Commit) (q : Nat → Option Entry) : Nat → Option Entry := fun e =>
  match q e with
  | some ⟨v, .waiting⟩ => if h.any (Commit.lands v) then some ⟨v, .landed⟩ else q e
  | x => x

def onUp (s : St) : Up → St
  | .enq r v =>
    if r ∈ s.rids then s
    else { s with rids := s.rids ++ [r], queue := s.queue ++ [(r, v)], enqLog := s.enqLog ++ [r] }
  | .done m k => { s with box := upd s.box m ((s.box m).filter (· ≠ k)) }
  | .push c => if c ∈ s.pushed then s else { s with pushed := s.pushed ++ [c] }

def onDown (cfg : Cfg) (s : St) : Down → St
  | .main m h =>
    if (s.lmain m).all (· ∈ h) then
      { s with lmain := upd s.lmain m h, lq := upd s.lq m (recon h (s.lq m)) }
    else s
  | .mail m k =>
    if k ∈ s.done m then { s with up := s.up ++ [.done m k] }
    else if cfg.atomicMail then
      { s with done := upd s.done m (s.done m ++ [k]), execd := upd s.execd m (s.execd m ++ [k]),
               up := s.up ++ [.done m k] }
    else if k ∈ s.ran m then s
    else { s with ran := upd s.ran m (s.ran m ++ [k]), execd := upd s.execd m (s.execd m ++ [k]) }
  | .rejected r =>
    match s.lq r.m r.e with
    | some ⟨v, .waiting⟩ => { s with lq := upd s.lq r.m (upd (s.lq r.m) r.e (some ⟨v, .rejected⟩)) }
    | _ => s

def step (cfg : Cfg) (s : St) : Act → St
  | .land =>
    match s.queue with
    | [] => s
    | (r, v) :: rest =>
      { s with queue := rest, main := s.main ++ [.land r v], landings := s.landings ++ [.land r v] }
  | .reject =>
    match s.queue with
    | [] => s
    | (r, _) :: rest => { s with queue := rest, rejected := s.rejected ++ [r] }
  | .mergeGit c => if c ∈ s.pushed ∧ c ∉ s.main then { s with main := s.main ++ [c] } else s
  | .post m k =>
    if k ∈ s.posted m then s
    else { s with box := upd s.box m (s.box m ++ [k]), posted := upd s.posted m (s.posted m ++ [k]) }
  | .sendMain m => { s with down := s.down ++ [.main m s.main] }
  | .sendMail m k => if k ∈ s.box m then { s with down := s.down ++ [.mail m k] } else s
  | .sendRejected r => if r ∈ s.rejected then { s with down := s.down ++ [.rejected r] } else s
  | .expire r => if cfg.keepRids then s else { s with rids := s.rids.erase r }
  | .recvUp u => if u ∈ s.up then onUp { s with up := s.up.erase u } u else s
  | .dupUp u => if u ∈ s.up then { s with up := s.up ++ [u] } else s
  | .dupDown d => if d ∈ s.down then { s with down := s.down ++ [d] } else s
  | .dropUp u => { s with up := s.up.erase u }
  | .dropDown d => { s with down := s.down.erase d }
  | .disconnect => { s with up := [], down := [] }
  | .request m e v =>
    match s.lq m e with
    | none => { s with lq := upd s.lq m (upd (s.lq m) e (some ⟨v, .waiting⟩)) }
    | some _ => s
  | .gitCommit m n =>
    if Commit.git m n ∈ s.lmain m then s
    else { s with lmain := upd s.lmain m (s.lmain m ++ [.git m n]) }
  | .sendEnq m e =>
    match s.lq m e with
    | some ⟨v, .waiting⟩ => { s with up := s.up ++ [.enq ⟨m, e⟩ v] }
    | _ => s
  | .sendPush m c => if c ∈ s.lmain m then { s with up := s.up ++ [.push c] } else s
  | .recvDown d => if d ∈ s.down then onDown cfg { s with down := s.down.erase d } d else s
  | .record m k =>
    if k ∈ s.ran m then
      { s with ran := upd s.ran m ((s.ran m).erase k), done := upd s.done m (s.done m ++ [k]),
               up := s.up ++ [.done m k] }
    else s
  | .crash m => { s with ran := upd s.ran m [] }

def run (cfg : Cfg) (s : St) (as : List Act) : St := as.foldl (step cfg) s

/-- States the adversary can reach from the start. -/
inductive Reach (cfg : Cfg) : St → Prop
  | init : Reach cfg St.init
  | step {s : St} (a : Act) : Reach cfg s → Reach cfg (step cfg s a)

theorem Reach.run {cfg : Cfg} {s : St} (h : Reach cfg s) :
    ∀ as : List Act, Reach cfg (run cfg s as)
  | [] => h
  | a :: as => Reach.run (Reach.step a h) as

end Upstream
