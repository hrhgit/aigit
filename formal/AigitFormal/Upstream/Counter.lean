import AigitFormal.Upstream.Model

/-!
# Concrete runs

Checked by evaluation (`decide`). A pair runs the same actions with a `Cfg` switch on (what the
design allows to go wrong, or the other choice of a trade-off) and off (as it is now).

* S5 (`s5_undone_without_base`, `s5_kept_by_base`): a machine fetched `git 1 0`, the server
  drops it, the machine pushes. Without `base` the push brings it back; with it the server
  refuses (the server's rewound tips are off in both, to see `base` alone).
* `unseen_undone_without_tips`, `unseen_kept_by_tips`: pushed, the answer lost, dropped before
  the machine fetched it: the machine never saw it; the server's rewound tips refuse it.
* `ref_first_brings_back`, `alarm_first_kept` (upwire, single ref): `fetch_main` moving the ref
  before writing the `rewound` alarm (`refFirst`) and killed between the two leaves the ref at
  the rewound main and no alarm: with the tips check off too, the next push brings the dropped
  commit back. Alarm first, the same crash leaves the ref old and the alarm on, and nothing is
  pushed.
* `s7_ends_and_retries`: landed on the server, then reverted before the machine synced: phase C
  turns the request down as taken back once the local main caught up, and the same version
  asked again is a new request.
* `rewound_revert_kept_by_check` (`README` 18): a landing reverted, the revert rewound away:
  phase C waits while the server's main has the version; after `aigit upstream reset` the
  local entry is landed.
* `lost_answer_merged_requeued`, `lost_answer_merged_in_7_days`, `lost_answer_merged_found`
  (`README` 17): machine 0 asks for the version machine 1 already has in line, it is added to
  machine 1's entry and the answer is lost; the entry is rejected. Looking a request up by the
  entry's first request id only (`firstOnly`), after the 7-day answer record expired it is put
  in line again; within the 7 days the record finds machine 1's entry. Keeping every requester
  (`asked`, now) finds it however late.
* `local_landing_refused`, `forged_landing_counts`: a local center that lands by itself, or a
  hand-written landing trailer of a version the local center has: the local center counts it
  as landed, the server never takes it.
* `mail_aborted_not_run`, `mail_aborted_ran`, `mail_db_lost_not_rerun`: killed after taking
  a mail, or `state.db` lost what it recorded: the mail is reported aborted, never run twice.
* `mail_new_box_drops_results` (upwire): the server's mailbox changed (new identity) after the
  client ran a mail: the report gets `stale_mailbox`, the client drops what it kept for the old
  box, and the mail is never reported. By design (`upstream.md`): the old box's mails are gone
  with it.
-/

namespace Upstream

def s5Run : List Act :=
  [.gitCommit 1 0, .pushMain 1 true, .fetchMain 0 false, .follow 0, .gitCommit 0 0, .rewind 0,
   .pushMain 0 true]

theorem s5_undone_without_base :
    (run { noBase := true, noTips := true } St.init s5Run).main = [.git 1 0, .git 0 0] := by
  decide

theorem s5_kept_by_base : (run { noTips := true } St.init s5Run).main = [] := by
  decide

def unseenRun : List Act :=
  [.gitCommit 0 0, .pushMain 0 false, .rewind 0, .fetchMain 0 false, .pushMain 0 true]

theorem unseen_undone_without_tips :
    (run { noTips := true } St.init unseenRun).main = [.git 0 0] := by
  decide

theorem unseen_kept_by_tips : (run {} St.init unseenRun).main = [] := by
  decide

/-- Machine 0 fetched and followed `git 1 0`; the server rewinds it away; machine 0's fetch is
killed between its two writes; it pushes. -/
def crashRun : List Act :=
  [.gitCommit 1 0, .pushMain 1 true, .fetchMain 0 false, .follow 0, .rewind 0,
   .fetchMain 0 true, .pushMain 0 true]

theorem ref_first_brings_back :
    let s := run { noTips := true, refFirst := true } St.init crashRun
    s.main = [.git 1 0] ∧ s.rew 0 = false := by
  decide

/-- Alarm first: the crash leaves the ref old and the alarm on; the push then finds nothing new
against the old ref (that clears the alarm) and sends nothing, and the next fetch raises it
again. -/
theorem alarm_first_kept :
    let s := run { noTips := true } St.init crashRun
    let s' := run { noTips := true } s [.fetchMain 0 false, .pushMain 0 true]
    s.main = [] ∧ s'.main = [] ∧ s'.rew 0 = true := by
  decide

def s7Run : List Act :=
  [.request 0 0 5, .phB 0 0 true, .land ⟨0, 0⟩, .revert ⟨0, 0⟩, .fetchMain 0 false,
   .follow 0, .phC 0 0, .preLand 0 0, .request 0 0 5]

theorem s7_ends_and_retries :
    let s := run {} St.init s7Run
    s.lq 0 0 = some ⟨0, 5, .denied⟩ ∧ s.den 0 0 = some .reverted ∧
      s.lq 0 1 = some ⟨0, 5, .waiting⟩ := by
  decide

def suspRun : List Act :=
  [.request 0 0 5, .phB 0 0 true, .land ⟨0, 0⟩, .revert ⟨0, 0⟩, .fetchMain 0 false,
   .follow 0, .rewind 1, .fetchMain 0 false, .phC 0 0, .preLand 0 0]

theorem rewound_revert_kept_by_check :
    let s := run {} St.init suspRun
    let s' := run {} s [.reset 0, .phC 0 0]
    s.lq 0 0 = some ⟨0, 5, .waiting⟩ ∧ s.den 0 0 = none ∧ landedIn s.main 5 = true ∧
      s.rew 0 = true ∧ s'.lq 0 0 = some ⟨0, 5, .landed⟩ := by
  decide

def mergedRun (gap : List Act) : List Act :=
  [.request 1 0 5, .phB 1 0 true, .request 0 0 5, .phB 0 0 false, .reject ⟨1, 0⟩] ++ gap ++
  [.phB 0 0 true, .phC 0 0]

def asks (s : St) : Nat := (s.tab.filter (fun y => decide ((⟨0, 0⟩ : Rid) ∈ y.who))).length

theorem lost_answer_merged_requeued :
    let s := run { firstOnly := true } St.init (mergedRun [.expire ⟨0, 0⟩])
    asks s = 2 ∧ s.den 0 0 = none := by
  decide

theorem lost_answer_merged_in_7_days :
    let s := run { firstOnly := true } St.init (mergedRun [])
    asks s = 1 ∧ s.den 0 0 = some .rejected := by
  decide

theorem lost_answer_merged_found :
    let s := run {} St.init (mergedRun [.expire ⟨0, 0⟩])
    asks s = 1 ∧ s.den 0 0 = some .rejected := by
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
      [.post 0 0, .fetchMail 0 0, .crash 0, .fetchMail 0 0, .exec 0 0, .report 0 0 true]
    ((s.mail 0).execd).count 0 = 0 ∧ (s.mail 0).alarm = [0] ∧ (s.mail 0).box = [] := by
  decide

theorem mail_aborted_ran :
    let s := run {} St.init
      [.post 0 0, .fetchMail 0 0, .exec 0 0, .crash 0, .fetchMail 0 0, .finish 0 0,
       .report 0 0 true]
    ((s.mail 0).execd).count 0 = 1 ∧ (s.mail 0).alarm = [0] ∧ (s.mail 0).box = [] := by
  decide

theorem mail_db_lost_not_rerun :
    let s := run { dbLoss := true } St.init
      [.post 0 0, .fetchMail 0 0, .exec 0 0, .finish 0 0, .loseMail 0 0, .crash 0,
       .fetchMail 0 0, .exec 0 0, .report 0 0 true]
    ((s.mail 0).execd).count 0 = 1 ∧ (s.mail 0).alarm = [0] ∧ (s.mail 0).box = [] := by
  decide

theorem mail_new_box_drops_results :
    let s := run {} St.init
      [.post 0 0, .fetchMail 0 0, .exec 0 0, .finish 0 0, .newBox 0, .report 0 0 true,
       .fetchMail 0 0]
    ((s.mail 0).execd).count 0 = 1 ∧ (s.mail 0).sdone = [] ∧ (s.mail 0).fin = [] ∧
      (s.mail 0).alarm = [] ∧ (s.mail 0).cgen = (s.mail 0).gen := by
  decide

end Upstream
