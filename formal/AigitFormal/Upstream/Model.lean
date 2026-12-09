import AigitFormal.Upstream.Types

/-!
# Multi-machine sync (`docs/plus/upstream/`): the model

One server center and any number of machines (`Nat`-numbered). Each machine has a local
center (on disk: its main and its queue), `aigit-upstream`'s `state.db` (one row per local
request, the `superseded` table, the mails it took) and refs (the fetched and the seen server
main), and the mails it is running (in memory). The types are in `Types.lean`.

Every exchange is a call the machine makes (the plugin's `link.call`; what the server pushes
down is only a hint and is not modelled): the server does its part in one step, and the
answer may be lost. A lost request is a step not taken; a lost answer is a call whose local
half is skipped (`sendEnq … false`, `pushMain … false`, `cancelSrv … false`). Calls can be
repeated any number of times, in any order, interleaved with anything else, and the service
can be killed (`crash`) between any two steps. git fetch and push are calls too: they read or
write the server's current state.

A write can also arrive late (`sendLate`): `serve` checks the session of a write
(`check_session`) and then hands it to its `aigit request --stream` child, so the check and
the core's write are two steps (`checkFly`, `commitFly`); a write that waited past a newer
`hello` of its machine fails the check (`stale_session`, `Cfg.noSession` turns that off), one
that passed it can still be written after any number of other steps. Every `hello` bumps the
machine's session (`ep`): the plugin's syncs start with one, and so do its cancels
(`cancelSrv`, `cancelSup`).

What the model keeps:

* server center: main (the list of commits in it), its queue table (`tab`: every request put
  in, with the request id the core keeps for it, `queue.request_id`, and its state), the core's
  answer record (`answers`, `requests`: 7 days, `expire` ends it), the commits git rewinds dropped
  from main (`dropped`, the plugin's `rewound_tips`), each machine's session, the writes on
  their way, and for every machine its mailbox, the mails taken (`mail_take`), done and
  reported aborted;
* local center: its main, its queue entries (number ↦ change, version, state), the next number;
* `aigit-upstream`: `state.db` rows (`db`: number ↦ change, version, state, server entry),
  `superseded` (`sup`), the server main it last fetched (`refs/aigit/upstream/main`) and has
  seen (`refs/aigit/upstream/seen`), the mails it took, finished, recorded as aborted; in memory
  the mails it started and has not run, ran and has not recorded.

A request id is the machine and the local entry number (`up/<machine>/<entry>/<version>`: an
entry's version never changes in the model, so it adds nothing; the core's in-place change of
version is a new entry here, `replace`). A server entry is named by the id it was created with;
requests whose version was already in line there get that entry back and are listed in its
`who` (a ghost field).

Ghost fields are never read by a step: `landings` (every landing, revert and rollback commit
the server made), `who`, `late`, `posted` and `execd` (every mail put in a box, every run of a
mail). `made` (every commit made with git) only makes a new commit new.

Every action is a total function: an action that is not enabled does nothing. `Cfg` turns on
what the design allows to go wrong (`localLand`, `forge`, `dbLoss`), puts back what the plugin
did before a fix (`old…`, `no…`), or turns on a proposed fix (`settleCheck`, `newById`), so
`Counter.lean` can show the run each fix stops.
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

/-- The change's last entry on the server (`show`'s `queue`). -/
def lastOf (tab : List SEnt) (ch : Nat) : Option SEnt := (tab.filter (·.ch == ch)).getLast?

def findR (tab : List SEnt) (i : Rid) : Option SEnt := tab.find? (·.rid == i)

/-- What `send_landing` learns before it sends row `x` of entry `(m, e)`: the version landed
and was not taken back (`settling`); the server holds this request (`sent`), found as the
change's last entry, or, after a `sending` row (any row with `Cfg.newById`), anywhere by its
exact id. -/
def asked (cfg : Cfg) (s : St) (m e : Nat) (x : Row) : Option DSt :=
  if landedIn s.main x.v then some .settling
  else match lastOf s.tab x.ch with
    | none => none
    | some y =>
      if cfg.oldAsk then
        if y.v = x.v ∧ (x.st = .sending ∨ y.st = .queued) then some (.sent y.rid) else none
      else if y.rid = ⟨m, e⟩ then some (.sent y.rid)
      else if (x.st = .sending ∨ cfg.newById) ∧ s.tab.any (·.rid == ⟨m, e⟩) then
        some (.sent ⟨m, e⟩)
      else none

/-- The server's answer to `enqueue`. -/
inductive Ans where
  | entry (i : Rid) | older

