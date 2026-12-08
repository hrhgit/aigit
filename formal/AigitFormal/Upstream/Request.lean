import AigitFormal.Upstream.Model

/-!
# (d) A landing request is neither lost nor queued twice across disconnects

The local service asks the server to queue each local request that is still waiting, with the
request id `(machine, local entry number)`; it resends after every reconnect, after every
crash, as often as it likes. The server's request table answers a known id with the saved
answer and does not queue it again.

Premise (`Cfg.keepRids`): the server remembers a request id for as long as the machine may
resend it. The core keeps them for 7 days; `Counter.lean` shows a request queued twice when an
id is forgotten while the machine still resends it.

* `enqueued_once`: every request id is put into the server's queue at most once.
* `lands_once`: every request id lands at most once (`InvD.acc`: queued + landed + rejected
  accounts for each time it was queued).
* `request_kept`: nothing (a crash of the service included) removes a local request or
  changes its version.
* `request_reaches`: whatever happened before, once the service sends it and the server reads
  it, the server knows the request; `run_rids_mono`: and keeps knowing it.
-/

set_option linter.unusedSimpArgs false

namespace Upstream

/-- The request of each landing commit. -/
def landRids : List Commit → List Rid
  | [] => []
  | .land r _ :: cs => r :: landRids cs
  | .git _ _ :: cs => landRids cs

theorem landRids_append (a b : List Commit) : landRids (a ++ b) = landRids a ++ landRids b := by
  induction a with
  | nil => rfl
  | cons c cs ih => cases c <;> simp [landRids, ih]

structure InvD (s : St) : Prop where
  nd  : s.enqLog.Nodup
  sub : ∀ r ∈ s.enqLog, r ∈ s.rids
  acc : ∀ r, (s.queue.map Prod.fst).count r + (landRids s.landings).count r + s.rejected.count r
        = s.enqLog.count r

theorem invD_init : InvD St.init := by
  constructor <;> simp [St.init, landRids]

