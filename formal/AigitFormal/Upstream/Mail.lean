import AigitFormal.Upstream.Model

/-!
# (c) Mail: recorded before it runs, at most once, never lost silently

`aigit upstream at` puts an aigit command in a machine's mailbox on the server. The machine
fetches it; a mail it has not started is first recorded as started (on disk), then run, then
recorded as finished, then reported (`down.rs` `mail`). A mail fetched again that was started
and is not running any more (the service was killed between the steps) is not run again: it is
recorded as aborted and reported `aborted`; the server keeps it among its alarms. Each step is
its own action, so the service can be killed between any two of them, any number of times.

* `mail_at_most_once`: in every reachable state every mail has run at most once.
* `mail_not_lost`: in every reachable state a posted mail is still in the mailbox, or finished
  on its machine, or among the server's alarms as aborted.
* `mail_aborted_started`: a mail the server holds as aborted was started and not recorded as
  finished on its machine, and is not running there.
* `mail_aborted_stays`: and nothing makes it run afterwards.
* `mail_finished_ran`: a mail recorded as finished ran exactly once.
* `mail_settles`: from any reachable state, once the service is not killed while it fetches,
  runs, records and reports a posted mail (`settle`), the mail is out of the mailbox and either
  finished or among the alarms.
-/

set_option linter.unusedSimpArgs false

namespace Upstream

namespace MailSt

structure Inv (s : MailSt) : Prop where
  run_t : ∀ k ∈ s.running, k ∈ s.taken
  ran_t : ∀ k ∈ s.ran, k ∈ s.taken
  fin_t : ∀ k ∈ s.fin, k ∈ s.taken
  abt_t : ∀ k ∈ s.abt, k ∈ s.taken
  ex_t  : ∀ k ∈ s.execd, k ∈ s.taken
  run_x : ∀ k ∈ s.running, k ∉ s.ran ∧ k ∉ s.fin ∧ k ∉ s.abt ∧ k ∉ s.execd
  ran_x : ∀ k ∈ s.ran, k ∉ s.fin ∧ k ∉ s.abt ∧ k ∈ s.execd
  fin_x : ∀ k ∈ s.fin, k ∉ s.abt ∧ k ∈ s.execd
  ex_nd : s.execd.Nodup
  alarm : ∀ k ∈ s.alarm, k ∈ s.abt
  box   : ∀ k ∈ s.box, k ∈ s.posted
  gone  : ∀ k ∈ s.posted, k ∉ s.box → k ∈ s.fin ∨ k ∈ s.alarm

theorem inv_init : Inv init := by
  constructor <;> simp [init]

