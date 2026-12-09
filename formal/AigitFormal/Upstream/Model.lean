import AigitFormal.Upstream.Types

/-!
# Multi-machine sync (`docs/plus/upstream/`): the model

One server center and any number of machines (`Nat`-numbered). Each machine has a local
center (on disk: its main and its queue), `aigit-upstream`'s `state.db` (only the two
hand-over tables `want_cancel` and `denials`, its alarms, the mails it has not reported), one
ref (`refs/aigit/upstream/main`, the server main last fetched), and the mails it is running (in
memory). The types are in `Types.lean`.

The client keeps no row per request (upreq): each sync reads both cores as they are now and
reconciles (`up/requests/reconcile.rs`). Here every part of that is its own action for one
local entry, so the parts interleave with anything else, any number of times:

* `phA`: the server lists this machine's requests still active (in line, not withdrawn); one
  whose local entry is no longer in line, or that the machine wants canceled, is canceled with
  `if_request`; a wanted one not listed is looked up by its id and canceled, or, not found, the
  local entry is canceled.
* `phB`: a waiting local entry not listed is looked up by its id (`entry` with `request_id`);
  found, it is left for `phC`; not found, it is sent (`enqueue`) unless the version is landed
  on the server or a cancel is wanted.
* `phC`: a waiting local entry whose request is found and done on the server is settled by
  `outcome::settle_action`: canceled or withdrawn or replaced → the local entry is canceled;
  rejected, noop, or landed and no longer live once the local main caught up → a denial is
  written for `pre-land` to say; in line, or landed and live → wait (following the server main
  lands it locally). A local entry not in line drops its denial (`prune_denials`).

`pre-land` (`land.rs`): `stage: "land"` (`preLand`) only reads `denials` and answers deny or
pending. `stage: "cancel"` (`askCancel`, and before the core changes an entry's version in
place, `replace`) is allowed at once when there is a denial; offline (`reach` false) or with
the answer lost (`got` false) it notes `want_cancel` and answers pending; otherwise it says
`hello` and cancels on the server by the request id: not found or withdrawn/canceled → allowed
(the local entry is canceled), being landed or landed → denied (`cancel_refused`, in `late`).

Every exchange is a call the machine makes (the plugin's `link.call`): the server does its part
in one step, and the answer may be lost (`got`). A write can also arrive late: the server
checks the session of a write when it comes in (`Server::handle_in_session`) and writes it under
the machine's write lock, one step (`checkFly`; `Cfg.noLock` puts back two, `checkFly` and
`commitFly`, with any number of other steps in between); a write that waited past a newer
`hello` of its machine fails the check (`stale_session`, `Cfg.noSession` turns that off).
`serve` killed past the check leaves the write to its child (`killServe`, `Cfg.kill`). `sendLate` is an `enqueue` taking that path,
`reportAlarms` a `client_alarms`. Every `hello` bumps the machine's session (`ep`): each sync
starts with one, and so does each cancel that reaches the server. The sync's `hello` carries
the machine's divergence alarms (`client_alarms`), like `reportAlarms`.

What the server keeps: main (the list of commits in it), its queue table (`tab`: every entry,
with the request that created it, every request that got it and those that withdrew, `asked`,
kept for good), the core's 7-day answer record (`answers`, `expire` ends it), the commits git
rewinds dropped (`dropped`, `rewound_tips`), each machine's session, the writes on their way,
the alarms `apart:<m>` and `client_apart:<m>`, and every machine's mailbox.

Ghost fields are never read by a step: `landings` (every landing, revert and rollback commit
the server made), `late`, `posted`, `cur` and `execd`. `made` (every commit made with git) only
makes a new commit new.

Every action is a total function: an action that is not enabled does nothing. `Cfg` turns on
what the design allows to go wrong (`localLand`, `forge`, `dbLoss`, `kill`, `srvLoss`), or puts
back what the code did before a fix or another order of two writes (`noBase`, `noTips`,
`noSession`, `firstOnly`, `refFirst`, `noFence`, `noLock`, `resendDenied`, `sessLt`,
`envCancel`), so `Counter.lean` and `CounterCancel.lean` can show the run each one lets through.
-/

