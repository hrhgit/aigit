import AigitFormal.Upstream.Model

/-!
# Runs of canceling a request, and of late writes

Checked by `decide`, each on `run cfg St.init`. These follow `pre_land_cancel` (`land.rs`),
`cancel_on_server`/`settle_action` (`up/requests/outcome.rs`), the reconciling phases
(`up/requests/reconcile.rs`), the core's `asked` table (`check_cancel`, `mark_withdrawn`) and
the server's session check (`Server::handle_in_session`).

* `cancel_late_told`: the request lands before the cancel reaches the server; the server says
  so and the cancel is refused (`late`). Nothing is lost.
* `stale_write_refused`, `stale_write_lands_without_session`: a request is sent, the answer is
  lost, the user cancels. Canceling says `hello`, so the late send belongs to an old session:
  `check_session` refuses it. Without sessions (`noSession`) it is put in line after the
  cancel and lands with the local entry canceled and nobody told.
* `merged_cancel_keeps_other`, `merged_all_withdraw_cancels`: machine 0 asks for the version
  machine 1 has in line and is added to its entry. Machine 0 canceling withdraws only itself:
  the entry stays in line for machine 1 and lands; when both withdraw, it is canceled.
* `late_write_lands_unseen` (`no_unwanted_landing` refuted): a send that passed the session
  check before the cancel's `hello` is written after it (check, then write: two steps). The
  cancel found nothing, so `pre-land` allowed it and the local entry is canceled; the late write
  puts the request in line and it lands. A sync before the landing catches it (phase A cancels
  an active request whose local entry is not in line, `late_write_caught_by_sync`), but a
  landing first is never told: the request is no longer active, phase A lists only active
  requests, and nothing is left that remembers the cancel (the grace period is gone, upreq).
* `older_resent_lands_denied` (`no_unwanted_landing` refuted, second way): the server refused a
  request as older than machine 1's version in line and the denial `older` is written; machine 1's
  entry is then rejected, and the next sync's phase B sends the request again (it does not
  look at `denials`): it goes in line, `pre-land` denies the local entry (`older`), and the
  server lands it anyway.
* `stale_alarm_clear_run`, `alarm_clear_wipes_new_alarm`: a `client_alarms` with no alarms
  (it clears `apart:<m>` and `client_apart:<m>`) that waited past a newer `hello` is refused by
  the session check; one that passed the check before the `hello` is written after it and
  clears an `apart:<m>` that a push refused in between had just raised.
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
  [.request 0 0 5, .sendLate 0 0, .askCancel 0 0 true true, .checkFly 0, .commitFly 0,
   .land ⟨0, 0⟩]

theorem stale_write_refused :
    let s := run {} St.init staleRun
    s.tab = [] ∧ view s = (some .canceled, []) := by
  decide

theorem stale_write_lands_without_session :
    let s := run { noSession := true } St.init staleRun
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

/-- The send passes the session check, then the cancel says `hello` and finds nothing. -/
def lateRun : List Act :=
  [.request 0 0 5, .sendLate 0 0, .checkFly 0, .askCancel 0 0 true true, .commitFly 0]

theorem late_write_lands_unseen :
    let s := run {} St.init (lateRun ++ [.land ⟨0, 0⟩, .phA 0 0 true, .phB 0 0 true, .phC 0 0])
    landedIn s.main 5 = true ∧ view s = (some .canceled, []) := by
  decide

theorem late_write_caught_by_sync :
    let s := run {} St.init (lateRun ++ [.phA 0 0 true, .land ⟨0, 0⟩])
    s.main = [] ∧ s.tab.map (·.st) = [.canceled] ∧ view s = (some .canceled, []) := by
  decide

def olderRun : List Act :=
  [.request 1 0 6, .phB 1 0 true, .request 0 0 5, .phB 0 0 true, .reject ⟨1, 0⟩,
   .phB 0 0 true, .preLand 0 0, .land ⟨0, 0⟩]

theorem older_resent_lands_denied :
    let s := run {} St.init olderRun
    s.den 0 0 = some .older ∧ view s = (some .denied, []) ∧ landedIn s.main 5 = true := by
  decide

/-- Machine 0 pushed `git 0 0`; the server rewinds it away; machine 0 reports no alarms; its
next push (made against the old server main, answer lost) is refused and raises `apart:0`. -/
def alarmRun (check : List Act) (rest : List Act) : List Act :=
  [.gitCommit 0 0, .pushMain 0 true, .rewind 0, .reportAlarms 0] ++ check ++
  [.hello 0, .gitCommit 0 1, .pushMain 0 false] ++ rest ++ [.commitFly 0]

theorem stale_alarm_clear_run :
    let s := run {} St.init (alarmRun [] [.checkFly 0])
    s.apart 0 = true ∧ s.fly = [] ∧ s.main = [] := by
  decide

theorem alarm_clear_wipes_new_alarm :
    let s := run {} St.init (alarmRun [.checkFly 0] [])
    s.apart 0 = false ∧ s.fly = [] ∧ s.main = [] := by
  decide

end Upstream
