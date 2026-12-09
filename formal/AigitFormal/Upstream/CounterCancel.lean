import AigitFormal.Upstream.Model

/-!
# Runs of canceling a request, and of late writes

Checked by `decide`, each on `run cfg St.init`. These follow `pre_land_cancel` (`land.rs`),
`cancel_on_server`/`cancel_ask_on_server`/`settle_action` (`up/requests/outcome.rs`), the
reconciling phases (`up/requests/reconcile.rs`), the core's `asked` and `withdrawn_requests`
tables (`request/asked.rs`) and the server's session check and write lock
(`Server::handle_in_session`). Every run starts with a `hello`: a write without a session record
is refused.

* `cancel_late_told`: the request lands before the cancel reaches the server; the server says
  so and the cancel is refused (`late`). Nothing is lost.
* `stale_write_refused`, `stale_write_fenced_without_session`,
  `stale_write_lands_without_session`: a request is sent, the answer is lost, the user cancels.
  Canceling says `hello`, so the late send belongs to an old session: `check_session` refuses
  it. Without sessions (`noSession`) the core still refuses it: the cancel found nothing and
  recorded the id as withdrawn. Only without both (`noFence` too) it is put in line after the
  cancel and lands with the local entry canceled and nobody told.
* `merged_cancel_keeps_other`, `merged_all_withdraw_cancels`: machine 0 asks for the version
  machine 1 has in line and is added to its entry. Machine 0 canceling withdraws only itself:
  the entry stays in line for machine 1 and lands; when both withdraw, it is canceled.
* `README` 21, a send that passed the session check before the cancel's `hello`:
  `late_write_lands_unseen` (`noLock`, `noFence`: written after the `hello`, lands unseen),
  `late_write_caught_by_sync` (the same, a sync before the landing cancels it),
  `late_write_fenced` (`noLock` alone: the core refuses the late write), `late_write_locked`
  (now: check and write are one step, the cancel finds the entry and withdraws).
* `serve` killed past the check (`Cfg.kill`), the child writes later: `orphan_write_fenced`
  (the cancel recorded the id, the core refuses the write), `orphan_write_lands_without_fence`
  (`noFence`). The kernel fence does not help where the client cancels without the server:
  `orphan_lands_after_denial`, `orphan_lands_after_denied_cancel` (the denial `older` written
  by the next sync, `pre-land` denies, or allows the cancel locally) and
  `orphan_lands_after_wanted_cancel` (phase B cancels locally a cancel wanted while the sync
  held `pass.lock`): `README` 24. The same with no write lock and nothing killed:
  `unlocked_lands_after_denied_cancel` (`noLock`).
* phase B's local cancel of a wanted cancel relies on the session check: `wanted_cancel_write_refused`,
  `wanted_cancel_lands_without_session` (`noSession`), `wanted_cancel_lands_after_loss`
  (`srvLoss`: after `server.db` is lost the old send's number is the new session's, under `≠`
  and `<`; `README` 25).
* `README` 22: `older_resent_lands_denied` (`resendDenied`: phase B sends again a request
  judged too old), `older_not_resent` (now: phase B skips a request with a denial).
* `README` 23: `alarm_clear_wipes_new_alarm` (`noLock`: a `client_alarms` with no alarms passed
  the check before a `hello` and is written after a push raised `apart:0`),
  `alarm_clear_kept_by_lock` (now: written before the `hello`), `stale_alarm_clear_run` (one
  that waited past the `hello` is refused, with or without the lock).
