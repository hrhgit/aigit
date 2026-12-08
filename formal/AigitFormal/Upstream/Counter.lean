import AigitFormal.Upstream.Model

/-!
# Concrete runs

Checked by evaluation (`decide`).

* `rewind_undone_by_code_seen`: with the plugin's rule as it is (`Cfg.codeSeen`: `seen` moves
  only to a server main that contains it, `mainline.rs` `note_server_main`), a sync that stops
  between fetching the server main and following it leaves `seen` behind for good; a later
  rewind of commits the machine fetched and followed is then sent back and silently undone.
* `rewind_kept`: the same run with the rule `gaps.md` 9 states (a rewound main is accepted as
  seen when the local main carries none of what it dropped) keeps the rewind.
* `rewind_undone_if_unseen`: a machine that pushed a commit and lost the answer has not seen
  it on the server; when the server drops it, the machine sends it again. `no_push_dropped`
  covers only commits the machine has seen.
* `local_landing_refused`: a local center that lands by itself (`aigit.preLand` not set up)
  has a landing commit in its main; the server does not take it (`landing_outside`).
* `queued_twice_after_db_loss`: `gaps.md` 5 says a request that falls back from `sending` to
  `new` (state.db lost its last writes) is taken back by `gaps.md` 2; but a `new` entry does
  not take a finished request, so one the server already rejected is queued again.
* `mail_aborted_not_run`, `mail_aborted_ran`: killed after recording the start, a mail is
  reported aborted whether or not it ran; it never runs a second time.
-/

namespace Upstream

/-- Machine 1 makes `git 1 0`; machine 0 fetches it, the sync stops before following; the
server rewinds; machine 2 adds `git 2 0`, which machine 0 fetches and follows; the server
rewinds again; machine 0 pushes. -/
def rewindRun : List Act :=
  [.gitCommit 1 0, .pushMain 1, .fetchMain 0, .rewind 0, .fetchMain 0,
   .gitCommit 2 0, .pushMain 2, .fetchMain 0, .follow 0, .rewind 0, .fetchMain 0, .pushMain 0]

theorem rewind_undone_by_code_seen :
    (run ⟨false, true, false⟩ St.init rewindRun).main = [.git 2 0] := by
  decide

theorem rewind_kept :
    (run ⟨false, false, false⟩ St.init rewindRun).main = [] := by
  decide

theorem rewind_undone_if_unseen :
    (run ⟨false, false, false⟩ St.init
      [.gitCommit 0 0, .pushMain 0, .rewind 0, .fetchMain 0, .pushMain 0]).main = [.git 0 0] := by
  decide

theorem local_landing_refused :
    let s := run ⟨true, false, false⟩ St.init [.request 0 0 7, .localLand 0 0, .pushMain 0]
    s.lmain 0 = [.loc ⟨0, 0⟩ 7] ∧ s.main = [] := by
  decide

theorem mail_aborted_not_run :
    let s := run ⟨false, false, false⟩ St.init
      [.post 0 0, .fetchMail 0 0, .crash 0, .fetchMail 0 0, .exec 0 0, .report 0 0]
    ((s.mail 0).execd).count 0 = 0 ∧ (s.mail 0).alarm = [0] ∧ (s.mail 0).box = [] := by
  decide

theorem mail_aborted_ran :
    let s := run ⟨false, false, false⟩ St.init
      [.post 0 0, .fetchMail 0 0, .exec 0 0, .crash 0, .fetchMail 0 0, .finish 0 0, .report 0 0]
    ((s.mail 0).execd).count 0 = 1 ∧ (s.mail 0).alarm = [0] ∧ (s.mail 0).box = [] := by
  decide

/-- A request is sent and its answer lost (`sending`); the server rejects it; `state.db`
loses the `sending` write; the entry, `new` again, does not take the finished request and is
queued a second time. -/
theorem queued_twice_after_db_loss :
    ((run ⟨false, false, true⟩ St.init
      [.request 0 0 5, .sendEnq 0 0 false, .reject, .lose 0 0, .sendEnq 0 0 true]).enqLog).count
      ⟨0, 0⟩ = 2 := by
  decide

end Upstream