macro "mail_tac" h:ident : tactic => `(tactic| (
  obtain ⟨_, _, _, _, _, _, _, _, _, _, _, _⟩ := $h
  constructor
  all_goals (try simp_all [List.mem_filter, List.nodup_append, or_imp])
  all_goals (repeat' (first | apply And.intro | intro))
  all_goals (try subst_vars)
  all_goals (try simp_all)))

theorem inv_post {s : MailSt} (h : Inv s) (k : Nat) : Inv (s.post k) := by
  unfold post; split
  · exact h
  · mail_tac h

theorem inv_fetch {s : MailSt} (h : Inv s) (k : Nat) : Inv (s.fetch k) := by
  unfold fetch; split
  · split
    · exact h
    · split
      · mail_tac h
      · mail_tac h
  · exact h

theorem inv_exec {s : MailSt} (h : Inv s) (k : Nat) : Inv (s.exec k) := by
  unfold exec; split
  · mail_tac h
  · exact h

theorem inv_finish {s : MailSt} (h : Inv s) (k : Nat) : Inv (s.finish k) := by
  unfold finish; split
  · mail_tac h
    rename_i k0 hp hb
    rcases (‹∀ (k : Nat), k ∈ s.posted → ¬k ∈ s.box → k ∈ s.fin ∨ k ∈ s.alarm› k0 hp hb) with h | h <;> simp [h]
  · exact h

theorem inv_report {s : MailSt} (h : Inv s) (k : Nat) : Inv (s.report k) := by
  unfold report; split
  · mail_tac h
    all_goals (rename_i k0 hp hb; by_cases hk : k0 ∈ s.box)
    all_goals (first | (have := hb hk; subst this; simp_all) | (rcases (‹∀ (k : Nat), k ∈ s.posted → ¬k ∈ s.box → k ∈ s.fin ∨ k ∈ s.alarm› k0 hp hk) with h | h <;> simp [h]))
  · split
    · mail_tac h
      all_goals (rename_i k0 hp hb; by_cases hk : k0 ∈ s.box)
      all_goals (first | (have := hb hk; subst this; simp_all) | (rcases (‹∀ (k : Nat), k ∈ s.posted → ¬k ∈ s.box → k ∈ s.fin ∨ k ∈ s.alarm› k0 hp hk) with h | h <;> simp [h]))
    · exact h

theorem inv_crash {s : MailSt} (h : Inv s) : Inv s.crash := by
  unfold crash; mail_tac h

end MailSt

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
  | fetchMail m k => exact keep _ (fun x h => MailSt.inv_fetch h k) m
  | exec m k => exact keep _ (fun x h => MailSt.inv_exec h k) m
  | finish m k => exact keep _ (fun x h => MailSt.inv_finish h k) m
  | report m k => exact keep _ (fun x h => MailSt.inv_report h k) m
  | crash m => exact keep _ (fun x h => MailSt.inv_crash h) m
  | _ => simp only [step]; (repeat' split) <;> exact hs m'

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
    (hp : k ∈ (s.mail m).posted) :
    k ∈ (s.mail m).box ∨ k ∈ (s.mail m).fin ∨ k ∈ (s.mail m).alarm := by
  by_cases hb : k ∈ (s.mail m).box
  · exact Or.inl hb
  · exact Or.inr ((invM_reach hr m).gone k hp hb)

theorem mail_aborted_started {cfg : Cfg} {s : St} (hr : Reach cfg s) {m k : Nat}
    (h : k ∈ (s.mail m).alarm) :
    k ∈ (s.mail m).taken ∧ k ∉ (s.mail m).fin ∧ k ∉ (s.mail m).running ∧ k ∉ (s.mail m).ran := by
  have hi := invM_reach hr m
  have ha := hi.alarm k h
  refine ⟨hi.abt_t k ha, fun hf => (hi.fin_x k hf).1 ha, fun hn => ?_, fun hn => ?_⟩
  · exact (hi.run_x k hn).2.2.1 ha
  · exact (hi.ran_x k hn).2.1 ha

theorem mail_finished_ran {cfg : Cfg} {s : St} (hr : Reach cfg s) {m k : Nat}
    (h : k ∈ (s.mail m).fin) : (s.mail m).execd.count k = 1 := by
  have hi := invM_reach hr m
  rw [List.Nodup.count hi.ex_nd]; simp [(hi.fin_x k h).2]

/-- The steps of one machine's mail. -/
inductive MailStep : (MailSt → MailSt) → Prop
  | post (k : Nat) : MailStep (MailSt.post k)
  | fetch (k : Nat) : MailStep (MailSt.fetch k)
  | exec (k : Nat) : MailStep (MailSt.exec k)
  | finish (k : Nat) : MailStep (MailSt.finish k)
  | report (k : Nat) : MailStep (MailSt.report k)
  | crash : MailStep MailSt.crash

/-- On one machine: every mail step keeps an aborted mail aborted and does not run it. -/
theorem MailSt.abt_keep {s : MailSt} (hs : s.Inv) {k : Nat} (h : k ∈ s.abt) {f : MailSt → MailSt}
    (hf : MailStep f) : k ∈ (f s).abt ∧ (f s).execd.count k = s.execd.count k := by
  have hnr : k ∉ s.running := fun hn => (hs.run_x k hn).2.2.1 h
  cases hf <;>
    simp only [MailSt.post, MailSt.fetch, MailSt.exec, MailSt.finish, MailSt.report,
      MailSt.crash] <;> (repeat' split) <;> simp_all [List.count_append]
  all_goals (simp [List.count_cons]; intro he; subst he; simp_all)

theorem abt_step {cfg : Cfg} {s : St} (hs : InvM s) (a : Act) {m k : Nat}
    (h : k ∈ (s.mail m).abt) :
    k ∈ ((step cfg s a).mail m).abt ∧
      ((step cfg s a).mail m).execd.count k = (s.mail m).execd.count k := by
  have keep : ∀ (f : MailSt → MailSt) m', MailStep f →
      k ∈ (upd s.mail m' (f (s.mail m')) m).abt ∧
        (upd s.mail m' (f (s.mail m')) m).execd.count k = (s.mail m).execd.count k := by
    intro f m' hf; simp only [upd_apply]; split
    · subst_vars; exact MailSt.abt_keep (hs _) h hf
    · exact ⟨h, rfl⟩
  cases a with
  | post m' k' => exact keep _ m' (.post k')
  | fetchMail m' k' => exact keep _ m' (.fetch k')
  | exec m' k' => exact keep _ m' (.exec k')
  | finish m' k' => exact keep _ m' (.finish k')
  | report m' k' => exact keep _ m' (.report k')
  | crash m' => exact keep _ m' .crash
  | _ => simp only [step]; (repeat' split) <;> simp [h]

theorem mail_aborted_stays {cfg : Cfg} {s : St} (hr : Reach cfg s) {m k : Nat}
    (h : k ∈ (s.mail m).abt) : ∀ as : List Act,
      k ∈ ((run cfg s as).mail m).abt ∧
        ((run cfg s as).mail m).execd.count k = (s.mail m).execd.count k := by
  intro as
  induction as generalizing s with
  | nil => exact ⟨h, rfl⟩
  | cons a as ih =>
    have h1 := abt_step (cfg := cfg) (invM_reach hr) a h
    have := ih (hr.step a) h1.1
    exact ⟨this.1, this.2.trans h1.2⟩

/-- Fetch, run, record, report: the service's whole handling of one mail, not killed. -/
def settle (m k : Nat) : List Act := [.fetchMail m k, .exec m k, .finish m k, .report m k]

theorem MailSt.fetch_eq (s : MailSt) (k : Nat) :
    (s.fetch k).box = s.box ∧ (s.fetch k).posted = s.posted := by
  unfold MailSt.fetch; (repeat' split) <;> simp

theorem MailSt.exec_eq (s : MailSt) (k : Nat) :
    (s.exec k).box = s.box ∧ (s.exec k).posted = s.posted := by
  unfold MailSt.exec; (repeat' split) <;> simp

theorem MailSt.finish_eq (s : MailSt) (k : Nat) :
    (s.finish k).box = s.box ∧ (s.finish k).posted = s.posted := by
  unfold MailSt.finish; (repeat' split) <;> simp

theorem MailSt.report_posted (s : MailSt) (k : Nat) : (s.report k).posted = s.posted := by
  unfold MailSt.report; (repeat' split) <;> simp

theorem MailSt.settle (s : MailSt) (k : Nat) :
    let s' := (((s.fetch k).exec k).finish k).report k
    k ∉ s'.box ∧ s'.posted = s.posted := by
  intro s'
  refine ⟨?_, by simp only [s', MailSt.report_posted, (MailSt.finish_eq _ _).2,
    (MailSt.exec_eq _ _).2, (MailSt.fetch_eq _ _).2]⟩
  by_cases hb : k ∈ s.box
  · have e1 : k ∈ (s.fetch k).running ∨ k ∈ (s.fetch k).ran ∨ k ∈ (s.fetch k).fin ∨
        k ∈ (s.fetch k).abt := by
      unfold MailSt.fetch; simp only [hb, ite_true]; split
      · assumption
      · split <;> simp
    have e2 : k ∈ ((s.fetch k).exec k).ran ∨ k ∈ ((s.fetch k).exec k).fin ∨
        k ∈ ((s.fetch k).exec k).abt := by
      unfold MailSt.exec; split
      · simp
      · next hn =>
        rcases e1 with h | h | h | h <;> simp_all
    have e3 : k ∈ (((s.fetch k).exec k).finish k).fin ∨ k ∈ (((s.fetch k).exec k).finish k).abt := by
      unfold MailSt.finish; split
      · simp
      · next hn =>
        rcases e2 with h | h | h <;> simp_all
    simp only [s']; unfold MailSt.report; split
    · simp
    · split
      · simp
      · next h1 h2 => exact absurd (e3.resolve_left h1) h2
  · have : (((s.fetch k).exec k).finish k).box = s.box := by
      simp only [(MailSt.finish_eq _ _).1, (MailSt.exec_eq _ _).1, (MailSt.fetch_eq _ _).1]
    simp only [s']; unfold MailSt.report; (repeat' split) <;> simp [this, hb]

theorem mail_settles {cfg : Cfg} {s : St} (hr : Reach cfg s) {m k : Nat}
    (hp : k ∈ (s.mail m).posted) :
    let s' := run cfg s (settle m k)
    k ∉ (s'.mail m).box ∧ (k ∈ (s'.mail m).fin ∨ k ∈ (s'.mail m).alarm) := by
  intro s'
  have he : s'.mail m = ((((s.mail m).fetch k).exec k).finish k).report k := by
    simp [s', run, settle, step, upd_apply]
  have ⟨hb, hpost⟩ := MailSt.settle (s.mail m) k
  rw [he]
  have hi := invM_reach (hr.run (settle m k)) m
  rw [show s'.mail m = _ from he] at hi
  exact ⟨hb, hi.gone k (hpost ▸ hp) hb⟩

end Upstream
