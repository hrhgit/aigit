import AigitFormal.Multi.Ancestry

/-!
# Multi-machine protocol: trunk history landing/revert/rollback recognition (Round 2)

Recognizes landings, reverts, multi-target rollbacks, human commits, and pending sync-reverts
purely from the commit DAG (`docs/plugins/multi-machine.md`, `docs/multi/trunk.md`,
`crates/aigit-core/src/store/history_batch.rs`):

* `commitRevertTargets` unifies `.revert`, `.rollback` (multiple `Aigit-Revert` trailers),
  and forged `.git` revert trailers.
* `liveVersionStep` matches `crates/aigit-core/src/store/history_batch.rs`: requires revert
  targets to be reachable in trunk history up to the batch, ignores duplicate reverts of
  already-reverted earlier-batch landings, cancels in-batch pairs without touching earlier live
  landings, and gives `hasNetLiveLand` priority over `hasRevertingCommit`.
* `landingCommitsFor` checks both `change` and `ver` (F-23).
* `pendingSyncReverts` supports multi-target sync rollbacks and enforces `isAncestor d sh localTip`
  (F-02) alongside `isAncestor d r sh`.
-/

namespace Multi

/-- Landing `(change, verCommit)` carried by commit `c` (real `land` or forged `git`). -/
def commitLanding (d : Dag) (c : CommitId) : Option (ChangeId × CommitId) :=
  match d[c]? with
  | some n =>
    match n.kind with
    | .land ch v _                 => some (ch, v)
    | .git _ _ (some (.land ch v)) => some (ch, v)
    | _                            => none
  | none => none

/-- All landing commit targets reverted by commit `c` (`.revert`, `.rollback`, or forged `.git`). -/
def commitRevertTargets (d : Dag) (c : CommitId) : List CommitId :=
  match d[c]? with
  | some n =>
    match n.kind with
    | .revert target _                 => [target]
    | .rollback _ reverts _            => reverts
    | .git _ _ (some (.revert target)) => [target]
    | _                                => []
  | none => []

/-- Sync-created revert/rollback targets and creator (`none` for human reverts/rollbacks/others). -/
def commitSyncRevertTargets (d : Dag) (c : CommitId) : Option (List CommitId × MachineId) :=
  match d[c]? with
  | some n =>
    match n.kind with
    | .revert target (some m)      => some ([target], m)
    | .rollback _ reverts (some m) => some (reverts, m)
    | _                            => none
  | none => none

/-- Whether commit `c` is human-made on `main`: plain `git` commit, human `revert`, or human
`rollback` (`docs/multi/trunk.md`: sync never rolls back human commits, stopping with `main_conflict`). -/
def isHumanCommit (d : Dag) (c : CommitId) : Bool :=
  match d[c]? with
  | some n =>
    match n.kind with
    | .git _ _ _         => true
    | .revert _ none     => true
    | .rollback _ _ none => true
    | _                  => false
  | none => false

/-- Whether the segment `(target..tip]` contains any human-made commit. -/
def hasHumanCommitInSegment (d : Dag) (target tip : CommitId) : Bool :=
  (reachSet d tip).any fun c => !isAncestor d c target && isHumanCommit d c

/-- Version commit metadata `(change, verSeq, owner, base)` if `c` is a version commit. -/
def commitVersionInfo (d : Dag) (c : CommitId) : Option (ChangeId × Nat × MachineId × CommitId) :=
  match d[c]? with
  | some n =>
    match n.kind, n.parents with
    | .version ch seq owner, base :: _ => some (ch, seq, owner, base)
    | _, _                             => none
  | none => none

theorem commitLanding_prefix {d1 d2 : Dag} (hp : DagPrefix d1 d2) {c : CommitId}
    (hc : c < d1.length) : commitLanding d2 c = commitLanding d1 c := by
  unfold commitLanding; rw [hp.2 c hc]

theorem commitRevertTargets_prefix {d1 d2 : Dag} (hp : DagPrefix d1 d2) {c : CommitId}
    (hc : c < d1.length) : commitRevertTargets d2 c = commitRevertTargets d1 c := by
  unfold commitRevertTargets; rw [hp.2 c hc]

theorem commitSyncRevertTargets_prefix {d1 d2 : Dag} (hp : DagPrefix d1 d2) {c : CommitId}
    (hc : c < d1.length) : commitSyncRevertTargets d2 c = commitSyncRevertTargets d1 c := by
  unfold commitSyncRevertTargets; rw [hp.2 c hc]