namespace Upstream

/-- Machine `m` has no waiting queue entry for change `ch` (the core keeps one per change; a
newer version asked for while one waits is `replace`). -/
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

def findR (tab : List SEnt) (i : Rid) : Option SEnt := tab.find? (·.rid == i)

/-- Request `r` got entry `y`, as the core can tell by `r`: it is among those who asked
(`asked`); with `Cfg.firstOnly`, only if it created the entry. -/
def holds (cfg : Cfg) (r : Rid) (y : SEnt) : Bool :=
  if cfg.firstOnly then y.rid == r else y.who.contains r

/-- The entry the core's 7-day answer record gives request `r`, if it is still kept. -/
def recOf (rec : List (Rid × Rid)) (r : Rid) : Option Rid := (rec.find? (·.1 == r)).map (·.2)

/-- The entry request `r` got, found by its id (`asked::lookup`, `entry` with `request_id`):
among the requesters first, else in the answer record (`README` 17). -/
def entryOf (cfg : Cfg) (tab : List SEnt) (rec : List (Rid × Rid)) (r : Rid) : Option SEnt :=
  match tab.find? (holds cfg r) with
  | some y => some y
  | none =>
    match recOf rec r with
    | some i => findR tab i
    | none => none

/-- `queue` with `request_prefix` lists request `r` while its entry is in line and `r` has not
withdrawn (a replaced entry is `gone` here). -/
def active (cfg : Cfg) (tab : List SEnt) (r : Rid) : Option SEnt :=
  tab.find? fun y => holds cfg r y && y.st.inLine && !y.wd.contains r

/-- The server's answer to `enqueue`: an entry, refused as older, or refused because the request
was withdrawn before it got an entry (`withdrawn`, upfence). -/
inductive Ans where
  | entry (i : Rid) | older | withdrawn

/-- The core's `enqueue` on the server's queue table (`queue/ops.rs` `commit_enqueue`): the
same version in line is that request (it is added to the requesters); a version older than one
in line is refused; otherwise the request goes in line, and an older version that is only
queued leaves it (`gone`: the core puts the new version in its place). One being landed stays. -/
def enq (tab : List SEnt) (r : Rid) (ch v : Nat) : List SEnt × Ans :=
  match tab.find? (fun y => y.ch == ch && y.st.inLine && y.v == v) with
  | some y => (tab.map fun z => if z.rid = y.rid then { z with who := z.who ++ [r] } else z, .entry y.rid)
  | none =>
    if tab.any (fun y => y.ch == ch && y.st.inLine && v < y.v) then (tab, .older)
    else (tab.map (fun y => if y.ch = ch ∧ y.st = .queued then { y with st := .gone } else y)
            ++ [⟨r, ch, v, .queued, [r], []⟩], .entry r)

/-- `enqueue` with the request's id (`request/mod.rs`): a request that got an entry before is
given it again and nothing changes; one in `withdrawn_requests` (`wdn`) is refused
(`asked::lookup`, upfence); otherwise `enq`, and an entry answer is recorded (a refusal is an
error, not recorded). -/
def enqR (cfg : Cfg) (wdn : List Rid) (rec : List (Rid × Rid)) (tab : List SEnt) (r : Rid)
    (ch v : Nat) : List SEnt × Ans × List (Rid × Rid) :=
  match entryOf cfg tab rec r with
  | some y => (tab, .entry y.rid, rec)
  | none =>
    if r ∈ wdn then (tab, .withdrawn, rec)
    else match enq tab r ch v with
    | (t, .entry i) => (t, .entry i, rec ++ [(r, i)])
    | (t, _) => (t, .older, rec)

/-- The server moves its entry `r` that is in line to `st`. -/
def mark (tab : List SEnt) (r : Rid) (st : SSt) : List SEnt :=
  tab.map fun y => if y.rid = r ∧ y.st.inLine then { y with st := st } else y

