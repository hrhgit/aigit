import AigitFormal.Workdir.Model

/-! Safety under arbitrary finite interruptions of a recovery. An external edit
    between attempts gives a fresh scene. Retry equivalence concerns the suffix
    after the last edit, whereas preservation applies separately at each cut. -/
namespace Workdir

variable {p : Plan} {s : Scene}

theorem no_backfill (h : s.log ≠ .clear) : sample p s = none := by
  simp [sample, h]

theorem unsettled_keeps_scene (h : verdict p s = .unsettled) (cuts : List Cut) :
    run p s cuts = s ∧ publish p s = none := by
  have hl : s.log ≠ .clear := by
    intro clear
    simp [verdict, clear] at h
  constructor
  · induction cuts with
    | nil => rfl
    | cons cut cuts ih =>
      change run p (recover p s cut) cuts = s
      simpa only [recover, h] using ih
  · simp [publish, recover, h, no_backfill hl]

/-- Even a later complete commit cannot turn a partially received first
    commit into evidence of receipt. -/
theorem incomplete_refused (c : Commit) (hw : s.log = .writing)
    (hs : s.tip.atStart = false) (hc : firstTouch p s.tip = some c)
    (incomplete : complete p c = false) : verdict p s = .unsettled := by
  simp [verdict, hw, beforeMove, hs, hc, incomplete]

theorem received_requires_evidence (hw : s.log = .writing) :
    verdict p s = .received ↔ containsTarget p s = false ∧ s.tip.atStart = false ∧
      s.tip.sameBranch = true ∧ ∃ c, firstTouch p s.tip = some c ∧ complete p c = true := by
  cases hc : firstTouch p s.tip <;>
    simp [verdict, hw, beforeMove, hc] <;> grind

theorem received_all_entries (c : Commit) (h : complete p c = true) :
    p.installed = true ∧ p.index.paths ≠ [] ∧
    (∀ x ∈ p.index.paths, c.parent x ≠ c.tree x ∧ c.tree x = p.index.after x) ∧
    (∀ x ∈ p.peer.paths, x ∉ p.index.paths → c.tree x = p.peer.after x) := by
  simp [complete, List.all_eq_true] at h
  exact ⟨h.1.1.2, h.1.1.1, h.1.2, fun x hx hn => (h.2 x hx).resolve_left hn⟩

theorem stale_join_refused (parent target : Nat) (h : s.log = .joining parent target)
    (later : s.tip.atStart = false) (stale : parent ≠ s.tip.id ∨ target ≠ p.target) :
    verdict p s = .unsettled := by
  simp [verdict, h, later, undone]
  grind

theorem undone_requires_both (h : verdict p s = .undone) :
    s.tip.sameBranch = true ∧ s.tip.atStart = true ∧
    (∀ x ∈ p.files.paths, s.files x = p.files.before x) ∧
    (∀ x ∈ p.index.paths, s.index x = p.index.before x) := by
  have hu : undone p s = true := by
    unfold verdict beforeMove at h
    split at h <;> repeat' first | contradiction | split at h | assumption
  simp [undone, List.all_eq_true] at hu
  refine ⟨hu.1.1.1, hu.1.1.2, hu.1.2, ?_⟩
  intro x hx
  simpa [hx] using hu.2.1 x hx

theorem resume_requires_evidence (h : verdict p s = .resume) :
    s.log = .pending .unchanged true ∧ s.tip.sameBranch = true ∧
    s.tip.atStart = true ∧ p.installed = true ∧
    (∀ x ∈ p.files.paths, s.files x = p.files.after x) ∧
    (∀ x ∈ p.index.paths, s.index x = p.index.after x) ∧
    (∀ x ∈ p.peer.paths, x ∉ p.index.paths → s.index x = p.peer.after x) := by
  unfold verdict beforeMove at h
  split at h <;> repeat' split at h
  all_goals try contradiction
  rename_i stamp rest log ok
  simp [ready, List.all_eq_true] at ok
  rcases ok with ⟨⟨⟨⟨⟨⟨branch, atStart⟩, unchanged⟩, restMatch⟩, installed⟩, files⟩,
                  recorded, others⟩
  refine ⟨by simp [log, unchanged, restMatch], branch, atStart, installed, files, ?_, ?_⟩
  · intro x hx
    simpa [hx] using recorded x hx
  · intro x hx hn
    simpa [hn] using others x hx

private theorem resume_origin (cut : Cut) (h : verdict p (recover p s cut) = .resume) :
    verdict p s = .resume := by
  have pending := (resume_requires_evidence h).1
  cases hv : verdict p s <;> cases cut <;>
    simp [recover, hv, release, rollback] at pending h ⊢ <;>
    simp [verdict, pending] at hv <;> grind

private theorem preserves_cut (p : Plan) (s : Scene) (cut : Cut) (x : Path) :
    let next := recover p s cut
    (next.tip = s.tip ∨ verdict p s = .resume ∧ next.tip = resumedTip p) ∧
    (s.files x ≠ p.files.after x ∨ x ∉ p.files.paths → next.files x = s.files x) ∧
    (s.index x ≠ p.index.after x ∨ x ∉ p.index.paths ∨ p.installed = false →
      next.index x = s.index x) := by
  cases h : verdict p s <;> cases cut <;>
    simp [recover, h, release, rollback] <;> cases hi : p.installed <;> simp [undo] <;> grind

/-- Latest complete working files and independent staged changes survive
    separately. Only a proven pending move can advance the recorded tip. -/