theorem isHumanCommit_prefix {d1 d2 : Dag} (hp : DagPrefix d1 d2) {c : CommitId}
    (hc : c < d1.length) : isHumanCommit d2 c = isHumanCommit d1 c := by
  unfold isHumanCommit; rw [hp.2 c hc]

theorem commitVersionInfo_prefix {d1 d2 : Dag} (hp : DagPrefix d1 d2) {c : CommitId}
    (hc : c < d1.length) : commitVersionInfo d2 c = commitVersionInfo d1 c := by
  unfold commitVersionInfo; rw [hp.2 c hc]

/-- Commit-level liveness: landing commit `l` is reachable from `tip` and no commit reachable from
`tip` names `l` in its `commitRevertTargets`. -/
def isCommitLive (d : Dag) (tip : CommitId) (l : CommitId) : Bool :=
  isAncestor d l tip && !(reachSet d tip).any (fun r => (commitRevertTargets d r).contains l)

/-- New commits brought into trunk history by step `cur` on the first-parent line after `prev?`. -/
def stepNewCommits (d : Dag) (prev? : Option CommitId) (cur : CommitId) : List CommitId :=
  match prev? with
  | none      => reachSet d cur
  | some prev => (reachSet d cur).filter (fun x => !isAncestor d x prev)

/-- Whether commit `t` was commit-live in optional previous first-parent step `prev?`. -/
def prevCommitLive (d : Dag) (prev? : Option CommitId) (t : CommitId) : Bool :=
  match prev? with
  | none      => false
  | some prev => isCommitLive d prev t

/-- Whether revert target `t` is valid for `(ch, ver)` in the batch `newCs` after `prev?`
(`crates/aigit-core/src/store/history_batch.rs`): `t` is a landing of `(ch, ver)` that is either
in this batch (`newCs`) or was commit-live in `prev` (reachable in an earlier batch and not yet
reverted before this batch). -/
def validBatchRevertTarget (d : Dag) (prev? : Option CommitId) (newCs : List CommitId)
    (ch : ChangeId) (ver : CommitId) (t : CommitId) : Bool :=
  commitLanding d t == some (ch, ver) &&
  (newCs.contains t || prevCommitLive d prev? t)