/-- Request `r` withdraws from queued entry `i`; the entry is canceled with it when `cancel`. -/
def wdraw (tab : List SEnt) (i r : Rid) (cancel : Bool) : List SEnt :=
  tab.map fun z => if z.rid = i ∧ z.st = .queued then
    { z with wd := z.wd ++ [r], st := if cancel then .canceled else z.st } else z

/-- What a cancel on the server says: done (the table after it), or too late. -/
inductive CRes where
  | done (tab : List SEnt)
  | late

/-- Someone other than `r` who got entry `y` has not withdrawn. -/
def others (y : SEnt) (r : Rid) : Bool := y.who.any fun r' => r' ≠ r ∧ r' ∉ y.wd

/-- Request `r` cancels entry `y` it got (`outcome::cancel_on_server`, the core's
`commit_cancel_request`): being landed or landed is too late; ended, or `r` withdrew before,
is done with nothing to do; otherwise `r` withdraws, and the entry is canceled only when no
other requester is left. -/
def withdraw (tab : List SEnt) (y : SEnt) (r : Rid) : CRes :=
  if y.st = .landing ∨ y.st = .landed then .late
  else if y.st ≠ .queued ∨ r ∈ y.wd then .done tab
  else .done (wdraw tab y.rid r !(others y r))

/-- The network half of canceling request `r` by its id: found, `withdraw`; not found, done.
The table after it and whether it came too late. -/
def cancelNet (cfg : Cfg) (s : St) (r : Rid) : List SEnt × Bool :=
  match entryOf cfg s.tab s.answers r with
  | none => (s.tab, false)
  | some y =>
    match withdraw s.tab y r with
    | .done t => (t, false)
    | .late => (s.tab, true)

/-- `withdrawn_requests` after canceling request `r` by its id (`cancel` with only
`if_request`): the core records an id that never got an entry (`mark_withdrawn_unqueued`);
`Cfg.noFence` puts back recording nothing. -/
def cancelW (cfg : Cfg) (s : St) (r : Rid) : List Rid :=
  if !cfg.noFence && (entryOf cfg s.tab s.answers r).isNone then s.wdn ++ [r] else s.wdn

def setL (s : St) (m e : Nat) (x : Option LEnt) : Nat → Nat → Option LEnt :=
  upd s.lq m (upd (s.lq m) e x)

def setW (s : St) (m e : Nat) (b : Bool) : Nat → Nat → Bool :=
  upd s.want m (upd (s.want m) e b)

def setN (s : St) (m e : Nat) (o : Option Why) : Nat → Nat → Option Why :=
  upd s.den m (upd (s.den m) e o)

def bump (s : St) (m : Nat) : Nat → Nat := upd s.ep m (s.ep m + 1)

/-- Local entry `e` of machine `m` canceled (`cancel_local_entry`, or `pre-land` allowing it). -/
def cancelL (s : St) (m e : Nat) : Nat → Nat → Option LEnt :=
  match s.lq m e with
  | some l => setL s m e (some { l with st := .canceled })
  | none => s.lq

/-- The server part of `pre-land` with `stage: "cancel"` once it holds `pass.lock`: offline or
busy (`reach` false) it notes `want_cancel` and answers pending; otherwise `hello` and `cancel`
with only `if_request` (`confirm_cancel_on_link`), and whether it allowed the cancel. -/
def cancelSrv (cfg : Cfg) (s : St) (m e : Nat) (reach got : Bool) : St × Bool :=
  if !reach then ({ s with want := setW s m e true }, false)
  else if !got then
    ({ s with ep := bump s m, tab := (cancelNet cfg s ⟨m, e⟩).1, wdn := cancelW cfg s ⟨m, e⟩,
              want := setW s m e true }, false)
  else if (cancelNet cfg s ⟨m, e⟩).2 then
    ({ s with ep := bump s m, late := s.late ++ [⟨m, e⟩], want := setW s m e false }, false)
  else
    ({ s with ep := bump s m, tab := (cancelNet cfg s ⟨m, e⟩).1, wdn := cancelW cfg s ⟨m, e⟩,
              lq := cancelL s m e, want := setW s m e false }, true)

