/-!
# Multi-machine sync: what the model keeps

The types of the model in `Model.lean` (read its header first): commits, the server's queue
table and the core's record of who asked for each entry, the local queue, the two hand-over
tables `aigit-upstream` keeps, mail, the whole state and the actions.
-/

namespace Upstream

/-- Update a function at one point. -/
def upd {α : Type} (f : Nat → α) (a : Nat) (b : α) : Nat → α :=
  fun x => if x = a then b else f x

@[simp] theorem upd_same {α : Type} (f : Nat → α) (a : Nat) (b : α) : upd f a b a = b := by
  simp [upd]

theorem upd_apply {α : Type} (f : Nat → α) (a : Nat) (b : α) (x : Nat) :
    upd f a b x = if x = a then b else f x := rfl

/-- A request id: the machine and the number of its local queue entry. The plugin's id is
`up/<machine>/<entry>/land/<version>`, a function of the local entry; an entry's version never
changes in the model (the core's in-place change of version is a new entry here, `replace`), so
the version and the kind add nothing. -/
structure Rid where
  m : Nat
  e : Nat
deriving DecidableEq, Repr

inductive Commit where
  /-- a landing commit, made by the server center for its entry `r` and version `v` -/
  | land (r : Rid) (v : Nat)
  /-- a revert commit, made by the server center, taking back `land r v` -/
  | rev (r : Rid) (v : Nat)
  /-- a rollback commit (`revert --to`, `Aigit-Rollback`), made by the server center, taking
  back the landings of the requests `rs` (those after the commit main is put back to) -/
  | rb (rs : List Rid)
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

/-- Whether a commit is a rollback that takes back the landing of request `r`. -/
def Commit.takes (r : Rid) : Commit → Bool
  | .rb rs => rs.contains r
  | _ => false

/-- The requests whose landing commits are in `h`, in order. -/
def landRids : List Commit → List Rid
  | [] => []
  | .land r _ :: cs => r :: landRids cs
  | _ :: cs => landRids cs

theorem landRids_append (a b : List Commit) : landRids (a ++ b) = landRids a ++ landRids b := by
  induction a with
  | nil => rfl
  | cons c cs ih => cases c <;> simp [landRids, ih]

/-- Version `v` is landed in main `h`: `h` has a landing of it that `h` has not reverted or
rolled back. (The core's `live` of a landed entry, `queue::entry_live`, read on the server.) -/
def landedIn (h : List Commit) (v : Nat) : Bool :=
  h.any fun c => c.lands v && match c with
    | .land r _ => !h.contains (.rev r v) && !h.any (Commit.takes r)
    | _ => true

/-- `a` is contained in `b` (git: `a` is an ancestor of `b`). -/
def sub (a b : List Commit) : Bool := a.all (· ∈ b)

/-- The local main `l` still has a commit of `prev` that `h` no longer has
(`mainline::carries_from`). -/
def carries (l prev h : List Commit) : Bool := l.any (fun c => c ∈ prev ∧ c ∉ h)

inductive SSt where
  /-- `landing`: the server's queue started landing it (the core's `landing`); it can no longer
  be canceled. `gone`: a newer version of the change took its place in line (the core changes
  the entry in place; every request that asked for the old version is `replaced`). `canceled`:
  every requester withdrew before it started. `noop`: landing it changed nothing. -/
  | queued | landing | landed | rejected | gone | canceled | noop
deriving DecidableEq, Repr

/-- In line on the server (the core's `IN_LINE` without `waiting`, which the server's own
queue does not reach for these requests): queued or being landed. -/
def SSt.inLine : SSt → Bool
  | .queued | .landing => true
  | _ => false

/-- A server queue entry: the request that created it (`queue.request_id`), change, version,
state; every request that got it (`asked`, kept for good, the creator first) and those of them
that withdrew (`asked.withdrawn`). -/
structure SEnt where
  rid : Rid
  ch  : Nat
  v   : Nat
  st  : SSt
  who : List Rid
  wd  : List Rid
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

/-- Why `aigit-upstream` turns a request down (the `denials` table): the server rejected it,
it landed and was then taken back (not `live`), a newer version of the change is in line or
landed, landing it changed nothing; `canceled` (upreq2; not with `Cfg.envCancel`): the server
confirmed the request withdrawn and the local entry is to be canceled through the local link. -/
inductive Why where
  | rejected | reverted | older | noop | canceled
deriving DecidableEq, Repr

structure Cfg where
  /-- the local center may land by itself (`aigit.preLand` not set up) -/
  localLand : Bool := false
  /-- a person writes landing trailers of a version the local center has (`gaps.md` 8) -/
  forge     : Bool := false
  /-- `state.db` may lose its last writes, or all of them (power loss, deleted): here the two
  hand-over tables `want_cancel` and `denials`, and the mails it took -/
  dbLoss    : Bool := false
  /-- before kiface-b: `main_in` does not send the server main it saw (`base`, S5) -/
  noBase    : Bool := false
  /-- before upfix2: the server does not remember what rewinds dropped (`rewound_tips`) -/
  noTips    : Bool := false
  /-- before upfix4: the server does not check a write's session (`stale_session`) -/
  noSession : Bool := false
  /-- before upreq (`README` 17): the core keeps only the request id that created an entry
  (`queue.request_id`), plus 7 days of answers; one merged onto it is not found by its id -/
  firstOnly : Bool := false
  /-- `fetch_main` moves `refs/aigit/upstream/main` before it writes the `rewound` alarm (the
  plugin writes the alarm first) -/
  refFirst  : Bool := false
  /-- before upfence (`README` 21): a cancel of a request id the core never queued records
  nothing (now `withdrawn_requests` keeps it for good and a later `enqueue` of it is refused) -/
  noFence   : Bool := false
  /-- before upfence (`README` 23): the server checks a write's session and writes it in two
  steps any `hello` of the machine can come between (now a per-machine write lock holds across
  both, and `hello` takes it) -/
  noLock    : Bool := false
  /-- before upfence (`README` 22): phase B and the late send ignore `denials` -/
  resendDenied : Bool := false
  /-- `serve` may be killed after a write passed the session check; the `aigit request` child it
  started still writes it, after the lock is gone (`killServe`) -/
  kill      : Bool := false
  /-- `server.db` may be lost: sessions and the alarms start over (`srvLoss`) -/
  srvLoss   : Bool := false
  /-- before upwire3: the session check refuses only an older session (`<`; now any session
  that is not the current one, `≠`) -/
  sessLt    : Bool := false
  /-- before upreq2: once the server confirmed a cancel, a process started with
  `AIGIT_UPSTREAM_ALLOW_CANCEL` cancels the local entry (now the sync writes the denial
  `canceled` first and cancels through the local link; `pre-land` allows on the denial) -/
  envCancel : Bool := false
deriving DecidableEq, Repr

/-- One machine's mail, both ends: on the server its mailbox, the box's id (`gen`, a new one
when the server's identity changes), the mails taken (`staken`), done (`sdone`) and reported
aborted (`alarm`); `aigit-upstream` on disk (the box its records are for, `cgen`; `taken`
started, `fin` finished, `abt` aborted, each kept until the server confirms the report); in
memory (`running` started and not run, `ran` run and not recorded); ghost fields (`posted` every
mail ever put in a box, `cur` those put in the current box, `execd` every run). A mail number
stands for the pair `(mail_box, id)` the plugin keys on, so it is never reused. -/
structure MailSt where
  box     : List Nat
  gen     : Nat
  alarm   : List Nat
  staken  : List Nat
  sdone   : List Nat
  cgen    : Nat
  taken   : List Nat
  fin     : List Nat
  abt     : List Nat
  running : List Nat
  ran     : List Nat
  posted  : List Nat
  cur     : List Nat
  execd   : List Nat
deriving DecidableEq, Repr

def MailSt.init : MailSt := ⟨[], 0, [], [], [], 0, [], [], [], [], [], [], [], []⟩

namespace MailSt

def post (k : Nat) (s : MailSt) : MailSt :=
  if k ∈ s.posted then s
  else { s with box := s.box ++ [k], posted := s.posted ++ [k], cur := s.cur ++ [k] }

/-- The server's mailbox is a new one (the server's identity changed, `mail.db` rebuilt): a new
id, nothing in it. -/
def newBox (s : MailSt) : MailSt :=
  { s with gen := s.gen + 1, box := [], staken := [], sdone := [], alarm := [], cur := [] }

/-- `stale_mailbox`: the client's records are for an old box; it drops what it kept for it
(`down/mail.rs` `drop_stale_box_results`) and goes on with the new one. -/
def stale (s : MailSt) : MailSt := { s with taken := [], fin := [], abt := [], cgen := s.gen }

/-- The service fetched mail `k`: leave it if it is running or recorded; record it as aborted
if it was taken before (here, or on the server: `state.db` was lost) and is not running now;
otherwise take it on both ends (`mail_take`) and start it. -/
def fetch (k : Nat) (s : MailSt) : MailSt :=
  if s.cgen ≠ s.gen then s.stale
  else if k ∈ s.box then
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

/-- The client forgets mail `k` once the server confirmed its report (`delete_mail`). -/
def forget (k : Nat) (s : MailSt) : MailSt :=
  { s with taken := s.taken.filter (· ≠ k), fin := s.fin.filter (· ≠ k),
           abt := s.abt.filter (· ≠ k) }

/-- The server's half of `mail_done` for a finished mail: done, out of the box (a mail no longer
in the box changes nothing). -/
def srvDone (k : Nat) (s : MailSt) : MailSt :=
  if k ∈ s.box then { s with box := s.box.filter (· ≠ k), sdone := s.sdone ++ [k] } else s