theorem invD_step {cfg : Cfg} (hk : cfg.keepRids = true) {s : St} (hs : InvD s) (a : Act) :
    InvD (step cfg s a) := by
  cases a with
  | land =>
    simp only [step]; split
    · exact ⟨hs.1, hs.2, hs.3⟩
    · next r v rest hq =>
      refine ⟨hs.nd, hs.sub, fun r' => ?_⟩
      have := hs.acc r'
      rw [hq] at this
      simp only [List.map_cons, List.count_cons, landRids_append, landRids, List.count_append] at this ⊢
      simp at this ⊢; omega
  | reject =>
    simp only [step]; split
    · exact ⟨hs.1, hs.2, hs.3⟩
    · next r v rest hq =>
      refine ⟨hs.nd, hs.sub, fun r' => ?_⟩
      have := hs.acc r'
      rw [hq] at this
      simp only [List.map_cons, List.count_cons, List.count_append] at this ⊢
      simp at this ⊢; omega
  | expire r => simp only [step, hk]; exact ⟨hs.1, hs.2, hs.3⟩
  | recvUp u =>
    simp only [step]; split
    · cases u with
      | enq r v =>
        simp only [onUp]; split
        · exact ⟨hs.1, hs.2, hs.3⟩
        · next hr =>
          refine ⟨?_, ?_, fun r' => ?_⟩
          · rw [List.nodup_append]
            exact ⟨hs.nd, by simp, fun a ha b hb => by
              simp at hb; subst hb; intro h; subst h; exact hr (hs.sub _ ha)⟩
          · intro r' h; simp at h; rcases h with h | h
            · simp [hs.sub _ h]
            · simp [h]
          · have := hs.acc r'
            simp only [List.map_append, List.count_append] at this ⊢
            simp at this ⊢; omega
      | done m k => exact ⟨hs.1, hs.2, hs.3⟩
      | push c => simp only [onUp]; split <;> exact ⟨hs.1, hs.2, hs.3⟩
    · exact ⟨hs.1, hs.2, hs.3⟩
  | recvDown d =>
    simp only [step]; split
    · cases d <;> simp only [onDown] <;> (repeat' split) <;> exact ⟨hs.1, hs.2, hs.3⟩
    · exact ⟨hs.1, hs.2, hs.3⟩
  | _ => simp only [step]; (repeat' split) <;> exact ⟨hs.1, hs.2, hs.3⟩

theorem invD_reach {cfg : Cfg} (hk : cfg.keepRids = true) {s : St} (h : Reach cfg s) : InvD s := by
  induction h with
  | init => exact invD_init
  | step a _ ih => exact invD_step hk ih a

theorem enqueued_once {cfg : Cfg} (hk : cfg.keepRids = true) {s : St} (hr : Reach cfg s)
    (r : Rid) : s.enqLog.count r ≤ 1 := by
  rw [List.Nodup.count (invD_reach hk hr).nd]; split <;> omega

theorem lands_once {cfg : Cfg} (hk : cfg.keepRids = true) {s : St} (hr : Reach cfg s)
    (r : Rid) : (landRids s.landings).count r ≤ 1 := by
  have hi := invD_reach hk hr
  have := hi.acc r
  have := enqueued_once hk hr r
  omega

theorem rids_mono {cfg : Cfg} (hk : cfg.keepRids = true) (s : St) (a : Act) {r : Rid}
    (h : r ∈ s.rids) : r ∈ (step cfg s a).rids := by
  cases a with
  | expire r' => simp only [step, hk]; exact h
  | recvUp u =>
    simp only [step]; split
    · cases u <;> simp only [onUp] <;> (repeat' split) <;> simp [h]
    · exact h
  | recvDown d =>
    simp only [step]; split
    · cases d <;> simp only [onDown] <;> (repeat' split) <;> exact h
    · exact h
  | _ => simp only [step]; (repeat' split) <;> exact h

theorem run_rids_mono {cfg : Cfg} (hk : cfg.keepRids = true) {r : Rid} :
    ∀ (as : List Act) (s : St), r ∈ s.rids → r ∈ (run cfg s as).rids
  | [], _, h => h
  | a :: as, s, h => run_rids_mono hk as _ (rids_mono hk s a h)

/-- A request on the local center is never lost by anything, a crash of the service included:
its entry stays, with the same version. -/
theorem recon_keeps {h : List Commit} {q : Nat → Option Entry} {e v : Nat} {st : EState}
    (hq : q e = some ⟨v, st⟩) : ∃ st', recon h q e = some ⟨v, st'⟩ := by
  simp only [recon, hq]
  split
  · next heq => cases heq; split <;> exact ⟨_, rfl⟩
  · exact ⟨_, rfl⟩

/-- A request on the local center is never lost by anything, a crash of the service included:
its entry stays, with the same version. -/
theorem request_kept (cfg : Cfg) (s : St) (a : Act) {m e : Nat} {v : Nat} {st : EState}
    (h : s.lq m e = some ⟨v, st⟩) : ∃ st', (step cfg s a).lq m e = some ⟨v, st'⟩ := by
  have keep := (⟨st, h⟩ : ∃ st', s.lq m e = some ⟨v, st'⟩)
  cases a with
  | request m' e' v' =>
    simp only [step]; split
    · next hn =>
      simp only [upd_apply]
      by_cases h1 : m = m' <;> by_cases h2 : e = e' <;>
        simp_all [upd_apply]
    · exact keep
  | recvUp u =>
    simp only [step]; split
    · cases u <;> simp only [onUp] <;> (repeat' split) <;> exact keep
    · exact keep
  | recvDown d =>
    simp only [step]; split
    · cases d with
      | main m' hh =>
        simp only [onDown]; split
        · simp only [upd_apply]; split
          · subst_vars; exact recon_keeps h
          · exact keep
        · exact keep
      | mail m' k => simp only [onDown]; (repeat' split) <;> exact keep
      | rejected r =>
        simp only [onDown]; split
        · simp only [upd_apply]
          by_cases h1 : m = r.m <;> by_cases h2 : e = r.e <;>
            simp_all [upd_apply]
        · exact keep
    · exact keep
  | _ => simp only [step]; (repeat' split) <;> exact keep

/-- Once connected: sending the request and the server reading it puts it in the server's
request table, whatever happened before (resends, losses, crashes). -/
theorem request_reaches {cfg : Cfg} {s : St} {m e v : Nat}
    (h : s.lq m e = some ⟨v, .waiting⟩) :
    ⟨m, e⟩ ∈ (run cfg s [.sendEnq m e, .recvUp (.enq ⟨m, e⟩ v)]).rids := by
  simp only [run, List.foldl, step, h]
  simp only [List.mem_append, List.mem_singleton, or_true, ite_true, onUp]
  split <;> simp_all

end Upstream