/-- The core's `enqueue` on the server's queue table (`queue/ops.rs` `commit_enqueue`): the
same version in line is that request; a version older than one in line is refused; otherwise
the request goes in line, and an older version that is only queued leaves it (`gone`: the core
puts the new version in its place). One being landed stays. -/
def enq (tab : List SEnt) (r : Rid) (ch v : Nat) : List SEnt × Ans :=
  match tab.find? (fun y => y.ch == ch && y.st.inLine && y.v == v) with
  | some y => (tab.map fun z => if z.rid = y.rid then { z with who := z.who ++ [r] } else z, .entry y.rid)
  | none =>
    if tab.any (fun y => y.ch == ch && y.st.inLine && v < y.v) then (tab, .older)
    else (tab.map (fun y => if y.ch = ch ∧ y.st = .queued then { y with st := .gone } else y)
            ++ [⟨r, ch, v, .queued, [r]⟩], .entry r)

/-- The entry the core's answer record gives request `r`, if it is still kept. -/
def recOf (rec : List (Rid × Rid)) (r : Rid) : Option Rid := (rec.find? (·.1 == r)).map (·.2)

/-- `enqueue` with the answer record (`request.rs`): a request answered before is given the
same entry again and nothing changes; otherwise `enq`, and an entry answer is recorded (a
refusal is an error, not recorded). -/
def enqR (rec : List (Rid × Rid)) (tab : List SEnt) (r : Rid) (ch v : Nat) :
    List SEnt × Ans × List (Rid × Rid) :=
  match recOf rec r with
  | some i => (tab, .entry i, rec)
  | none =>
    match enq tab r ch v with
    | (t, .entry i) => (t, .entry i, rec ++ [(r, i)])
    | (t, .older) => (t, .older, rec)

/-- The row's state after the `enqueue` call: the answer, or `sending` if it was lost. -/
def ansSt (got : Bool) : Ans → DSt
  | .entry i => if got then .sent i else .sending
  | .older => if got then .denied .older else .sending

/-- The server moves its entry `r` that is in line to `st`. -/
def mark (tab : List SEnt) (r : Rid) (st : SSt) : List SEnt :=
  tab.map fun y => if y.rid = r ∧ y.st.inLine then { y with st := st } else y

/-- The server's `cancel` of entry `r`: only one not started (`UNSTARTED`). -/
def cancelE (tab : List SEnt) (r : Rid) : List SEnt :=
  tab.map fun y => if y.rid = r ∧ y.st = .queued then { y with st := .canceled } else y

/-- What a cancel on the server says (`CancelServerOutcome`): done, with the table after it and
whether to note the request in `superseded`; or too late (being landed or landed). -/
inductive CRes where
  | done (tab : List SEnt) (sup : Bool)
  | late