/-- The same for an aborted mail: among the alarms. -/
def srvAbt (k : Nat) (s : MailSt) : MailSt :=
  if k ∈ s.box then { s with box := s.box.filter (· ≠ k), alarm := s.alarm ++ [k] } else s

/-- `mail_done`: the server records a finished mail as done, an aborted one as an alarm; when
the answer comes back (`got`) the client forgets it. -/
def report (k : Nat) (got : Bool) (s : MailSt) : MailSt :=
  if s.cgen ≠ s.gen then s.stale
  else if k ∈ s.fin then (if got then (s.srvDone k).forget k else s.srvDone k)
  else if k ∈ s.abt then (if got then (s.srvAbt k).forget k else s.srvAbt k)
  else s

def crash (s : MailSt) : MailSt := { s with running := [], ran := [] }

/-- `state.db` lost what it recorded of mail `k`. -/
def lose (k : Nat) (s : MailSt) : MailSt := s.forget k

end MailSt

/-- A write on its way through a connection (`serve` and the `aigit request` child it starts,
or `client_alarms` in the server itself): the machine and session it was sent in, whether it has
passed the server's session check (`Server::handle_in_session` → `check_session`; the write
itself comes after, not in the same step), and what it writes. -/
inductive Wr where
  /-- `enqueue` of request `r` for change `ch`, version `v` -/
  | enq (r : Rid) (ch v : Nat)
  /-- `client_alarms`: the machine's divergence alarms are on (`true`) or none (`false`) -/
  | alarms (on : Bool)
