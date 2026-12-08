import AigitFormal.Upstream.Model

/-!
# (e) A rewound server main is not silently undone

The server's main can be moved back by git to any earlier point (`rewind`). Each machine
records the server main it has seen (`seen`, `refs/aigit/upstream/seen`). When it fetches the
server main: if that main contains `seen`, or the local main carries none of the commits of
`seen` it lacks, the fetched main becomes `seen`; otherwise the machine is `rewound`: it
neither follows the server (its main is not contained in the fetched one) nor pushes
(`gaps.md` 9). The person then resets the local main to the fetched server main (`reset`).

This is the rule `gaps.md` 9 states; `Cfg.codeSeen` is the plugin as it is, where `seen` moves
only to a main that contains it, and `Counter.lean` shows it undoing a rewind.

* `no_push_dropped`: with that rule, a push by machine `m` adds to the server's main only
  commits `m` never recorded as seen, or commits the server main `m` last fetched still has.
  So a commit `m` saw on the server and then saw dropped by a rewind is never sent back by
  `m`, however the steps interleave and however often the main is rewound. A commit the
  machine never saw (it pushed it and lost the answer) can come back:
  `rewind_undone_if_unseen`.
-/

set_option linter.unusedSimpArgs false

namespace Upstream

def Commit.isLoc : Commit → Bool
  | .loc _ _ => true
  | _ => false

/-- Made with git and recorded, or the server's landing: never a local landing. -/
def Good (s : St) (c : Commit) : Prop := (∀ m n, c = .git m n → c ∈ s.made) ∧ c.isLoc = false

structure InvR (s : St) : Prop where
  main  : ∀ c ∈ s.main, Good s c
  smain : ∀ m, ∀ c ∈ s.smain m, Good s c
  known : ∀ m, ∀ c ∈ s.known m, Good s c
  lgit  : ∀ m, ∀ c ∈ s.lmain m, ∀ m' n, c = .git m' n → c ∈ s.made
  seen  : ∀ m, ∀ c ∈ s.lmain m, c ∈ s.known m → c ∈ s.seen m
  cover : ∀ m, (∀ c ∈ s.smain m, c ∈ s.seen m) ∨ (∃ c ∈ s.lmain m, c ∈ s.seen m ∧ c ∉ s.smain m)

theorem Good.mono {s s' : St} {c : Commit} (h : Good s c) (hm : ∀ c, c ∈ s.made → c ∈ s'.made) :
    Good s' c := ⟨fun m n hc => hm _ (h.1 m n hc), h.2⟩

theorem invR_init : InvR St.init := by
  constructor <;> simp [St.init]

