import AigitFormal.Upstream.Mail

/-!
# (c) Mail: a mail the service works through ends (`mail_settles`)

How far mail `k` has got (`Lv`): started (`0`), run (`1`), recorded (`2`), out of the box
(`3`); below `3` the client also knows the current box (`cgen = gen`). No step but killing the
service, losing `state.db` or replacing the box takes a mail back down; out of the box stays
out, whatever happens, while the box is not replaced.
-/

set_option linter.unusedSimpArgs false

namespace Upstream

def MailSt.Pos (k : Nat) (s : MailSt) : Nat → Prop
  | 0 => k ∈ s.running ∨ k ∈ s.ran ∨ k ∈ s.fin ∨ k ∈ s.abt ∨ k ∉ s.box
  | 1 => k ∈ s.ran ∨ k ∈ s.fin ∨ k ∈ s.abt ∨ k ∉ s.box
  | 2 => k ∈ s.fin ∨ k ∈ s.abt ∨ k ∉ s.box
  | _ => k ∉ s.box

def MailSt.Lv (k : Nat) (s : MailSt) (n : Nat) : Prop :=
  k ∈ s.cur ∧ (n < 3 → s.cgen = s.gen) ∧ s.Pos k n

/-- Neither killing machine `m`'s service, nor losing its `state.db`, nor replacing its box. -/
def Quiet (m : Nat) (a : Act) : Prop := a ≠ .crash m ∧ a ≠ .newBox m ∧ ∀ k, a ≠ .loseMail m k

/-- A step that keeps the box and only adds to the client's lists keeps `Lv`. -/
theorem MailSt.lv_grow {s t : MailSt} {k n : Nat} (h : s.Lv k n) (hc : t.cur = s.cur)
    (hg : t.gen = s.gen) (hcg : t.cgen = s.cgen) (hb : t.box = s.box)
    (hr : ∀ x ∈ s.running, x ∈ t.running ∨ x ∈ t.ran) (hn : ∀ x ∈ s.ran, x ∈ t.ran ∨ x ∈ t.fin)
    (hf : ∀ x ∈ s.fin, x ∈ t.fin) (ha : ∀ x ∈ s.abt, x ∈ t.abt) : t.Lv k n := by
  obtain ⟨h1, h2, h3⟩ := h
  refine ⟨hc ▸ h1, fun hl => by rw [hg, hcg]; exact h2 hl, ?_⟩
  match n, h3 with
  | 0, h3 =>
    rcases h3 with x | x | x | x | x
    · rcases hr k x with y | y
      · exact Or.inl y
      · exact Or.inr (Or.inl y)
    · rcases hn k x with y | y
      · exact Or.inr (Or.inl y)
      · exact Or.inr (Or.inr (Or.inl y))
    · exact Or.inr (Or.inr (Or.inl (hf k x)))
    · exact Or.inr (Or.inr (Or.inr (Or.inl (ha k x))))
    · exact Or.inr (Or.inr (Or.inr (Or.inr (hb ▸ x))))
  | 1, h3 =>
    rcases h3 with x | x | x | x
    · rcases hn k x with y | y
      · exact Or.inl y
      · exact Or.inr (Or.inl y)
    · exact Or.inr (Or.inl (hf k x))
    · exact Or.inr (Or.inr (Or.inl (ha k x)))
    · exact Or.inr (Or.inr (Or.inr (hb ▸ x)))
  | 2, h3 =>
    rcases h3 with x | x | x
    · exact Or.inl (hf k x)
    · exact Or.inr (Or.inl (ha k x))
    · exact Or.inr (Or.inr (hb ▸ x))
  | _ + 3, h3 => show k ∉ t.box; rw [hb]; exact h3

