import AigitFormal.Upstream.Model

/-!
# (a) Only the server center makes "landed"; (b) local main only moves forward

* `landings_only_by_land`: the only action that adds a landing is the server center landing
  the head of its queue.
* `landed_by_server`: whenever a local center records one of its requests as landed, the
  server made a landing commit of that version.
* `local_main_landings`: every landing commit in a machine's main was made by the server.
* `local_main_ff`: no action takes a commit out of a machine's main (git's fast-forward: the
  new main contains the old one). This holds for every action from every state, not only
  reachable ones.
-/

set_option linter.unusedSimpArgs false

namespace Upstream

theorem local_main_ff (cfg : Cfg) (s : St) (a : Act) (m : Nat) :
    ∀ c ∈ s.lmain m, c ∈ (step cfg s a).lmain m := by
  intro c hc
  cases a with
  | recvUp u =>
    simp only [step]; split
    · cases u <;> simp only [onUp] <;> (repeat' split) <;> exact hc
    · exact hc
  | recvDown d =>
    simp only [step]; split
    · cases d with
      | main m' h =>
        simp only [onDown]; split
        · next hall =>
          simp only [upd_apply]; split
          · subst_vars; simp at hall; exact hall c hc
          · exact hc
        · exact hc
      | mail m' k => simp only [onDown]; repeat' (first | split | exact hc)
      | rejected r => simp only [onDown]; split <;> exact hc
    · exact hc
  | gitCommit m' n =>
    simp only [step]; split
    · exact hc
    · simp only [upd_apply]; split
      · subst_vars; simp [hc]
      · exact hc
  | _ => simp only [step]; repeat' (first | split | exact hc)

theorem landings_only_by_land (cfg : Cfg) (s : St) (a : Act)
    (h : (step cfg s a).landings ≠ s.landings) : a = .land := by
  cases a with
  | land => rfl
  | recvUp u =>
    exfalso; apply h; simp only [step]; split
    · cases u <;> simp only [onUp] <;> (repeat' split) <;> rfl
    · rfl
  | recvDown d =>
    exfalso; apply h; simp only [step]; split
    · cases d <;> simp only [onDown] <;> (repeat' split) <;> rfl
    · rfl
  | _ => exfalso; apply h; simp only [step] <;> (repeat' split) <;> rfl


def Made (s : St) (c : Commit) : Prop := c.isLand = true → c ∈ s.landings

structure InvA (s : St) : Prop where
  main   : ∀ c ∈ s.main, Made s c
  lmain  : ∀ m, ∀ c ∈ s.lmain m, Made s c
  pushed : ∀ c ∈ s.pushed, Made s c
  up     : ∀ c, Up.push c ∈ s.up → Made s c
  down   : ∀ m h, Down.main m h ∈ s.down → ∀ c ∈ h, Made s c
  landed : ∀ m e v, s.lq m e = some ⟨v, .landed⟩ → ∃ c ∈ s.landings, c.lands v = true

theorem lands_isLand {c : Commit} {v : Nat} (h : c.lands v = true) : c.isLand = true := by
  cases c <;> simp_all [Commit.lands, Commit.isLand]

theorem recon_landed {h : List Commit} {q : Nat → Option Entry} {e v : Nat}
    (hr : recon h q e = some ⟨v, .landed⟩) :
    q e = some ⟨v, .landed⟩ ∨ ∃ c ∈ h, c.lands v = true := by
  unfold recon at hr
  split at hr
  · next v' heq =>
    split at hr
    · next hany =>
      cases hr
      right; simpa [List.any_eq_true] using hany
    · left; rw [heq] at hr; exact heq.trans hr
  · left; assumption

theorem invA_init : InvA St.init := by
  constructor <;> simp [St.init]

/-- Where each commit of the next state comes from; the landing step is apart. -/
theorem InvA.frame {s s' : St} (hs : InvA s) (hL : s'.landings = s.landings)
    (hmain : ∀ c ∈ s'.main, c ∈ s.main ∨ c ∈ s.pushed)
    (hl : ∀ m, ∀ c ∈ s'.lmain m,
      c ∈ s.lmain m ∨ c.isLand = false ∨ ∃ m' h, Down.main m' h ∈ s.down ∧ c ∈ h)
    (hp : ∀ c ∈ s'.pushed, c ∈ s.pushed ∨ Up.push c ∈ s.up)
    (hu : ∀ c, Up.push c ∈ s'.up → Up.push c ∈ s.up ∨ ∃ m, c ∈ s.lmain m)
    (hd : ∀ m h, Down.main m h ∈ s'.down → Down.main m h ∈ s.down ∨ h = s.main)
    (hq : ∀ m e v, s'.lq m e = some ⟨v, .landed⟩ →
      s.lq m e = some ⟨v, .landed⟩ ∨ ∃ m' h, Down.main m' h ∈ s.down ∧ ∃ c ∈ h, c.lands v = true) :
    InvA s' := by
  have made : ∀ c, Made s c → Made s' c := fun c h hl => hL ▸ h hl
  constructor
  · intro c hc
    rcases hmain c hc with h | h
    · exact made c (hs.main c h)
    · exact made c (hs.pushed c h)
  · intro m c hc
    rcases hl m c hc with h | h | ⟨m', h', hd', hc'⟩
    · exact made c (hs.lmain m c h)
    · intro hl'; simp [h] at hl'
    · exact made c (hs.down m' h' hd' c hc')
  · intro c hc
    rcases hp c hc with h | h
    · exact made c (hs.pushed c h)
    · exact made c (hs.up c h)
  · intro c hc
    rcases hu c hc with h | ⟨m, h⟩
    · exact made c (hs.up c h)
    · exact made c (hs.lmain m c h)
  · intro m h hh c hc
    rcases hd m h hh with h1 | h1
    · exact made c (hs.down m h h1 c hc)
    · subst h1; exact made c (hs.main c hc)
  · intro m e v he
    rw [hL]
    rcases hq m e v he with h | ⟨m', h, hd', c, hc, hlv⟩
    · exact hs.landed m e v h
    · exact ⟨c, hs.down m' h hd' c hc (lands_isLand hlv), hlv⟩

macro "frame_tac" h:ident : tactic => `(tactic| (
  refine InvA.frame $h rfl ?_ ?_ ?_ ?_ ?_ ?_ <;> intros
  all_goals (try simp_all [upd_apply])
  all_goals (try split at *)
  all_goals (try simp_all [List.mem_of_mem_erase, Commit.isLand])
  all_goals (try (cases ‹_ ∨ _› <;> simp_all [List.mem_of_mem_erase, Commit.isLand]))
  all_goals (try first
    | (left; assumption)
    | exact Or.inl (List.mem_of_mem_erase ‹_›)
    | exact Or.inr ⟨_, ‹_›⟩)
  all_goals (simp only [upd_apply] at *; split at * <;> simp_all)))

theorem invA_step {cfg : Cfg} {s : St} (hs : InvA s) (a : Act) : InvA (step cfg s a) := by
  cases a with
  | land =>
    simp only [step]; split
    · exact hs
    · next r v rest hq =>
      have mono : ∀ c, Made s c → c ∈ s.landings ++ [.land r v] ∨ c.isLand = false := by
        intro c hc; cases h : c.isLand
        · simp
        · simp [hc h]
      constructor
      · intro c hc; simp at hc
        rcases hc with hc | hc
        · intro hl; simp [hs.main c hc hl]
        · subst hc; intro _; simp
      · intro m c hc hl; simp [hs.lmain m c hc hl]
      · intro c hc hl; simp [hs.pushed c hc hl]
      · intro c hc hl; simp [hs.up c hc hl]
      · intro m h hh c hc hl; simp [hs.down m h hh c hc hl]
      · intro m e v' he
        obtain ⟨c, hc, hl⟩ := hs.landed m e v' he
        exact ⟨c, by simp [hc], hl⟩
  | reject => simp only [step]; split
                <;> (first | exact hs | frame_tac hs)
  | mergeGit c => simp only [step]; split
                <;> (first | exact hs | frame_tac hs)
  | post m k => simp only [step]; split <;> (first | exact hs | frame_tac hs)
  | sendMain m => simp only [step]; frame_tac hs
  | sendMail m k => simp only [step]; split <;> (first | exact hs | frame_tac hs)
  | sendRejected r => simp only [step]; split <;> (first | exact hs | frame_tac hs)
  | expire r => simp only [step]; split <;> (first | exact hs | frame_tac hs)
  | dupUp u => simp only [step]; split <;> (first | exact hs | frame_tac hs)
  | dupDown d => simp only [step]; split <;> (first | exact hs | frame_tac hs)
  | dropUp u => simp only [step]; frame_tac hs
  | dropDown d => simp only [step]; frame_tac hs
  | disconnect => simp only [step]; frame_tac hs
  | request m e v => simp only [step]; split <;> (first | exact hs | frame_tac hs)
  | gitCommit m n => simp only [step]; split <;> (first | exact hs | frame_tac hs)
  | sendEnq m e => simp only [step]; split <;> (first | exact hs | frame_tac hs)
  | sendPush m c => simp only [step]; split <;> (first | exact hs | frame_tac hs)
  | record m k => simp only [step]; split <;> (first | exact hs | frame_tac hs)
  | crash m => simp only [step]; frame_tac hs
  | recvUp u =>
    simp only [step]; split
    · cases u with
      | enq r v => simp only [onUp]; split <;> frame_tac hs
      | done m k => simp only [onUp]; frame_tac hs
      | push c => simp only [onUp]; split <;> frame_tac hs
    · exact hs
  | recvDown d =>
    simp only [step]; split
    · next hd =>
      cases d with
      | main m h =>
        simp only [onDown]; split
        · refine hs.frame rfl (fun c hc => Or.inl hc) ?_ (fun c hc => Or.inl hc)
            (fun c hc => Or.inl hc) (fun m h hh => Or.inl (List.mem_of_mem_erase hh)) ?_
          · intro m' c hc
            simp only [upd_apply] at hc; split at hc
            · subst_vars; exact Or.inr (Or.inr ⟨_, _, hd, hc⟩)
            · exact Or.inl hc
          · intro m' e v he
            simp only [upd_apply] at he; split at he
            · subst_vars
              rcases recon_landed he with h1 | ⟨c, hc, hl⟩
              · exact Or.inl h1
              · exact Or.inr ⟨_, _, hd, c, hc, hl⟩
            · exact Or.inl he
        · frame_tac hs
      | mail m k => simp only [onDown]; repeat' split
                    all_goals frame_tac hs
      | rejected r => simp only [onDown]; split <;> frame_tac hs
    · exact hs

theorem invA_reach {cfg : Cfg} {s : St} (h : Reach cfg s) : InvA s := by
  induction h with
  | init => exact invA_init
  | step a _ ih => exact invA_step ih a

theorem landed_by_server {cfg : Cfg} {s : St} (hr : Reach cfg s) {m e v : Nat}
    (h : s.lq m e = some ⟨v, .landed⟩) : ∃ r, Commit.land r v ∈ s.landings := by
  obtain ⟨c, hc, hl⟩ := (invA_reach hr).landed m e v h
  cases c with
  | land r v' => simp [Commit.lands] at hl; subst hl; exact ⟨r, hc⟩
  | git _ _ => simp [Commit.lands] at hl

theorem local_main_landings {cfg : Cfg} {s : St} (hr : Reach cfg s) {m : Nat} {c : Commit}
    (hc : c ∈ s.lmain m) (hl : c.isLand = true) : c ∈ s.landings :=
  (invA_reach hr).lmain m c hc hl

end Upstream
