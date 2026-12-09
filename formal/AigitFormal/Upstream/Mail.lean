import AigitFormal.Upstream.MailInv

/-!
# (c) Mail: taken on both ends before it runs, at most once, never lost silently in one box

`aigit upstream at` puts an aigit command in a machine's mailbox on the server. The machine
fetches it; a mail it has not taken is first recorded as taken on disk and on the server
(`mail_take`), then run, then recorded as finished, then reported; once the server confirms
the report the client deletes its record (`down/mail.rs`, `local/mail.rs`). A mail fetched again
that was taken and is not running any more (the service was killed between the steps, or
`state.db` lost what it recorded and the server says `taken`) is not run again: it is recorded
as aborted and reported `aborted`; the server keeps it among its alarms. Each step is its own
action, so the service can be killed, and `state.db` can lose what it recorded (`Cfg.dbLoss`,
`loseMail`), between any two of them, any number of times; the answer to a report may be lost.

The server's mailbox can be replaced (`newBox`: the server's identity changed, its `mail.db` is
new, with a new `mail_box` id). The client finds out at its next call (`stale_mailbox`) and drops
what it kept for the old box, results not yet reported included: that is the design (a report
can no longer reach the old box). So the results are about one box: `cur` is what was posted to
the current box.

* `mail_at_most_once`: in every reachable state every mail has run at most once (across boxes).
* `mail_not_lost`: a mail of the current box is still in it, or done on the server, or among
  the server's alarms as aborted.
* `mail_aborted_started`: a mail the server holds as aborted was taken, is not recorded as
  finished on its machine and is not running there.
* `mail_aborted_stays`: while the box is not replaced, it stays among the alarms; and nothing
  ever makes it run afterwards.
* `mail_finished_ran`, `mail_done_ran`: a mail recorded as finished, or done on the server,
  ran exactly once.
* `mail_settles`: from any reachable state where the client knows the current box, if the
  service fetches, runs, records and reports a mail of the box, in this order, with any other
  actions in between but without being killed, losing `state.db` or the box being replaced
  from the fetch to the report (`Quiet`), the mail is out of the box for good and done or among
  the alarms, as long as the box is not replaced.
-/

set_option linter.unusedSimpArgs false

namespace Upstream

theorem mail_req {cfg : Cfg} {s : St} {a : Act} (ha : a.req = true) :
    (step cfg s a).mail = s.mail := (sameMains_step cfg s a ha).2.2.2.2.2.1

def InvM (s : St) : Prop := ∀ m, (s.mail m).Inv

