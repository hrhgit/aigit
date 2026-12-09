import AigitFormal.Upstream.TabStep
import AigitFormal.Upstream.Landed

/-!
# (e) A rewound server main is not silently undone; a push keeps what the pusher saw

The server's main can be moved back by git to any earlier point (`rewind`). The server keeps
the tips a rewind dropped (`rewound_tips`, here `dropped`: the commits the old main had and the
new one lacks), and `main_in` sends the server main the push was made against: the one ref
`refs/aigit/upstream/main` (upwire; `smain`). `pushMain` is refused when that base is not in
the server's main (`rewound`, S5) or when the push would bring back a dropped commit (upfix2);
landings (`aigit:landing`-trailer commits, forged ones included) are never pushed (kiface-b).

* `no_push_dropped`: a push never adds to the server main a commit a rewind dropped.
* `dropped_stays_out`: stronger, about the server's current main: in every reachable state, a
  commit the server's main has that some rewind dropped is a revert or rollback the server made
  again. Nothing a machine pushes, and no landing, comes back after a rewind, however steps
  interleave, whatever the one ref holds and wherever the service is killed. Without
  `rewound_tips` (`Cfg.noTips`) `Counter.lean` shows a dropped commit coming back.
* `push_keeps_base`: a push that changes the server main was made against a server main
  that the current one still contains (S5; `Counter.s5_undone_without_base` without the check).
* `alarm_before_ref`, `rewound_no_push`: `fetch_main` writes the `rewound` alarm before it moves
  the ref, so a crash between the two never leaves the ref moved with the alarm off; with the
  alarm on nothing is pushed. `Counter.ref_first_brings_back`: the other order, with the tips
  check off as well, lets a crash bring a dropped commit back.
-/

set_option linter.unusedSimpArgs false

namespace Upstream

structure InvT (s : St) : Prop where
  land : ∀ r v, (Commit.land r v ∈ s.main ∨ Commit.land r v ∈ s.dropped) → Settled s.tab r
  back : ∀ c ∈ s.main, c ∈ s.dropped → (∃ r v, c = .rev r v) ∨ ∃ rs, c = .rb rs

theorem InvT.of {s s' : St} (hs : InvT s) (ht : ∀ r, Settled s.tab r → Settled s'.tab r)
    (h2 : s'.main = s.main) (h3 : s'.dropped = s.dropped) : InvT s' := by
  refine ⟨fun r v h => ?_, fun c h1 h2' => ?_⟩
  · rw [h2, h3] at h; exact ht r (hs.land r v h)
  · rw [h2] at h1; rw [h3] at h2'; exact hs.back c h1 h2'

theorem settled_mark {tab : List SEnt} {r r' : Rid} (st : SSt) (h : Settled tab r') :
    Settled (mark tab r st) r' := by
  have := h.tab (markF r st) (markF_rid r st) (fun y hy => by unfold markF; split <;> simp_all) []
  have e : mark tab r st = tab.map (markF r st) := by simp [mark, markF]
  rw [e]; simpa using this

