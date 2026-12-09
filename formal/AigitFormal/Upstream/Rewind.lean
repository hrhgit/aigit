import AigitFormal.Upstream.Reaches

/-!
# (e) A rewound server main is not silently undone; a push keeps what the pusher saw

The server's main can be moved back by git to any earlier point (`rewind`). The server keeps
the tips a rewind dropped (`rewound_tips`, here `dropped`: the commits the old main had and the
new one lacks), and `main_in` sends the server main the push was made against (`base`).
`pushMain` is refused when that base is not in the server's main (`rewound`, S5) or when the
push would bring back a dropped commit (upfix2); landings (`aigit:landing`-trailer commits,
forged ones included) are never pushed (kiface-b).

* `no_push_dropped`: a push never adds to the server main a commit a rewind dropped.
* `dropped_stays_out`: stronger, about the server's current main: in every reachable state, a
  commit the server's main has that some rewind dropped is a revert the server made again
  (`revert` after its earlier revert was rewound away). Nothing a machine pushes, and no
  landing, comes back after a rewind, however steps interleave and whatever each machine's
  `seen` holds. Without `rewound_tips` (`Cfg.noTips`) `Counter.lean` shows a dropped commit
  coming back.
* `push_keeps_base`: a push that changes the server main was made against a server main
  that the current one still contains: what the pusher last fetched is not undone (S5;
  `Counter.s5_undone_without_base` without the base check).
-/

set_option linter.unusedSimpArgs false

namespace Upstream

structure InvT (s : St) : Prop where
  land : ∀ r v, (Commit.land r v ∈ s.main ∨ Commit.land r v ∈ s.dropped) →
           ∃ y, findR s.tab r = some y ∧ y.st.inLine = false
  back : ∀ c ∈ s.main, c ∈ s.dropped → (∃ r v, c = .rev r v) ∨ ∃ rs, c = .rb rs