/-- `pre-land` with `stage: "cancel"` (`land.rs` `pre_land_cancel`), and whether it allowed the
cancel: with a denial (`denial_for`) at once, else `cancelSrv`. -/
def cancelAsk (cfg : Cfg) (s : St) (m e : Nat) (reach got : Bool) : St × Bool :=
  match s.lq m e with
  | some l =>
    if l.st = .waiting then
      if (s.den m e).isSome then ({ s with lq := cancelL s m e }, true)
      else cancelSrv cfg s m e reach got
    else (s, false)
  | none => (s, false)

/-- The sync ends local entry `e` once the server confirmed it is withdrawn (or replaced)
(`cancel_local_entry`, upreq2): the denial `canceled` is written first, and the local cancel
through the local link is the next `pre-land` (`askCancel` allows on the denial; at
`stage: "land"` the code holds the landing, here `preLand` denies: either way it does not land).
`Cfg.envCancel` puts back a process started with `AIGIT_UPSTREAM_ALLOW_CANCEL` canceling it. -/
def endL (cfg : Cfg) (s : St) (m e : Nat) : St :=
  if cfg.envCancel then { s with lq := cancelL s m e }
  else { s with den := setN s m e (some .canceled) }

/-- The rest of an asynchronous cancel once the server answered (`apply_async_cancel`): done →
the local entry, if it still waits, is ended (`endL`); too late → a `cancel_late` alarm. Either
way `want_cancel` is cleared. -/
def cancelDone (cfg : Cfg) (s : St) (m e : Nat) (t : List SEnt) (late : Bool) : St :=
  if late then { s with late := s.late ++ [⟨m, e⟩], want := setW s m e false }
  else
    match s.lq m e with
    | some l =>
      if l.st = .waiting then endL cfg { s with tab := t, want := setW s m e false } m e
      else { s with tab := t, want := setW s m e false }
    | none => { s with tab := t, want := setW s m e false }

/-- A cancel on the server for request `⟨m, e⟩` of entry `y`, answer received or not. -/
def cancelA (cfg : Cfg) (s : St) (m e : Nat) (y : SEnt) (got : Bool) : St :=
  match withdraw s.tab y ⟨m, e⟩ with
  | .done t => if got then cancelDone cfg s m e t false else { s with tab := t }
  | .late => if got then cancelDone cfg s m e s.tab true else s

def Fly.isFor (f : Fly) (r : Rid) : Bool :=
  match f.w with
  | .enq r' _ _ => r' == r
  | .alarms _ => false

/-- The server's session check refuses write `f` (`Server::check_session`): no session record
(`ep` 0: before any `hello`, or `server.db` lost), or any session but the current one (upwire3;
`Cfg.sessLt`: only an older one). `Cfg.noSession` checks nothing. -/
def refused (cfg : Cfg) (s : St) (f : Fly) : Bool :=
  !cfg.noSession && (s.ep f.m == 0 || if cfg.sessLt then f.ep < s.ep f.m else f.ep != s.ep f.m)

/-- The server writes write `k` (`f`, past the session check) and it is off the wire. -/
def commitF (cfg : Cfg) (s : St) (k : Nat) (f : Fly) : St :=
  match f.w with
  | .enq r ch v =>
    { s with tab := (enqR cfg s.wdn s.answers s.tab r ch v).1,
             answers := (enqR cfg s.wdn s.answers s.tab r ch v).2.2, fly := s.fly.eraseIdx k }
  | .alarms on =>
    if on then { s with capart := upd s.capart f.m true, fly := s.fly.eraseIdx k }
    else { s with capart := upd s.capart f.m false, apart := upd s.apart f.m false,
                  fly := s.fly.eraseIdx k }

def Wr.isEnq : Wr → Bool
  | .enq _ _ _ => true
  | .alarms _ => false

