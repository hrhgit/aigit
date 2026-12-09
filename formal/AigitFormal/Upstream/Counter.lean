import AigitFormal.Upstream.Model

/-!
# Concrete runs

Checked by evaluation (`decide`). Each pair runs the same actions with the plugin before a
fix (`Cfg` with an `old…`/`no…` switch on) and as it is now (the switch off).

* S1 (`s1_old_takes_rejected`, `s1_fixed`): the first request of a version is rejected; the
  same version is asked again, written `sending` and the call lost. Taking the change's last
  request of that version as this one (before upfix4) turns the new request down with the old
  answer, never queued; by exact request id it is queued.
* S5 (`s5_undone_without_base`, `s5_kept_by_base`): a machine fetched `git 1 0`, the server
  drops it, the machine pushes. Without `base` the push brings it back; with it the server
  refuses (the server's rewound tips are off in both, to see `base` alone).
* `unseen_undone_without_tips`, `unseen_kept_by_tips`: pushed, the answer lost, dropped before
  the machine fetched it: the machine never saw it; the server's rewound tips refuse it.
* `rewind_undone_by_old_seen`, `rewind_kept_by_seen` (`README` 14): a sync that stops between
  fetching and following leaves the old `seen` behind; a second rewind is then undone. The
  `seen` rule as it is now keeps it (`base` and tips off in both).
* `git_reset_undone_by_old_seen`, `git_reset_kept_by_seen` (S4): after a plain `git reset` to
  the fetched main, a second rewind before the next sync. The fetched main before (`prev`)
  catches it now.
* S7 (`s7_stuck_without_settle`, `s7_ends_and_retries`, `s7_rewound_ends`): landed on the
  server, then reverted (or rewound) before the machine synced. Before upfix4 the local entry
  waits forever and the same version cannot be asked again; now it is turned down and asked
  again it is a new request.
* `db_loss_old_queued_twice`, `db_loss_recognized` (`README` 15): `state.db` loses the
  `sending` write after the server rejected the request, and the core's answer record expired;
  by exact request id it is not queued again.
* `db_loss_queued_twice_overtaken`, `db_deleted_queued_twice_overtaken` (`README` 16): what is
  left of 15. A `new` row only looks at the change's last request; another machine asked for
  the same change since, so the server's last request is not this one, and it is queued a
  second time once the core's 7-day answer record expired (`expire`;
  `db_deleted_overtaken_in_7_days` before that). Still so after upstream3, now by deleting
  `state.db`; `db_deleted_overtaken_by_id` with the proposed fix.
* `lost_answer_merged_requeued` (`README` 17): machine 0 asks for the version machine 1 already
  has in line, the server lists it on machine 1's entry and the answer is lost; the entry is
  rejected; on asking again after 7 days, neither the change's last entry nor an entry under
  machine 0's id is its own, so it is put in line again (`lost_answer_merged_in_7_days`
  before).
* `rewound_revert_told_reverted`, `rewound_revert_kept_by_check` (`README` 18): a landing that
  is reverted and the revert rewound away is turned down as taken back while it is on the
  server's main.
* `local_landing_refused`, `forged_landing_counts`: a local center that lands by itself, or a
  hand-written landing trailer of a version the local center has: the local center counts it
  as landed, the server never takes it.
* `mail_aborted_not_run`, `mail_aborted_ran`, `mail_db_lost_not_rerun`: killed after taking
  a mail, or `state.db` lost what it recorded: the mail is reported aborted, never run twice.
-/

namespace Upstream

def s1Run : List Act :=
  [.request 0 0 5, .preLand 0 0, .sendEnq 0 0 true, .reject ⟨0, 0⟩, .query 0 0, .preLand 0 0,
   .request 0 0 5, .preLand 0 1, .markSending 0 1, .sendEnq 0 1 true, .query 0 1]

theorem s1_old_takes_rejected :
    let s := run { oldAsk := true } St.init s1Run
    s.db 0 1 = some ⟨0, 5, .denied .rejected⟩ ∧ s.tab.length = 1 := by
  decide

theorem s1_fixed :
    let s := run {} St.init s1Run
    s.db 0 1 = some ⟨0, 5, .sent ⟨0, 1⟩⟩ ∧ s.tab.length = 2 := by
  decide

def s5Run : List Act :=
  [.gitCommit 1 0, .pushMain 1 true, .fetchMain 0, .follow 0, .gitCommit 0 0, .rewind 0,
   .pushMain 0 true]

theorem s5_undone_without_base :
    (run { noBase := true, noTips := true } St.init s5Run).main = [.git 1 0, .git 0 0] := by
  decide

theorem s5_kept_by_base : (run { noTips := true } St.init s5Run).main = [] := by
  decide

def unseenRun : List Act :=
  [.gitCommit 0 0, .pushMain 0 false, .rewind 0, .fetchMain 0, .pushMain 0 true]

theorem unseen_undone_without_tips :
    (run { noTips := true } St.init unseenRun).main = [.git 0 0] := by
  decide

