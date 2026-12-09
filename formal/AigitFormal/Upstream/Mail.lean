import AigitFormal.Upstream.Model

/-!
# (c) Mail: taken on both ends before it runs, at most once, never lost silently

`aigit upstream at` puts an aigit command in a machine's mailbox on the server. The machine
fetches it; a mail it has not taken is first recorded as taken on disk and on the server
(`mail_take`), then run, then recorded as finished, then reported (`down/mail.rs`). A mail
fetched again that was taken and is not running any more (the service was killed between the
steps, or `state.db` lost what it recorded and the server says `taken`) is not run again: it
is recorded as aborted and reported `aborted`; the server keeps it among its alarms. Each step
is its own action, so the service can be killed, and `state.db` can lose what it recorded
(`Cfg.dbLoss`, `loseMail`), between any two of them, any number of times. None of the results
needs `Cfg.dbLoss` off.

* `mail_at_most_once`: in every reachable state every mail has run at most once.
* `mail_not_lost`: in every reachable state a posted mail is still in the mailbox, or done on
  the server, or among the server's alarms as aborted.
* `mail_aborted_started`: a mail the server holds as aborted was taken, is not recorded as
  finished on its machine and is not running there.
* `mail_aborted_stays`: it stays among the alarms and nothing makes it run afterwards.
* `mail_finished_ran`, `mail_done_ran`: a mail recorded as finished, or done on the server,
  ran exactly once.
* `mail_settles`: from any reachable state, if the service fetches, runs, records and reports
  a posted mail, in this order, with any other actions in between but without being killed or
  losing `state.db` from the fetch to the report (`Quiet`), the mail is out of the mailbox for
  good and done or among the alarms, whatever happens afterwards.
-/

set_option linter.unusedSimpArgs false

namespace Upstream

theorem mem_filt {a : Nat} {l : List Nat} {p : Nat → Bool} (h : a ∈ l.filter p) : a ∈ l :=
  (List.mem_filter.1 h).1

namespace MailSt

structure Inv (s : MailSt) : Prop where
  run_s : ∀ k ∈ s.running, k ∈ s.staken
  ran_s : ∀ k ∈ s.ran, k ∈ s.staken
  tk_s  : ∀ k ∈ s.taken, k ∈ s.staken
  abt_s : ∀ k ∈ s.abt, k ∈ s.staken
  ex_s  : ∀ k ∈ s.execd, k ∈ s.staken
  run_x : ∀ k ∈ s.running, k ∉ s.ran ∧ k ∉ s.fin ∧ k ∉ s.abt ∧ k ∉ s.execd
  ran_x : ∀ k ∈ s.ran, k ∉ s.fin ∧ k ∉ s.abt ∧ k ∈ s.execd
  fin_x : ∀ k ∈ s.fin, k ∉ s.abt ∧ k ∈ s.execd
  ex_nd : s.execd.Nodup
  alarm : ∀ k ∈ s.alarm, k ∈ s.staken ∧ k ∉ s.running ∧ k ∉ s.ran ∧ k ∉ s.fin
  done  : ∀ k ∈ s.sdone, k ∈ s.execd
  box   : ∀ k ∈ s.box, k ∈ s.posted
  gone  : ∀ k ∈ s.posted, k ∉ s.box → k ∈ s.sdone ∨ k ∈ s.alarm

theorem inv_init : Inv init := by
  constructor <;> simp [init]