def step (cfg : Cfg) (s : St) : Act → St
  | .start r =>
    match findR s.tab r with
    | some y =>
      if y.st = .queued then
        { s with tab := s.tab.map fun z => if z.rid = r ∧ z.st = .queued then { z with st := .landing } else z }
      else s
    | none => s
  | .land r =>
    match findR s.tab r with
    | some y =>
      if y.st.inLine then
        { s with tab := mark s.tab r .landed, main := s.main ++ [.land r y.v],
                 landings := s.landings ++ [.land r y.v] }
      else s
    | none => s
  | .reject r => { s with tab := mark s.tab r .rejected }
  | .noop r => { s with tab := mark s.tab r .noop }
  | .revert r =>
    match findR s.tab r with
    | some y =>
      if Commit.land r y.v ∈ s.main ∧ Commit.rev r y.v ∉ s.main then
        { s with main := s.main ++ [.rev r y.v], landings := s.landings ++ [.rev r y.v] }
      else s
    | none => s
  -- main put back to its first `n` commits by a new commit: the landings after it are taken back
  | .rollback n =>
    if landRids (s.main.drop n) = [] then s
    else { s with main := s.main ++ [.rb (landRids (s.main.drop n))],
                  landings := s.landings ++ [.rb (landRids (s.main.drop n))] }
  -- dropped: what the old main had and the new one lacks (reachable from a `rewound_tips` tip,
  -- not from the new main)
  | .rewind n =>
    { s with main := s.main.take n,
             dropped := s.dropped ++ (s.main.drop n).filter (· ∉ s.main.take n) }
  | .post m k => { s with mail := upd s.mail m ((s.mail m).post k) }
  | .newBox m => { s with mail := upd s.mail m (s.mail m).newBox }
  -- premise: a write in flight is written (or refused) long before its answer record expires
  | .expire r =>
    if s.fly.any (·.isFor r) then s else { s with answers := s.answers.filter (·.1 ≠ r) }
  -- with the write lock (upfence) the check and the write are one step: a `hello` of the machine
  -- waits for the lock; `Cfg.noLock` puts back the two steps
  | .checkFly k =>
    match s.fly[k]? with
    | some f =>
      if f.ok then s
      else if refused cfg s f then { s with fly := s.fly.eraseIdx k }
      else if cfg.noLock then { s with fly := s.fly.set k { f with ok := true } }
      else commitF cfg s k f
    | none => s
  | .commitFly k =>
    match s.fly[k]? with
    | some f => if f.ok then commitF cfg s k f else s
    | none => s
  -- `serve` killed while it holds the lock for `enqueue` `k`, past the check: the lock is gone,
  -- the child still writes the line (`commitFly`, any time later)
  | .killServe k =>
    match s.fly[k]? with
    | some f =>
      if cfg.kill ∧ !cfg.noLock ∧ !f.ok ∧ f.w.isEnq ∧ !refused cfg s f then
        { s with fly := s.fly.set k { f with ok := true } }
      else s
    | none => s
  -- `server.db` deleted or lost: no session record, no alarms; the next `hello` starts at 1
  | .srvLoss =>
    if cfg.srvLoss then { s with ep := fun _ => 0, apart := fun _ => false, capart := fun _ => false }
    else s
  | .request m ch v =>
    if free s m ch && !landedIn (s.lmain m) v then
      { s with lq := setL s m (s.next m) (some ⟨ch, v, .waiting⟩), next := upd s.next m (s.next m + 1) }
    else s
  -- the core changes a waiting entry's version in place once the plugin allows the old one's
  -- cancel (`ask_replace_holders`); here the old request ends and the new version is a new entry
  | .replace m e v reach got =>
    match s.lq m e with
    | some l =>
      if l.v < v ∧ !landedIn (s.lmain m) v then
        match cancelAsk cfg s m e reach got with
        | (s1, true) =>
          { s1 with lq := upd s1.lq m (upd (s1.lq m) (s1.next m) (some ⟨l.ch, v, .waiting⟩)),
                    next := upd s1.next m (s1.next m + 1) }
        | (s1, false) => s1
      else s
    | none => s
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
  -- `aigit upstream reset`: local main to the fetched server main, divergence alarms cleared
  | .reset m =>
    { s with lmain := upd s.lmain m (s.smain m), lq := upd s.lq m (recon (s.smain m) (s.lq m)),
             rew := upd s.rew m false }
  | .gitReset m =>
    { s with lmain := upd s.lmain m (s.smain m), lq := upd s.lq m (recon (s.smain m) (s.lq m)) }
  | .preLand m e =>
    match s.lq m e with
    | some l =>
      if l.st = .waiting ∧ (s.den m e).isSome then { s with lq := setL s m e (some { l with st := .denied }) }
      else s
    | none => s
  | .askCancel m e reach got => (cancelAsk cfg s m e reach got).1
  | .askRace m e got =>
    match s.lq m e with
    | some l => if l.st = .waiting then (cancelSrv cfg s m e true got).1 else s
    | none => s
  | .hello m =>
    { s with ep := bump s m, capart := upd s.capart m (s.rew m),
             apart := if s.rew m then s.apart else upd s.apart m false }
  | .phA m e got =>
    match s.lq m e with
    | some l =>
      match active cfg s.tab ⟨m, e⟩ with
      | some y => if l.st ≠ .waiting ∨ s.want m e = true then cancelA cfg s m e y got else s
      | none =>
        if s.want m e then
          if l.st ≠ .waiting then { s with want := setW s m e false }
          else match entryOf cfg s.tab s.answers ⟨m, e⟩ with
            | none =>
              if got then endL cfg { s with want := setW s m e false, wdn := cancelW cfg s ⟨m, e⟩ } m e
              else { s with wdn := cancelW cfg s ⟨m, e⟩ }
            | some y => cancelA cfg s m e y got
        else s
    | none => s
  -- every sync starts with a `hello` (`ep` bumped here): a write of an earlier session still on
  -- its way is stale. With a denial (`denial_for`) it sends nothing (`Cfg.resendDenied`: before
  -- upfence it did); `withdrawn` ends the local entry (`send_one`); a cancel wanted is done
  -- locally (`still_waiting_and_unwanted`: `want_cancel` cleared, then `cancel_local_entry`)
  | .phB m e got =>
    match s.lq m e with
    | some l =>
      if l.st = .waiting ∧ active cfg s.tab ⟨m, e⟩ = none ∧ entryOf cfg s.tab s.answers ⟨m, e⟩ = none
          ∧ !landedIn s.main l.v ∧ (cfg.resendDenied ∨ s.den m e = none) then
        if s.want m e then endL cfg { s with ep := bump s m, want := setW s m e false } m e
        else
          match enqR cfg s.wdn s.answers s.tab ⟨m, e⟩ l.ch l.v with
          | (t, .entry _, rec) => { s with ep := bump s m, tab := t, answers := rec }
          | (_, .older, _) =>
            { s with ep := bump s m, den := if got then setN s m e (some .older) else s.den }
          | (_, .withdrawn, _) =>
            if got then endL cfg { s with ep := bump s m, want := setW s m e false } m e
            else { s with ep := bump s m }
      else { s with ep := bump s m }
    | none => { s with ep := bump s m }
  | .phC m e =>
    match s.lq m e with
    | some l =>
      if l.st ≠ .waiting then { s with den := setN s m e none }
      else match entryOf cfg s.tab s.answers ⟨m, e⟩ with
        | none => s
        | some y =>
          if (⟨m, e⟩ : Rid) ∈ y.wd ∨ y.st = .gone ∨ y.st = .canceled then endL cfg s m e
          else if y.st = .rejected then { s with den := setN s m e (some .rejected) }
          else if y.st = .noop then { s with den := setN s m e (some .noop) }
          else if y.st = .landed ∧ !landedIn s.main y.v ∧ sub (s.smain m) (s.lmain m) then
            { s with den := setN s m e (some .reverted) }
          else s
    | none => s
  | .sendLate m e =>
    match s.lq m e with
    | some l =>
      if l.st = .waiting ∧ active cfg s.tab ⟨m, e⟩ = none ∧ entryOf cfg s.tab s.answers ⟨m, e⟩ = none
          ∧ !landedIn s.main l.v ∧ s.want m e = false ∧ (cfg.resendDenied ∨ s.den m e = none) then
        { s with fly := s.fly ++ [⟨m, s.ep m, false, .enq ⟨m, e⟩ l.ch l.v⟩] }
      else s
    | none => s
  | .reportAlarms m => { s with fly := s.fly ++ [⟨m, s.ep m, false, .alarms (s.rew m)⟩] }
  -- `up::fetch_main`: the `rewound` alarm when the new server main dropped what the old ref had
  -- and the local main carries it; written before the ref moves (`refFirst`: after); `crash`:
  -- the service is killed between the two writes
  | .fetchMain m crash =>
    let al := !sub (s.smain m) s.main && carries (s.lmain m) (s.smain m) s.main
    let rew1 := upd s.rew m (s.rew m || al)
    if cfg.refFirst then
      if crash then { s with smain := upd s.smain m s.main }
      else { s with smain := upd s.smain m s.main, rew := rew1 }
    else
      if crash then { s with rew := rew1 }
      else { s with smain := upd s.smain m s.main, rew := rew1 }
  | .follow m =>
    if sub (s.lmain m) (s.smain m) then
      { s with lmain := upd s.lmain m (s.smain m), lq := upd s.lq m (recon (s.smain m) (s.lq m)) }
    else s
  -- `up::main`: nothing to push clears the `rewound` alarm; with it on nothing is sent; `main_in`
  -- is sent in a sync, after its `hello` (`ep` bumped)
  | .pushMain m got =>
    if sub (s.lmain m) (s.smain m) then { s with rew := upd s.rew m false }
    else if s.rew m then s
    else
      let new := (s.lmain m).filter (· ∉ s.main)
      if (!cfg.noBase && !sub (s.smain m) s.main) || (!cfg.noTips && new.any (· ∈ s.dropped)) then
        { s with ep := bump s m, apart := upd s.apart m true,
                 rew := if got then upd s.rew m true else s.rew }
      else if new.any Commit.isLand then { s with ep := bump s m, apart := upd s.apart m true }
      else if got then
        { s with ep := bump s m, main := s.main ++ new, smain := upd s.smain m (s.main ++ new),
                 apart := upd s.apart m false }
      else { s with ep := bump s m, main := s.main ++ new, apart := upd s.apart m false }
  | .fetchMail m k => { s with mail := upd s.mail m ((s.mail m).fetch k) }
  | .exec m k => { s with mail := upd s.mail m ((s.mail m).exec k) }
  | .finish m k => { s with mail := upd s.mail m ((s.mail m).finish k) }
  | .report m k got => { s with mail := upd s.mail m ((s.mail m).report k got) }
  | .crash m => { s with mail := upd s.mail m (s.mail m).crash }
  | .lose m e w d =>
    if cfg.dbLoss then
      { s with want := if w then setW s m e false else s.want,
               den := if d then setN s m e none else s.den }
    else s
  | .loseMail m k =>
    if cfg.dbLoss then { s with mail := upd s.mail m ((s.mail m).lose k) } else s

def run (cfg : Cfg) (s : St) (as : List Act) : St := as.foldl (step cfg) s

/-- States the adversary can reach from the start. -/
inductive Reach (cfg : Cfg) : St → Prop
  | init : Reach cfg St.init
  | step {s : St} (a : Act) : Reach cfg s → Reach cfg (step cfg s a)

theorem Reach.run {cfg : Cfg} {s : St} (h : Reach cfg s) :
    ∀ as : List Act, Reach cfg (run cfg s as) :=
  fun as => match as with
  | [] => h
  | a :: as => Reach.run (Reach.step a h) as

end Upstream