theorem unseen_kept_by_tips : (run {} St.init unseenRun).main = [] := by
  decide

/-- Machine 1 makes `git 1 0`; machine 0 fetches it, the sync stops before following; the
server rewinds; machine 2 adds `git 2 0`, which machine 0 fetches and follows; the server
rewinds again; machine 0 pushes. -/
def rewindRun : List Act :=
  [.gitCommit 1 0, .pushMain 1 true, .fetchMain 0, .rewind 0, .fetchMain 0,
   .gitCommit 2 0, .pushMain 2 true, .fetchMain 0, .follow 0, .rewind 0, .fetchMain 0,
   .pushMain 0 true]

theorem rewind_undone_by_old_seen :
    (run { oldSeen := true, noBase := true, noTips := true } St.init rewindRun).main =
      [.git 2 0] := by
  decide

theorem rewind_kept_by_seen :
    (run { noBase := true, noTips := true } St.init rewindRun).main = [] := by
  decide

def gitResetRun : List Act :=
  [.gitCommit 1 0, .pushMain 1 true, .fetchMain 0, .follow 0, .rewind 0, .gitCommit 2 0,
   .pushMain 2 true, .fetchMain 0, .gitReset 0, .rewind 0, .fetchMain 0, .pushMain 0 true]

theorem git_reset_undone_by_old_seen :
    (run { oldSeen := true, noBase := true, noTips := true } St.init gitResetRun).main =
      [.git 2 0] := by
  decide

theorem git_reset_kept_by_seen :
    (run { noBase := true, noTips := true } St.init gitResetRun).main = [] := by
  decide

def s7Run (undo : Act) : List Act :=
  [.request 0 0 5, .preLand 0 0, .sendEnq 0 0 true, .land ⟨0, 0⟩, undo, .fetchMain 0,
   .follow 0, .query 0 0, .settle 0 0, .preLand 0 0, .request 0 0 5]

theorem s7_stuck_without_settle :
    let s := run { noSettle := true } St.init (s7Run (.revert ⟨0, 0⟩))
    s.lq 0 0 = some ⟨0, 5, .waiting⟩ ∧ s.next 0 = 1 := by
  decide

theorem s7_ends_and_retries :
    let s := run {} St.init (s7Run (.revert ⟨0, 0⟩))
    s.lq 0 0 = some ⟨0, 5, .denied⟩ ∧ s.db 0 0 = some ⟨0, 5, .told .reverted⟩ ∧
      s.lq 0 1 = some ⟨0, 5, .waiting⟩ := by
  decide

theorem s7_rewound_ends :
    let s := run {} St.init (s7Run (.rewind 0))
    s.lq 0 0 = some ⟨0, 5, .denied⟩ ∧ s.lq 0 1 = some ⟨0, 5, .waiting⟩ := by
  decide

def dbLossRun : List Act :=
  [.request 0 0 5, .preLand 0 0, .sendEnq 0 0 false, .reject ⟨0, 0⟩, .lose 0 0 false,
   .expire ⟨0, 0⟩, .sendEnq 0 0 true]

theorem db_loss_old_queued_twice :
    ((run { dbLoss := true, oldAsk := true } St.init dbLossRun).tab.filter
      (·.rid == ⟨0, 0⟩)).length = 2 := by
  decide

theorem db_loss_recognized :
    let s := run { dbLoss := true } St.init dbLossRun
    (s.tab.filter (·.rid == ⟨0, 0⟩)).length = 1 ∧ s.db 0 0 = some ⟨0, 5, .sent ⟨0, 0⟩⟩ := by
  decide

/-- Machine 0's request is rejected, machine 1 asks for a newer version of the change (also
rejected), then machine 0's row goes back to `new` and it sends again. -/
def overtakenRun (loss : List Act) (gap : List Act) : List Act :=
  [.request 0 0 5, .preLand 0 0, .sendEnq 0 0 false, .reject ⟨0, 0⟩,
   .request 1 0 6, .preLand 1 0, .sendEnq 1 0 true, .reject ⟨1, 0⟩] ++ loss ++ gap ++
  [.sendEnq 0 0 true]

def ownCount (s : St) : Nat := (s.tab.filter (·.rid == ⟨0, 0⟩)).length

theorem db_loss_queued_twice_overtaken :
    ownCount (run { dbLoss := true, newById := false } St.init
      (overtakenRun [.lose 0 0 false] [.expire ⟨0, 0⟩])) = 2 := by
  decide

/-- The same before upstream4 (`README` 16 & 20), with `state.db` deleted (`synchronous=FULL`
keeps the last writes through a power loss): the core asks again (`reaskAfter`) before the
service rebuilds the row, so old `pre-land` writes it `new` and old `new` does not search by id. -/
theorem db_deleted_queued_twice_overtaken :
    ownCount (run { dbLoss := true, newById := false, oldRebuildNew := true } St.init
      (overtakenRun [.lose 0 0 true, .preLand 0 0] [.expire ⟨0, 0⟩])) = 2 := by
  decide