/-- `cancel_request_on_server` (`find_and_cancel_on_server`) for request `me`: by the server
entry the row knows, or else by its exact id. An entry whose id is not `me` is left alone: if it
was replaced by another change/version it is done; if it is still the same change and version in
line or landed (merged onto another machine's entry, `README` 19), canceling is refused/late
(`oldMergedCancel` puts back the old behavior). Not found at all by id, the request may still be
on its way, so it goes to `superseded`. -/
def cancelOn (cfg : Cfg) (tab : List SEnt) (me : Rid) (ch v : Nat) (io : Option Rid) : CRes :=
  match (match io with | some i => findR tab i | none => findR tab me) with
  | none => .done tab io.isNone
  | some y =>
    if y.rid ≠ me then
      if !cfg.oldMergedCancel && y.ch == ch && y.v == v && (y.st.inLine || y.st == .landed) then .late
      else .done tab false
    else match y.st with
      | .queued => .done (cancelE tab me) false
      | .landing | .landed => .late
      | .gone => .done tab io.isNone
      | _ => .done tab false

def setL (s : St) (m e : Nat) (x : Option LEnt) : Nat → Nat → Option LEnt :=
  upd s.lq m (upd (s.lq m) e x)

def setD (s : St) (m e : Nat) (x : Option Row) : Nat → Nat → Option Row :=
  upd s.db m (upd (s.db m) e x)

def setA (s : St) (m e : Nat) : Nat → Nat → Bool :=
  upd s.asked m (upd (s.asked m) e true)

/-- The seen server main after fetching `h` (`mainline.rs` `note_server_main`): kept while the
local main carries what `h` dropped of it; else the fetched main before (`prev`) if the local
main carries what `h` dropped of that (a plain `git reset` since); else `h`. -/
def noteSeen (cfg : Cfg) (l seen prev h : List Commit) : List Commit :=
  if cfg.oldSeen then (if sub seen h then h else seen)
  else if !sub seen h && carries l seen h then seen
  else if !sub prev h && carries l prev h then prev
  else h

/-- A `superseded` row for entry `e` of machine `m` may be dropped though the server does not
have the request: the 600 s grace is over. Premise of the model: a write that passed the
session check is in the core within the grace (it is one `aigit request` child's write); one
that did not is refused, since the cancel's own `hello` came after it. -/
def graceOver (cfg : Cfg) (s : St) (me : Rid) : Bool :=
  cfg.noGrace || !(s.fly.any fun f => f.r == me && f.ok)

/-- The row after a cancel came too late (or the entry is shared in line with another machine):
the local entry has ended already, so has the row; else it waits for the landing (`settling`), or
stays `sent` to the server entry (`io.getD me`). -/
def lateSt (tab : List SEnt) (l : LEnt) (me : Rid) (io : Option Rid) : DSt :=
  if l.st ≠ .waiting then .canceled
  else match findR tab (io.getD me) with
    | some y => if y.st = .landed then .settling else .sent (io.getD me)
    | none => .settling

def bump (s : St) (m : Nat) : Nat → Nat := upd s.ep m (s.ep m + 1)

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
  -- premise: a write in flight is written (or refused) long before its answer record expires
  | .expire r =>
    if s.fly.any (·.r == r) then s else { s with answers := s.answers.filter (·.1 ≠ r) }
  | .checkFly k =>
    match s.fly[k]? with
    | some f =>
      if f.ok then s
      else if !cfg.noSession && f.ep < s.ep f.r.m then { s with fly := s.fly.eraseIdx k }
      else { s with fly := s.fly.set k { f with ok := true } }
    | none => s
  | .commitFly k =>
    match s.fly[k]? with
    | some f =>
      if f.ok then
        { s with tab := (enqR s.answers s.tab f.r f.ch f.v).1, answers := (enqR s.answers s.tab f.r f.ch f.v).2.2,
                 fly := s.fly.eraseIdx k }
      else s
    | none => s
  | .request m ch v =>
    if free s m ch && !landedIn (s.lmain m) v then
      { s with lq := setL s m (s.next m) (some ⟨ch, v, .waiting⟩), next := upd s.next m (s.next m + 1) }
    else s
  -- the core changes a waiting entry's version in place without asking the plugin; here the
  -- old request ends and the new version is a new entry
  | .replace m e v =>
    match s.lq m e with
    | some l =>
      if l.st = .waiting ∧ l.v < v ∧ !landedIn (s.lmain m) v then
        { s with lq := upd (setL s m e (some { l with st := .canceled })) m
                   (upd (setL s m e (some { l with st := .canceled }) m) (s.next m) (some ⟨l.ch, v, .waiting⟩)),
                 next := upd s.next m (s.next m + 1) }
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
        | none =>
          { s with db := setD s m e (some ⟨l.ch, l.v, if !cfg.oldRebuildNew && s.asked m e then .sending else .new⟩),
                   asked := setA s m e }
        | some x =>
          match x.st with
          | .denied w =>
            { s with lq := setL s m e (some { l with st := .denied }),
                     db := setD s m e (some { x with st := .told w }) }
          | .told _ => { s with lq := setL s m e (some { l with st := .denied }) }
          | .noop =>
            { s with lq := setL s m e (some { l with st := .denied }),
                     db := setD s m e (some { x with st := .told .noop }) }
          | .landed =>
            if cfg.noSettle then s
            else { s with lq := setL s m e (some { l with st := .denied }),
                          db := setD s m e (some { x with st := .told .reverted }) }
          | _ => s
      else s
    | none => s
  -- `stage: "cancel"`, the part before the network (`land.rs` `pre_land_cancel`)
  | .askCancel m e =>
    match s.lq m e with
    | some l =>
      if l.st = .waiting then
        match s.db m e with
        | none => { s with db := setD s m e (some ⟨l.ch, l.v, .cancelPending none⟩) }
        | some x =>
          match x.st with
          | .new => { s with lq := setL s m e (some { l with st := .canceled }),
                             db := setD s m e (some { x with st := .canceled }) }
          | .sending => { s with db := setD s m e (some { x with st := .cancelPending none }) }
          | .sent i => { s with db := setD s m e (some { x with st := .cancelPending (some i) }) }
          | .cancelPending _ => s
          | .settling | .landed => { s with late := s.late ++ [⟨m, e⟩] }
          | _ => { s with lq := setL s m e (some { l with st := .canceled }) }
      else s
    | none => s
  | .hello m => { s with ep := bump s m }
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
          { s with tab := (enqR s.answers s.tab ⟨m, e⟩ x.ch x.v).1,
                   answers := (enqR s.answers s.tab ⟨m, e⟩ x.ch x.v).2.2,
                   db := setD s m e (some { x with st := ansSt got (enqR s.answers s.tab ⟨m, e⟩ x.ch x.v).2.1 }) }
      else s
    | _, _ => s
  | .sendLate m e =>
    match s.db m e, s.lq m e with
    | some x, some l =>
      if (x.st = .new ∨ x.st = .sending) ∧ l.st = .waiting ∧ asked cfg s m e x = none then
        { s with db := setD s m e (some { x with st := .sending }),
                 fly := s.fly ++ [⟨⟨m, e⟩, x.ch, x.v, s.ep m, false⟩] }
      else s
    | _, _ => s
  | .query m e =>
    match s.db m e with
    | some x =>
      match x.st with
      | .sent i =>
        match findR s.tab i with
        | some y =>
          if y.ch ≠ x.ch ∨ y.v ≠ x.v ∨ y.st = .gone ∨ y.st = .canceled then
            { s with db := setD s m e (some { x with st := .canceling }) }
          else if y.st = .landed then
            { s with db := setD s m e (some { x with st := if cfg.noSettle then .landed else .settling }) }
          else if y.st = .rejected then
            { s with db := setD s m e (some { x with st := .denied .rejected }) }
          else if y.st = .noop then
            { s with db := setD s m e (some { x with st := .noop }) }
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
        else if sub (s.smain m) (s.lmain m) && (!cfg.settleCheck || !landedIn (s.smain m) x.v) then
          { s with db := setD s m e (some { x with st := .denied .reverted }) }
        else s
      | .canceling =>
        if l.st = .waiting then
          { s with lq := setL s m e (some { l with st := .canceled }),
                   db := setD s m e (some { x with st := .canceled }) }
        else { s with db := setD s m e (some { x with st := .canceled }) }
      | _ => s
    | _, _ => s
  -- the cancel on the server, after `hello` (`confirm_cancel_on_link`, `process_cancel_pending`)
  | .cancelSrv m e got =>
    match s.db m e, s.lq m e with
    | some x, some l =>
      match x.st with
      | .cancelPending io =>
        match cancelOn cfg s.tab ⟨m, e⟩ x.ch x.v io with
        | .done t sp =>
          if got then
            { s with ep := bump s m, tab := t,
                     db := setD s m e (some { x with st := if l.st = .waiting then .canceling else .canceled }),
                     sup := if sp then upd s.sup m (s.sup m ++ [e]) else s.sup }
          else { s with ep := bump s m, tab := t }
        | .late =>
          if got then
            { s with ep := bump s m, late := s.late ++ [⟨m, e⟩],
                     db := setD s m e (some { x with st := lateSt s.tab l ⟨m, e⟩ io }) }
          else { s with ep := bump s m }
      | _ => s
    | _, _ => s
  -- `forward_cancels`: the local entry was canceled (or its version replaced) without asking
  | .fwdCancel m e =>
    match s.db m e, s.lq m e with
    | some x, some l =>
      if l.st = .canceled then
        match x.st with
        | .new => { s with db := setD s m e (some { x with st := .canceled }) }
        | .sending => { s with db := setD s m e (some { x with st := .canceled }),
                               sup := upd s.sup m (s.sup m ++ [e]) }
        | .sent i =>
          match findR s.tab i with
          | some y =>
            if y.rid = ⟨m, e⟩ ∧ y.st = .queued then
              { s with tab := cancelE s.tab ⟨m, e⟩, db := setD s m e (some { x with st := .canceled }) }
            else if (y.rid = ⟨m, e⟩ ∧ (y.st = .landing ∨ y.st = .landed)) ∨
                (!cfg.oldMergedCancel ∧ y.ch = x.ch ∧ y.v = x.v ∧ (y.st.inLine ∨ y.st = .landed)) then
              { s with late := s.late ++ [⟨m, e⟩], db := setD s m e (some { x with st := .canceled }) }
            else { s with db := setD s m e (some { x with st := .canceled }) }
          | none => { s with db := setD s m e (some { x with st := .canceled }) }
        | _ => s
      else s
    | _, _ => s
  -- `cancel_superseded` for one row, after the sync's `hello`
  | .cancelSup m e =>
    if e ∈ s.sup m then
      match findR s.tab ⟨m, e⟩ with
      | some y =>
        if y.st ≠ .gone then
          { s with ep := bump s m, tab := cancelE s.tab ⟨m, e⟩, sup := upd s.sup m ((s.sup m).erase e),
                   late := if y.st = .landing ∨ y.st = .landed then s.late ++ [⟨m, e⟩] else s.late }
        else if graceOver cfg s ⟨m, e⟩ then
          { s with ep := bump s m, sup := upd s.sup m ((s.sup m).erase e) }
        else { s with ep := bump s m }
      | none =>
        if graceOver cfg s ⟨m, e⟩ then
          { s with ep := bump s m, sup := upd s.sup m ((s.sup m).erase e) }
        else { s with ep := bump s m }
    else s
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
        if all then { s with db := setD s m e none, sup := upd s.sup m ((s.sup m).erase e) }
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