theorem upd_mem {α : Type} {f : Nat → List α} {m m' : Nat} {l : List α} {c : α}
    (h : c ∈ upd f m l m') : (m' = m ∧ c ∈ l) ∨ (m' ≠ m ∧ c ∈ f m') := by
  simp only [upd_apply] at h; split at h
  · exact Or.inl ⟨by assumption, h⟩
  · exact Or.inr ⟨by assumption, h⟩

theorem invR_step {cfg : Cfg} (hc : cfg.codeSeen = false) {s : St} (hs : InvR s) (a : Act) :
    InvR (step cfg s a) := by
  cases a with
  | land =>
    simp only [step]; split
    · exact hs
    · refine { hs with main := fun c h => ?_ }
      simp at h; rcases h with h | rfl
      · exact hs.main c h
      · exact ⟨by simp, rfl⟩
  | rewind n => exact { hs with main := fun c h => hs.main c (List.mem_of_mem_take h) }
  | gitCommit m n =>
    simp only [step]; split
    · exact hs
    · next hn =>
      have mono : ∀ c, c ∈ s.made → c ∈ s.made ++ [.git m n] := fun c h => by simp [h]
      refine ⟨fun c h => (hs.main c h).mono mono, fun m' c h => (hs.smain m' c h).mono mono,
        fun m' c h => (hs.known m' c h).mono mono, fun m' c h m'' n' he => ?_,
        fun m' c h hk => ?_, fun m' => ?_⟩
      · rcases upd_mem h with ⟨_, h⟩ | ⟨_, h⟩
        · simp at h; rcases h with h | rfl
          · exact mono _ (hs.lgit _ c h m'' n' he)
          · simp
        · exact mono _ (hs.lgit _ c h m'' n' he)
      · rcases upd_mem h with ⟨rfl, h⟩ | ⟨_, h⟩
        · simp at h; rcases h with h | rfl
          · exact hs.seen _ c h hk
          · exact absurd ((hs.known _ _ hk).1 _ _ rfl) hn
        · exact hs.seen _ c h hk
      · simp only [upd_apply]; split
        · subst_vars; rcases hs.cover m' with h | ⟨c, hc, h⟩
          · exact Or.inl h
          · exact Or.inr ⟨c, by simp [hc], h⟩
        · exact hs.cover m'
  | localLand m e =>
    simp only [step]; split
    · split
      · refine { hs with lgit := fun m' c h m'' n' he => ?_, seen := fun m' c h hk => ?_,
                         cover := fun m' => ?_ }
        · rcases upd_mem h with ⟨_, h⟩ | ⟨_, h⟩
          · simp at h; rcases h with h | rfl
            · exact hs.lgit _ c h m'' n' he
            · cases he
          · exact hs.lgit _ c h m'' n' he
        · rcases upd_mem h with ⟨rfl, h⟩ | ⟨_, h⟩
          · simp at h; rcases h with h | rfl
            · exact hs.seen _ c h hk
            · exact absurd (hs.known _ _ hk).2 (by simp [Commit.isLoc])
          · exact hs.seen _ c h hk
        · simp only [upd_apply]; split
          · subst_vars; rcases hs.cover m' with h | ⟨c, hc, h⟩
            · exact Or.inl h
            · exact Or.inr ⟨c, by simp [hc], h⟩
          · exact hs.cover m'
      · exact hs
    · exact hs
  | reset m =>
    simp only [step]
    refine { hs with known := fun m' c h => ?_, lgit := fun m' c h => ?_,
                     seen := fun m' c h hk => ?_, cover := fun m' => ?_ }
    · rcases upd_mem h with ⟨rfl, h⟩ | ⟨_, h⟩
      · simp at h; rcases h with h | h
        · exact hs.known _ c h
        · exact hs.smain _ c h
      · exact hs.known _ c h
    · rcases upd_mem h with ⟨_, h⟩ | ⟨_, h⟩
      · exact fun m'' n' he => (hs.smain _ c h).1 m'' n' he
      · exact hs.lgit _ c h
    · rcases upd_mem h with ⟨rfl, h⟩ | ⟨hne, h⟩
      · simp [h]
      · simp only [upd_apply, hne, ite_false] at hk ⊢
        exact hs.seen _ c h hk
    · simp only [upd_apply]; split
      · subst_vars; exact Or.inl (fun c h => h)
      · exact hs.cover m'
  | fetchMain m =>
    simp only [step, hc]; split
    · next hcond =>
      refine { hs with smain := fun m' c h => ?_, known := fun m' c h => ?_,
                       seen := fun m' c h hk => ?_, cover := fun m' => ?_ }
      · rcases upd_mem h with ⟨_, h⟩ | ⟨_, h⟩
        · exact hs.main c h
        · exact hs.smain _ c h
      · rcases upd_mem h with ⟨_, h⟩ | ⟨_, h⟩
        · simp at h; rcases h with h | h
          · exact hs.known _ c h
          · exact hs.main c h
        · exact hs.known _ c h
      · simp only [upd_apply] at hk ⊢; split
        · next hm =>
          subst hm; simp at hk
          rcases hk with hk | hk
          · have hseen := hs.seen _ c h hk
            simp [sub, carries, List.all_eq_true, List.any_eq_true] at hcond
            rcases hcond with h1 | h1
            · exact h1 c hseen
            · exact h1 c h hseen
          · exact hk
        · next hm => simp [hm] at hk; exact hs.seen _ c h hk
      · simp only [upd_apply]; split
        · subst_vars; exact Or.inl (fun c h => h)
        · exact hs.cover m'
    · next hcond =>
      refine { hs with smain := fun m' c h => ?_, cover := fun m' => ?_ }
      · rcases upd_mem h with ⟨_, h⟩ | ⟨_, h⟩
        · exact hs.main c h
        · exact hs.smain _ c h
      · simp only [upd_apply]; split
        · subst_vars
          simp [sub, carries, List.all_eq_true, List.any_eq_true] at hcond
          obtain ⟨_, c, hc, h1, h2⟩ := hcond
          exact Or.inr ⟨c, hc, h1, h2⟩
        · exact hs.cover m'
  | follow m =>
    simp only [step]; split
    · next hsub =>
      have hcov : ∀ c ∈ s.smain m, c ∈ s.seen m := by
        rcases hs.cover m with h | ⟨c, hc, h1, h2⟩
        · exact h
        · simp [sub, List.all_eq_true] at hsub; exact absurd (hsub c hc) h2
      refine { hs with lgit := fun m' c h => ?_, seen := fun m' c h hk => ?_,
                       cover := fun m' => ?_ }
      · rcases upd_mem h with ⟨_, h⟩ | ⟨_, h⟩
        · exact fun m'' n' he => (hs.smain _ c h).1 m'' n' he
        · exact hs.lgit _ c h
      · rcases upd_mem h with ⟨rfl, h⟩ | ⟨_, h⟩
        · exact hcov c h
        · exact hs.seen _ c h hk
      · simp only [upd_apply]; split
        · subst_vars; exact Or.inl hcov
        · exact hs.cover m'
    · exact hs
  | pushMain m =>
    simp only [step, hc, Bool.false_eq_true, ite_false]; split
    · exact hs
    · split
      · exact hs
      · next hl =>
        refine { hs with main := fun c h => ?_ }
        simp at h; rcases h with h | ⟨h, _⟩
        · exact hs.main c h
        · have hnl : c.isLand = false := by
            simp [List.any_eq_true, List.mem_filter] at hl
            cases hc' : c.isLand
            · rfl
            · exact absurd hc' (by simpa using hl c h ‹_›)
          refine ⟨hs.lgit _ c h, ?_⟩
          cases c <;> simp_all [Commit.isLand, Commit.isLoc]
  | _ => simp only [step]; (repeat' split) <;> exact ⟨hs.1, hs.2, hs.3, hs.4, hs.5, hs.6⟩

theorem invR_reach {cfg : Cfg} (hc : cfg.codeSeen = false) {s : St} (h : Reach cfg s) :
    InvR s := by
  induction h with
  | init => exact invR_init
  | step a _ ih => exact invR_step hc ih a

theorem no_push_dropped {cfg : Cfg} (hc : cfg.codeSeen = false) {s : St} (hr : Reach cfg s)
    {m : Nat} {c : Commit} (h : c ∈ (step cfg s (.pushMain m)).main) (hnew : c ∉ s.main)
    (hk : c ∈ s.known m) : c ∈ s.smain m := by
  have hi := invR_reach hc hr
  simp only [step, hc, Bool.false_eq_true, ite_false] at h; split at h
  · exact absurd h hnew
  · next hguard =>
    split at h
    · exact absurd h hnew
    · simp at h; rcases h with h | ⟨h, _⟩
      · exact absurd h hnew
      · have hseen := hi.seen m c h hk
        simp [carries, List.any_eq_true] at hguard
        exact hguard.2 c h hseen

end Upstream