theorem invT_step {cfg : Cfg} (ht : cfg.noTips = false) {s : St} (hs : InvT s) (a : Act) :
    InvT (step cfg s a) := by
  cases a with
  | land r =>
    simp only [step]; split
    · next y hy =>
      split
      · next hq =>
        have hnot : Commit.land r y.v ∉ s.dropped := fun h => by
          obtain ⟨z, hz, hn⟩ := hs.land r y.v (Or.inr h); rw [hy] at hz; cases hz; simp_all
        refine ⟨fun r' v h => ?_, fun c h1 h2 => ?_⟩
        · simp only [List.mem_append, List.mem_singleton] at h
          rcases h with (h | h) | h
          · exact settled_mark _ (hs.land r' v (Or.inl h))
          · cases h; exact ⟨_, findR_mark hy hq _, by simp [SSt.inLine]⟩
          · exact settled_mark _ (hs.land r' v (Or.inr h))
        · simp only [List.mem_append, List.mem_singleton] at h1
          rcases h1 with h1 | rfl
          · exact hs.back c h1 h2
          · exact absurd h2 hnot
      · exact hs
    · exact hs
  | rollback n =>
    simp only [step]; split
    · exact hs
    · refine ⟨fun r' v h => ?_, fun c h1 h2 => ?_⟩
      · simp only [List.mem_append, List.mem_singleton, reduceCtorEq, or_false] at h
        exact hs.land r' v h
      · simp only [List.mem_append, List.mem_singleton] at h1
        rcases h1 with h1 | rfl
        · exact hs.back c h1 h2
        · exact Or.inr ⟨_, rfl⟩
  | revert r =>
    simp only [step]; split
    · split
      · refine ⟨fun r' v h => ?_, fun c h1 h2 => ?_⟩
        · simp only [List.mem_append, List.mem_singleton, reduceCtorEq, or_false] at h
          exact hs.land r' v h
        · simp only [List.mem_append, List.mem_singleton] at h1
          rcases h1 with h1 | rfl
          · exact hs.back c h1 h2
          · exact Or.inl ⟨_, _, rfl⟩
      · exact hs
    · exact hs
  | rewind n =>
    refine ⟨fun r v h => ?_, fun c h1 h2 => ?_⟩
    · apply hs.land r v
      simp only [step, List.mem_append, List.mem_filter] at h
      rcases h with h | h | ⟨h, -⟩
      · exact Or.inl (List.mem_of_mem_take h)
      · exact Or.inr h
      · exact Or.inl (List.mem_of_mem_drop h)
    · simp only [step, List.mem_append, List.mem_filter, decide_eq_true_eq] at h1 h2
      rcases h2 with h2 | ⟨-, h2⟩
      · exact hs.back c (List.mem_of_mem_take h1) h2
      · exact absurd h1 h2
  | pushMain m got =>
    have keep : ∀ s' : St, s'.tab = s.tab → s'.main = s.main → s'.dropped = s.dropped →
        InvT s' := fun s' h1 h2 h3 => hs.of (fun _ h => h1 ▸ h) h2 h3
    have go : ∀ s' : St, s'.tab = s.tab → s'.dropped = s.dropped →
        (∀ c ∈ s'.main, c ∈ s.main ∨ (c ∉ s.dropped ∧ c.isLand = false)) → InvT s' := by
      intro s' ht hd' hm
      refine ⟨fun r v h => ?_, fun c h1 h2 => ?_⟩
      · rw [ht]; rw [hd'] at h
        rcases h with h | h
        · rcases hm _ h with h | ⟨-, h⟩
          · exact hs.land r v (Or.inl h)
          · cases h
        · exact hs.land r v (Or.inr h)
      · rw [hd'] at h2
        rcases hm c h1 with h1 | ⟨h1, -⟩
        · exact hs.back c h1 h2
        · exact absurd h2 h1
    simp only [step]; split
    · exact keep _ rfl rfl rfl
    · split
      · exact hs
      · split
        · split <;> exact keep _ rfl rfl rfl
        · next hc =>
          split
          · exact keep _ rfl rfl rfl
          · next hl =>
            simp only [ht, Bool.not_false, Bool.true_and, Bool.or_eq_true, not_or,
              Bool.not_eq_true, List.any_eq_false] at hc hl
            have add : ∀ c ∈ s.main ++ (s.lmain m).filter (· ∉ s.main), c ∈ s.main ∨
                (c ∉ s.dropped ∧ c.isLand = false) := by
              intro c h
              simp only [List.mem_append] at h
              rcases h with h | h
              · exact Or.inl h
              · exact Or.inr ⟨by simpa using hc.2 c h, by simpa using hl c h⟩
            split
            · exact go _ rfl rfl add
            · exact go _ rfl rfl add
  | _ =>
    first
    | exact hs.of (fun _ h => settled_step h _) (sameMains_step cfg s _ rfl).1
        (sameMains_step cfg s _ rfl).2.2.2.1
    | exact hs.of (fun _ h => settled_step h _)
        (by simp only [step]; try ((repeat' split) <;> rfl))
        (by simp only [step]; try ((repeat' split) <;> rfl))

theorem invT_reach {cfg : Cfg} (ht : cfg.noTips = false) {s : St} (h : Reach cfg s) : InvT s := by
  induction h with
  | init => constructor <;> simp [St.init]
  | step a _ ih => exact invT_step ht ih a

theorem dropped_stays_out {cfg : Cfg} (ht : cfg.noTips = false) {s : St} (hr : Reach cfg s)
    {c : Commit} (hm : c ∈ s.main) (hd : c ∈ s.dropped) :
    (∃ r v, c = .rev r v) ∨ ∃ rs, c = .rb rs :=
  (invT_reach ht hr).back c hm hd

/-- What a push puts on the server main: nothing, or the pusher's commits the server main
lacks, with the tips and base checks passed and no landing among them. -/
theorem push_spec (cfg : Cfg) (s : St) (m : Nat) (got : Bool) :
    (step cfg s (.pushMain m got)).main = s.main ∨
    ((step cfg s (.pushMain m got)).main = s.main ++ (s.lmain m).filter (· ∉ s.main) ∧
      s.rew m = false ∧ (cfg.noBase = false → sub (s.smain m) s.main = true) ∧
      (cfg.noTips = false → ∀ c ∈ (s.lmain m).filter (· ∉ s.main), c ∉ s.dropped) ∧
      ∀ c ∈ (s.lmain m).filter (· ∉ s.main), c.isLand = false) := by
  simp only [step]; split
  · exact Or.inl rfl
  · next hs1 =>
    split
    · exact Or.inl rfl
    · next hrew =>
      split
      · split <;> exact Or.inl rfl
      · next hc =>
        split
        · exact Or.inl rfl
        · next hl =>
          simp only [Bool.or_eq_true, Bool.and_eq_true, Bool.not_eq_true', not_or, not_and,
            List.any_eq_true, not_exists, Bool.not_eq_true] at hc hl
          right
          refine ⟨by split <;> rfl, by simpa using hrew, fun hb => ?_, fun ht c hc' => ?_,
            fun c hc' => by simpa using hl c hc'⟩
          · have := hc.1; simp [hb] at this; simpa using this
          · have := hc.2; simp [ht] at this
            intro hd; have hc2 := List.mem_filter.1 hc'
            exact this c hc2.1 (by simpa using hc2.2) hd

theorem no_push_dropped {cfg : Cfg} (ht : cfg.noTips = false) (s : St) (m : Nat) (got : Bool)
    {c : Commit} (h : c ∈ (step cfg s (.pushMain m got)).main) (hn : c ∉ s.main) :
    c ∉ s.dropped := by
  rcases push_spec cfg s m got with he | ⟨he, -, -, hd, -⟩ <;> rw [he] at h
  · exact absurd h hn
  · simp only [List.mem_append] at h
    rcases h with h | h
    · exact absurd h hn
    · exact hd ht c h

theorem push_keeps_base {cfg : Cfg} (hb : cfg.noBase = false) (s : St) (m : Nat) (got : Bool)
    (h : (step cfg s (.pushMain m got)).main ≠ s.main) : ∀ c ∈ s.smain m, c ∈ s.main := by
  rcases push_spec cfg s m got with he | ⟨-, -, hs, -, -⟩
  · exact absurd he h
  · simpa [sub] using hs hb

/-- `fetch_main` writes the `rewound` alarm before it moves the ref (`up::fetch_main`): killed
between the two writes, the alarm is on and the ref still old; either way, once the ref moves to
a server main that dropped what the old ref had and the local main still carries, the alarm is on
(and `pushMain` sends nothing until the local main is reset or nothing is left to push).
`Counter.ref_first_brings_back`: in the other order, a crash between the writes loses it. -/
theorem alarm_before_ref {cfg : Cfg} (hr : cfg.refFirst = false) (s : St) (m : Nat) (crash : Bool)
    (hc : carries (s.lmain m) (s.smain m) s.main = true) (hn : sub (s.smain m) s.main = false) :
    (step cfg s (.fetchMain m crash)).rew m = true := by
  simp only [step, hr, hc, hn]; cases crash <;> simp [upd_apply]

/-- With the `rewound` alarm on, a push sends nothing. -/
theorem rewound_no_push (cfg : Cfg) (s : St) (m : Nat) (got : Bool) (h : s.rew m = true) :
    (step cfg s (.pushMain m got)).main = s.main := by
  rcases push_spec cfg s m got with he | ⟨-, hr, -⟩
  · exact he
  · rw [h] at hr; cases hr

end Upstream