deriving DecidableEq, Repr

structure Fly where
  m  : Nat
  ep : Nat
  ok : Bool
  w  : Wr
deriving DecidableEq, Repr

structure St where
  -- server
  main     : List Commit
  tab      : List SEnt
  dropped  : List Commit
  /-- each machine's session (`sessions`), bumped by every `hello` -/
  ep       : Nat → Nat
  /-- writes on their way (`Fly`) -/
  fly      : List Fly
  /-- the core's answer record (`requests`, kept 7 days): request id ↦ the entry it was given -/
  answers  : List (Rid × Rid)
  /-- server alarms `apart:<m>` (found by the server's `main_in`) and `client_apart:<m>`
  (reported by the machine) -/
  apart    : Nat → Bool
  capart   : Nat → Bool
  -- machine: local center
  lmain    : Nat → List Commit
  next     : Nat → Nat
  lq       : Nat → Nat → Option LEnt
  -- machine: aigit-upstream on disk
  /-- `want_cancel`: a cancel the local center asked for that is still to be done on the server -/
  want     : Nat → Nat → Bool
  /-- `denials`: why the plugin turns the request down, for `pre-land` to say -/
  den      : Nat → Nat → Option Why
  /-- `refs/aigit/upstream/main`: the server main last fetched (the only ref) -/
  smain    : Nat → List Commit
  /-- the `rewound` alarm (a divergence alarm): the local main carries what a rewind dropped -/
  rew      : Nat → Bool
  -- mail, both ends
  mail     : Nat → MailSt
  -- ghost
  landings : List Commit
  made     : List Commit
  /-- every request whose cancel came too late: `cancel_refused` said to the person, or a
  `cancel_late:<request id>` alarm -/
  late     : List Rid
  /-- server: the core's `withdrawn_requests`, request ids canceled before they got an entry
  (kept for good) -/
  wdn      : List Rid

def St.init : St where
  main := []; tab := []; dropped := []; ep := fun _ => 0; fly := []; answers := []
  apart := fun _ => false; capart := fun _ => false
  lmain := fun _ => []; next := fun _ => 0; lq := fun _ _ => none
  want := fun _ _ => false; den := fun _ _ => none; smain := fun _ => []; rew := fun _ => false
  mail := fun _ => MailSt.init
  landings := []; made := []; late := []; wdn := []

inductive Act where
  -- server center
  | start (r : Rid)
  | land (r : Rid)
  | reject (r : Rid)
  | noop (r : Rid)
  | revert (r : Rid)
  | rollback (n : Nat)
  | rewind (n : Nat)
  | post (m k : Nat)
  | newBox (m : Nat)
  | expire (r : Rid)
  | checkFly (k : Nat)
  | commitFly (k : Nat)
  /-- `serve` killed after write `k` passed the session check (`Cfg.kill`) -/
  | killServe (k : Nat)
  /-- `server.db` lost (`Cfg.srvLoss`) -/
  | srvLoss
  -- machine `m`: its local center and the person at it
  | request (m ch v : Nat)
  | gitCommit (m n : Nat)
  | forge (m n v : Nat)
  | localLand (m e : Nat)
  | reset (m : Nat)
  | gitReset (m : Nat)
  -- the local center asks `aigit-upstream` (`pre-land`): `stage: "land"`, again after
  -- `reaskAfter` or `retry`; `stage: "cancel"` before `queue cancel` (`askCancel`) or before
  -- the core changes the entry's version in place (`replace`); `reach`: the server was reached,
  -- `got`: the answer came back
  | preLand (m e : Nat)
  | askCancel (m e : Nat) (reach got : Bool)
  -- a `stage: "cancel"` that read no denial, then waited for `pass.lock` while a sync wrote one:
  -- it goes to the server all the same
  | askRace (m e : Nat) (got : Bool)
  | replace (m e v : Nat) (reach got : Bool)
  -- machine `m`: aigit-upstream's sync (each part its own action, for one local entry)
  | hello (m : Nat)
  | phA (m e : Nat) (got : Bool)
  | phB (m e : Nat) (got : Bool)
  | phC (m e : Nat)
  | sendLate (m e : Nat)
  | reportAlarms (m : Nat)
  | fetchMain (m : Nat) (crash : Bool)
  | follow (m : Nat)
  | pushMain (m : Nat) (got : Bool)
  | fetchMail (m k : Nat)
  | exec (m k : Nat)
  | finish (m k : Nat)
  | report (m k : Nat) (got : Bool)
  | crash (m : Nat)
  -- `state.db` losing writes
  | lose (m e : Nat) (w d : Bool)
  | loseMail (m k : Nat)
deriving DecidableEq, Repr

end Upstream