theorem preserves_edits (p : Plan) (s : Scene) (cuts : List Cut) (x : Path) :
    let next := run p s cuts
    (next.tip = s.tip ∨ verdict p s = .resume ∧ next.tip = resumedTip p) ∧
    (s.files x ≠ p.files.after x ∨ x ∉ p.files.paths → next.files x = s.files x) ∧
    (s.index x ≠ p.index.after x ∨ x ∉ p.index.paths ∨ p.installed = false →
      next.index x = s.index x) := by
  induction cuts generalizing s with
  | nil => exact ⟨Or.inl rfl, fun _ => rfl, fun _ => rfl⟩
  | cons cut cuts ih =>
    have one := preserves_cut p s cut x
    have rest := ih (recover p s cut)
    simp only [run, List.foldl_cons] at rest ⊢
    refine ⟨?_,
      fun hx => (rest.2.1 (by rw [one.2.1 hx]; exact hx)).trans (one.2.1 hx),
      fun hx => (rest.2.2 (by rw [one.2.2 hx]; exact hx)).trans (one.2.2 hx)⟩
    rcases rest.1 with same | ⟨hr, moved⟩
    · rw [same]
      exact one.1
    · exact Or.inr ⟨resume_origin cut hr, moved⟩

private theorem undo_twice (d : Change) (t : Tree) : undo d (undo d t) = undo d t := by
  funext x
  unfold undo
  split <;> grind

private theorem undo_subset (d : Change) (t : Tree) (xs : List Path) :
    undo d (fun x => if x ∈ xs then undo d t x else t x) = undo d t := by
  funext x
  unfold undo
  split <;> grind

private theorem retry_rollback (h : verdict p s = .notStarted) (f i : Tree) :
    verdict p {s with files := f, index := i} = .notStarted := by
  have hw : s.log = .writing := by
    unfold verdict at h
    split at h <;> repeat' first | contradiction | split at h | assumption
  simp only [verdict, hw] at h ⊢
  exact h

private theorem retry_join (h : verdict p s = .received) :
    verdict p {s with log := .joining s.tip.id p.target} = .received := by
  have hh : s.tip.atStart = false ∧ s.tip.sameBranch = true := by
    unfold verdict beforeMove at h
    split at h <;> repeat' split at h
    all_goals grind
  simp [verdict, hh.1, hh.2]

private theorem retry_step (p : Plan) (s : Scene) (cut : Cut) :
    recover p (recover p s cut) .finish = recover p s .finish := by
  cases h : verdict p s with
  | unsettled => simp [recover, h]
  | done | undone | resume =>
    cases cut <;> simp only [recover, h, release] <;> rfl
  | received =>
    cases cut <;> simp only [recover, h, release, retry_join h] <;> rfl
  | notStarted =>
    cases cut with
    | interrupted xs => simp [recover, h, retry_rollback h, release, rollback, undo_subset]
    | applied =>
      cases hi : p.installed <;>
        simp [recover, h, retry_rollback h, release, rollback, hi, undo_twice]
    | finish => simp only [recover, h, release]; rfl

/-- Even retries interrupted while doing a rollback or writing the join
    leave exactly the same final state, including the list of joins. -/
theorem restart_equivalent (p : Plan) (s : Scene) (cuts : List Cut) :
    recover p (run p s cuts) .finish = recover p s .finish := by
  induction cuts generalizing s with
  | nil => rfl
  | cons cut cuts ih =>
    exact (ih (recover p s cut)).trans (retry_step p s cut)

/-- Restarts before or after the ref update neither rewrite files nor add
    a synthetic join to a pending fast-forward. -/
theorem resume_exact (h : verdict p s = .resume) (cuts : List Cut) :
    recover p (run p s cuts) .finish = {s with tip := resumedTip p, log := .clear} ∧
    publish p (run p s cuts) = some (p.peer.after, s.files) := by
  simp only [publish, restart_equivalent]
  simp [recover, h, release, sample, baseAt, containsTarget, resumedTip]

/-- A leftover checkout entry in an uncommitted step cannot leak into the
    next publish, even if earlier recovery attempts stopped mid-rollback. -/
theorem no_half_publish (h : verdict p s = .notStarted) (x : Path)
    (hp : x ∈ p.files.paths) (hw : s.files x = p.files.after x) (cuts : List Cut) :
    (publish p (run p s cuts)).map (fun snap => snap.2 x) = some (p.files.before x) := by
  simp only [publish, restart_equivalent]
  simp [recover, h, release, rollback, sample, undo, hp, hw]

/-- A recovered join attaches the exact peer as the second parent and keeps
    the successor's tree, staging area and files, even when all three differ. -/
theorem received_exact_join (h : verdict p s = .received) (cuts : List Cut) :
    recover p (run p s cuts) .finish =
      {s with log := .clear, joins := (s.tip.id, p.target) :: s.joins} ∧
    publish p (run p s cuts) = some (p.peer.after, s.files) := by
  simp only [publish, restart_equivalent]
  simp [recover, h, release, sample, baseAt, containsTarget]

/-- Equal content alone cannot tell a received path from an independent
    edit. Only the former follows the peer's subsequent revert. -/
theorem revert_distinguishes_origin (h : verdict p s = .received) (other : Scene)
    (independent : containsTarget p other = false) (x : Path)
    (same : s.files x = p.peer.after x) (identical : other.files x = s.files x)
    (changed : p.peer.after x ≠ p.peer.before x) (cuts : List Cut) :
    revertAt p (recover p (run p s cuts) .finish) x = some (p.peer.before x) ∧
    revertAt p other x = some (p.peer.after x) := by
  rw [(received_exact_join h cuts).1]
  constructor
  · simp [revertAt, baseAt, same, containsTarget]
  · simp [revertAt, baseAt, identical, same, independent, changed]

end Workdir
