import AigitFormal.Upstream.Model

/-!
# Runs of canceling a request

Checked by `decide`, each on `run cfg St.init`. These follow `pre_land_cancel`,
`confirm_cancel_on_link`, `cancel_request_on_server`, `process_cancel_pending`,
`forward_cancels` and `cancel_superseded` (`SUPERSEDED_KEEP_SECS = 600`).

* `cancel_late_told`: the request lands before the cancel reaches the server; the server says
  so, the row goes back to `settling` and `cancel_late` is raised. Nothing is lost.
* `stale_write_refused`, `stale_write_lands_without_session`: a request is sent, the service
  restarts before the answer and the user cancels. Canceling says `hello`, so the late send
  belongs to an old session: `check_session` refuses it. Without sessions (`noSession`) it is
  put in line after the cancel and lands with the local entry canceled and nobody told (the
  grace period does not help: the send had not been let in when `superseded` was looked at).
* `late_write_lands_without_grace`, `late_write_caught_by_grace`: sessions do not cover a send
  that passed `check_session` before the cancel's `hello` and is written after it
  (check-then-act). The cancel did not find it, so the request is kept in `superseded`; while
  a send is still possible the 600 s grace keeps it, and a later pass cancels it or raises
  `cancel_late`. Without the grace it is dropped at once and the late write lands unseen.
* `merged_cancel_lands`, `merged_cancel_refused` (`README` 19): machine 0 asks for the version
  machine 1 already has in line, so it is listed on machine 1's entry. Before upstream4
  (`oldMergedCancel`), canceling saw an entry whose request id was not its own and treated it as
  canceled, so the entry landed while machine 0 stayed `canceled`. Now canceling refuses/raises
  `late`, keeps the row on machine 1's entry, and settles it as `landed` when the entry lands.
* `db_loss_new_cancel_lands`, `db_loss_rebuild_sending_cancels` (`README` 20): `state.db` is
  deleted after the request is put in line and the core asks again (`attempt > 1`). Before
  upstream4 (`oldRebuildNew`), the row was rebuilt `new` and canceling stayed local only, so the
  server's entry landed. Now `pre-land` rebuilds it `sending` on re-ask, so canceling asks the
  server and cancels the server entry before ending the local entry.
-/

namespace Upstream

def view (s : St) : Option LSt × Option DSt × List Rid :=
  ((s.lq 0 0).map (·.st), (s.db 0 0).map (·.st), s.late)

theorem cancel_late_told :
    let s := run {} St.init
      [.request 0 0 5, .preLand 0 0, .sendEnq 0 0 true, .askCancel 0 0, .land ⟨0, 0⟩,
       .cancelSrv 0 0 true]
    view s = (some .waiting, some .settling, [⟨0, 0⟩]) := by
  decide

/-- Sent from the old session, then canceled; the cancel finds nothing on the server. -/
def staleRun : List Act :=
  [.request 0 0 5, .preLand 0 0, .markSending 0 0, .sendLate 0 0, .askCancel 0 0,
   .cancelSrv 0 0 true, .settle 0 0, .cancelSup 0 0, .checkFly 0, .commitFly 0, .land ⟨0, 0⟩]

theorem stale_write_refused :
    let s := run {} St.init staleRun
    s.tab = [] ∧ view s = (some .canceled, some .canceled, []) := by
  decide

theorem stale_write_lands_without_session :
    let s := run { noSession := true } St.init staleRun
    landedIn s.main 5 = true ∧ view s = (some .canceled, some .canceled, []) ∧ s.sup 0 = [] := by
  decide

/-- The send passes `check_session` before the cancel; the write comes after it. -/
def lateRun : List Act :=
  [.request 0 0 5, .preLand 0 0, .markSending 0 0, .sendLate 0 0, .checkFly 0, .askCancel 0 0,
   .cancelSrv 0 0 true, .settle 0 0, .cancelSup 0 0, .commitFly 0, .land ⟨0, 0⟩]

theorem late_write_lands_without_grace :
    let s := run { noGrace := true } St.init lateRun
    landedIn s.main 5 = true ∧ view s = (some .canceled, some .canceled, []) ∧ s.sup 0 = [] := by
  decide

theorem late_write_caught_by_grace :
    (run {} St.init lateRun).sup 0 = [0] ∧
      view (run {} St.init (lateRun ++ [.cancelSup 0 0])) =
        (some .canceled, some .canceled, [⟨0, 0⟩]) := by
  decide

theorem merged_cancel_lands :
    let s := run { oldMergedCancel := true } St.init
      [.request 1 0 5, .preLand 1 0, .sendEnq 1 0 true, .request 0 0 5, .preLand 0 0,
       .sendEnq 0 0 true, .askCancel 0 0, .cancelSrv 0 0 true, .settle 0 0, .land ⟨1, 0⟩]
    landedIn s.main 5 = true ∧ view s = (some .canceled, some .canceled, []) := by
  decide

theorem merged_cancel_refused :
    let s := run {} St.init
      [.request 1 0 5, .preLand 1 0, .sendEnq 1 0 true, .request 0 0 5, .preLand 0 0,
       .sendEnq 0 0 true, .askCancel 0 0, .cancelSrv 0 0 true, .land ⟨1, 0⟩,
       .query 0 0, .fetchMain 0, .follow 0, .settle 0 0]
    landedIn s.main 5 = true ∧ view s = (some .landed, some .landed, [⟨0, 0⟩]) := by
  decide

theorem db_loss_new_cancel_lands :
    let s := run { dbLoss := true, oldRebuildNew := true } St.init
      [.request 0 0 5, .preLand 0 0, .sendEnq 0 0 true, .lose 0 0 true, .preLand 0 0,
       .askCancel 0 0, .fwdCancel 0 0, .land ⟨0, 0⟩]
    landedIn s.main 5 = true ∧ view s = (some .canceled, some .canceled, []) := by
  decide

theorem db_loss_rebuild_sending_cancels :
    let s := run { dbLoss := true } St.init
      [.request 0 0 5, .preLand 0 0, .sendEnq 0 0 true, .lose 0 0 true, .preLand 0 0,
       .askCancel 0 0, .cancelSrv 0 0 true, .settle 0 0, .land ⟨0, 0⟩]
    landedIn s.main 5 = false ∧ view s = (some .canceled, some .canceled, []) := by
  decide

end Upstream
