/-!
# Multi-machine sync (`docs/plus/upstream/`): the model

One server center and any number of machines (`Nat`-numbered). Each machine has a local
center (on disk: its main and its queue), `aigit-upstream`'s `state.db` (one row per local
request, the mails it took) and refs (the fetched and the seen server main), and the mails it
is running (in memory).

Every exchange is a call the machine makes (the plugin's `link.call`; what the server pushes
down is only a hint and is not modelled): the server does its part in one step, and the
answer may be lost. A lost request is a step not taken; a lost answer is a call whose local
half is skipped (`sendEnq … false`, `pushMain … false`). Calls can be repeated any number of
times, in any order, interleaved with anything else, and the service can be killed (`crash`)
between any two steps. git fetch and push are calls too: they read or write the server's
current state.

What the model keeps:

* server center: main (the list of commits in it), its queue table (`tab`: every request put
  in, with the request id the core keeps for it, `queue.request_id`, and its state), the
  commits git rewinds dropped from main (`dropped`, the plugin's `rewound_tips`), and for every
  machine its mailbox, the mails taken (`mail_take`), done and reported aborted;
* local center: its main, its queue entries (number ↦ change, version, state), the next number;
* `aigit-upstream`: `state.db` rows (`db`: number ↦ change, version, state, server entry),
  the server main it last fetched (`refs/aigit/upstream/main`) and has seen
  (`refs/aigit/upstream/seen`), the mails it took, finished, recorded as aborted; in memory the
  mails it started and has not run, ran and has not recorded.

A request id is the machine and the local entry number (`up/<machine>/<entry>/<version>`: the
version never changes in the model, so it adds nothing). A server entry is named by the id it
was created with; requests whose version was already in line there get that entry back and
are listed in its `who` (a ghost field).

Ghost fields are never read by a step: `landings` (every landing and revert commit the server
made), `who`, `posted` and `execd` (every mail put in a box, every run of a mail). `made` (every
commit made with git) only makes a new commit new.

Every action is a total function: an action that is not enabled does nothing. `Cfg` turns on
what the design allows to go wrong (`localLand`, `forge`, `dbLoss`) or puts back what the
plugin did before a fix (`old…`, `no…`), so `Counter.lean` can show the run each fix stops.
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
  /-- a landing commit, made by the server center for its entry `r` and version `v` -/
  | land (r : Rid) (v : Nat)
  /-- a revert commit, made by the server center, taking back `land r v` -/
  | rev (r : Rid) (v : Nat)
  /-- a commit made with git on machine `m`'s `main` branch -/
  | git (m n : Nat)
  /-- the same, with hand-written landing trailers of version `v` (only with `Cfg.forge`) -/
  | forged (m n v : Nat)
  /-- a landing commit made by machine `r.m`'s own center (only with `Cfg.localLand`) -/
  | loc (r : Rid) (v : Nat)
deriving DecidableEq, Repr

/-- Whether a commit is a landing of version `v` (the core reads `Aigit-Version`). -/
def Commit.lands (v : Nat) : Commit → Bool
  | .land _ v' => v' == v
  | .forged _ _ v' => v' == v
  | .loc _ v' => v' == v
  | _ => false

/-- Whether a commit carries landing trailers (`Aigit-Change`, `Aigit-Revert`, …). -/
def Commit.isLand : Commit → Bool
  | .git _ _ => false
  | _ => true

/-- Version `v` is landed in main `h`: `h` has a landing of it that `h` has not reverted. -/
def landedIn (h : List Commit) (v : Nat) : Bool :=
  h.any fun c => c.lands v && match c with
    | .land r _ => !h.contains (.rev r v)
    | _ => true

/-- `a` is contained in `b` (git: `a` is an ancestor of `b`). -/
def sub (a b : List Commit) : Bool := a.all (· ∈ b)

/-- The local main `l` still has a commit of `seen` that `h` no longer has. -/
def carries (l seen h : List Commit) : Bool := l.any (fun c => c ∈ seen ∧ c ∉ h)

inductive SSt where
  /-- `gone`: a newer version of the change took its place in line -/
  | queued | landed | rejected | gone
deriving DecidableEq, Repr

structure SEnt where
  rid : Rid
  ch  : Nat
  v   : Nat
  st  : SSt
  who : List Rid
deriving DecidableEq, Repr

/-- A local center's queue entry. -/
inductive LSt where
  | waiting | landed | denied | canceled
deriving DecidableEq, Repr

structure LEnt where
  ch : Nat
  v  : Nat
  st : LSt
deriving DecidableEq, Repr

/-- Why `aigit-upstream` turns a request down: the server rejected it, it landed and was then
taken back (reverted or rewound, S7), the server holds a newer version of the change. -/
inductive Why where
  | rejected | reverted | older
deriving DecidableEq, Repr

/-- A `state.db` row (`aigit-plus/aigit-upstream/src/local/`). -/
inductive DSt where
  | new | sending | sent (i : Rid) | settling | canceling | denied (w : Why) | told (w : Why)
  | landed | canceled
deriving DecidableEq, Repr

structure Row where
  ch : Nat
  v  : Nat
  st : DSt
deriving DecidableEq, Repr

structure Cfg where
  /-- the local center may land by itself (`aigit.preLand` not set up) -/
  localLand : Bool := false
  /-- a person writes landing trailers of a version the local center has (`gaps.md` 8) -/
  forge     : Bool := false
  /-- `state.db` may lose its last writes, or all of them (power loss, deleted) -/
  dbLoss    : Bool := false
  /-- before upfix2: `seen` moves only to a main that contains it, `git reset` does not move it -/
  oldSeen   : Bool := false
  /-- before kiface-b: `main_in` does not send the server main it saw (`base`, S5) -/
  noBase    : Bool := false
  /-- before upfix2: the server does not remember what rewinds dropped (`rewound_tips`) -/
  noTips    : Bool := false
  /-- before upfix4: a request is taken as the change's last one of the same version (S1) -/
  oldAsk    : Bool := false
  /-- before upfix4: a landed answer is final, the local entry is not checked again (S7) -/
  noSettle  : Bool := false
deriving DecidableEq, Repr

/-- One machine's mail, both ends: on the server its mailbox, the mails taken (`staken`), done
(`sdone`) and reported aborted (`alarm`); `aigit-upstream` on disk (`taken` started, `fin`
finished, `abt` aborted); in memory (`running` started and not run, `ran` run and not
recorded); two ghost fields (`posted` every mail put in the box, `execd` every run).
A mail number stands for the pair `(mail_box, id)` the plugin keys on, so it is never reused. -/
structure MailSt where
  box     : List Nat
  alarm   : List Nat
  staken  : List Nat
  sdone   : List Nat
  taken   : List Nat
  fin     : List Nat
  abt     : List Nat
  running : List Nat
  ran     : List Nat
  posted  : List Nat
  execd   : List Nat
deriving DecidableEq, Repr

def MailSt.init : MailSt := ⟨[], [], [], [], [], [], [], [], [], [], []⟩

namespace MailSt

def post (k : Nat) (s : MailSt) : MailSt :=
  if k ∈ s.posted then s else { s with box := s.box ++ [k], posted := s.posted ++ [k] }

/-- The service fetched mail `k`: leave it if it is running or recorded; record it as aborted
if it was taken before (here, or on the server: `state.db` was lost) and is not running now;
otherwise take it on both ends (`mail_take`) and start it. -/
def fetch (k : Nat) (s : MailSt) : MailSt :=
  if k ∈ s.box then
    if k ∈ s.running ∨ k ∈ s.ran ∨ k ∈ s.fin ∨ k ∈ s.abt then s
    else if k ∈ s.taken ∨ k ∈ s.staken then { s with abt := s.abt ++ [k] }
    else { s with taken := s.taken ++ [k], staken := s.staken ++ [k], running := s.running ++ [k] }
  else s

def exec (k : Nat) (s : MailSt) : MailSt :=
  if k ∈ s.running then
    { s with running := s.running.filter (· ≠ k), ran := s.ran ++ [k], execd := s.execd ++ [k] }
  else s

def finish (k : Nat) (s : MailSt) : MailSt :=
  if k ∈ s.ran then { s with ran := s.ran.filter (· ≠ k), fin := s.fin ++ [k] } else s

/-- `mail_done`: the server records a finished mail as done, an aborted one as an alarm. -/
def report (k : Nat) (s : MailSt) : MailSt :=
  if k ∈ s.fin then { s with box := s.box.filter (· ≠ k), sdone := s.sdone ++ [k] }
  else if k ∈ s.abt then
    { s with box := s.box.filter (· ≠ k), alarm := s.alarm ++ [k] }
  else s

def crash (s : MailSt) : MailSt := { s with running := [], ran := [] }

/-- `state.db` lost what it recorded of mail `k`. -/
def lose (k : Nat) (s : MailSt) : MailSt :=
  { s with taken := s.taken.filter (· ≠ k), fin := s.fin.filter (· ≠ k),
           abt := s.abt.filter (· ≠ k) }

end MailSt

structure St where
  -- server
  main     : List Commit
  tab      : List SEnt
  dropped  : List Commit
  -- machine: local center
  lmain    : Nat → List Commit
  next     : Nat → Nat
  lq       : Nat → Nat → Option LEnt
  -- machine: aigit-upstream on disk
  db       : Nat → Nat → Option Row
  smain    : Nat → List Commit
  seen     : Nat → List Commit
  -- mail, both ends
  mail     : Nat → MailSt
  -- ghost
  landings : List Commit
  made     : List Commit

def St.init : St where
  main := []; tab := []; dropped := []
  lmain := fun _ => []; next := fun _ => 0; lq := fun _ _ => none
  db := fun _ _ => none; smain := fun _ => []; seen := fun _ => []
  mail := fun _ => MailSt.init
  landings := []; made := []

inductive Act where
  -- server center
  | land (r : Rid)
  | reject (r : Rid)
  | revert (r : Rid)
  | rewind (n : Nat)
  | post (m k : Nat)
  -- machine `m`: its local center and the person at it
  | request (m ch v : Nat)
  | gitCommit (m n : Nat)
  | forge (m n v : Nat)
  | localLand (m e : Nat)
  | reset (m : Nat)
  | gitReset (m : Nat)
  -- the local center asks `aigit-upstream` (`pre-land`, again after `reaskAfter` or `retry`)
  | preLand (m e : Nat)
  -- machine `m`: aigit-upstream
  | markSending (m e : Nat)
  | sendEnq (m e : Nat) (got : Bool)
  | query (m e : Nat)
  | settle (m e : Nat)
  | fetchMain (m : Nat)
  | follow (m : Nat)
  | pushMain (m : Nat) (got : Bool)
  | fetchMail (m k : Nat)
  | exec (m k : Nat)
  | finish (m k : Nat)
  | report (m k : Nat)
  | crash (m : Nat)
  -- `state.db` losing writes, and finding lost rows again (`recover_waiting`)
  | lose (m e : Nat) (all : Bool)
  | recover (m e : Nat)
  | loseMail (m k : Nat)
deriving DecidableEq, Repr

/-- Machine `m` has no waiting queue entry for change `ch` (premise: the core keeps one per
change and the model does not change an entry's version in place). -/
def free (s : St) (m ch : Nat) : Bool :=
  (List.range (s.next m)).all fun e =>
    match s.lq m e with
    | some x => x.ch ≠ ch || x.st ≠ .waiting
    | none => true

/-- The local center reads its new main: waiting entries whose version landed are landed
(the core counts only versions it has, kiface-b; an entry's version is one it has). -/
def recon (h : List Commit) (q : Nat → Option LEnt) : Nat → Option LEnt := fun e =>
  match q e with
  | some x => if x.st = .waiting && landedIn h x.v then some { x with st := .landed } else q e
  | none => none

/-- The change's last entry on the server (`show`'s `queue`). -/
def lastOf (tab : List SEnt) (ch : Nat) : Option SEnt := (tab.filter (·.ch == ch)).getLast?

def findR (tab : List SEnt) (i : Rid) : Option SEnt := tab.find? (·.rid == i)

/-- What `send_landing` learns before it sends row `x` of entry `(m, e)`: the version landed
and was not taken back (`settling`); the server holds this request (`sent`), found as the
change's last entry, or, after a `sending` row, anywhere by its exact id. -/
def asked (cfg : Cfg) (s : St) (m e : Nat) (x : Row) : Option DSt :=
  if landedIn s.main x.v then some .settling
  else match lastOf s.tab x.ch with
    | none => none
    | some y =>
      if cfg.oldAsk then
        if y.v = x.v ∧ (x.st = .sending ∨ y.st = .queued) then some (.sent y.rid) else none
      else if y.rid = ⟨m, e⟩ then some (.sent y.rid)
      else if x.st = .sending ∧ s.tab.any (·.rid == ⟨m, e⟩) then some (.sent ⟨m, e⟩)
      else none

/-- The server's answer to `enqueue`. -/
inductive Ans where
  | entry (i : Rid) | older

/-- The core's `enqueue` on the server's queue table (`queue/ops.rs` `commit_enqueue`): the
same version in line is that request; a version older than one in line is refused; otherwise
the request goes in line and an older version in line leaves it (`gone`). -/
def enq (tab : List SEnt) (r : Rid) (ch v : Nat) : List SEnt × Ans :=
  match tab.find? (fun y => y.ch == ch && y.st == .queued && y.v == v) with
  | some y => (tab.map fun z => if z.rid = y.rid then { z with who := z.who ++ [r] } else z, .entry y.rid)
  | none =>
    if tab.any (fun y => y.ch == ch && y.st == .queued && v < y.v) then (tab, .older)
    else (tab.map (fun y => if y.ch = ch ∧ y.st = .queued then { y with st := .gone } else y)
            ++ [⟨r, ch, v, .queued, [r]⟩], .entry r)

/-- The row's state after the `enqueue` call: the answer, or `sending` if it was lost. -/
def ansSt (got : Bool) : Ans → DSt
  | .entry i => if got then .sent i else .sending
  | .older => if got then .denied .older else .sending

/-- The server moves its queued entry `r` to `st`. -/
def mark (tab : List SEnt) (r : Rid) (st : SSt) : List SEnt :=
  tab.map fun y => if y.rid = r ∧ y.st = .queued then { y with st := st } else y

def setL (s : St) (m e : Nat) (x : Option LEnt) : Nat → Nat → Option LEnt :=
  upd s.lq m (upd (s.lq m) e x)

def setD (s : St) (m e : Nat) (x : Option Row) : Nat → Nat → Option Row :=
  upd s.db m (upd (s.db m) e x)

/-- The seen server main after fetching `h` (`mainline.rs` `note_server_main`): kept while the
local main carries what `h` dropped of it; else the fetched main before (`prev`) if the local
main carries what `h` dropped of that (a plain `git reset` since); else `h`. -/
def noteSeen (cfg : Cfg) (l seen prev h : List Commit) : List Commit :=
  if cfg.oldSeen then (if sub seen h then h else seen)
  else if !sub seen h && carries l seen h then seen
  else if !sub prev h && carries l prev h then prev
  else h

def step (cfg : Cfg) (s : St) : Act → St
  | .land r =>
    match findR s.tab r with
    | some y =>
      if y.st = .queued then
        { s with tab := mark s.tab r .landed, main := s.main ++ [.land r y.v],
                 landings := s.landings ++ [.land r y.v] }
      else s
    | none => s
  | .reject r => { s with tab := mark s.tab r .rejected }
  | .revert r =>
    match findR s.tab r with
    | some y =>
      if Commit.land r y.v ∈ s.main ∧ Commit.rev r y.v ∉ s.main then
        { s with main := s.main ++ [.rev r y.v], landings := s.landings ++ [.rev r y.v] }
      else s
    | none => s
  -- dropped: what the old main had and the new one lacks (reachable from a `rewound_tips` tip,
  -- not from the new main)
  | .rewind n =>
    { s with main := s.main.take n,
             dropped := s.dropped ++ (s.main.drop n).filter (· ∉ s.main.take n) }
  | .post m k => { s with mail := upd s.mail m ((s.mail m).post k) }
  | .request m ch v =>
    if free s m ch && !landedIn (s.lmain m) v then
      { s with lq := setL s m (s.next m) (some ⟨ch, v, .waiting⟩), next := upd s.next m (s.next m + 1) }
    else s
  | .gitCommit m n =>
    if Commit.git m n ∈ s.made then s
    else { s with lmain := upd s.lmain m (s.lmain m ++ [.git m n]), made := s.made ++ [.git m n] }
  | .forge m n v =>
    if cfg.forge ∧ Commit.forged m n v ∉ s.made then
      { s with lmain := upd s.lmain m (s.lmain m ++ [.forged m n v]),
               lq := upd s.lq m (recon (s.lmain m ++ [.forged m n v]) (s.lq m)),
               made := s.made ++ [.forged m n v] }
    else s
  | .localLand m e =>
    match s.lq m e with
    | some x =>
      if cfg.localLand ∧ x.st = .waiting then
        { s with lmain := upd s.lmain m (s.lmain m ++ [.loc ⟨m, e⟩ x.v]),
                 lq := setL s m e (some { x with st := .landed }) }
      else s
    | none => s
  | .reset m =>
    { s with lmain := upd s.lmain m (s.smain m), lq := upd s.lq m (recon (s.smain m) (s.lq m)),
             seen := upd s.seen m (if cfg.oldSeen then s.seen m else s.smain m) }
  | .gitReset m =>
    { s with lmain := upd s.lmain m (s.smain m), lq := upd s.lq m (recon (s.smain m) (s.lq m)) }
  | .preLand m e =>
    match s.lq m e with
    | some l =>
      if l.st = .waiting then
        match s.db m e with
        | none => { s with db := setD s m e (some ⟨l.ch, l.v, .new⟩) }
        | some x =>
          match x.st with
          | .denied w =>
            { s with lq := setL s m e (some { l with st := .denied }),
                     db := setD s m e (some { x with st := .told w }) }
          | .told _ => { s with lq := setL s m e (some { l with st := .denied }) }
          | .landed =>
            if cfg.noSettle then s
            else { s with lq := setL s m e (some { l with st := .denied }),
                          db := setD s m e (some { x with st := .told .reverted }) }
          | _ => s
      else s
    | none => s
  | .markSending m e =>
    match s.db m e with
    | some x => if x.st = .new then { s with db := setD s m e (some { x with st := .sending }) } else s
    | none => s
  | .sendEnq m e got =>
    match s.db m e, s.lq m e with
    | some x, some l =>
      if (x.st = .new ∨ x.st = .sending) ∧ l.st = .waiting then
        match asked cfg s m e x with
        | some st => { s with db := setD s m e (some { x with st := st }) }
        | none =>
          { s with tab := (enq s.tab ⟨m, e⟩ x.ch x.v).1,
                   db := setD s m e (some { x with st := ansSt got (enq s.tab ⟨m, e⟩ x.ch x.v).2 }) }
      else s
    | _, _ => s
  | .query m e =>
    match s.db m e with
    | some x =>
      match x.st with
      | .sent i =>
        match findR s.tab i with
        | some y =>
          if y.ch ≠ x.ch ∨ y.v ≠ x.v ∨ y.st = .gone then
            { s with db := setD s m e (some { x with st := .canceling }) }
          else if y.st = .landed then
            { s with db := setD s m e (some { x with st := if cfg.noSettle then .landed else .settling }) }
          else if y.st = .rejected then
            { s with db := setD s m e (some { x with st := .denied .rejected }) }
          else s
        | none => s
      | _ => s
    | none => s
  | .settle m e =>
    match s.db m e, s.lq m e with
    | some x, some l =>
      match x.st with
      | .settling =>
        if l.st ≠ .waiting then { s with db := setD s m e (some { x with st := .landed }) }
        else if sub s.main (s.lmain m) then
          { s with db := setD s m e (some { x with st := .denied .reverted }) }
        else s
      | .canceling =>
        if l.st = .waiting then
          { s with lq := setL s m e (some { l with st := .canceled }),
                   db := setD s m e (some { x with st := .canceled }) }
        else { s with db := setD s m e (some { x with st := .canceled }) }
      | _ => s
    | _, _ => s
  | .fetchMain m =>
    { s with smain := upd s.smain m s.main,
             seen := upd s.seen m (noteSeen cfg (s.lmain m) (s.seen m) (s.smain m) s.main) }
  | .follow m =>
    if sub (s.lmain m) (s.smain m) then
      { s with lmain := upd s.lmain m (s.smain m), lq := upd s.lq m (recon (s.smain m) (s.lq m)) }
    else s
  | .pushMain m got =>
    if sub (s.lmain m) (s.smain m) ∨ carries (s.lmain m) (s.seen m) (s.smain m) then s
    else
      let seen1 := if cfg.oldSeen then upd s.seen m (s.smain m) else s.seen
      let new := (s.lmain m).filter (· ∉ s.main)
      if (!cfg.noBase && !sub (s.smain m) s.main) || (!cfg.noTips && new.any (· ∈ s.dropped))
          || new.any Commit.isLand then { s with seen := seen1 }
      else if got then
        { s with main := s.main ++ new, smain := upd s.smain m (s.main ++ new),
                 seen := upd seen1 m (s.main ++ new) }
      else { s with main := s.main ++ new, seen := seen1 }
  | .fetchMail m k => { s with mail := upd s.mail m ((s.mail m).fetch k) }
  | .exec m k => { s with mail := upd s.mail m ((s.mail m).exec k) }
  | .finish m k => { s with mail := upd s.mail m ((s.mail m).finish k) }
  | .report m k => { s with mail := upd s.mail m ((s.mail m).report k) }
  | .crash m => { s with mail := upd s.mail m (s.mail m).crash }
  | .lose m e all =>
    if cfg.dbLoss then
      match s.db m e with
      | some x =>
        if all then { s with db := setD s m e none }
        else match x.st with
          | .sending => { s with db := setD s m e (some { x with st := .new }) }
          | .sent _ => { s with db := setD s m e (some { x with st := .sending }) }
          | _ => s
      | none => s
    else s
  | .recover m e =>
    match s.lq m e, s.db m e with
    | some l, none =>
      if l.st = .waiting then { s with db := setD s m e (some ⟨l.ch, l.v, .sending⟩) } else s
    | _, _ => s
  | .loseMail m k =>
    if cfg.dbLoss then { s with mail := upd s.mail m ((s.mail m).lose k) } else s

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