* `server.db` lost (`Cfg.srvLoss`), sessions from 1 again: `stale_alarm_after_loss_lt`
  (`sessLt`, before upwire3: an old connection's session number is bigger than the new one, `<`
  lets its write in), `stale_alarm_after_loss_ne` (upwire3's `≠`: refused),
  `stale_alarm_after_loss_ne_equal` (the old number equals the new one: `≠` lets it in too,
  `README` 25).
* upreq2: `deny_cancel_run` (phase A cancels on the server, writes the denial `canceled`;
  `pre-land` allows the local cancel on it), `deny_cancel_lost_redone` (the denial is lost, the
  next sync writes it again from the server's answer), `env_cancel_run` (`envCancel`, before:
  the sync's process cancels the local entry at once). `deny_cancel_lost_unseen`: phase B's
  local cancel of a wanted cancel writes the denial for a request the server never got; lost,
  nothing writes it again and the request is sent and lands (`README` 26; with `envCancel` the
  entry is already canceled).
-/

namespace Upstream

def view (s : St) : Option LSt × List Rid := ((s.lq 0 0).map (·.st), s.late)

theorem cancel_late_told :
    let s := run {} St.init
      [.request 0 0 5, .phB 0 0 true, .land ⟨0, 0⟩, .askCancel 0 0 true true]
    view s = (some .waiting, [⟨0, 0⟩]) ∧ s.want 0 0 = false := by
  decide

/-- Sent, the answer lost, then canceled; the cancel finds nothing on the server. -/
def staleRun : List Act :=
  [.hello 0, .request 0 0 5, .sendLate 0 0, .askCancel 0 0 true true, .checkFly 0, .commitFly 0,
   .land ⟨0, 0⟩]

theorem stale_write_refused :
    let s := run {} St.init staleRun
    s.tab = [] ∧ view s = (some .canceled, []) := by
  decide

theorem stale_write_fenced_without_session :
    let s := run { noSession := true } St.init staleRun
    s.tab = [] ∧ s.wdn = [⟨0, 0⟩] ∧ view s = (some .canceled, []) := by
  decide

theorem stale_write_lands_without_session :
    let s := run { noSession := true, noFence := true } St.init staleRun
    landedIn s.main 5 = true ∧ view s = (some .canceled, []) := by
  decide

def mergedCancel : List Act :=
  [.request 1 0 5, .phB 1 0 true, .request 0 0 5, .phB 0 0 true, .askCancel 0 0 true true]

theorem merged_cancel_keeps_other :
    let s := run {} St.init (mergedCancel ++ [.land ⟨1, 0⟩])
    view s = (some .canceled, []) ∧ landedIn s.main 5 = true ∧
      s.tab.map (·.st) = [.landed] := by
  decide

theorem merged_all_withdraw_cancels :
    let s := run {} St.init (mergedCancel ++ [.askCancel 1 0 true true, .land ⟨1, 0⟩])
    s.tab.map (·.st) = [.canceled] ∧ s.main = [] := by
  decide

/-- The send passes the session check, then the cancel says `hello` and asks the server. -/
def lateRun : List Act :=
  [.hello 0, .request 0 0 5, .sendLate 0 0, .checkFly 0, .askCancel 0 0 true true, .commitFly 0]

theorem late_write_lands_unseen :
    let s := run { noLock := true, noFence := true } St.init
      (lateRun ++ [.land ⟨0, 0⟩, .phA 0 0 true, .phB 0 0 true, .phC 0 0])
    landedIn s.main 5 = true ∧ view s = (some .canceled, []) := by
  decide

theorem late_write_caught_by_sync :
    let s := run { noLock := true, noFence := true } St.init
      (lateRun ++ [.phA 0 0 true, .land ⟨0, 0⟩])
    s.main = [] ∧ s.tab.map (·.st) = [.canceled] ∧ view s = (some .canceled, []) := by
  decide

theorem late_write_fenced :
    let s := run { noLock := true } St.init (lateRun ++ [.land ⟨0, 0⟩])
    s.main = [] ∧ s.tab = [] ∧ s.wdn = [⟨0, 0⟩] ∧ view s = (some .canceled, []) := by
  decide

theorem late_write_locked :
    let s := run {} St.init (lateRun ++ [.land ⟨0, 0⟩])
    s.main = [] ∧ s.tab.map (·.st) = [.canceled] ∧ view s = (some .canceled, []) := by
  decide

/-- The send passes the check, `serve` is killed, the cancel says `hello` and asks the server
before the child writes the line. -/
def orphanRun : List Act :=
  [.hello 0, .request 0 0 5, .sendLate 0 0, .killServe 0, .askCancel 0 0 true true, .commitFly 0,
   .land ⟨0, 0⟩]

theorem orphan_write_fenced :
    let s := run { kill := true } St.init orphanRun
    s.main = [] ∧ s.tab = [] ∧ view s = (some .canceled, []) := by
  decide

theorem orphan_write_lands_without_fence :
    let s := run { kill := true, noFence := true } St.init orphanRun
    landedIn s.main 5 = true ∧ view s = (some .canceled, []) := by
  decide

/-- Machine 1 has version 6 in line; machine 0's send of version 5 passes the check and waits
to be written (`pass`: `serve` killed, or no write lock); the next sync sends it again and the
server refuses it as older (denial `older`). -/
def orphanOlder (pass : Act) (cancel : List Act) : List Act :=
  [.hello 0, .request 1 0 6, .phB 1 0 true, .request 0 0 5, .sendLate 0 0, pass,
   .phB 0 0 true] ++ cancel ++ [.reject ⟨1, 0⟩, .commitFly 0, .land ⟨0, 0⟩]

theorem orphan_lands_after_denial :
    let s := run { kill := true } St.init (orphanOlder (.killServe 0) [.preLand 0 0])
    s.den 0 0 = some .older ∧ view s = (some .denied, []) ∧ landedIn s.main 5 = true := by
  decide

theorem orphan_lands_after_denied_cancel :
    let s := run { kill := true } St.init (orphanOlder (.killServe 0) [.askCancel 0 0 true true])
    view s = (some .canceled, []) ∧ s.wdn = [] ∧ landedIn s.main 5 = true := by
  decide

theorem unlocked_lands_after_denied_cancel :
    let s := run { noLock := true } St.init (orphanOlder (.checkFly 0) [.askCancel 0 0 true true])
    view s = (some .canceled, []) ∧ s.wdn = [] ∧ landedIn s.main 5 = true := by
  decide

/-- The send is orphaned; a cancel comes while the sync holds `pass.lock` (noted in
`want_cancel`); phase B finds nothing on the server and cancels the local entry by itself. -/
theorem orphan_lands_after_wanted_cancel :
    let s := run { kill := true } St.init
      [.hello 0, .request 0 0 5, .sendLate 0 0, .killServe 0, .askCancel 0 0 false false,
       .phB 0 0 true, .commitFly 0, .land ⟨0, 0⟩]
    view s = (some .waiting, []) ∧ s.den 0 0 = some .canceled ∧ s.wdn = [] ∧
      landedIn s.main 5 = true := by
  decide

/-- Sent, the answer lost; a cancel comes while the sync holds `pass.lock`; phase B cancels
the local entry by itself (its `hello` makes the send stale); `gap`, then the send is checked. -/
def wantRun (gap : List Act) : List Act :=
  [.hello 0, .request 0 0 5, .sendLate 0 0, .askCancel 0 0 false false, .phB 0 0 true] ++ gap ++
    [.checkFly 0, .land ⟨0, 0⟩]

theorem wanted_cancel_write_refused :
    let s := run {} St.init (wantRun [])
    s.den 0 0 = some .canceled ∧ s.fly = [] ∧ s.main = [] := by
  decide

theorem wanted_cancel_lands_without_session :
    let s := run { noSession := true } St.init (wantRun [])
    s.den 0 0 = some .canceled ∧ s.wdn = [] ∧ landedIn s.main 5 = true := by
  decide

theorem wanted_cancel_lands_after_loss :
    let s := run { srvLoss := true } St.init (wantRun [.srvLoss, .hello 0])
    let s' := run { srvLoss := true, sessLt := true } St.init (wantRun [.srvLoss, .hello 0])
    s.den 0 0 = some .canceled ∧ landedIn s.main 5 = true ∧ landedIn s'.main 5 = true := by
  decide

def olderRun : List Act :=
  [.request 1 0 6, .phB 1 0 true, .request 0 0 5, .phB 0 0 true, .reject ⟨1, 0⟩,
   .phB 0 0 true, .preLand 0 0, .land ⟨0, 0⟩]

theorem older_resent_lands_denied :
    let s := run { resendDenied := true } St.init olderRun
    s.den 0 0 = some .older ∧ view s = (some .denied, []) ∧ landedIn s.main 5 = true := by
  decide

theorem older_not_resent :
    let s := run {} St.init olderRun
    s.den 0 0 = some .older ∧ view s = (some .denied, []) ∧ s.main = [] := by
  decide

/-- Machine 0 pushed `git 0 0`; the server rewinds it away; machine 0 reports no alarms; its
next push (made against the old server main, answer lost) is refused and raises `apart:0`. -/
def alarmRun (check : List Act) (rest : List Act) : List Act :=
  [.hello 0, .gitCommit 0 0, .pushMain 0 true, .rewind 0, .reportAlarms 0] ++ check ++
  [.hello 0, .gitCommit 0 1, .pushMain 0 false] ++ rest ++ [.commitFly 0]

theorem stale_alarm_clear_run :
    let s := run {} St.init (alarmRun [] [.checkFly 0])
    let s' := run { noLock := true } St.init (alarmRun [] [.checkFly 0])
    s.apart 0 = true ∧ s.fly = [] ∧ s'.apart 0 = true ∧ s'.fly = [] := by
  decide

theorem alarm_clear_wipes_new_alarm :
    let s := run { noLock := true } St.init (alarmRun [.checkFly 0] [])
    s.apart 0 = false ∧ s.fly = [] ∧ s.main = [] := by
  decide

theorem alarm_clear_kept_by_lock :
    let s := run {} St.init (alarmRun [.checkFly 0] [])
    s.apart 0 = true ∧ s.fly = [] ∧ s.main = [] := by
  decide

/-- An old connection of machine 0 (session `n`, `hello`s before it) sends `client_alarms`
with none; `server.db` is lost; the machine says `hello` again (session 1) and its push is
refused (`apart:0`, session 2); then the old write reaches the check. -/
def lossRun (hellos : List Act) : List Act :=
  hellos ++ [.gitCommit 0 0, .pushMain 0 true, .rewind 0, .reportAlarms 0, .srvLoss, .hello 0,
    .gitCommit 0 1, .pushMain 0 false, .checkFly 0]

theorem stale_alarm_after_loss_lt :
    let s := run { srvLoss := true, sessLt := true } St.init (lossRun [.hello 0, .hello 0])
    s.ep 0 = 2 ∧ s.apart 0 = false ∧ s.fly = [] := by
  decide

theorem stale_alarm_after_loss_ne :
    let s := run { srvLoss := true } St.init (lossRun [.hello 0, .hello 0])
    s.apart 0 = true ∧ s.fly = [] := by
  decide

theorem stale_alarm_after_loss_ne_equal :
    let s := run { srvLoss := true } St.init (lossRun [.hello 0])
    s.ep 0 = 2 ∧ s.apart 0 = false ∧ s.fly = [] := by
  decide

/-- upreq2: a cancel noted while offline; phase A cancels on the server and writes the denial
`canceled`; the local cancel through the local link is a `pre-land` that allows on it. -/
def denyRun : List Act :=
  [.hello 0, .request 0 0 5, .phB 0 0 true, .askCancel 0 0 false false, .phA 0 0 true]

theorem deny_cancel_run :
    let s := run {} St.init denyRun
    let s' := run {} St.init (denyRun ++ [.askCancel 0 0 true true])
    s.den 0 0 = some .canceled ∧ view s = (some .waiting, []) ∧
      s.tab.map (·.st) = [.canceled] ∧ view s' = (some .canceled, []) := by
  decide

theorem deny_cancel_lost_redone :
    let s := run { dbLoss := true } St.init
      (denyRun ++ [.lose 0 0 false true, .phA 0 0 true, .phB 0 0 true, .phC 0 0])
    s.den 0 0 = some .canceled ∧ view s = (some .waiting, []) := by
  decide

/-- A cancel noted while the sync held `pass.lock`; phase B finds nothing on the server, clears
`want_cancel` and writes the denial `canceled` (`cancel_local_entry`); `state.db` loses the
denial before the local cancel; the next sync sends the request. -/
def lostWantRun : List Act :=
  [.hello 0, .request 0 0 5, .askCancel 0 0 false false, .phB 0 0 true, .lose 0 0 false true,
   .phB 0 0 true, .land ⟨0, 0⟩]

theorem deny_cancel_lost_unseen :
    let s := run { dbLoss := true } St.init lostWantRun
    let s' := run { dbLoss := true, envCancel := true } St.init lostWantRun
    view s = (some .waiting, []) ∧ s.want 0 0 = false ∧ s.den 0 0 = none ∧
      landedIn s.main 5 = true ∧ view s' = (some .canceled, []) ∧ s'.main = [] := by
  decide

theorem env_cancel_run :
    let s := run { envCancel := true } St.init denyRun
    s.den 0 0 = none ∧ view s = (some .canceled, []) ∧ s.tab.map (·.st) = [.canceled] := by
  decide

end Upstream
