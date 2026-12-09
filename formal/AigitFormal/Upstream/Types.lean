/-!
# Multi-machine sync: what the model keeps

The types of the model in `Model.lean` (read its header first): commits, the server's queue
table, the local queue, `state.db` rows, mail, the whole state and the actions.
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
rolled back. -/
def landedIn (h : List Commit) (v : Nat) : Bool :=
  h.any fun c => c.lands v && match c with
    | .land r _ => !h.contains (.rev r v) && !h.any (Commit.takes r)
    | _ => true

/-- `a` is contained in `b` (git: `a` is an ancestor of `b`). -/
def sub (a b : List Commit) : Bool := a.all (· ∈ b)

/-- The local main `l` still has a commit of `seen` that `h` no longer has. -/
def carries (l seen h : List Commit) : Bool := l.any (fun c => c ∈ seen ∧ c ∉ h)

inductive SSt where
  /-- `landing`: the server's queue started landing it (the core's `landing`); it can no longer
  be canceled. `gone`: a newer version of the change took its place in line. `canceled`: the
  server canceled it (`queue cancel` there, or a machine's cancel passed on). `noop`: landing
  it changed nothing. -/
  | queued | landing | landed | rejected | gone | canceled | noop
deriving DecidableEq, Repr

/-- In line on the server (the core's `IN_LINE` without `waiting`, which the server's own
queue does not reach for these requests): queued or being landed. -/
def SSt.inLine : SSt → Bool
  | .queued | .landing => true
  | _ => false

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
taken back (reverted, rolled back or rewound, S7), the server holds a newer version of the
change, landing it changed nothing. -/
inductive Why where
  | rejected | reverted | older | noop
deriving DecidableEq, Repr

/-- A `state.db` row (`aigit-plus/aigit-upstream/src/local/`). `cancelPending` keeps the
server entry the row knew (`server_entry`, kept by `mark_cancel_pending`). -/
inductive DSt where
  | new | sending | sent (i : Rid) | settling | canceling | cancelPending (i : Option Rid)
  | denied (w : Why) | told (w : Why) | landed | canceled | noop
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
  /-- before upfix4: the server does not check a write's session (`stale_session`) -/
  noSession : Bool := false
  /-- a `superseded` row not found on the server is dropped at once, without the 600 s grace -/
  noGrace   : Bool := false
  /-- `README` 18 (fixed in upstream4): turn a `settling` row down only when the fetched server
  main does not have its version landed (set `false` for the old behavior) -/
  settleCheck : Bool := true
  /-- `README` 16 (fixed in upstream4): a `new` row also looks for its exact request id everywhere
  (set `false` for the old behavior) -/
  newById   : Bool := true
  /-- before upstream4 (`README` 19): canceling an entry merged onto another machine's request id
  is treated as canceled instead of refused/late -/
  oldMergedCancel : Bool := false
  /-- before upstream4 (`README` 20): after `state.db` is deleted, a re-asked `pre-land` rebuilds
  the row as `new` instead of `sending` -/
  oldRebuildNew : Bool := false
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

/-- An `enqueue` on its way through an old connection (`serve` and the `aigit request` child it
started): the request, the change and version, the session it was sent in, and whether it has
passed the server's session check (`check_session`; the core's write comes after, not in the
same step). -/
structure Fly where
  r  : Rid
  ch : Nat
  v  : Nat
  ep : Nat
  ok : Bool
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
  -- machine: local center
  lmain    : Nat → List Commit
  next     : Nat → Nat
  lq       : Nat → Nat → Option LEnt
  /-- whether the local core has already asked `pre-land` for entry `(m, e)` (`attempt > 1` on
  reask; kept in the local center's queue table, so it survives deleting `upstream/state.db`) -/
  asked    : Nat → Nat → Bool
  -- machine: aigit-upstream on disk
  db       : Nat → Nat → Option Row
  smain    : Nat → List Commit
  seen     : Nat → List Commit
  /-- the `superseded` table: local entries whose request may still reach the server -/
  sup      : Nat → List Nat
  -- mail, both ends
  mail     : Nat → MailSt
  -- ghost
  landings : List Commit
  made     : List Commit
  /-- every request whose cancel came too late: `cancel_refused` said to the person, or a
  `cancel_late` alarm -/
  late     : List Rid

def St.init : St where
  main := []; tab := []; dropped := []; ep := fun _ => 0; fly := []; answers := []
  lmain := fun _ => []; next := fun _ => 0; lq := fun _ _ => none; asked := fun _ _ => false
  db := fun _ _ => none; smain := fun _ => []; seen := fun _ => []; sup := fun _ => []
  mail := fun _ => MailSt.init
  landings := []; made := []; late := []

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
  | expire (r : Rid)
  | checkFly (k : Nat)
  | commitFly (k : Nat)
  -- machine `m`: its local center and the person at it
  | request (m ch v : Nat)
  | replace (m e v : Nat)
  | gitCommit (m n : Nat)
  | forge (m n v : Nat)
  | localLand (m e : Nat)
  | reset (m : Nat)
  | gitReset (m : Nat)
  -- the local center asks `aigit-upstream` (`pre-land`; again after `reaskAfter` or `retry`;
  -- `stage: "cancel"` before `queue cancel` or `close`)
  | preLand (m e : Nat)
  | askCancel (m e : Nat)
  -- machine `m`: aigit-upstream
  | hello (m : Nat)
  | markSending (m e : Nat)
  | sendEnq (m e : Nat) (got : Bool)
  | sendLate (m e : Nat)
  | query (m e : Nat)
  | settle (m e : Nat)
  | cancelSrv (m e : Nat) (got : Bool)
  | fwdCancel (m e : Nat)
  | cancelSup (m e : Nat)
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

end Upstream