theorem MailSt.lv_post {s : MailSt} {k n : Nat} (k' : Nat) (hp : k ∈ s.posted) (h : s.Lv k n) :
    (s.post k').Lv k n := by
  unfold post; split
  · exact h
  · next hk' =>
    have hne : k ≠ k' := fun he => hk' (he ▸ hp)
    obtain ⟨h1, h2, h3⟩ := h
    refine ⟨by simp [h1], h2, ?_⟩
    have hb : k ∈ s.box ++ [k'] ↔ k ∈ s.box := by simp [hne]
    match n, h3 with
    | 0, h3 => simp only [Pos, hb]; exact h3
    | 1, h3 => simp only [Pos, hb]; exact h3
    | 2, h3 => simp only [Pos, hb]; exact h3
    | _ + 3, h3 => simp only [Pos, hb]; exact h3

theorem MailSt.lv_fetch {s : MailSt} {k n : Nat} (k' : Nat) (h : s.Lv k n) : (s.fetch k').Lv k n := by
  unfold fetch; split
  · next hne =>
    obtain ⟨h1, h2, h3⟩ := h
    refine ⟨h1, fun hl => absurd (h2 hl) hne, ?_⟩
    match n, h3 with
    | 0, _ => exact absurd (h2 (by omega)) hne
    | 1, _ => exact absurd (h2 (by omega)) hne
    | 2, _ => exact absurd (h2 (by omega)) hne
    | _ + 3, h3 => exact h3
  · repeat' split
    all_goals first
      | exact h
      | exact MailSt.lv_grow h rfl rfl rfl rfl (fun x hx => Or.inl hx) (fun x hx => Or.inl hx)
          (fun x hx => hx) (fun x hx => by simp [hx])
      | exact MailSt.lv_grow h rfl rfl rfl rfl (fun x hx => Or.inl (by simp [hx])) (fun x hx => Or.inl hx)
          (fun x hx => hx) (fun x hx => hx)

theorem MailSt.lv_exec {s : MailSt} {k n : Nat} (k' : Nat) (h : s.Lv k n) : (s.exec k').Lv k n := by
  unfold exec; split
  · refine MailSt.lv_grow h rfl rfl rfl rfl (fun x hx => ?_) (fun x hx => Or.inl (by simp [hx]))
      (fun x hx => hx) (fun x hx => hx)
    by_cases he : x = k' <;> simp_all
  · exact h

theorem MailSt.lv_finish {s : MailSt} {k n : Nat} (k' : Nat) (h : s.Lv k n) :
    (s.finish k').Lv k n := by
  unfold finish; split
  · refine MailSt.lv_grow h rfl rfl rfl rfl (fun x hx => Or.inl hx) (fun x hx => ?_)
      (fun x hx => by simp [hx]) (fun x hx => hx)
    by_cases he : x = k' <;> simp_all
  · exact h

/-- Reporting mail `k'`: the server half takes it out of the box; forgetting it is only done
for a mail out of the box. -/
theorem MailSt.lv_report {s : MailSt} {k n : Nat} (k' : Nat) (got : Bool) (h : s.Lv k n) :
    (s.report k' got).Lv k n := by
  obtain ⟨h1, h2, h3⟩ := h
  unfold report; split
  · next hne =>
    refine ⟨h1, fun hl => absurd (h2 hl) hne, ?_⟩
    match n, h3 with
    | 0, _ => exact absurd (h2 (by omega)) hne
    | 1, _ => exact absurd (h2 (by omega)) hne
    | 2, _ => exact absurd (h2 (by omega)) hne
    | _ + 3, h3 => exact h3
  -- after the server half, `k'` is out of the box; forgetting it keeps `Pos` of `k`
  have out : ∀ t : MailSt, t.cur = s.cur → t.gen = s.gen → t.cgen = s.cgen →
      (k' ∈ t.box → False) → t.Pos k n → (t.forget k').Lv k n := by
    intro t hc hg hcg hb hp
    refine ⟨hc ▸ h1, fun hl => by simp only [forget]; rw [hg, hcg]; exact h2 hl, ?_⟩
    by_cases he : k = k'
    · subst he
      match n with
      | 0 => exact Or.inr (Or.inr (Or.inr (Or.inr hb)))
      | 1 => exact Or.inr (Or.inr (Or.inr hb))
      | 2 => exact Or.inr (Or.inr hb)
      | _ + 3 => exact hb
    · match n, hp with
      | 0, hp => simp only [Pos, forget, List.mem_filter, he] at hp ⊢; simp_all
      | 1, hp => simp only [Pos, forget, List.mem_filter, he] at hp ⊢; simp_all
      | 2, hp => simp only [Pos, forget, List.mem_filter, he] at hp ⊢; simp_all
      | _ + 3, hp => exact hp
  have srv : ∀ t : MailSt, (t = s.srvDone k' ∨ t = s.srvAbt k') → t.Lv k n ∧ (k' ∉ t.box) := by
    intro t ht
    rcases ht with rfl | rfl
    · unfold srvDone; split
      · refine ⟨⟨h1, h2, ?_⟩, by simp⟩
        match n, h3 with
        | 0, h3 => simp only [Pos, List.mem_filter] at h3 ⊢; rcases h3 with x | x | x | x | x <;> simp [x]
        | 1, h3 => simp only [Pos, List.mem_filter] at h3 ⊢; rcases h3 with x | x | x | x <;> simp [x]
        | 2, h3 => simp only [Pos, List.mem_filter] at h3 ⊢; rcases h3 with x | x | x <;> simp [x]
        | _ + 3, h3 => simp only [Pos, List.mem_filter] at h3 ⊢; simp [h3]
      · next hb => exact ⟨⟨h1, h2, h3⟩, hb⟩
    · unfold srvAbt; split
      · refine ⟨⟨h1, h2, ?_⟩, by simp⟩
        match n, h3 with
        | 0, h3 => simp only [Pos, List.mem_filter] at h3 ⊢; rcases h3 with x | x | x | x | x <;> simp [x]
        | 1, h3 => simp only [Pos, List.mem_filter] at h3 ⊢; rcases h3 with x | x | x | x <;> simp [x]
        | 2, h3 => simp only [Pos, List.mem_filter] at h3 ⊢; rcases h3 with x | x | x <;> simp [x]
        | _ + 3, h3 => simp only [Pos, List.mem_filter] at h3 ⊢; simp [h3]
      · next hb => exact ⟨⟨h1, h2, h3⟩, hb⟩
  have sd : (s.srvDone k').cur = s.cur ∧ (s.srvDone k').gen = s.gen ∧ (s.srvDone k').cgen = s.cgen := by
    unfold srvDone; split <;> exact ⟨rfl, rfl, rfl⟩
  have sa : (s.srvAbt k').cur = s.cur ∧ (s.srvAbt k').gen = s.gen ∧ (s.srvAbt k').cgen = s.cgen := by
    unfold srvAbt; split <;> exact ⟨rfl, rfl, rfl⟩
  split
  · split
    · obtain ⟨⟨-, -, hp⟩, hb⟩ := srv _ (Or.inl rfl)
      exact out _ sd.1 sd.2.1 sd.2.2 hb hp
    · exact (srv _ (Or.inl rfl)).1
  · split
    · split
      · obtain ⟨⟨-, -, hp⟩, hb⟩ := srv _ (Or.inr rfl)
        exact out _ sa.1 sa.2.1 sa.2.2 hb hp
      · exact (srv _ (Or.inr rfl)).1
    · exact ⟨h1, h2, h3⟩

theorem lv_step {cfg : Cfg} {s : St} {m k n : Nat} (hi : InvM s) (a : Act) (hq : Quiet m a)
    (h : (s.mail m).Lv k n) : ((step cfg s a).mail m).Lv k n := by
  rcases mail_step cfg s a m with he | ⟨f, he, hf⟩
  · rw [he]; exact h
  rw [he]
  rcases hf with ⟨k', rfl, rfl⟩ | ⟨rfl, rfl⟩ | ⟨k', rfl, rfl⟩ | ⟨k', rfl, rfl⟩ | ⟨k', rfl, rfl⟩ |
    ⟨k', got, rfl, rfl⟩ | ⟨rfl, rfl⟩ | ⟨k', rfl, rfl⟩
  · exact MailSt.lv_post k' ((hi m).cur k h.1) h
  · exact absurd rfl hq.2.1
  · exact MailSt.lv_fetch k' h
  · exact MailSt.lv_exec k' h
  · exact MailSt.lv_finish k' h
  · exact MailSt.lv_report k' got h
  · exact absurd rfl hq.1
  · exact absurd rfl (hq.2.2 k')

theorem lv_run {cfg : Cfg} {m k n : Nat} : ∀ {s : St}, Reach cfg s → ∀ (as : List Act),
    (∀ a ∈ as, Quiet m a) → (s.mail m).Lv k n → ((run cfg s as).mail m).Lv k n
  | _, _, [], _, h => h
  | _, hr, a :: as, hq, h => lv_run (hr.step a) as (fun b hb => hq b (by simp [hb]))
      (lv_step (invM_reach hr) a (hq a (by simp)) h)

/-- Out of the box stays out while the box is not replaced. -/
theorem out_step {cfg : Cfg} {s : St} {m k : Nat} (hi : InvM s) (a : Act) (hn : a ≠ .newBox m)
    (h : (s.mail m).Lv k 3) : ((step cfg s a).mail m).Lv k 3 := by
  rcases mail_step cfg s a m with he | ⟨f, he, hf⟩
  · rw [he]; exact h
  rw [he]
  rcases hf with ⟨k', rfl, rfl⟩ | ⟨rfl, rfl⟩ | ⟨k', rfl, rfl⟩ | ⟨k', rfl, rfl⟩ | ⟨k', rfl, rfl⟩ |
    ⟨k', got, rfl, rfl⟩ | ⟨rfl, rfl⟩ | ⟨k', rfl, rfl⟩
  · exact MailSt.lv_post k' ((hi m).cur k h.1) h
  · exact absurd rfl hn
  · exact MailSt.lv_fetch k' h
  · exact MailSt.lv_exec k' h
  · exact MailSt.lv_finish k' h
  · exact MailSt.lv_report k' got h
  · exact ⟨h.1, fun hl => absurd hl (by omega), h.2.2⟩
  · exact ⟨h.1, fun hl => absurd hl (by omega), h.2.2⟩

theorem out_run {cfg : Cfg} {m k : Nat} : ∀ {s : St}, Reach cfg s → ∀ (as : List Act),
    (∀ a ∈ as, a ≠ .newBox m) → (s.mail m).Lv k 3 → ((run cfg s as).mail m).Lv k 3
  | _, _, [], _, h => h
  | _, hr, a :: as, hn, h => out_run (hr.step a) as (fun b hb => hn b (by simp [hb]))
      (out_step (invM_reach hr) a (hn a (by simp)) h)

theorem MailSt.lv_fetch_up {s : MailSt} {k : Nat} (hc : k ∈ s.cur) (hg : s.cgen = s.gen) :
    (s.fetch k).Lv k 0 := by
  unfold fetch
  rw [ite_eq_right_iff.mpr (fun h => absurd hg h)]
  repeat' split
  all_goals first
    | exact ⟨hc, fun _ => hg, by simp_all [Pos]⟩
    | exact ⟨hc, fun _ => hg, by simp [Pos]⟩

theorem MailSt.lv_exec_up {s : MailSt} {k : Nat} (h : s.Lv k 0) : (s.exec k).Lv k 1 := by
  obtain ⟨hc, hg, h⟩ := h
  have hg' : 1 < 3 → s.cgen = s.gen := fun _ => hg (by omega)
  unfold exec; split
  · exact ⟨hc, hg', by simp [Pos]⟩
  · next hn => exact ⟨hc, hg', by simp only [Pos] at h ⊢; rcases h with h | h | h | h | h <;> simp_all⟩

theorem MailSt.lv_finish_up {s : MailSt} {k : Nat} (h : s.Lv k 1) : (s.finish k).Lv k 2 := by
  obtain ⟨hc, hg, h⟩ := h
  have hg' : 2 < 3 → s.cgen = s.gen := fun _ => hg (by omega)
  unfold finish; split
  · exact ⟨hc, hg', by simp [Pos]⟩
  · next hn => exact ⟨hc, hg', by simp only [Pos] at h ⊢; rcases h with h | h | h | h <;> simp_all⟩

theorem MailSt.lv_report_up {s : MailSt} {k : Nat} (h : s.Lv k 2) : (s.report k true).Lv k 3 := by
  obtain ⟨hc, hg, h⟩ := h
  have hg' := hg (by omega)
  unfold report
  rw [ite_eq_right_iff.mpr (fun h => absurd hg' h)]
  refine ⟨?_, fun hl => absurd hl (by omega), ?_⟩
  · split
    · simp only [ite_true, forget, srvDone]; split <;> exact hc
    · split
      · simp only [ite_true, forget, srvAbt]; split <;> exact hc
      · exact hc
  · simp only [Pos] at h ⊢
    split
    · simp only [ite_true, forget, srvDone]; split <;> simp_all
    · split
      · simp only [ite_true, forget, srvAbt]; split <;> simp_all
      · rcases h with h | h | h <;> simp_all

theorem run_append (cfg : Cfg) (s : St) (a b : List Act) :
    run cfg s (a ++ b) = run cfg (run cfg s a) b := by
  simp [run, List.foldl_append]

/-- Fetch, run, record and report mail `k`, with any actions before each but the first. -/
def settleRun (m k : Nat) (as1 as2 as3 as4 : List Act) : List Act :=
  .fetchMail m k :: as1 ++ .exec m k :: as2 ++ .finish m k :: as3 ++ .report m k true :: as4

theorem mail_settles {cfg : Cfg} {s : St} (hr : Reach cfg s) {m k : Nat}
    (hp : k ∈ (s.mail m).cur) (hg : (s.mail m).cgen = (s.mail m).gen)
    (as1 as2 as3 as4 : List Act) (q1 : ∀ a ∈ as1, Quiet m a)
    (q2 : ∀ a ∈ as2, Quiet m a) (q3 : ∀ a ∈ as3, Quiet m a) (q4 : ∀ a ∈ as4, a ≠ .newBox m) :
    k ∉ ((run cfg s (settleRun m k as1 as2 as3 as4)).mail m).box ∧
      (k ∈ ((run cfg s (settleRun m k as1 as2 as3 as4)).mail m).sdone ∨
       k ∈ ((run cfg s (settleRun m k as1 as2 as3 as4)).mail m).alarm) := by
  have r0 := hr.step (.fetchMail m k)
  have h0 : ((step cfg s (.fetchMail m k)).mail m).Lv k 0 := by
    simp only [step, upd_same]; exact MailSt.lv_fetch_up hp hg
  have h0' := lv_run r0 as1 q1 h0
  have r1 := (r0.run as1).step (.exec m k)
  have h1 : ((step cfg (run cfg (step cfg s (.fetchMail m k)) as1) (.exec m k)).mail m).Lv k 1 := by
    simp only [step, upd_same]; exact MailSt.lv_exec_up h0'
  have h1' := lv_run r1 as2 q2 h1
  have r2 := (r1.run as2).step (.finish m k)
  have h2 : ((step cfg (run cfg (step cfg (run cfg (step cfg s (.fetchMail m k)) as1) (.exec m k))
      as2) (.finish m k)).mail m).Lv k 2 := by
    simp only [step, upd_same]; exact MailSt.lv_finish_up h1'
  have h2' := lv_run r2 as3 q3 h2
  have r3 := (r2.run as3).step (.report m k true)
  have h3r : ((step cfg (run cfg (step cfg (run cfg (step cfg (run cfg (step cfg s
      (.fetchMail m k)) as1) (.exec m k)) as2) (.finish m k)) as3) (.report m k true)).mail m).Lv k 3 := by
    simp only [step, upd_same]; exact MailSt.lv_report_up h2'
  have h3 := out_run r3 as4 q4 h3r
  have he : run cfg s (settleRun m k as1 as2 as3 as4) = run cfg (step cfg (run cfg (step cfg
      (run cfg (step cfg (run cfg (step cfg s (.fetchMail m k)) as1) (.exec m k)) as2)
      (.finish m k)) as3) (.report m k true)) as4 := by
    simp only [settleRun, run_append]; rfl
  rw [← he] at h3
  obtain ⟨hp', -, hb⟩ := h3
  exact ⟨hb, (invM_reach (hr.run _) m).gone k hp' hb⟩

end Upstream
