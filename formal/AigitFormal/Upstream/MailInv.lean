import AigitFormal.Upstream.Landed

/-!
# Mail: the invariant behind `Mail.lean`

What holds of one machine's mail at every reachable state, both ends together (`MailSt.Inv`),
and that every action keeps it. A mail of the current box (`cur`) that is running, has run, is
taken or aborted locally was taken on the server too; local records only say how far a mail
got; an alarm is a mail taken and not running, run or finished; a mail of the current box is in
the box, done or among the alarms; mails never posted are nowhere.
-/

set_option linter.unusedSimpArgs false

namespace Upstream

theorem mem_filt {a : Nat} {l : List Nat} {p : Nat → Bool} (h : a ∈ l.filter p) : a ∈ l :=
  (List.mem_filter.1 h).1

namespace MailSt

structure Inv (s : MailSt) : Prop where
  run_s : ∀ k ∈ s.running, k ∈ s.cur → k ∈ s.staken
  ran_s : ∀ k ∈ s.ran, k ∈ s.cur → k ∈ s.staken
  tk_s  : ∀ k ∈ s.taken, k ∈ s.cur → k ∈ s.staken
  abt_s : ∀ k ∈ s.abt, k ∈ s.cur → k ∈ s.staken
  ex_s  : ∀ k ∈ s.execd, k ∈ s.cur → k ∈ s.staken
  run_x : ∀ k ∈ s.running, k ∉ s.ran ∧ k ∉ s.fin ∧ k ∉ s.abt ∧ k ∉ s.execd
  ran_x : ∀ k ∈ s.ran, k ∉ s.fin ∧ k ∉ s.abt ∧ k ∈ s.execd
  fin_x : ∀ k ∈ s.fin, k ∉ s.abt ∧ k ∈ s.execd
  ex_nd : s.execd.Nodup
  alarm : ∀ k ∈ s.alarm, k ∈ s.staken ∧ k ∉ s.running ∧ k ∉ s.ran ∧ k ∉ s.fin
  done  : ∀ k ∈ s.sdone, k ∈ s.execd
  box   : ∀ k ∈ s.box, k ∈ s.cur
  cur   : ∀ k ∈ s.cur, k ∈ s.posted
  gone  : ∀ k ∈ s.cur, k ∉ s.box → k ∈ s.sdone ∨ k ∈ s.alarm
  fresh : ∀ k, k ∉ s.posted →
    k ∉ s.running ∧ k ∉ s.ran ∧ k ∉ s.taken ∧ k ∉ s.fin ∧ k ∉ s.abt ∧ k ∉ s.execd

theorem inv_init : Inv init := by
  constructor <;> simp [init]