/-- Within the core's 7 days the answer record gives the old entry back. -/
theorem db_deleted_overtaken_in_7_days :
    ownCount (run { dbLoss := true, newById := false, oldRebuildNew := true } St.init
      (overtakenRun [.lose 0 0 true, .preLand 0 0] [])) = 1 := by
  decide

/-- Fixed in upstream4 (`README` 16): even when a row is `new` (`oldRebuildNew := true`),
`newById := true` (now the default) finds its exact request id everywhere. -/
theorem db_deleted_overtaken_by_id :
    ownCount (run { dbLoss := true, oldRebuildNew := true } St.init
      (overtakenRun [.lose 0 0 true, .preLand 0 0] [.expire ⟨0, 0⟩])) = 1 := by
  decide

def mergedRun (gap : List Act) : List Act :=
  [.request 1 0 5, .preLand 1 0, .sendEnq 1 0 true, .request 0 0 5, .preLand 0 0,
   .sendEnq 0 0 false, .reject ⟨1, 0⟩] ++ gap ++ [.sendEnq 0 0 true]

theorem lost_answer_merged_requeued :
    let s := run {} St.init (mergedRun [.expire ⟨0, 0⟩])
    (s.tab.filter (fun y => decide ((⟨0, 0⟩ : Rid) ∈ y.who))).length = 2 := by
  decide

/-- Within the 7 days the record answers machine 1's entry again: the row takes its rejection. -/
theorem lost_answer_merged_in_7_days :
    let s := run {} St.init (mergedRun [] ++ [.query 0 0])
    (s.tab.filter (fun y => decide ((⟨0, 0⟩ : Rid) ∈ y.who))).length = 1 ∧
      s.db 0 0 = some ⟨0, 5, .denied .rejected⟩ := by
  decide

/-- The suspicion upformal2 left open, confirmed (`README` 18): landed, reverted, the machine
follows both; the server rewinds the revert away and the machine fetches. Its local main still
has the revert (it is in `rewound`), so the local entry still waits; the fetched server main is
contained in the local main, so `finish_settling` turns the request down as taken back, though
the server's main has the version landed. -/
def suspRun : List Act :=
  [.request 0 0 5, .preLand 0 0, .sendEnq 0 0 true, .land ⟨0, 0⟩, .query 0 0, .revert ⟨0, 0⟩,
   .fetchMain 0, .follow 0, .rewind 1, .fetchMain 0, .settle 0 0, .preLand 0 0]

theorem rewound_revert_told_reverted :
    let s := run { settleCheck := false } St.init suspRun
    s.db 0 0 = some ⟨0, 5, .told .reverted⟩ ∧ s.lq 0 0 = some ⟨0, 5, .denied⟩ ∧
      landedIn s.main 5 = true := by
  decide

/-- Fixed in upstream4 (`README` 18, `settleCheck := true` is now the default): the row waits;
after `aigit upstream reset` it is landed. -/
theorem rewound_revert_kept_by_check :
    let s := run {} St.init (suspRun ++ [.reset 0, .settle 0 0])
    s.db 0 0 = some ⟨0, 5, .landed⟩ ∧ s.lq 0 0 = some ⟨0, 5, .landed⟩ := by
  decide

theorem local_landing_refused :
    let s := run { localLand := true } St.init [.request 0 0 7, .localLand 0 0, .pushMain 0 true]
    s.lmain 0 = [.loc ⟨0, 0⟩ 7] ∧ s.main = [] := by
  decide

theorem forged_landing_counts :
    let s := run { forge := true } St.init [.request 0 0 7, .forge 0 0 7, .pushMain 0 true]
    s.lq 0 0 = some ⟨0, 7, .landed⟩ ∧ s.landings = [] ∧ s.main = [] := by
  decide

theorem mail_aborted_not_run :
    let s := run {} St.init
      [.post 0 0, .fetchMail 0 0, .crash 0, .fetchMail 0 0, .exec 0 0, .report 0 0]
    ((s.mail 0).execd).count 0 = 0 ∧ (s.mail 0).alarm = [0] ∧ (s.mail 0).box = [] := by
  decide

theorem mail_aborted_ran :
    let s := run {} St.init
      [.post 0 0, .fetchMail 0 0, .exec 0 0, .crash 0, .fetchMail 0 0, .finish 0 0, .report 0 0]
    ((s.mail 0).execd).count 0 = 1 ∧ (s.mail 0).alarm = [0] ∧ (s.mail 0).box = [] := by
  decide

theorem mail_db_lost_not_rerun :
    let s := run { dbLoss := true } St.init
      [.post 0 0, .fetchMail 0 0, .exec 0 0, .finish 0 0, .loseMail 0 0, .crash 0,
       .fetchMail 0 0, .exec 0 0, .report 0 0]
    ((s.mail 0).execd).count 0 = 1 ∧ (s.mail 0).alarm = [0] ∧ (s.mail 0).box = [] := by
  decide

end Upstream