theorem inv_post {s : MailSt} (h : Inv s) (k : Nat) : Inv (s.post k) := by
  unfold post; split
  · exact h
  · next hk =>
    refine { h with box := fun k' hk' => ?_, gone := fun k' hp hb => ?_ }
    · simp only [List.mem_append, List.mem_singleton] at hk' ⊢
      rcases hk' with hk' | rfl
      · exact Or.inl (h.box _ hk')
      · exact Or.inr rfl
    · simp only [List.mem_append, List.mem_singleton, not_or] at hp hb
      rcases hp with hp | rfl
      · exact h.gone _ hp hb.1
      · exact absurd rfl hb.2

theorem inv_fetch {s : MailSt} (h : Inv s) (k : Nat) : Inv (s.fetch k) := by
  unfold fetch; split
  · split
    · exact h
    · next hn =>
      simp only [not_or] at hn
      obtain ⟨hn1, hn2, hn3, hn4⟩ := hn
      split
      · next ht =>
        have hs : k ∈ s.staken := ht.elim (h.tk_s k) id
        refine { h with abt_s := fun k' hk' => ?_, run_x := fun k' hk' => ?_,
                        ran_x := fun k' hk' => ?_, fin_x := fun k' hk' => ?_ }
        · simp only [List.mem_append, List.mem_singleton] at hk'
          rcases hk' with hk' | rfl
          · exact h.abt_s _ hk'
          · exact hs
        · have hne : k' ≠ k := fun he => hn1 (he ▸ hk')
          have := h.run_x k' hk'; simp_all
        · have hne : k' ≠ k := fun he => hn2 (he ▸ hk')
          have := h.ran_x k' hk'; simp_all
        · have hne : k' ≠ k := fun he => hn3 (he ▸ hk')
          have := h.fin_x k' hk'; simp_all
      · next ht =>
        simp only [not_or] at ht
        obtain ⟨_, hs⟩ := ht
        have nr : k ∉ s.ran := fun hk => hs (h.ran_s k hk)
        have ne : k ∉ s.execd := fun hk => hs (h.ex_s k hk)
        have nf : k ∉ s.fin := fun hk => ne (h.fin_x k hk).2
        have na : k ∉ s.abt := fun hk => hs (h.abt_s k hk)
        refine { h with run_s := fun k' hk' => ?_, ran_s := fun k' hk' => ?_,
                        tk_s := fun k' hk' => ?_, abt_s := fun k' hk' => ?_,
                        ex_s := fun k' hk' => ?_, run_x := fun k' hk' => ?_,
                        alarm := fun k' hk' => ?_ }
        · simp only [List.mem_append, List.mem_singleton] at hk' ⊢
          rcases hk' with hk' | rfl
          · exact Or.inl (h.run_s _ hk')
          · exact Or.inr rfl
        · exact List.mem_append_left _ (h.ran_s _ hk')
        · simp only [List.mem_append, List.mem_singleton] at hk' ⊢
          rcases hk' with hk' | rfl
          · exact Or.inl (h.tk_s _ hk')
          · exact Or.inr rfl
        · exact List.mem_append_left _ (h.abt_s _ hk')
        · exact List.mem_append_left _ (h.ex_s _ hk')
        · simp only [List.mem_append, List.mem_singleton] at hk'
          rcases hk' with hk' | rfl
          · exact h.run_x _ hk'
          · exact ⟨nr, nf, na, ne⟩
        · obtain ⟨a1, a2, a3, a4⟩ := h.alarm k' hk'
          have hne : k' ≠ k := fun he => hs (he ▸ a1)
          refine ⟨List.mem_append_left _ a1, ?_, a3, a4⟩
          simp only [List.mem_append, List.mem_singleton, not_or]; exact ⟨a2, hne⟩
  · exact h

theorem inv_exec {s : MailSt} (h : Inv s) (k : Nat) : Inv (s.exec k) := by
  unfold exec; split
  · next hk =>
    obtain ⟨r1, r2, r3, r4⟩ := h.run_x k hk
    refine { h with run_s := fun k' hk' => ?_, ran_s := fun k' hk' => ?_,
                    ex_s := fun k' hk' => ?_, run_x := fun k' hk' => ?_,
                    ran_x := fun k' hk' => ?_, fin_x := fun k' hk' => ?_, ex_nd := ?_,
                    alarm := fun k' hk' => ?_, done := fun k' hk' => ?_ }
    · exact h.run_s _ (mem_filt hk')
    · simp only [List.mem_append, List.mem_singleton] at hk'
      rcases hk' with hk' | rfl
      · exact h.ran_s _ hk'
      · exact h.run_s _ hk
    · simp only [List.mem_append, List.mem_singleton] at hk'
      rcases hk' with hk' | rfl
      · exact h.ex_s _ hk'
      · exact h.run_s _ hk
    · simp only [List.mem_filter, decide_eq_true_eq] at hk'
      have := h.run_x k' hk'.1
      simp only [List.mem_append, List.mem_singleton, not_or]
      exact ⟨⟨this.1, hk'.2⟩, this.2.1, this.2.2.1, this.2.2.2, hk'.2⟩
    · simp only [List.mem_append, List.mem_singleton] at hk' ⊢
      rcases hk' with hk' | rfl
      · have := h.ran_x k' hk'; exact ⟨this.1, this.2.1, Or.inl this.2.2⟩
      · exact ⟨r2, r3, Or.inr rfl⟩
    · have := h.fin_x k' hk'; exact ⟨this.1, List.mem_append_left _ this.2⟩
    · rw [List.nodup_append]
      exact ⟨h.ex_nd, by simp, by intro a ha b hb; simp at hb; subst hb; intro he; subst he; exact r4 ha⟩
    · obtain ⟨a1, a2, a3, a4⟩ := h.alarm k' hk'
      have hne : k' ≠ k := fun he => a2 (he ▸ hk)
      refine ⟨a1, fun hm => a2 (mem_filt hm), ?_, a4⟩
      simp only [List.mem_append, List.mem_singleton, not_or]; exact ⟨a3, hne⟩
    · exact List.mem_append_left _ (h.done _ hk')
  · exact h

theorem inv_finish {s : MailSt} (h : Inv s) (k : Nat) : Inv (s.finish k) := by
  unfold finish; split
  · next hk =>
    obtain ⟨r1, r2, r3⟩ := h.ran_x k hk
    refine { h with ran_s := fun k' hk' => ?_, run_x := fun k' hk' => ?_,
                    ran_x := fun k' hk' => ?_, fin_x := fun k' hk' => ?_,
                    alarm := fun k' hk' => ?_ }
    · exact h.ran_s _ (mem_filt hk')
    · have := h.run_x k' hk'
      have hne : k' ≠ k := fun he => this.1 (he ▸ hk)
      simp only [List.mem_filter, List.mem_append, List.mem_singleton, not_or, not_and,
        decide_eq_true_eq]
      exact ⟨fun h1 => absurd h1 this.1, ⟨this.2.1, hne⟩, this.2.2.1, this.2.2.2⟩
    · simp only [List.mem_filter, decide_eq_true_eq] at hk'
      have := h.ran_x k' hk'.1
      simp only [List.mem_append, List.mem_singleton, not_or]
      exact ⟨⟨this.1, hk'.2⟩, this.2.1, this.2.2⟩
    · simp only [List.mem_append, List.mem_singleton] at hk'
      rcases hk' with hk' | rfl
      · exact h.fin_x _ hk'
      · exact ⟨r2, r3⟩
    · obtain ⟨a1, a2, a3, a4⟩ := h.alarm k' hk'
      have hne : k' ≠ k := fun he => a3 (he ▸ hk)
      refine ⟨a1, a2, fun hm => a3 (mem_filt hm), ?_⟩
      simp only [List.mem_append, List.mem_singleton, not_or]; exact ⟨a4, hne⟩
  · exact h

theorem inv_report {s : MailSt} (h : Inv s) (k : Nat) : Inv (s.report k) := by
  unfold report; split
  · next hk =>
    refine { h with done := fun k' hk' => ?_, box := fun k' hk' => ?_,
                    gone := fun k' hp hb => ?_ }
    · simp only [List.mem_append, List.mem_singleton] at hk'
      rcases hk' with hk' | rfl
      · exact h.done _ hk'
      · exact (h.fin_x _ hk).2
    · exact h.box _ (mem_filt hk')
    · simp only [List.mem_filter, not_and, decide_eq_true_eq] at hb
      simp only [List.mem_append, List.mem_singleton]
      by_cases hb' : k' ∈ s.box
      · exact Or.inl (Or.inr (Classical.not_not.mp (hb hb')))
      · rcases h.gone k' hp hb' with h1 | h1
        · exact Or.inl (Or.inl h1)
        · exact Or.inr h1
  · split
    · next hf ha =>
      refine { h with alarm := fun k' hk' => ?_, box := fun k' hk' => ?_,
                      gone := fun k' hp hb => ?_ }
      · simp only [List.mem_append, List.mem_singleton] at hk'
        rcases hk' with hk' | rfl
        · exact h.alarm _ hk'
        · exact ⟨h.abt_s _ ha, fun hr => (h.run_x _ hr).2.2.1 ha,
            fun hr => (h.ran_x _ hr).2.1 ha, hf⟩
      · exact h.box _ (mem_filt hk')
      · simp only [List.mem_filter, not_and, decide_eq_true_eq] at hb
        simp only [List.mem_append, List.mem_singleton]
        by_cases hb' : k' ∈ s.box
        · exact Or.inr (Or.inr (Classical.not_not.mp (hb hb')))
        · rcases h.gone k' hp hb' with h1 | h1
          · exact Or.inl h1
          · exact Or.inr (Or.inl h1)
    · exact h

theorem inv_crash {s : MailSt} (h : Inv s) : Inv s.crash := by
  unfold crash
  exact { h with run_s := by simp, ran_s := by simp, run_x := by simp, ran_x := by simp,
                 alarm := fun k hk => ⟨(h.alarm k hk).1, by simp, by simp, (h.alarm k hk).2.2.2⟩ }

theorem inv_lose {s : MailSt} (h : Inv s) (k : Nat) : Inv (s.lose k) := by
  unfold lose
  refine { h with tk_s := fun k' hk' => h.tk_s _ (mem_filt hk'),
                  abt_s := fun k' hk' => h.abt_s _ (mem_filt hk'),
                  run_x := fun k' hk' => ?_, ran_x := fun k' hk' => ?_,
                  fin_x := fun k' hk' => ?_, alarm := fun k' hk' => ?_ }
  · have := h.run_x k' hk'
    exact ⟨this.1, fun hm => this.2.1 (mem_filt hm),
      fun hm => this.2.2.1 (mem_filt hm), this.2.2.2⟩
  · have := h.ran_x k' hk'
    exact ⟨fun hm => this.1 (mem_filt hm),
      fun hm => this.2.1 (mem_filt hm), this.2.2⟩
  · have := h.fin_x k' (mem_filt hk')
    exact ⟨fun hm => this.1 (mem_filt hm), this.2⟩
  · have := h.alarm k' hk'
    exact ⟨this.1, this.2.1, this.2.2.1, fun hm => this.2.2.2 (mem_filt hm)⟩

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
  | loseMail m k =>
    simp only [step]; split
    · exact keep _ (fun x h => MailSt.inv_lose h k) m
    · exact hs m'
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

/-- One step keeps a mail among the alarms and does not run it. -/
theorem alarm_step {cfg : Cfg} {s : St} (hs : InvM s) (a : Act) {m k : Nat}
    (h : k ∈ (s.mail m).alarm) :
    k ∈ ((step cfg s a).mail m).alarm ∧
      ((step cfg s a).mail m).execd.count k = (s.mail m).execd.count k := by
  have hnr : k ∉ (s.mail m).running := ((hs m).alarm k h).2.1
  have keep : ∀ (f : MailSt → MailSt) m',
      (∀ x : MailSt, k ∈ x.alarm → k ∉ x.running → k ∈ (f x).alarm ∧ (f x).execd.count k = x.execd.count k) →
      k ∈ (upd s.mail m' (f (s.mail m')) m).alarm ∧
        (upd s.mail m' (f (s.mail m')) m).execd.count k = (s.mail m).execd.count k := by
    intro f m' hf; simp only [upd_apply]; split
    · subst_vars; exact hf _ h hnr
    · exact ⟨h, rfl⟩
  cases a with
  | post m' k' => exact keep _ m' (fun x h1 _ => by unfold MailSt.post; split <;> simp [h1])
  | fetchMail m' k' =>
    exact keep _ m' (fun x h1 _ => by unfold MailSt.fetch; (repeat' split) <;> simp [h1])
  | exec m' k' =>
    exact keep _ m' (fun x h1 h2 => by
      unfold MailSt.exec; split
      · next hk =>
        have hne : k' ≠ k := fun he => h2 (he ▸ hk)
        refine ⟨by simp [h1], ?_⟩
        simp [List.count_append, List.count_cons, hne]
      · simp [h1])
  | finish m' k' => exact keep _ m' (fun x h1 _ => by unfold MailSt.finish; split <;> simp [h1])
  | report m' k' => exact keep _ m' (fun x h1 _ => by unfold MailSt.report; (repeat' split) <;> simp [h1])
  | crash m' => exact keep _ m' (fun x h1 _ => by simp [MailSt.crash, h1])
  | loseMail m' k' =>
    simp only [step]; split
    · exact keep _ m' (fun x h1 _ => by simp [MailSt.lose, h1])
    · exact ⟨h, rfl⟩
  | _ => simp only [step]; (repeat' split) <;> simp [h]

theorem mail_aborted_stays {cfg : Cfg} {s : St} (hr : Reach cfg s) {m k : Nat}
    (h : k ∈ (s.mail m).alarm) : ∀ as : List Act,
      k ∈ ((run cfg s as).mail m).alarm ∧
        ((run cfg s as).mail m).execd.count k = (s.mail m).execd.count k := by
  intro as
  induction as generalizing s with
  | nil => exact ⟨h, rfl⟩
  | cons a as ih =>
    have h1 := alarm_step (cfg := cfg) (invM_reach hr) a h
    have := ih (hr.step a) h1.1
    exact ⟨this.1, this.2.trans h1.2⟩

/-- How far mail `k` has got: started (`0`), run (`1`), recorded (`2`), out of the box (`3`). -/
def MailSt.Lv (k : Nat) (s : MailSt) : Nat → Prop
  | 0 => k ∈ s.posted ∧ (k ∈ s.running ∨ k ∈ s.ran ∨ k ∈ s.fin ∨ k ∈ s.abt ∨ k ∉ s.box)
  | 1 => k ∈ s.posted ∧ (k ∈ s.ran ∨ k ∈ s.fin ∨ k ∈ s.abt ∨ k ∉ s.box)
  | 2 => k ∈ s.posted ∧ (k ∈ s.fin ∨ k ∈ s.abt ∨ k ∉ s.box)
  | _ => k ∈ s.posted ∧ k ∉ s.box

/-- Neither killing machine `m`'s service nor losing its `state.db`. -/
def Quiet (m : Nat) (a : Act) : Prop := a ≠ .crash m ∧ ∀ k, a ≠ .loseMail m k

theorem MailSt.Lv.posted {s : MailSt} {k n : Nat} (h : s.Lv k n) : k ∈ s.posted := by
  match n, h with
  | 0, h => exact h.1
  | 1, h => exact h.1
  | 2, h => exact h.1
  | _ + 3, h => exact h.1

theorem MailSt.lv_post {s : MailSt} {k n : Nat} (k' : Nat) (h : s.Lv k n) : (s.post k').Lv k n := by
  unfold post; split
  · exact h
  · next hk' =>
    have hne : k ≠ k' := fun he => hk' (he ▸ h.posted)
    have hb : k ∈ s.box ++ [k'] ↔ k ∈ s.box := by simp [hne]
    match n, h with
    | 0, ⟨hp, h⟩ => exact ⟨by simp [hp], by rw [hb]; exact h⟩
    | 1, ⟨hp, h⟩ => exact ⟨by simp [hp], by rw [hb]; exact h⟩
    | 2, ⟨hp, h⟩ => exact ⟨by simp [hp], by rw [hb]; exact h⟩
    | _ + 3, ⟨hp, h⟩ => exact ⟨by simp [hp], by rw [hb]; exact h⟩

theorem MailSt.lv_fetch {s : MailSt} {k n : Nat} (k' : Nat) (h : s.Lv k n) : (s.fetch k').Lv k n := by
  unfold fetch
  repeat' split
  all_goals first
    | exact h
    | (match n, h with
       | 0, ⟨hp, h⟩ => exact ⟨hp, by simp only [List.mem_append, List.mem_singleton]; rcases h with h | h <;> (try rcases h with h | h) <;> (try rcases h with h | h) <;> (try rcases h with h | h) <;> simp [h]⟩
       | 1, ⟨hp, h⟩ => exact ⟨hp, by simp only [List.mem_append, List.mem_singleton]; rcases h with h | h <;> (try rcases h with h | h) <;> (try rcases h with h | h) <;> (try rcases h with h | h) <;> simp [h]⟩
       | 2, ⟨hp, h⟩ => exact ⟨hp, by simp only [List.mem_append, List.mem_singleton]; rcases h with h | h <;> (try rcases h with h | h) <;> (try rcases h with h | h) <;> (try rcases h with h | h) <;> simp [h]⟩
       | _ + 3, ⟨hp, h⟩ => exact ⟨hp, h⟩)

theorem MailSt.lv_exec {s : MailSt} {k n : Nat} (k' : Nat) (h : s.Lv k n) : (s.exec k').Lv k n := by
  unfold exec; split
  · match n, h with
    | 0, ⟨hp, h⟩ =>
      refine ⟨hp, ?_⟩; simp only [List.mem_filter, List.mem_append, List.mem_singleton]
      by_cases he : k = k' <;> simp_all
    | 1, ⟨hp, h⟩ => exact ⟨hp, by simp only [List.mem_append, List.mem_singleton]; rcases h with h | h <;> (try rcases h with h | h) <;> (try rcases h with h | h) <;> (try rcases h with h | h) <;> simp [h]⟩
    | 2, ⟨hp, h⟩ => exact ⟨hp, h⟩
    | _ + 3, ⟨hp, h⟩ => exact ⟨hp, h⟩
  · exact h

theorem MailSt.lv_finish {s : MailSt} {k n : Nat} (k' : Nat) (h : s.Lv k n) :
    (s.finish k').Lv k n := by
  unfold finish; split
  · match n, h with
    | 0, ⟨hp, h⟩ =>
      refine ⟨hp, ?_⟩; simp only [List.mem_filter, List.mem_append, List.mem_singleton]
      by_cases he : k = k' <;> simp_all
    | 1, ⟨hp, h⟩ =>
      refine ⟨hp, ?_⟩; simp only [List.mem_filter, List.mem_append, List.mem_singleton]
      by_cases he : k = k' <;> simp_all
    | 2, ⟨hp, h⟩ => exact ⟨hp, by simp only [List.mem_append, List.mem_singleton]; rcases h with h | h <;> (try rcases h with h | h) <;> (try rcases h with h | h) <;> (try rcases h with h | h) <;> simp [h]⟩
    | _ + 3, ⟨hp, h⟩ => exact ⟨hp, h⟩
  · exact h

theorem MailSt.lv_report {s : MailSt} {k n : Nat} (k' : Nat) (h : s.Lv k n) :
    (s.report k').Lv k n := by
  unfold report
  repeat' split
  all_goals first
    | exact h
    | (match n, h with
       | 0, ⟨hp, h⟩ =>
         refine ⟨hp, ?_⟩; simp only [List.mem_filter]; by_cases he : k = k' <;> simp_all
       | 1, ⟨hp, h⟩ =>
         refine ⟨hp, ?_⟩; simp only [List.mem_filter]; by_cases he : k = k' <;> simp_all
       | 2, ⟨hp, h⟩ =>
         refine ⟨hp, ?_⟩; simp only [List.mem_filter]; by_cases he : k = k' <;> simp_all
       | _ + 3, ⟨hp, h⟩ => exact ⟨hp, by simp only [List.mem_filter]; simp_all⟩)

theorem lv_step {cfg : Cfg} {s : St} {m k n : Nat} (a : Act) (hq : Quiet m a)
    (h : (s.mail m).Lv k n) : ((step cfg s a).mail m).Lv k n := by
  have keep : ∀ (f : MailSt → MailSt) m', (∀ x : MailSt, x.Lv k n → (f x).Lv k n) →
      (upd s.mail m' (f (s.mail m')) m).Lv k n := by
    intro f m' hf; simp only [upd_apply]; split
    · subst_vars; exact hf _ h
    · exact h
  cases a with
  | post m' k' => exact keep _ m' (fun x hx => MailSt.lv_post k' hx)
  | fetchMail m' k' => exact keep _ m' (fun x hx => MailSt.lv_fetch k' hx)
  | exec m' k' => exact keep _ m' (fun x hx => MailSt.lv_exec k' hx)
  | finish m' k' => exact keep _ m' (fun x hx => MailSt.lv_finish k' hx)
  | report m' k' => exact keep _ m' (fun x hx => MailSt.lv_report k' hx)
  | crash m' =>
    simp only [step, upd_apply]; split
    · subst_vars; exact absurd rfl hq.1
    · exact h
  | loseMail m' k' =>
    simp only [step]; split
    · simp only [upd_apply]; split
      · subst_vars; exact absurd rfl (hq.2 k')
      · exact h
    · exact h
  | _ => simp only [step]; (repeat' split) <;> exact h

theorem lv_run {cfg : Cfg} {m k n : Nat} : ∀ {s : St} (as : List Act), (∀ a ∈ as, Quiet m a) →
    (s.mail m).Lv k n → ((run cfg s as).mail m).Lv k n
  | _, [], _, h => h
  | _, a :: as, hq, h => lv_run as (fun b hb => hq b (by simp [hb]))
      (lv_step a (hq a (by simp)) h)

/-- Out of the box is for good: every action keeps it. -/
theorem out_step {cfg : Cfg} {s : St} {m k : Nat} (a : Act) (h : (s.mail m).Lv k 3) :
    ((step cfg s a).mail m).Lv k 3 := by
  have keep : ∀ (f : MailSt → MailSt) m', (∀ x : MailSt, x.Lv k 3 → (f x).Lv k 3) →
      (upd s.mail m' (f (s.mail m')) m).Lv k 3 := by
    intro f m' hf; simp only [upd_apply]; split
    · subst_vars; exact hf _ h
    · exact h
  cases a with
  | post m' k' => exact keep _ m' (fun x hx => MailSt.lv_post k' hx)
  | fetchMail m' k' => exact keep _ m' (fun x hx => MailSt.lv_fetch k' hx)
  | exec m' k' => exact keep _ m' (fun x hx => MailSt.lv_exec k' hx)
  | finish m' k' => exact keep _ m' (fun x hx => MailSt.lv_finish k' hx)
  | report m' k' => exact keep _ m' (fun x hx => MailSt.lv_report k' hx)
  | crash m' => exact keep _ m' (fun x hx => hx)
  | loseMail m' k' =>
    simp only [step]; split
    · exact keep _ m' (fun x hx => hx)
    · exact h
  | _ => simp only [step]; (repeat' split) <;> exact h

theorem out_run {cfg : Cfg} {m k : Nat} : ∀ {s : St} (as : List Act),
    (s.mail m).Lv k 3 → ((run cfg s as).mail m).Lv k 3
  | _, [], h => h
  | _, a :: as, h => out_run as (out_step a h)

theorem MailSt.lv_fetch_up {s : MailSt} {k : Nat} (hp : k ∈ s.posted) : (s.fetch k).Lv k 0 := by
  unfold fetch
  repeat' split
  all_goals first
    | exact ⟨hp, by simp_all⟩
    | exact ⟨by simpa using hp, by simp_all⟩

theorem MailSt.lv_exec_up {s : MailSt} {k : Nat} (h : s.Lv k 0) : (s.exec k).Lv k 1 := by
  obtain ⟨hp, h⟩ := h
  unfold exec; split
  · exact ⟨hp, by simp⟩
  · next hn => exact ⟨hp, by rcases h with h | h | h | h | h <;> simp_all⟩

theorem MailSt.lv_finish_up {s : MailSt} {k : Nat} (h : s.Lv k 1) : (s.finish k).Lv k 2 := by
  obtain ⟨hp, h⟩ := h
  unfold finish; split
  · exact ⟨hp, by simp⟩
  · next hn => exact ⟨hp, by rcases h with h | h | h | h <;> simp_all⟩

theorem MailSt.lv_report_up {s : MailSt} {k : Nat} (h : s.Lv k 2) : (s.report k).Lv k 3 := by
  obtain ⟨hp, h⟩ := h
  unfold report
  repeat' split
  all_goals first
    | exact ⟨hp, by simp⟩
    | (next h1 h2 => exact ⟨hp, by rcases h with h | h | h <;> simp_all⟩)

theorem step_mail_self {cfg : Cfg} {s : St} {m : Nat} {f : MailSt → MailSt}
    (h : (step cfg s a).mail = upd s.mail m (f (s.mail m))) : (step cfg s a).mail m = f (s.mail m) := by
  rw [h]; simp

theorem run_append (cfg : Cfg) (s : St) (a b : List Act) :
    run cfg s (a ++ b) = run cfg (run cfg s a) b := by
  simp [run, List.foldl_append]

/-- Fetch, run, record and report mail `k`, with any actions before each but the first. -/
def settleRun (m k : Nat) (as1 as2 as3 as4 : List Act) : List Act :=
  .fetchMail m k :: as1 ++ .exec m k :: as2 ++ .finish m k :: as3 ++ .report m k :: as4

theorem mail_settles {cfg : Cfg} {s : St} (hr : Reach cfg s) {m k : Nat}
    (hp : k ∈ (s.mail m).posted) (as1 as2 as3 as4 : List Act) (q1 : ∀ a ∈ as1, Quiet m a)
    (q2 : ∀ a ∈ as2, Quiet m a) (q3 : ∀ a ∈ as3, Quiet m a) :
    k ∉ ((run cfg s (settleRun m k as1 as2 as3 as4)).mail m).box ∧
      (k ∈ ((run cfg s (settleRun m k as1 as2 as3 as4)).mail m).sdone ∨
       k ∈ ((run cfg s (settleRun m k as1 as2 as3 as4)).mail m).alarm) := by
  have h0 : ((step cfg s (.fetchMail m k)).mail m).Lv k 0 := by
    simp only [step, upd_same]; exact MailSt.lv_fetch_up hp
  have h0' := lv_run (cfg := cfg) as1 q1 h0
  have h1 : ((step cfg (run cfg (step cfg s (.fetchMail m k)) as1) (.exec m k)).mail m).Lv k 1 := by
    simp only [step, upd_same]; exact MailSt.lv_exec_up h0'
  have h1' := lv_run (cfg := cfg) as2 q2 h1
  have h2 : ((step cfg (run cfg (step cfg (run cfg (step cfg s (.fetchMail m k)) as1) (.exec m k))
      as2) (.finish m k)).mail m).Lv k 2 := by
    simp only [step, upd_same]; exact MailSt.lv_finish_up h1'
  have h2' := lv_run (cfg := cfg) as3 q3 h2
  have h3r : ((step cfg (run cfg (step cfg (run cfg (step cfg (run cfg (step cfg s
      (.fetchMail m k)) as1) (.exec m k)) as2) (.finish m k)) as3) (.report m k)).mail m).Lv k 3 := by
    simp only [step, upd_same]; exact MailSt.lv_report_up h2'
  have h3 := out_run (cfg := cfg) as4 h3r
  have he : run cfg s (settleRun m k as1 as2 as3 as4) = run cfg (step cfg (run cfg (step cfg
      (run cfg (step cfg (run cfg (step cfg s (.fetchMail m k)) as1) (.exec m k)) as2)
      (.finish m k)) as3) (.report m k)) as4 := by
    simp only [settleRun, run_append]; rfl
  rw [← he] at h3
  obtain ⟨hp', hb⟩ := h3
  exact ⟨hb, (invM_reach (hr.run _) m).gone k hp' hb⟩

end Upstream