/-- Single first-parent-step transition for whether `(ch, ver)` is live-landed, matching
`crates/aigit-core/src/store/history_batch.rs`. -/
def liveVersionStep (naive : Bool) (d : Dag) (ch : ChangeId) (ver : CommitId)
    (state : Option CommitId × Bool) (cur : CommitId) : Option CommitId × Bool :=
  let (prev?, isLive) := state
  let newCs := stepNewCommits d prev? cur
  let hasNetLiveLand := newCs.any fun l =>
    commitLanding d l == some (ch, ver) &&
    !newCs.any (fun r =>
      (commitRevertTargets d r).any (fun t =>
        validBatchRevertTarget d prev? newCs ch ver t &&
        (t == l || isAncestor d l r)))
  let hasRevertingCommit :=
    if naive then
      newCs.any fun r =>
        (commitRevertTargets d r).any (fun t => commitLanding d t == some (ch, ver))
    else
      newCs.any fun r =>
        (commitRevertTargets d r).any (fun t =>
          commitLanding d t == some (ch, ver) &&
          !newCs.contains t &&
          prevCommitLive d prev? t)
  let isLive' :=
    if hasNetLiveLand then true
    else if hasRevertingCommit then false
    else isLive
  (some cur, isLive')

/-- Whether version `(ch, ver)` is currently live-landed in trunk `tip`. -/
def liveVersion (naive : Bool) (d : Dag) (tip : CommitId) (ch : ChangeId) (ver : CommitId) : Bool :=
  ((firstParentChain d tip).foldl (liveVersionStep naive d ch ver) (none, false)).2

/-- All landing commits for `(ch, ver)` reachable from `tip` (checks both `ch` and `ver`, F-23). -/
def landingCommitsFor (d : Dag) (tip : CommitId) (ch : ChangeId) (ver : CommitId) : List CommitId :=
  (reachSet d tip).filter fun c => commitLanding d c == some (ch, ver)

/-- Recompute the local center's landing records purely from trunk `tip` and `knownVersions`. -/
def computeLandings (naive : Bool) (d : Dag) (tip : CommitId) (knownVersions : List CommitId) :
    List LandingRec :=
  knownVersions.filterMap fun v =>
    match commitVersionInfo d v with
    | some (ch, _, _, _) =>
      let cs := landingCommitsFor d tip ch v
      if cs.isEmpty then none
      else some { ver := v, change := ch, live := liveVersion naive d tip ch v, commits := cs }
    | none => none

/-- Whether change `ch` has any currently live-landed KNOWN version in `tip`. -/
def changeHasLiveLanding (naive : Bool) (d : Dag) (tip : CommitId)
    (knownVersions : List CommitId) (ch : ChangeId) : Bool :=
  (computeLandings naive d tip knownVersions).any fun r => r.change == ch && r.live

/-- Whether change `ch` has ANY currently live landing on trunk `tip` (including versions not yet
in `knownVersions`, corresponding to SQLite `trunk_landings` pending rows; closes Review 1.7). -/
def changeHasAnyTrunkLiveLanding (naive : Bool) (d : Dag) (tip : CommitId) (ch : ChangeId) : Bool :=
  (reachSet d tip).any fun c =>
    match commitLanding d c with
    | some (ch', v) => ch' == ch && liveVersion naive d tip ch v
    | none          => false

/-- All revert/rollback commits reachable from `tip` that target any landing of change `ch`. -/
def revertsOfChange (d : Dag) (tip : CommitId) (ch : ChangeId) : List CommitId :=
  (reachSet d tip).filter fun r =>
    (commitRevertTargets d r).any fun t =>
      match commitLanding d t with
      | some (ch', _) => ch' == ch
      | none          => false

/-- Files modified by single-parent commit `c` relative to its first parent. -/
def commitChangedFiles (d : Dag) (c : CommitId) : List FileId :=
  match firstParent d c with
  | some p => diffFiles (treeOf d p) (treeOf d c)
  | none   => []

/-- Live landing commits in `localTip` that are NOT in `sharedTip` (and whose version is known
to the center), ordered oldest to newest by `CommitId`. -/
def localOnlyLiveLandings (d : Dag) (sharedTip localTip : CommitId)
    (knownVersions : List CommitId) : List CommitId :=
  (reachSet d localTip).filter fun c =>
    !isAncestor d c sharedTip &&
    isCommitLive d localTip c &&
    match commitLanding d c with
    | some (_, v) => knownVersions.contains v
    | none        => false

/-- Commit-live landings in `(target..main]` whose version is known (targets written into a
rollback commit's `Aigit-Revert` trailers, matching `crates/aigit-core/src/queue/rollback.rs`). -/
def rollbackTargets (d : Dag) (main : CommitId) (knownVersions : List CommitId)
    (target : CommitId) : List CommitId :=
  (reachSet d main).filter fun c =>
    !isAncestor d c target &&
    isCommitLive d main c &&
    match commitLanding d c with
    | some (_, v) => knownVersions.contains v
    | none        => false

/-- First commit on `tip`'s first-parent chain that made `c` reachable (`none` if unreachable). -/
def entryCommitOnFirstParent (d : Dag) (tip c : CommitId) : Option CommitId :=
  (firstParentChain d tip).find? (fun fp => isAncestor d c fp)

/-- Insert a `(revCommit, targetLand, ver, entryCommit)` tuple sorted ascending by `targetLand`. -/
def insByTarget (item : CommitId × CommitId × CommitId × CommitId) :
    List (CommitId × CommitId × CommitId × CommitId) →
    List (CommitId × CommitId × CommitId × CommitId)
  | [] => [item]
  | x :: xs => if item.2.1 < x.2.1 then item :: x :: xs else x :: insByTarget item xs

/-- Sync-marked revert/rollback items `(revCommit, targetLand, ver, entryCommit)` created by `m`
(or any machine when `ignoreOwner = true`) reachable from `localTip`, ordered by `targetLand`.
When `requireMainCaughtUp = true` (F-02 fix), requires `localTip` to already include `sharedTip`. -/
def pendingSyncReverts (ignoreOwner requireShared requireMainCaughtUp : Bool) (d : Dag)
    (sharedTip? : Option CommitId) (localTip : CommitId) (m : MachineId) :
    List (CommitId × CommitId × CommitId × CommitId) :=
  let mainOk :=
    if requireMainCaughtUp then
      match sharedTip? with
      | some sh => isAncestor d sh localTip
      | none    => false
    else true
  if !mainOk then []
  else
    let raw := (reachSet d localTip).flatMap fun r =>
      match commitSyncRevertTargets d r with
      | some (targets, creator) =>
        if !ignoreOwner && creator != m then []
        else
          targets.filterMap fun target =>
            match commitLanding d target with
            | some (_, ver) =>
              if requireShared then
                match sharedTip? with
                | some sh =>
                  if isAncestor d r sh then
                    match entryCommitOnFirstParent d localTip r with
                    | some entryC => some (r, target, ver, entryC)
                    | none        => none
                  else none
                | none => none
              else
                some (r, target, ver, r)
            | none => none
      | none => []
    raw.foldl (fun acc item => insByTarget item acc) []

theorem mem_insByTarget (item : CommitId × CommitId × CommitId × CommitId) :
    ∀ (xs : List (CommitId × CommitId × CommitId × CommitId)) x,
      x ∈ insByTarget item xs ↔ x = item ∨ x ∈ xs := by
  intro xs
  induction xs with
  | nil => intro x; simp [insByTarget]
  | cons y ys ih =>
    intro x; unfold insByTarget; split
    · simp [List.mem_cons]
    · simp only [List.mem_cons, ih]
      constructor
      · intro h; rcases h with rfl | rfl | h2; exact Or.inr (Or.inl rfl); exact Or.inl rfl; exact Or.inr (Or.inr h2)
      · intro h; rcases h with rfl | rfl | h2; exact Or.inr (Or.inl rfl); exact Or.inl rfl; exact Or.inr (Or.inr h2)

theorem foldl_insByTarget_mem {item : CommitId × CommitId × CommitId × CommitId} :
    ∀ (rs acc : List (CommitId × CommitId × CommitId × CommitId)),
      item ∈ rs.foldl (fun acc it => insByTarget it acc) acc ↔ item ∈ rs ∨ item ∈ acc := by
  intro rs
  induction rs with
  | nil => intro acc; simp
  | cons it rest ih =>
    intro acc; simp only [List.foldl_cons, ih, mem_insByTarget, List.mem_cons]
    constructor
    · intro h; rcases h with h1 | rfl | h2; exact Or.inl (Or.inr h1); exact Or.inl (Or.inl rfl); exact Or.inr h2
    · intro h; rcases h with (rfl | h1) | h2; exact Or.inr (Or.inl rfl); exact Or.inl h1; exact Or.inr (Or.inr h2)

theorem mem_pendingSyncReverts_iff {ignoreOwner requireShared requireMainCaughtUp : Bool} {d : Dag}
    {sh? : Option CommitId} {tip : CommitId} {m : MachineId}
    {item : CommitId × CommitId × CommitId × CommitId} :
    item ∈ pendingSyncReverts ignoreOwner requireShared requireMainCaughtUp d sh? tip m ↔
    (if requireMainCaughtUp then match sh? with | some sh => isAncestor d sh tip | none => false else true) = true ∧
    item ∈ (reachSet d tip).flatMap (fun r =>
      match commitSyncRevertTargets d r with
      | some (targets, creator) =>
        if !ignoreOwner && creator != m then []
        else
          targets.filterMap fun target =>
            match commitLanding d target with
            | some (_, ver) =>
              if requireShared then
                match sh? with
                | some sh =>
                  if isAncestor d r sh then
                    match entryCommitOnFirstParent d tip r with
                    | some entryC => some (r, target, ver, entryC)
                    | none        => none
                  else none
                | none => none
              else some (r, target, ver, r)
            | none => none
      | none => []) := by
  unfold pendingSyncReverts; dsimp only
  cases hm : (if requireMainCaughtUp then match sh? with | some sh => isAncestor d sh tip | none => false else true) with
  | false => simp
  | true =>
    simp only [Bool.not_true, Bool.false_eq_true, ↓reduceIte, true_and]
    rw [foldl_insByTarget_mem]; simp

/-! ## Prefix invariance lemmas for history queries -/

/-- Every commit on `firstParentChain d c` is `≤ c` (hence `< d.length` when `c < d.length`). -/
theorem firstParentChain_le {d : Dag} (hwf : DagWf d) :
    ∀ cur fuel x, x ∈ firstParentChainFuel d fuel cur → x ≤ cur := by
  intro cur
  induction cur using Nat.strongRecOn with
  | ind cur ih =>
    intro fuel x hx
    cases fuel with
    | zero =>
      simp [firstParentChainFuel] at hx
      exact Nat.le_of_eq hx
    | succ k =>
      unfold firstParentChainFuel at hx
      cases hp : firstParent d cur with
      | none =>
        rw [hp] at hx; simp at hx; exact Nat.le_of_eq hx
      | some p =>
        rw [hp] at hx
        simp only [List.mem_append, List.mem_singleton] at hx
        rcases hx with hx' | rfl
        · have hplt : p < cur := firstParent_lt hwf hp
          exact Nat.le_trans (ih p hplt k x hx') (Nat.le_of_lt hplt)
        · exact Nat.le_refl _

theorem firstParentChain_lt {d : Dag} (hwf : DagWf d) {c x : CommitId}
    (hc : c < d.length) (hx : x ∈ firstParentChain d c) : x < d.length :=
  Nat.lt_of_le_of_lt (firstParentChain_le hwf c c x hx) hc

theorem firstParentChain_last (d : Dag) (c : CommitId) :
    (firstParentChain d c).getLast? = some c := by
  cases c with
  | zero => unfold firstParentChain firstParentChainFuel; rfl
  | succ k =>
    unfold firstParentChain firstParentChainFuel
    cases firstParent d (k + 1) with
    | none => rfl
    | some p => simp

theorem foldl_liveVersionStep_fst (naive : Bool) (d : Dag) (ch : ChangeId) (ver : CommitId)
    (init : Option CommitId × Bool) (xs : List CommitId) (c : CommitId)
    (hlast : xs.getLast? = some c) :
    (xs.foldl (liveVersionStep naive d ch ver) init).1 = some c := by
  induction xs generalizing init with
  | nil => simp at hlast
  | cons x rest ih =>
    cases rest with
    | nil => simp at hlast; subst hlast; rfl
    | cons y ys => simp only [List.foldl_cons]; exact ih _ (by simpa using hlast)

theorem landingCommitsFor_prefix {d1 d2 : Dag} (hwf1 : DagWf d1) (hp : DagPrefix d1 d2)
    {tip : CommitId} {ch : ChangeId} {ver : CommitId} (htip : tip < d1.length) :
    landingCommitsFor d2 tip ch ver = landingCommitsFor d1 tip ch ver := by
  unfold landingCommitsFor
  rw [reachSet_prefix hwf1 hp htip]
  apply List.filter_congr
  intro c hc
  have hle : c ≤ tip := isAncestor_le hwf1 ((mem_reachSet hwf1).1 hc)
  rw [commitLanding_prefix hp (Nat.lt_of_le_of_lt hle htip)]

/-- Every revert/rollback target named by a commit in `d` is `< d.length`. -/
def RevertTargetsLt (d : Dag) : Prop :=
  ∀ c t, c < d.length → t ∈ commitRevertTargets d c → t < d.length

private theorem list_any_congr_h {α : Type} {l : List α} {f g : α → Bool}
    (h : ∀ x ∈ l, f x = g x) : l.any f = l.any g := by
  induction l with
  | nil => rfl
  | cons a xs ih =>
    simp only [List.any_cons, h a (List.Mem.head _), ih (fun x hx => h x (List.Mem.tail _ hx))]

theorem isCommitLive_prefix {d1 d2 : Dag} (hwf1 : DagWf d1) (hp : DagPrefix d1 d2)
    {tip l : CommitId} (htip : tip < d1.length) :
    isCommitLive d2 tip l = isCommitLive d1 tip l := by
  unfold isCommitLive
  rw [isAncestor_prefix hwf1 hp htip, reachSet_prefix hwf1 hp htip]
  congr 2
  apply list_any_congr_h
  intro r hr
  have hrlt := Nat.lt_of_le_of_lt (isAncestor_le hwf1 ((mem_reachSet hwf1).1 hr)) htip
  rw [commitRevertTargets_prefix hp hrlt]

theorem stepNewCommits_prefix {d1 d2 : Dag} (hwf1 : DagWf d1) (hp : DagPrefix d1 d2)
    {prev? : Option CommitId} {cur : CommitId} (hcur : cur < d1.length)
    (hprev : ∀ p, prev? = some p → p < d1.length) :
    stepNewCommits d2 prev? cur = stepNewCommits d1 prev? cur := by
  unfold stepNewCommits
  cases prev? with
  | none => exact reachSet_prefix hwf1 hp hcur
  | some prev =>
    rw [reachSet_prefix hwf1 hp hcur]
    apply List.filter_congr
    intro x _
    rw [isAncestor_prefix hwf1 hp (hprev prev rfl)]

theorem prevCommitLive_prefix {d1 d2 : Dag} (hwf1 : DagWf d1) (hp : DagPrefix d1 d2)
    {prev? : Option CommitId} {t : CommitId}
    (hprev : ∀ p, prev? = some p → p < d1.length) :
    prevCommitLive d2 prev? t = prevCommitLive d1 prev? t := by
  unfold prevCommitLive
  cases prev? with
  | none => rfl
  | some prev => exact isCommitLive_prefix hwf1 hp (hprev prev rfl)

theorem validBatchRevertTarget_prefix {d1 d2 : Dag} (hwf1 : DagWf d1) (hp : DagPrefix d1 d2)
    {prev? : Option CommitId} {newCs : List CommitId} {ch : ChangeId} {ver t : CommitId}
    (ht : t < d1.length) (hprev : ∀ p, prev? = some p → p < d1.length) :
    validBatchRevertTarget d2 prev? newCs ch ver t =
      validBatchRevertTarget d1 prev? newCs ch ver t := by
  unfold validBatchRevertTarget
  rw [commitLanding_prefix hp ht, prevCommitLive_prefix hwf1 hp hprev]

theorem liveVersionStep_prefix {d1 d2 : Dag} (hwf1 : DagWf d1) (hrt1 : RevertTargetsLt d1)
    (hp : DagPrefix d1 d2) (naive : Bool) (ch : ChangeId) (ver : CommitId)
    (st : Option CommitId × Bool) (cur : CommitId)
    (hcur : cur < d1.length) (hprev : ∀ p, st.1 = some p → p < d1.length) :
    liveVersionStep naive d2 ch ver st cur = liveVersionStep naive d1 ch ver st cur := by
  rcases st with ⟨prev?, isLive⟩
  unfold liveVersionStep
  have hnew : stepNewCommits d2 prev? cur = stepNewCommits d1 prev? cur :=
    stepNewCommits_prefix hwf1 hp hcur hprev
  have hmemLt : ∀ x ∈ stepNewCommits d1 prev? cur, x < d1.length := by
    intro x hx; unfold stepNewCommits at hx
    cases prev? with
    | none => exact Nat.lt_of_le_of_lt (isAncestor_le hwf1 ((mem_reachSet hwf1).1 hx)) hcur
    | some _ =>
      rw [List.mem_filter] at hx
      exact Nat.lt_of_le_of_lt (isAncestor_le hwf1 ((mem_reachSet hwf1).1 hx.1)) hcur
  dsimp only at hprev ⊢; rw [hnew]
  have h1 : (stepNewCommits d1 prev? cur).any (fun l =>
      commitLanding d2 l == some (ch, ver) &&
      !(stepNewCommits d1 prev? cur).any (fun r =>
        (commitRevertTargets d2 r).any (fun t =>
          validBatchRevertTarget d2 prev? (stepNewCommits d1 prev? cur) ch ver t &&
          (t == l || isAncestor d2 l r)))) =
    (stepNewCommits d1 prev? cur).any (fun l =>
      commitLanding d1 l == some (ch, ver) &&
      !(stepNewCommits d1 prev? cur).any (fun r =>
        (commitRevertTargets d1 r).any (fun t =>
          validBatchRevertTarget d1 prev? (stepNewCommits d1 prev? cur) ch ver t &&
          (t == l || isAncestor d1 l r)))) := by
    apply list_any_congr_h; intro l hl
    rw [commitLanding_prefix hp (hmemLt l hl)]
    congr 2; apply list_any_congr_h; intro r hr
    have hrlt := hmemLt r hr
    rw [commitRevertTargets_prefix hp hrlt]
    apply list_any_congr_h; intro t ht
    rw [validBatchRevertTarget_prefix hwf1 hp (hrt1 r t hrlt ht) hprev,
        isAncestor_prefix hwf1 hp hrlt]
  have h2 : (if naive then
      (stepNewCommits d1 prev? cur).any fun r =>
        (commitRevertTargets d2 r).any (fun t => commitLanding d2 t == some (ch, ver))
    else
      (stepNewCommits d1 prev? cur).any fun r =>
        (commitRevertTargets d2 r).any (fun t =>
          commitLanding d2 t == some (ch, ver) &&
          !(stepNewCommits d1 prev? cur).contains t &&
          prevCommitLive d2 prev? t)) =
    (if naive then
      (stepNewCommits d1 prev? cur).any fun r =>
        (commitRevertTargets d1 r).any (fun t => commitLanding d1 t == some (ch, ver))
    else
      (stepNewCommits d1 prev? cur).any fun r =>
        (commitRevertTargets d1 r).any (fun t =>
          commitLanding d1 t == some (ch, ver) &&
          !(stepNewCommits d1 prev? cur).contains t &&
          prevCommitLive d1 prev? t)) := by
    cases naive with
    | true =>
      simp only [↓reduceIte]; apply list_any_congr_h; intro r hr
      have hrlt := hmemLt r hr; rw [commitRevertTargets_prefix hp hrlt]
      apply list_any_congr_h; intro t ht; rw [commitLanding_prefix hp (hrt1 r t hrlt ht)]
    | false =>
      simp only [Bool.false_eq_true, ↓reduceIte]; apply list_any_congr_h; intro r hr
      have hrlt := hmemLt r hr; rw [commitRevertTargets_prefix hp hrlt]
      apply list_any_congr_h; intro t ht
      rw [commitLanding_prefix hp (hrt1 r t hrlt ht), prevCommitLive_prefix hwf1 hp hprev]
  rw [h1, h2]

theorem liveVersion_prefix {d1 d2 : Dag} (hwf1 : DagWf d1) (hrt1 : RevertTargetsLt d1)
    (hp : DagPrefix d1 d2) (naive : Bool) {tip : CommitId} (ch : ChangeId) (ver : CommitId)
    (htip : tip < d1.length) :
    liveVersion naive d2 tip ch ver = liveVersion naive d1 tip ch ver := by
  unfold liveVersion
  rw [firstParentChain_prefix hwf1 hp htip]
  have hfold : ∀ (xs : List CommitId) (st : Option CommitId × Bool),
      (∀ x ∈ xs, x < d1.length) →
      (∀ p, st.1 = some p → p < d1.length) →
      xs.foldl (liveVersionStep naive d2 ch ver) st =
      xs.foldl (liveVersionStep naive d1 ch ver) st := by
    intro xs
    induction xs with
    | nil => intro _ _ _; rfl
    | cons x rest ih =>
      intro st hxs hst; simp only [List.foldl_cons]
      have hxlt := hxs x (List.Mem.head _)
      rw [liveVersionStep_prefix hwf1 hrt1 hp naive ch ver st x hxlt hst]
      exact ih _ (fun y hy => hxs y (List.Mem.tail _ hy))
        (fun p hp' => by simp [liveVersionStep] at hp'; subst hp'; exact hxlt)
  rw [hfold (firstParentChain d1 tip) (none, false)
        (fun x hx => firstParentChain_lt hwf1 htip hx) (fun _ h => by cases h)]

theorem computeLandings_prefix {d1 d2 : Dag} (hwf1 : DagWf d1) (hrt1 : RevertTargetsLt d1)
    (hp : DagPrefix d1 d2) (naive : Bool) {tip : CommitId} {vs : List CommitId}
    (htip : tip < d1.length) (hvs : ∀ v ∈ vs, v < d1.length) :
    computeLandings naive d2 tip vs = computeLandings naive d1 tip vs := by
  unfold computeLandings
  induction vs with
  | nil => rfl
  | cons v rest ih =>
    simp only [List.filterMap_cons]
    have hvlt := hvs v (List.Mem.head _)
    rw [commitVersionInfo_prefix hp hvlt]
    cases hv : commitVersionInfo d1 v with
    | none => exact ih (fun x hx => hvs x (List.Mem.tail _ hx))
    | some info =>
      rcases info with ⟨ch, seq, owner, base⟩
      dsimp only
      rw [landingCommitsFor_prefix hwf1 hp htip]
      cases hcs : (landingCommitsFor d1 tip ch v).isEmpty with
      | true => simp only [↓reduceIte]; exact ih (fun x hx => hvs x (List.Mem.tail _ hx))
      | false =>
        simp only [Bool.false_eq_true, ↓reduceIte, liveVersion_prefix hwf1 hrt1 hp naive ch v htip]
        congr 1; exact ih (fun x hx => hvs x (List.Mem.tail _ hx))

end Multi
