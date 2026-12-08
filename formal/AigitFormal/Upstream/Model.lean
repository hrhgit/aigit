/-!
# Multi-machine sync (`docs/plus/upstream/`): the model

One server center and any number of machines (`Nat`-numbered). Each machine has a local
center (on disk) and `aigit-upstream` (its state database on disk, its running mails in
memory).

Every exchange is a call the machine makes (the plugin's `link.call`; what the server pushes
down is only a hint and is not modelled): the server does its part in one step, and the
answer may be lost. A lost request is a step not taken; a lost answer is a call whose local
half is skipped (`sendEnq … false`), or whose local half is a later, separate step (`pushMain`
learns nothing; the machine learns the server's main by `fetchMain`). Calls can be repeated
any number of times, in any order, interleaved with anything else, and the service can be
killed (`crash`) between any two steps. git fetch and push are calls too: they read or write
the server's current state.

What the model keeps:

* server center: main (as the list of commits in it), the queue, rejected requests, for each
  change the last request (what `show` answers as `queue`), the mailbox of every machine and
  the mails reported aborted (`alarm`);
* local center: its main, its queue entries (entry number ↦ change, version, state) and the
  next entry number;
* `aigit-upstream` on disk (`state.db` and refs): the server main it last fetched
  (`refs/aigit/upstream/main`), the server main it has seen (`refs/aigit/upstream/seen`), the
  mails it started, finished, recorded as aborted;
* `aigit-upstream` in memory: mails started and not yet run, mails run and not yet recorded.

Ghost fields are never read by a step: `landings` (every landing commit the server made),
`enqLog` (every time a request was put into the server's queue), `posted` (every mail put in
a mailbox), `execd` (every run of a mail), `known` (every commit machine `m` has recorded as
seen on the server), `made` (every commit made with git, so a new one is new).

Every action is a total function: an action that is not enabled does nothing.

Premises, as the design states them or as the model fixes them:

* the local center does not land by itself (`aigit-upstream` last in `aigit.preLand`) unless
  `Cfg.localLand`: then it may land any request of its own (`localLand`), as when `preLand` is
  not set up; the server then refuses that landing commit (`gaps.md` 7, 8);
* the core keeps at most one open queue entry per change and does not change an entry's
  version (an in-place new version is another request, `gaps.md` 3);
* the server does not lose what it has answered for, so a server crash is a pause; its
  request ids are not modelled at all (`gaps.md` 2: they are not relied on);
* the server's main can be moved back by git to any earlier point (`rewind`, `gaps.md` 9);
* `state.db` keeps what it wrote (`Cfg.dbLoss` lets a sent request fall back to `new`, as
  after losing the last writes, `gaps.md` 5; `Counter.lean` shows what that does);
* `reset` is the person following the `rewound` alarm (`git reset --keep` to the fetched
  server main); the model also records that main as seen, which the next sync does.
-/

namespace Upstream

/-- Update a function at one point. -/
def upd {α : Type} (f : Nat → α) (a : Nat) (b : α) : Nat → α :=
  fun x => if x = a then b else f x

@[simp] theorem upd_same {α : Type} (f : Nat → α) (a : Nat) (b : α) : upd f a b a = b := by
  simp [upd]

theorem upd_apply {α : Type} (f : Nat → α) (a : Nat) (b : α) (x : Nat) :
    upd f a b x = if x = a then b else f x := rfl

/-- A request: the machine and the number of its local queue entry. -/
structure Rid where
  m : Nat
  e : Nat
deriving DecidableEq, Repr

inductive Commit where
  /-- a landing commit, made by the server center for request `r` and version `v` -/
  | land (r : Rid) (v : Nat)
  /-- a commit made with git on machine `m`'s `main` branch -/
  | git (m n : Nat)
  /-- a landing commit made by machine `r.m`'s own center (only with `Cfg.localLand`) -/
  | loc (r : Rid) (v : Nat)
deriving DecidableEq, Repr

/-- Whether a commit is a landing of version `v` (the core reads `Aigit-Version`). -/
def Commit.lands (v : Nat) : Commit → Bool
  | .land _ v' => v' == v
  | .git _ _ => false
  | .loc _ v' => v' == v

/-- Whether a commit carries landing trailers (`Aigit-Change`, `Aigit-Version`, …). -/
def Commit.isLand : Commit → Bool
  | .git _ _ => false
  | _ => true

inductive EState where
  /-- `new`: not sent yet; `sending`: written before the `enqueue` call -/
  | new | sending | sent | landed | rejected
deriving DecidableEq, Repr

def EState.isOpen : EState → Bool
  | .landed | .rejected => false
  | _ => true

structure Entry where
  ch : Nat
  v  : Nat
  st : EState
deriving DecidableEq, Repr

structure Cfg where
  /-- the local center may land by itself (`aigit.preLand` not set up) -/
  localLand : Bool
  /-- `seen` follows the plugin as it is: it moves only to a main that contains it -/
  codeSeen  : Bool
  /-- `state.db` may lose its last writes (power loss): a sent request goes back to `new` -/
  dbLoss    : Bool

/-- One machine's mail, both ends: its mailbox and aborted mails on the server, what
`aigit-upstream` recorded on disk (`taken` started, `fin` finished, `abt` aborted), what it has
in memory (`running` started and not run, `ran` run and not recorded), and two ghost fields
(`posted` every mail put in the box, `execd` every run). -/
structure MailSt where
  box     : List Nat
  alarm   : List Nat
  taken   : List Nat
  fin     : List Nat
  abt     : List Nat
  running : List Nat
  ran     : List Nat
  posted  : List Nat
  execd   : List Nat
deriving DecidableEq, Repr

def MailSt.init : MailSt := ⟨[], [], [], [], [], [], [], [], []⟩

namespace MailSt

def post (k : Nat) (s : MailSt) : MailSt :=
  if k ∈ s.posted then s else { s with box := s.box ++ [k], posted := s.posted ++ [k] }

/-- The service fetched mail `k`: start it, or record it as aborted if it was started before
and is not running now, or leave it (running, or already finished or aborted). -/
def fetch (k : Nat) (s : MailSt) : MailSt :=
  if k ∈ s.box then
    if k ∈ s.running ∨ k ∈ s.ran ∨ k ∈ s.fin ∨ k ∈ s.abt then s
    else if k ∈ s.taken then { s with abt := s.abt ++ [k] }
    else { s with taken := s.taken ++ [k], running := s.running ++ [k] }
  else s

def exec (k : Nat) (s : MailSt) : MailSt :=
  if k ∈ s.running then
    { s with running := s.running.filter (· ≠ k), ran := s.ran ++ [k], execd := s.execd ++ [k] }
  else s

def finish (k : Nat) (s : MailSt) : MailSt :=
  if k ∈ s.ran then { s with ran := s.ran.filter (· ≠ k), fin := s.fin ++ [k] } else s

/-- `mail_done`: the server deletes a finished mail, and keeps an aborted one as an alarm. -/
def report (k : Nat) (s : MailSt) : MailSt :=
  if k ∈ s.fin then { s with box := s.box.filter (· ≠ k) }
  else if k ∈ s.abt then
    { s with box := s.box.filter (· ≠ k), alarm := s.alarm ++ [k] }
  else s

def crash (s : MailSt) : MailSt := { s with running := [], ran := [] }

end MailSt

structure St where
  -- server
  main     : List Commit
  queue    : List (Rid × Nat × Nat)
  rejected : List Rid
  last     : Nat → Nat → Option (Rid × Nat)
  -- machine: local center
  lmain    : Nat → List Commit
  next     : Nat → Nat
  lq       : Nat → Nat → Option Entry
  -- machine: aigit-upstream on disk
  smain    : Nat → List Commit
  seen     : Nat → List Commit
  -- mail, both ends
  mail     : Nat → MailSt
  -- ghost
  landings : List Commit
  enqLog   : List Rid
  known    : Nat → List Commit
  made     : List Commit

def St.init : St where
  main := []; queue := []; rejected := []; last := fun _ _ => none
  lmain := fun _ => []; next := fun _ => 0; lq := fun _ _ => none
  smain := fun _ => []; seen := fun _ => []
  mail := fun _ => MailSt.init
  landings := []; enqLog := []
  known := fun _ => []; made := []

inductive Act where
  -- server center
  | land
  | reject
  | rewind (n : Nat)
  | post (m k : Nat)
  -- machine `m`: its local center and the person at it
  | request (m ch v : Nat)
  | gitCommit (m n : Nat)
  | localLand (m e : Nat)
  | reset (m : Nat)
  -- machine `m`: aigit-upstream
  | markSending (m e : Nat)
  | sendEnq (m e : Nat) (got : Bool)
  | query (m e : Nat)
  | fetchMain (m : Nat)
  | follow (m : Nat)
  | pushMain (m : Nat)
  | fetchMail (m k : Nat)
  | exec (m k : Nat)
  | finish (m k : Nat)
  | report (m k : Nat)
  | crash (m : Nat)
  | lose (m e : Nat)
deriving DecidableEq, Repr

/-- `a` is contained in `b` (git: `a` is an ancestor of `b`). -/
def sub (a b : List Commit) : Bool := a.all (· ∈ b)

/-- The local main `l` still has a commit of the seen server main that `h` no longer has. -/
def carries (l seen h : List Commit) : Bool := l.any (fun c => c ∈ seen ∧ c ∉ h)

/-- Machine `m` has no open entry for change `ch` (the core's one entry per change). -/
def free (s : St) (m ch : Nat) : Bool :=
  (List.range (s.next m)).all fun e =>
    match s.lq m e with
    | some x => x.ch ≠ ch || !x.st.isOpen
    | none => true

/-- The local center reads its new main: open entries whose version landed are landed. -/
def recon (h : List Commit) (q : Nat → Option Entry) : Nat → Option Entry := fun e =>
  match q e with
  | some x => if x.st.isOpen && h.any (Commit.lands x.v) then some { x with st := .landed } else q e
  | none => none

/-- What the server's `show` of the change says about entry `x` of machine `m`: landed,
the last request is this version (taken as this entry's), or nothing (queue it). A `new`
entry takes the last request only while it waits; a `sending` one takes it whatever its
result (`gaps.md` 2). -/
def asked (s : St) (m : Nat) (x : Entry) : Option EState :=
  if s.main.any (Commit.lands x.v) then some .landed
  else match s.last m x.ch with
    | some (r, v) =>
      if v = x.v ∧ (x.st = .sending ∨ r ∈ s.queue.map (·.1)) then some .sent else none
    | none => none

def setE (s : St) (m e : Nat) (x : Option Entry) : Nat → Nat → Option Entry :=
  upd s.lq m (upd (s.lq m) e x)

def step (cfg : Cfg) (s : St) : Act → St
  | .land =>
    match s.queue with
    | [] => s
    | (r, _, v) :: rest =>
      { s with queue := rest, main := s.main ++ [.land r v], landings := s.landings ++ [.land r v] }
  | .reject =>
    match s.queue with
    | [] => s
    | (r, _, _) :: rest => { s with queue := rest, rejected := s.rejected ++ [r] }
  | .rewind n => { s with main := s.main.take n }
  | .post m k => { s with mail := upd s.mail m ((s.mail m).post k) }
  | .request m ch v =>
    if free s m ch then
      { s with lq := setE s m (s.next m) (some ⟨ch, v, .new⟩), next := upd s.next m (s.next m + 1) }
    else s
  | .gitCommit m n =>
    if Commit.git m n ∈ s.made then s
    else { s with lmain := upd s.lmain m (s.lmain m ++ [.git m n]), made := s.made ++ [.git m n] }
  | .localLand m e =>
    match s.lq m e with
    | some x =>
      if cfg.localLand ∧ x.st.isOpen then
        { s with lmain := upd s.lmain m (s.lmain m ++ [.loc ⟨m, e⟩ x.v]),
                 lq := setE s m e (some { x with st := .landed }) }
      else s
    | none => s
  | .reset m =>
    { s with lmain := upd s.lmain m (s.smain m), seen := upd s.seen m (s.smain m),
             known := upd s.known m (s.known m ++ s.smain m) }
  | .markSending m e =>
    match s.lq m e with
    | some x => if x.st = .new then { s with lq := setE s m e (some { x with st := .sending }) } else s
    | none => s
  | .sendEnq m e got =>
    match s.lq m e with
    | some x =>
      if x.st = .new ∨ x.st = .sending then
        match asked s m x with
        | some st => { s with lq := setE s m e (some { x with st := st }) }
        | none =>
          { s with queue := s.queue ++ [(⟨m, e⟩, x.ch, x.v)], enqLog := s.enqLog ++ [⟨m, e⟩],
                   last := upd s.last m (upd (s.last m) x.ch (some (⟨m, e⟩, x.v))),
                   lq := setE s m e (some { x with st := if got then .sent else .sending }) }
      else s
    | none => s
  | .query m e =>
    match s.lq m e with
    | some x =>
      match s.last m x.ch with
      | some (r, v) =>
        if x.st = .sent ∧ v = x.v ∧ r ∈ s.rejected then
          { s with lq := setE s m e (some { x with st := .rejected }) }
        else s
      | none => s
    | none => s
  | .fetchMain m =>
    if sub (s.seen m) s.main ∨ (!cfg.codeSeen ∧ !carries (s.lmain m) (s.seen m) s.main) then
      { s with smain := upd s.smain m s.main, seen := upd s.seen m s.main,
               known := upd s.known m (s.known m ++ s.main) }
    else { s with smain := upd s.smain m s.main }
  | .follow m =>
    if sub (s.lmain m) (s.smain m) then
      { s with lmain := upd s.lmain m (s.smain m), lq := upd s.lq m (recon (s.smain m) (s.lq m)) }
    else s
  | .pushMain m =>
    if sub (s.lmain m) (s.smain m) ∨ carries (s.lmain m) (s.seen m) (s.smain m) then s
    else
      let s := if cfg.codeSeen then
          { s with seen := upd s.seen m (s.smain m), known := upd s.known m (s.known m ++ s.smain m) }
        else s
      let new := (s.lmain m).filter (· ∉ s.main)
      if new.any Commit.isLand then s else { s with main := s.main ++ new }
  | .fetchMail m k => { s with mail := upd s.mail m ((s.mail m).fetch k) }
  | .exec m k => { s with mail := upd s.mail m ((s.mail m).exec k) }
  | .finish m k => { s with mail := upd s.mail m ((s.mail m).finish k) }
  | .report m k => { s with mail := upd s.mail m ((s.mail m).report k) }
  | .crash m => { s with mail := upd s.mail m (s.mail m).crash }
  | .lose m e =>
    match s.lq m e with
    | some x =>
      if cfg.dbLoss ∧ (x.st = .sending ∨ x.st = .sent) then
        { s with lq := setE s m e (some { x with st := .new }) }
      else s
    | none => s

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