/-- A table change entry by entry that keeps ids and never puts an entry back in line, plus
new entries at the end. -/
theorem InvT.tab {s s' : St} (hs : InvT s) (f : SEnt → SEnt) (hf : ∀ y, (f y).rid = y.rid)
    (hq : ∀ y, y.st.inLine = false → (f y).st.inLine = false) (t : List SEnt) (htab : s'.tab = s.tab.map f ++ t)
    (hm : s'.main = s.main) (hd : s'.dropped = s.dropped) : InvT s' := by
  refine ⟨fun r v h => ?_, fun c h1 h2 => ?_⟩
  · rw [hm, hd] at h
    obtain ⟨y, hy, hn⟩ := hs.land r v h
    refine ⟨f y, ?_, hq y hn⟩
    rw [htab]; apply findR_append; rw [findR_map f hf, hy]; rfl
  · rw [hm] at h1; rw [hd] at h2; exact hs.back c h1 h2

theorem InvT.enq {s s' : St} (hs : InvT s) {r : Rid} {ch v : Nat}
    (h1 : s'.tab = (enq s.tab r ch v).1) (h2 : s'.main = s.main) (h3 : s'.dropped = s.dropped) :
    InvT s' := by
  rcases enq_spec s.tab r ch v with ⟨y, -, -, -, -, he⟩ | ⟨-, -, -, -, -, he⟩ | he <;>
    rw [he] at h1
  · exact hs.tab (fun z => if z.rid = y.rid then { z with who := z.who ++ [r] } else z)
      (fun z => by split <;> rfl) (fun z h => by split <;> exact h) [] (by simpa using h1) h2 h3
  · exact hs.tab id (fun _ => rfl) (fun _ h => h) [] (by simpa using h1) h2 h3
  · exact hs.tab (fun z => if z.ch = ch ∧ z.st = .queued then { z with st := .gone } else z)
      (fun z => by split <;> rfl) (fun z hz => by split <;> simp_all [SSt.inLine]) _ h1 h2 h3

theorem InvT.enqR {s s' : St} (hs : InvT s) {rec : List (Rid × Rid)} {r : Rid} {ch v : Nat}
    (h1 : s'.tab = (enqR rec s.tab r ch v).1) (h2 : s'.main = s.main) (h3 : s'.dropped = s.dropped) :
    InvT s' := by
  rcases enqR_spec rec s.tab r ch v with ⟨i, -, he⟩ | ⟨-, he, -⟩ <;> rw [he] at h1
  · exact hs.tab id (fun _ => rfl) (fun _ h => h) [] (by simpa using h1) h2 h3
  · exact hs.enq h1 h2 h3

theorem InvT.same {s s' : St} (hs : InvT s) (h1 : s'.tab = s.tab) (h2 : s'.main = s.main)
    (h3 : s'.dropped = s.dropped) : InvT s' :=
  hs.tab id (fun _ => rfl) (fun _ h => h) [] (by simp [h1]) h2 h3

def markF (r : Rid) (st : SSt) (y : SEnt) : SEnt :=
  if y.rid = r ∧ y.st.inLine then { y with st := st } else y

theorem markF_rid (r : Rid) (st : SSt) (y : SEnt) : (markF r st y).rid = y.rid := by
  unfold markF; split <;> rfl

theorem mark_tab (r : Rid) (st : SSt) {s s' : St} (hs : InvT s) (h1 : s'.tab = mark s.tab r st)
    (h2 : s'.main = s.main) (h3 : s'.dropped = s.dropped) : InvT s' :=
  hs.tab (markF r st) (markF_rid r st) (fun y hy => by unfold markF; split <;> simp_all) []
    (by rw [h1]; simp [mark, markF]) h2 h3

/-- A server step that moves queued entries of request `r` to `st` (`start`, `cancelE`). -/
theorem queued_tab (r : Rid) (st : SSt) {s s' : St} (hs : InvT s)
    (h1 : s'.tab = s.tab.map fun y => if y.rid = r ∧ y.st = .queued then { y with st := st } else y)
    (h2 : s'.main = s.main) (h3 : s'.dropped = s.dropped) : InvT s' :=
  hs.tab (fun y => if y.rid = r ∧ y.st = .queued then { y with st := st } else y)
    (fun y => by by_cases h : y.rid = r ∧ y.st = .queued <;> simp [h])
    (fun y hy => by
      by_cases h : y.rid = r ∧ y.st = .queued
      · rw [h.2] at hy; simp [SSt.inLine] at hy
      · simp only [h, ite_false]; exact hy) []
    (by rw [h1]; simp) h2 h3

theorem invT_step {cfg : Cfg} (ht : cfg.noTips = false) {s : St} (hs : InvT s) (a : Act) :
    InvT (step cfg s a) := by
  cases a with
  | land r =>
    simp only [step]; split
    · next y hy =>
      split
      · next hq =>
        have h2 : InvT { s with tab := mark s.tab r .landed } := mark_tab r .landed hs rfl rfl rfl
        have hf : findR (mark s.tab r .landed) r = some { y with st := .landed } := by
          have : mark s.tab r .landed = s.tab.map (markF r .landed) := by simp [mark, markF]
          rw [this, findR_map _ (markF_rid r .landed), hy]
          simp [markF, (findR_mem hy).2, hq]
        have hnot : Commit.land r y.v ∉ s.main ∧ Commit.land r y.v ∉ s.dropped := by
          constructor <;> intro h
          · obtain ⟨z, hz, hn⟩ := hs.land r y.v (Or.inl h); rw [hy] at hz; cases hz; simp_all
          · obtain ⟨z, hz, hn⟩ := hs.land r y.v (Or.inr h); rw [hy] at hz; cases hz; simp_all
        refine ⟨fun r' v h => ?_, fun c h1 h2 => ?_⟩
        · simp only [List.mem_append, List.mem_singleton] at h
          rcases h with (h | h) | h
          · exact h2.land r' v (Or.inl h)
          · cases h; exact ⟨_, hf, by simp [SSt.inLine]⟩
          · exact h2.land r' v (Or.inr h)
        · simp only [List.mem_append, List.mem_singleton] at h1
          rcases h1 with h1 | rfl
          · exact hs.back c h1 h2
          · exact absurd h2 hnot.2
      · exact hs
    · exact hs
  | reject r => exact mark_tab r .rejected hs rfl rfl rfl
  | noop r => exact mark_tab r .noop hs rfl rfl rfl
  | start r =>
    simp only [step]; split
    · split
      · exact queued_tab r .landing hs rfl rfl rfl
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
  | commitFly k =>
    simp only [step]; split
    · split
      · exact hs.enqR rfl rfl rfl
      · exact hs
    · exact hs
  | cancelSrv m e got =>
    simp only [step]; split
    · split
      · split
        · next t sp hc =>
          have h0 : InvT { s with tab := t } := by
            rcases cancelOn_tab _ _ _ _ _ _ hc with rfl | rfl
            · exact hs
            · exact queued_tab _ .canceled hs rfl rfl rfl
          split
          · exact h0.same rfl rfl rfl
          · exact h0.same rfl rfl rfl
        · split <;> exact hs.same rfl rfl rfl
      · exact hs
    · exact hs
  | fwdCancel m e =>
    simp only [step]; split
    · split
      · split
        all_goals first
          | exact hs.same rfl rfl rfl
          | exact hs
          | (split
             · split
               · exact queued_tab _ .canceled hs rfl rfl rfl
               · split <;> exact hs.same rfl rfl rfl
             · exact hs.same rfl rfl rfl)
      · exact hs
    · exact hs
  | cancelSup m e =>
    simp only [step]; split
    · split
      · split
        · exact queued_tab _ .canceled hs rfl rfl rfl
        · split <;> exact hs.same rfl rfl rfl
      · split <;> exact hs.same rfl rfl rfl
    · exact hs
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
    simp only [step]; split
    · exact hs
    · split
      · exact hs.same rfl rfl rfl
      · next hc =>
        simp only [ht, Bool.not_false, Bool.true_and, Bool.or_eq_true, not_or,
          Bool.not_eq_true, List.any_eq_false] at hc
        obtain ⟨⟨-, hd⟩, hl⟩ := hc
        have add : ∀ c ∈ s.main ++ (s.lmain m).filter (· ∉ s.main), c ∈ s.main ∨
            (c ∉ s.dropped ∧ c.isLand = false) := by
          intro c h
          simp only [List.mem_append] at h
          rcases h with h | h
          · exact Or.inl h
          · exact Or.inr ⟨by simpa using hd c h, by simpa using hl c h⟩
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
        split
        · exact go _ rfl rfl add
        · exact go _ rfl rfl add
  | sendEnq m e got =>
    simp only [step]; split
    · split
      · split
        · exact hs.same rfl rfl rfl
        · exact hs.enqR rfl rfl rfl
      · exact hs
    all_goals exact hs
  | _ =>
    exact hs.same (by simp only [step]; try ((repeat' split) <;> rfl))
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

theorem no_push_dropped {cfg : Cfg} (ht : cfg.noTips = false) (s : St) (m : Nat) (got : Bool)
    {c : Commit} (h : c ∈ (step cfg s (.pushMain m got)).main) (hn : c ∉ s.main) :
    c ∉ s.dropped := by
  simp only [step] at h; split at h
  · exact absurd h hn
  · split at h
    · exact absurd h hn
    · next hc =>
      simp only [ht, Bool.not_false, Bool.true_and, Bool.or_eq_true, not_or,
        Bool.not_eq_true, List.any_eq_false] at hc
      have : c ∈ s.main ++ (s.lmain m).filter (· ∉ s.main) := by split at h <;> exact h
      simp only [List.mem_append] at this
      rcases this with h' | h'
      · exact absurd h' hn
      · simpa using hc.1.2 c h'

theorem push_keeps_base {cfg : Cfg} (hb : cfg.noBase = false) (s : St) (m : Nat) (got : Bool)
    (h : (step cfg s (.pushMain m got)).main ≠ s.main) : ∀ c ∈ s.smain m, c ∈ s.main := by
  simp only [step] at h; split at h
  · exact absurd rfl h
  · split at h
    · exact absurd rfl h
    · next hc =>
      simp only [hb, Bool.not_false, Bool.true_and, Bool.or_eq_true, not_or,
        Bool.not_eq_true] at hc
      have := hc.1.1
      simpa [sub] using this

end Upstream