theorem invM_step {cfg : Cfg} {s : St} (hs : InvM s) (a : Act) : InvM (step cfg s a) := by
  intro m'
  have keep : ∀ (f : MailSt → MailSt), (∀ x, x.Inv → (f x).Inv) → ∀ m,
      (upd s.mail m (f (s.mail m)) m').Inv := by
    intro f hf m; simp only [upd_apply]; split
    · subst_vars; exact hf _ (hs _)
    · exact hs _
  cases a with
  | post m k => exact keep _ (fun x h => MailSt.inv_post h k) m
  | newBox m => exact keep _ (fun x h => MailSt.inv_newBox h) m
  | fetchMail m k => exact keep _ (fun x h => MailSt.inv_fetch h k) m
  | exec m k => exact keep _ (fun x h => MailSt.inv_exec h k) m
  | finish m k => exact keep _ (fun x h => MailSt.inv_finish h k) m
  | report m k got => exact keep _ (fun x h => MailSt.inv_report h k got) m
  | crash m => exact keep _ (fun x h => MailSt.inv_crash h) m
  | loseMail m k =>
    simp only [step]; split
    · exact keep _ (fun x h => MailSt.inv_lose h k) m
    · exact hs m'
  | _ =>
    first
      | (rw [mail_req rfl]; exact hs m')
      | (simp only [step]; (repeat' split) <;> exact hs m')

theorem invM_reach {cfg : Cfg} {s : St} (h : Reach cfg s) : InvM s := by
  induction h with
  | init => intro m; exact MailSt.inv_init
  | step a _ ih => exact invM_step ih a

theorem count_le_one {l : List Nat} (h : l.Nodup) (k : Nat) : l.count k ≤ 1 := by
  rw [List.Nodup.count h]; split <;> omega

theorem mail_at_most_once {cfg : Cfg} {s : St} (hr : Reach cfg s) (m k : Nat) :
    (s.mail m).execd.count k ≤ 1 :=
  count_le_one ((invM_reach hr m).ex_nd) k

theorem mail_not_lost {cfg : Cfg} {s : St} (hr : Reach cfg s) {m k : Nat}
    (hp : k ∈ (s.mail m).cur) :
    k ∈ (s.mail m).box ∨ k ∈ (s.mail m).sdone ∨ k ∈ (s.mail m).alarm := by
  by_cases hb : k ∈ (s.mail m).box
  · exact Or.inl hb
  · exact Or.inr ((invM_reach hr m).gone k hp hb)

theorem mail_aborted_started {cfg : Cfg} {s : St} (hr : Reach cfg s) {m k : Nat}
    (h : k ∈ (s.mail m).alarm) :
    k ∈ (s.mail m).staken ∧ k ∉ (s.mail m).running ∧ k ∉ (s.mail m).ran ∧ k ∉ (s.mail m).fin :=
  (invM_reach hr m).alarm k h

theorem mail_finished_ran {cfg : Cfg} {s : St} (hr : Reach cfg s) {m k : Nat}
    (h : k ∈ (s.mail m).fin) : (s.mail m).execd.count k = 1 := by
  have hi := invM_reach hr m
  rw [List.Nodup.count hi.ex_nd]; simp [(hi.fin_x k h).2]

theorem mail_done_ran {cfg : Cfg} {s : St} (hr : Reach cfg s) {m k : Nat}
    (h : k ∈ (s.mail m).sdone) : (s.mail m).execd.count k = 1 := by
  have hi := invM_reach hr m
  rw [List.Nodup.count hi.ex_nd]; simp [hi.done k h]

/-- What a step does to one machine's mail: nothing, or one of the mail operations. -/
theorem mail_step (cfg : Cfg) (s : St) (a : Act) (m : Nat) :
    (step cfg s a).mail m = s.mail m ∨
    ∃ f : MailSt → MailSt, (step cfg s a).mail m = f (s.mail m) ∧
      ((∃ k, f = MailSt.post k ∧ a = .post m k) ∨ (f = MailSt.newBox ∧ a = .newBox m) ∨
       (∃ k, f = MailSt.fetch k ∧ a = .fetchMail m k) ∨ (∃ k, f = MailSt.exec k ∧ a = .exec m k) ∨
       (∃ k, f = MailSt.finish k ∧ a = .finish m k) ∨
       (∃ k got, f = MailSt.report k got ∧ a = .report m k got) ∨
       (f = MailSt.crash ∧ a = .crash m) ∨ (∃ k, f = MailSt.lose k ∧ a = .loseMail m k)) := by
  have up : ∀ (m' : Nat) (f : MailSt → MailSt), upd s.mail m' (f (s.mail m')) m = s.mail m ∨
      (m' = m ∧ upd s.mail m' (f (s.mail m')) m = f (s.mail m)) := by
    intro m' f; simp only [upd_apply]; split
    · subst_vars; exact Or.inr ⟨rfl, rfl⟩
    · exact Or.inl rfl
  cases a with
  | post m' k => rcases up m' (MailSt.post k) with h | ⟨rfl, h⟩
                 · exact Or.inl h
                 · exact Or.inr ⟨_, h, Or.inl ⟨k, rfl, rfl⟩⟩
  | newBox m' => rcases up m' MailSt.newBox with h | ⟨rfl, h⟩
                 · exact Or.inl h
                 · exact Or.inr ⟨_, h, Or.inr (Or.inl ⟨rfl, rfl⟩)⟩
  | fetchMail m' k => rcases up m' (MailSt.fetch k) with h | ⟨rfl, h⟩
                      · exact Or.inl h
                      · exact Or.inr ⟨_, h, Or.inr (Or.inr (Or.inl ⟨k, rfl, rfl⟩))⟩
  | exec m' k => rcases up m' (MailSt.exec k) with h | ⟨rfl, h⟩
                 · exact Or.inl h
                 · exact Or.inr ⟨_, h, Or.inr (Or.inr (Or.inr (Or.inl ⟨k, rfl, rfl⟩)))⟩
  | finish m' k => rcases up m' (MailSt.finish k) with h | ⟨rfl, h⟩
                   · exact Or.inl h
                   · exact Or.inr ⟨_, h, Or.inr (Or.inr (Or.inr (Or.inr (Or.inl ⟨k, rfl, rfl⟩))))⟩
  | report m' k got =>
    rcases up m' (MailSt.report k got) with h | ⟨rfl, h⟩
    · exact Or.inl h
    · exact Or.inr ⟨_, h, Or.inr (Or.inr (Or.inr (Or.inr (Or.inr (Or.inl ⟨k, got, rfl, rfl⟩)))))⟩
  | crash m' => rcases up m' MailSt.crash with h | ⟨rfl, h⟩
                · exact Or.inl h
                · exact Or.inr ⟨_, h, Or.inr (Or.inr (Or.inr (Or.inr (Or.inr (Or.inr (Or.inl ⟨rfl, rfl⟩))))))⟩
  | loseMail m' k =>
    simp only [step]; split
    · rcases up m' (MailSt.lose k) with h | ⟨rfl, h⟩
      · exact Or.inl h
      · exact Or.inr ⟨_, h, Or.inr (Or.inr (Or.inr (Or.inr (Or.inr (Or.inr (Or.inr ⟨k, rfl, rfl⟩))))))⟩
    · exact Or.inl rfl
  | _ =>
    left
    first
      | (rw [mail_req rfl])
      | (simp only [step] <;> (repeat' split) <;> rfl)

/-- One step that does not replace machine `m`'s box keeps a mail among its alarms and does not
run it; no step runs it. -/
theorem alarm_step {cfg : Cfg} {s : St} (hs : InvM s) (a : Act) {m k : Nat}
    (h : k ∈ (s.mail m).alarm) :
    (a ≠ .newBox m → k ∈ ((step cfg s a).mail m).alarm) ∧
      ((step cfg s a).mail m).execd.count k = (s.mail m).execd.count k := by
  have hnr : k ∉ (s.mail m).running := ((hs m).alarm k h).2.1
  rcases mail_step cfg s a m with he | ⟨f, he, hf⟩
  · rw [he]; exact ⟨fun _ => h, rfl⟩
  rw [he]
  rcases hf with ⟨k', rfl, rfl⟩ | ⟨rfl, rfl⟩ | ⟨k', rfl, rfl⟩ | ⟨k', rfl, rfl⟩ | ⟨k', rfl, rfl⟩ |
    ⟨k', got, rfl, rfl⟩ | ⟨rfl, rfl⟩ | ⟨k', rfl, rfl⟩
  · refine ⟨fun _ => ?_, ?_⟩ <;> unfold MailSt.post <;> split <;> simp [h]
  · exact ⟨fun hn => absurd rfl hn, by simp [MailSt.newBox]⟩
  · refine ⟨fun _ => ?_, ?_⟩ <;> unfold MailSt.fetch MailSt.stale <;> (repeat' split) <;> simp [h]
  · unfold MailSt.exec; split
    · next hk =>
      have hne : k' ≠ k := fun he => hnr (he ▸ hk)
      refine ⟨fun _ => by simp [h], ?_⟩
      simp [List.count_append, List.count_cons, hne]
    · exact ⟨fun _ => h, rfl⟩
  · refine ⟨fun _ => ?_, ?_⟩ <;> unfold MailSt.finish <;> split <;> simp [h]
  · refine ⟨fun _ => ?_, ?_⟩ <;>
      unfold MailSt.report MailSt.stale MailSt.srvDone MailSt.srvAbt MailSt.forget <;>
      (repeat' split) <;> simp [h]
  · exact ⟨fun _ => by simp [MailSt.crash, h], by simp [MailSt.crash]⟩
  · exact ⟨fun _ => by simp [MailSt.lose, MailSt.forget, h], by simp [MailSt.lose, MailSt.forget]⟩

theorem mail_aborted_stays {cfg : Cfg} {s : St} (hr : Reach cfg s) {m k : Nat}
    (h : k ∈ (s.mail m).alarm) : ∀ as : List Act, (∀ a ∈ as, a ≠ .newBox m) →
      k ∈ ((run cfg s as).mail m).alarm ∧
        ((run cfg s as).mail m).execd.count k = (s.mail m).execd.count k := by
  intro as
  induction as generalizing s with
  | nil => intro _; exact ⟨h, rfl⟩
  | cons a as ih =>
    intro hn
    have h1 := alarm_step (cfg := cfg) (invM_reach hr) a h
    have := ih (hr.step a) (h1.1 (hn a (by simp))) (fun b hb => hn b (by simp [hb]))
    exact ⟨this.1, this.2.trans h1.2⟩

end Upstream