theorem inv_post {s : MailSt} (h : Inv s) (k : Nat) : Inv (s.post k) := by
  unfold post; split
  · exact h
  · next hk =>
    obtain ⟨f1, f2, f3, -, f4, f5⟩ := h.fresh k hk
    have cur' : ∀ l : List Nat, k ∉ l → ∀ k' ∈ l, k' ∈ s.cur ++ [k] → k' ∈ s.cur := by
      intro l hl k' hk' hc; simp only [List.mem_append, List.mem_singleton] at hc
      rcases hc with hc | rfl
      · exact hc
      · exact absurd hk' hl
    refine { h with run_s := fun k' hk' hc => h.run_s k' hk' (cur' _ f1 k' hk' hc),
                    ran_s := fun k' hk' hc => h.ran_s k' hk' (cur' _ f2 k' hk' hc),
                    tk_s := fun k' hk' hc => h.tk_s k' hk' (cur' _ f3 k' hk' hc),
                    abt_s := fun k' hk' hc => h.abt_s k' hk' (cur' _ f4 k' hk' hc),
                    ex_s := fun k' hk' hc => h.ex_s k' hk' (cur' _ f5 k' hk' hc),
                    box := fun k' hk' => ?_, cur := fun k' hk' => ?_,
                    gone := fun k' hp hb => ?_, fresh := fun k' hk' => h.fresh k' (by simp_all) }
    · simp only [List.mem_append, List.mem_singleton] at hk' ⊢
      rcases hk' with hk' | rfl
      · exact Or.inl (h.box _ hk')
      · exact Or.inr rfl
    · simp only [List.mem_append, List.mem_singleton] at hk' ⊢
      rcases hk' with hk' | rfl
      · exact Or.inl (h.cur _ hk')
      · exact Or.inr rfl
    · simp only [List.mem_append, List.mem_singleton, not_or] at hp hb
      rcases hp with hp | rfl
      · exact h.gone _ hp hb.1
      · exact absurd rfl hb.2

theorem inv_newBox {s : MailSt} (h : Inv s) : Inv s.newBox := by
  unfold newBox
  exact { h with run_s := by simp, ran_s := by simp, tk_s := by simp, abt_s := by simp,
                 ex_s := by simp, alarm := by simp, done := by simp, box := by simp,
                 cur := by simp, gone := by simp }

theorem inv_stale {s : MailSt} (h : Inv s) : Inv s.stale := by
  unfold stale
  exact { h with tk_s := by simp, abt_s := by simp, fin_x := by simp,
                 run_x := fun k hk => ⟨(h.run_x k hk).1, by simp, by simp, (h.run_x k hk).2.2.2⟩,
                 ran_x := fun k hk => ⟨by simp, by simp, (h.ran_x k hk).2.2⟩,
                 alarm := fun k hk => ⟨(h.alarm k hk).1, (h.alarm k hk).2.1, (h.alarm k hk).2.2.1, by simp⟩,
                 fresh := fun k hk => by
                   obtain ⟨a, b, -, -, -, f⟩ := h.fresh k hk; exact ⟨a, b, by simp, by simp, by simp, f⟩ }

theorem inv_forget {s : MailSt} (h : Inv s) (k : Nat) : Inv (s.forget k) := by
  unfold forget
  refine { h with tk_s := fun k' hk' => h.tk_s _ (mem_filt hk'),
                  abt_s := fun k' hk' => h.abt_s _ (mem_filt hk'),
                  run_x := fun k' hk' => ?_, ran_x := fun k' hk' => ?_,
                  fin_x := fun k' hk' => ?_, alarm := fun k' hk' => ?_, fresh := fun k' hk' => ?_ }
  · have := h.run_x k' hk'
    exact ⟨this.1, fun hm => this.2.1 (mem_filt hm), fun hm => this.2.2.1 (mem_filt hm), this.2.2.2⟩
  · have := h.ran_x k' hk'
    exact ⟨fun hm => this.1 (mem_filt hm), fun hm => this.2.1 (mem_filt hm), this.2.2⟩
  · have := h.fin_x k' (mem_filt hk')
    exact ⟨fun hm => this.1 (mem_filt hm), this.2⟩
  · have := h.alarm k' hk'
    exact ⟨this.1, this.2.1, this.2.2.1, fun hm => this.2.2.2 (mem_filt hm)⟩
  · obtain ⟨a, b, c, d, e, f⟩ := h.fresh k' hk'
    exact ⟨a, b, fun hm => c (mem_filt hm), fun hm => d (mem_filt hm), fun hm => e (mem_filt hm), f⟩

theorem inv_fetch {s : MailSt} (h : Inv s) (k : Nat) : Inv (s.fetch k) := by
  unfold fetch; split
  · exact inv_stale h
  split
  · split
    · exact h
    · next hb hn =>
      have hc : k ∈ s.cur := h.box k hb
      simp only [not_or] at hn
      obtain ⟨hn1, hn2, hn3, hn4⟩ := hn
      split
      · next ht =>
        have hs : k ∈ s.staken := ht.elim (fun t => h.tk_s k t hc) id
        refine { h with abt_s := fun k' hk' hc' => ?_, run_x := fun k' hk' => ?_,
                        ran_x := fun k' hk' => ?_, fin_x := fun k' hk' => ?_,
                        fresh := fun k' hk' => ?_ }
        · simp only [List.mem_append, List.mem_singleton] at hk'
          rcases hk' with hk' | rfl
          · exact h.abt_s _ hk' hc'
          · exact hs
        · have hne : k' ≠ k := fun he => hn1 (he ▸ hk')
          have := h.run_x k' hk'; simp_all
        · have hne : k' ≠ k := fun he => hn2 (he ▸ hk')
          have := h.ran_x k' hk'; simp_all
        · have hne : k' ≠ k := fun he => hn3 (he ▸ hk')
          have := h.fin_x k' hk'; simp_all
        · have hne : k' ≠ k := fun he => hk' (he ▸ h.cur k hc)
          have := h.fresh k' hk'; simp_all
      · next ht =>
        simp only [not_or] at ht
        obtain ⟨_, hs⟩ := ht
        have nr : k ∉ s.ran := fun hk => hs (h.ran_s k hk hc)
        have ne : k ∉ s.execd := fun hk => hs (h.ex_s k hk hc)
        have nf : k ∉ s.fin := fun hk => ne (h.fin_x k hk).2
        have na : k ∉ s.abt := fun hk => hs (h.abt_s k hk hc)
        refine { h with run_s := fun k' hk' _ => ?_, ran_s := fun k' hk' hc' => ?_,
                        tk_s := fun k' hk' hc' => ?_, abt_s := fun k' hk' hc' => ?_,
                        ex_s := fun k' hk' hc' => ?_, run_x := fun k' hk' => ?_,
                        alarm := fun k' hk' => ?_, fresh := fun k' hk' => ?_ }
        · simp only [List.mem_append, List.mem_singleton] at hk' ⊢
          rcases hk' with hk' | rfl
          · exact Or.inl (h.run_s _ hk' (by assumption))
          · exact Or.inr rfl
        · exact List.mem_append_left _ (h.ran_s _ hk' hc')
        · simp only [List.mem_append, List.mem_singleton] at hk' ⊢
          rcases hk' with hk' | rfl
          · exact Or.inl (h.tk_s _ hk' hc')
          · exact Or.inr rfl
        · exact List.mem_append_left _ (h.abt_s _ hk' hc')
        · exact List.mem_append_left _ (h.ex_s _ hk' hc')
        · simp only [List.mem_append, List.mem_singleton] at hk'
          rcases hk' with hk' | rfl
          · exact h.run_x _ hk'
          · exact ⟨nr, nf, na, ne⟩
        · obtain ⟨a1, a2, a3, a4⟩ := h.alarm k' hk'
          have hne : k' ≠ k := fun he => hs (he ▸ a1)
          refine ⟨List.mem_append_left _ a1, ?_, a3, a4⟩
          simp only [List.mem_append, List.mem_singleton, not_or]; exact ⟨a2, hne⟩
        · have hne : k' ≠ k := fun he => hk' (he ▸ h.cur k hc)
          have := h.fresh k' hk'; simp_all
  · exact h

theorem inv_exec {s : MailSt} (h : Inv s) (k : Nat) : Inv (s.exec k) := by
  unfold exec; split
  · next hk =>
    obtain ⟨r1, r2, r3, r4⟩ := h.run_x k hk
    refine { h with run_s := fun k' hk' => ?_, ran_s := fun k' hk' => ?_,
                    ex_s := fun k' hk' => ?_, run_x := fun k' hk' => ?_,
                    ran_x := fun k' hk' => ?_, fin_x := fun k' hk' => ?_, ex_nd := ?_,
                    alarm := fun k' hk' => ?_, done := fun k' hk' => ?_, fresh := fun k' hk' => ?_ }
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
    · have hne : k' ≠ k := fun he => (h.fresh k' hk').1 (he ▸ hk)
      have := h.fresh k' hk'
      simp only [List.mem_filter, List.mem_append, List.mem_singleton, not_and, not_or]
      exact ⟨fun h1 => absurd h1 this.1, ⟨this.2.1, hne⟩, this.2.2.1, this.2.2.2.1, this.2.2.2.2.1,
        this.2.2.2.2.2, hne⟩
  · exact h

theorem inv_finish {s : MailSt} (h : Inv s) (k : Nat) : Inv (s.finish k) := by
  unfold finish; split
  · next hk =>
    obtain ⟨r1, r2, r3⟩ := h.ran_x k hk
    refine { h with ran_s := fun k' hk' => ?_, run_x := fun k' hk' => ?_,
                    ran_x := fun k' hk' => ?_, fin_x := fun k' hk' => ?_,
                    alarm := fun k' hk' => ?_, fresh := fun k' hk' => ?_ }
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
    · have hne : k' ≠ k := fun he => (h.fresh k' hk').2.1 (he ▸ hk)
      have := h.fresh k' hk'
      simp only [List.mem_filter, List.mem_append, List.mem_singleton, not_and, not_or]
      exact ⟨this.1, fun h1 => absurd h1 this.2.1, this.2.2.1, ⟨this.2.2.2.1, hne⟩,
        this.2.2.2.2.1, this.2.2.2.2.2⟩
  · exact h

/-- The server half of `mail_done` for a finished mail of the box. -/
theorem inv_done {s : MailSt} (h : Inv s) {k : Nat} (hf : k ∈ s.fin) : Inv (s.srvDone k) := by
  unfold srvDone; split
  · refine { h with done := fun k' hk' => ?_, box := fun k' hk' => h.box _ (mem_filt hk'),
                    gone := fun k' hp hb => ?_ }
    · simp only [List.mem_append, List.mem_singleton] at hk'
      rcases hk' with hk' | rfl
      · exact h.done _ hk'
      · exact (h.fin_x _ hf).2
    · simp only [List.mem_filter, not_and, decide_eq_true_eq] at hb
      simp only [List.mem_append, List.mem_singleton]
      by_cases hb' : k' ∈ s.box
      · exact Or.inl (Or.inr (Classical.not_not.mp (hb hb')))
      · rcases h.gone k' hp hb' with h1 | h1
        · exact Or.inl (Or.inl h1)
        · exact Or.inr h1
  · exact h

/-- The server half of `mail_done` for an aborted mail of the box. -/
theorem inv_aborted {s : MailSt} (h : Inv s) {k : Nat} (hf : k ∉ s.fin) (ha : k ∈ s.abt) :
    Inv (s.srvAbt k) := by
  unfold srvAbt; split
  · next hb =>
    refine { h with alarm := fun k' hk' => ?_, box := fun k' hk' => h.box _ (mem_filt hk'),
                    gone := fun k' hp hb => ?_ }
    · simp only [List.mem_append, List.mem_singleton] at hk'
      rcases hk' with hk' | rfl
      · exact h.alarm _ hk'
      · exact ⟨h.abt_s _ ha (h.box _ hb), fun hr => (h.run_x _ hr).2.2.1 ha,
          fun hr => (h.ran_x _ hr).2.1 ha, hf⟩
    · simp only [List.mem_filter, not_and, decide_eq_true_eq] at hb
      simp only [List.mem_append, List.mem_singleton]
      by_cases hb' : k' ∈ s.box
      · exact Or.inr (Or.inr (Classical.not_not.mp (hb hb')))
      · rcases h.gone k' hp hb' with h1 | h1
        · exact Or.inl h1
        · exact Or.inr (Or.inl h1)
  · exact h

theorem inv_report {s : MailSt} (h : Inv s) (k : Nat) (got : Bool) : Inv (s.report k got) := by
  unfold report; split
  · exact inv_stale h
  split
  · next hf =>
    have := inv_done h hf
    split
    · exact inv_forget this k
    · exact this
  · split
    · next hf ha =>
      have := inv_aborted h hf ha
      split
      · exact inv_forget this k
      · exact this
    · exact h

theorem inv_crash {s : MailSt} (h : Inv s) : Inv s.crash := by
  unfold crash
  exact { h with run_s := by simp, ran_s := by simp, run_x := by simp, ran_x := by simp,
                 alarm := fun k hk => ⟨(h.alarm k hk).1, by simp, by simp, (h.alarm k hk).2.2.2⟩,
                 fresh := fun k hk => by
                   obtain ⟨-, -, c, d, e, f⟩ := h.fresh k hk; exact ⟨by simp, by simp, c, d, e, f⟩ }

theorem inv_lose {s : MailSt} (h : Inv s) (k : Nat) : Inv (s.lose k) := inv_forget h k

end MailSt

end Upstream
