import AigitFormal.Upstream.Model

/-!
# (c) A mail runs at most once on its machine, and exactly once once the connection holds

`aigit upstream at` puts an aigit command in a machine's mailbox on the server. The machine's
service runs each mail it receives unless its number is already recorded, records the number
on disk, and tells the server, which then deletes it.

Premise (`Cfg.atomicMail`): running a mail and recording its number are one step: a crash
comes before both or after both. `Counter.lean` shows that without it a crash runs a mail
twice.

* `mail_at_most_once`: in every reachable state, every mail has run at most once, whatever
  the network lost, duplicated or reordered and however often the service was killed.
* `mail_exactly_once`: from any reachable state, once the server sends a posted mail, the
  machine receives it and the server receives the answer (three deliveries, no loss), that
  mail has run exactly once and is out of the mailbox.
* `mail_stays_once`: after that, nothing makes it run again.
-/

set_option linter.unusedSimpArgs false

namespace Upstream

structure InvC (s : St) : Prop where
  ex   : ∀ m, s.execd m = s.done m
  nd   : ∀ m, (s.done m).Nodup
  ran  : ∀ m, s.ran m = []
  box  : ∀ m k, k ∈ s.box m → k ∈ s.posted m
  gone : ∀ m k, k ∈ s.posted m → k ∉ s.box m → k ∈ s.done m
  ack  : ∀ m k, Up.done m k ∈ s.up → k ∈ s.done m

theorem invC_init : InvC St.init := by
  constructor <;> simp [St.init]

macro "inv_tac" h:ident : tactic => `(tactic| (
  obtain ⟨_, _, _, _, _, _⟩ := $h
  constructor <;> intros
  all_goals (try simp_all [upd_apply])
  all_goals (try split at *)
  all_goals (try split)
  all_goals (try simp_all [upd_apply, List.nodup_append])
  all_goals (try (cases ‹_ ∨ _› <;> simp_all [List.mem_of_mem_erase]))
  all_goals (intro a ha hak; subst hak; contradiction)))

theorem invC_step {cfg : Cfg} (hc : cfg.atomicMail = true) {s : St} (hs : InvC s) (a : Act) :
    InvC (step cfg s a) := by
  cases a with
  | dropUp u =>
    simp only [step]
    exact { hs with ack := fun m k h => hs.ack m k (List.mem_of_mem_erase h) }
  | recvUp u =>
    simp only [step]; split
    · next hu =>
      cases u with
      | done m k =>
        simp only [onUp]
        refine { hs with ack := fun m' k' h => hs.ack m' k' (List.mem_of_mem_erase h),
                         box := ?_, gone := ?_ }
        · intro m' k' h
          simp only [upd_apply] at h; split at h
          · subst_vars; exact hs.box _ _ (List.mem_filter.mp h).1
          · exact hs.box _ _ h
        · intro m' k' hp hb
          simp only [upd_apply] at hb; split at hb
          · subst_vars
            by_cases hk : k' = k
            · subst hk; exact hs.ack _ _ hu
            · exact hs.gone _ _ hp (fun h => hb (List.mem_filter.mpr ⟨h, by simpa using hk⟩))
          · exact hs.gone _ _ hp hb
      | _ => simp only [onUp] <;> (repeat' split) <;> inv_tac hs
    · exact hs
  | recvDown d =>
    simp only [step]; split
    · cases d <;> simp only [onDown] <;> (repeat' split) <;> inv_tac hs
    · exact hs
  | _ => simp only [step]; repeat' split
         all_goals inv_tac hs

theorem invC_reach {cfg : Cfg} (hc : cfg.atomicMail = true) {s : St} (h : Reach cfg s) : InvC s := by
  induction h with
  | init => exact invC_init
  | step a _ ih => exact invC_step hc ih a

theorem count_le_one {l : List Nat} (h : l.Nodup) (k : Nat) : l.count k ≤ 1 := by
  rw [List.Nodup.count h]; split <;> omega

theorem mail_at_most_once {cfg : Cfg} (hc : cfg.atomicMail = true) {s : St} (hr : Reach cfg s)
    (m k : Nat) : (s.execd m).count k ≤ 1 := by
  have hi := invC_reach hc hr
  rw [hi.ex m]; exact count_le_one (hi.nd m) k

def deliver (m k : Nat) : List Act := [.sendMail m k, .recvDown (.mail m k), .recvUp (.done m k)]

theorem recvDown_box (cfg : Cfg) (s : St) (d : Down) : (step cfg s (.recvDown d)).box = s.box := by
  simp only [step]; split
  · cases d <;> simp only [onDown] <;> (repeat' split) <;> rfl
  · rfl

theorem deliver_clears {cfg : Cfg} (hc : cfg.atomicMail = true) (s : St) (m k : Nat) :
    k ∉ (run cfg s (deliver m k)).box m := by
  simp only [run, deliver, List.foldl]
  generalize hs2 : step cfg (step cfg s (.sendMail m k)) (.recvDown (.mail m k)) = s2
  by_cases hb : k ∈ s.box m
  · have hup : Up.done m k ∈ s2.up := by
      subst hs2; simp only [step, hb, ite_true, onDown]
      simp only [List.mem_append, List.mem_singleton, or_true, ite_true]
      split <;> simp [hc]
    simp only [step, hup, ite_true, onUp, upd_same]
    simp
  · have hb2 : k ∉ s2.box m := by
      subst hs2; rw [recvDown_box]; simp [step, hb]
    simp only [step]; split
    · simp only [onUp, upd_same]; simp
    · exact hb2

theorem posted_mono (cfg : Cfg) (s : St) (a : Act) {m k : Nat} (h : k ∈ s.posted m) :
    k ∈ (step cfg s a).posted m := by
  cases a with
  | post m' k' =>
    simp only [step]; split
    · exact h
    · simp only [upd_apply]; split
      · subst_vars; simp [h]
      · exact h
  | recvUp u =>
    simp only [step]; split
    · cases u <;> simp only [onUp] <;> (repeat' split) <;> exact h
    · exact h
  | recvDown d =>
    simp only [step]; split
    · cases d <;> simp only [onDown] <;> (repeat' split) <;> exact h
    · exact h
  | _ => simp only [step]; (repeat' split) <;> exact h

theorem done_mono (cfg : Cfg) (s : St) (a : Act) {m k : Nat} (h : k ∈ s.done m) :
    k ∈ (step cfg s a).done m := by
  have hu : ∀ (l : List Nat) (m' : Nat) (x : Nat), k ∈ upd s.done m' (s.done m' ++ [x]) m := by
    intro _ m' x; simp only [upd_apply]; split
    · subst_vars; simp [h]
    · exact h
  cases a with
  | recvUp u =>
    simp only [step]; split
    · cases u <;> simp only [onUp] <;> (repeat' split) <;> exact h
    · exact h
  | recvDown d =>
    simp only [step]; split
    · cases d <;> simp only [onDown] <;> (repeat' split) <;> first | exact h | exact hu [] _ _
    · exact h
  | record m' k' =>
    simp only [step]; split
    · exact hu [] _ _
    · exact h
  | _ => simp only [step]; (repeat' split) <;> exact h

theorem run_done_mono (cfg : Cfg) {m k : Nat} :
    ∀ (as : List Act) (s : St), k ∈ s.done m → k ∈ (run cfg s as).done m
  | [], _, h => h
  | a :: as, s, h => run_done_mono cfg as _ (done_mono cfg s a h)

theorem mail_exactly_once {cfg : Cfg} (hc : cfg.atomicMail = true) {s : St} (hr : Reach cfg s)
    {m k : Nat} (hk : k ∈ s.posted m) :
    ((run cfg s (deliver m k)).execd m).count k = 1 := by
  have hr' := hr.run (deliver m k)
  have hi := invC_reach hc hr'
  have hp : k ∈ (run cfg s (deliver m k)).posted m := by
    have h1 : ∀ s' a, k ∈ s'.posted m → k ∈ (step cfg s' a).posted m :=
      fun s' a h => posted_mono cfg s' a h
    simp only [run, deliver, List.foldl]
    exact h1 _ _ (h1 _ _ (h1 _ _ hk))
  have hd := hi.gone m k hp (deliver_clears hc s m k)
  rw [hi.ex m, List.Nodup.count (hi.nd m)]; simp [hd]

theorem mail_stays_once {cfg : Cfg} (hc : cfg.atomicMail = true) {s : St} (hr : Reach cfg s)
    {m k : Nat} (h1 : (s.execd m).count k = 1) (as : List Act) :
    ((run cfg s as).execd m).count k = 1 := by
  have hi := invC_reach hc hr
  have hi' := invC_reach hc (hr.run as)
  have hk : k ∈ s.done m := by
    rw [← hi.ex m]; exact List.count_pos_iff.mp (by omega)
  have hk' := run_done_mono cfg as s hk
  rw [hi'.ex m, List.Nodup.count (hi'.nd m)]; simp [hk']

end Upstream
