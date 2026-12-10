import AigitFormal.Multi.Ancestry

/-!
# Multi-machine protocol: trunk history landing/revert recognition

Recognizes landings, reverts, and pending sync-reverts purely from the commit DAG
(`docs/plugins/multi-machine.md`, `docs/multi/trunk.md`):
* `liveVersion` implements the fixed 3-case first-parent-step rule (Question 1 fix) alongside
  the draft naive rule (`naive = true`) for counterexamples.
* `computeLandings` derives a machine's landing records purely from `(dag, main, knownVersions)`.
* Prefix-invariance theorems (`liveVersion_prefix`, `computeLandings_prefix`, etc.) ensure
  appending commits to `dag` never alters the landing/revert history of any existing trunk tip.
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

/-- Revert target landing commit carried by commit `c` (real `revert` or forged `git`). -/
def commitRevertTarget (d : Dag) (c : CommitId) : Option CommitId :=
  match d[c]? with
  | some n =>
    match n.kind with
    | .revert target _                 => some target
    | .git _ _ (some (.revert target)) => some target
    | _                                => none
  | none => none

/-- `(change, verCommit)` of the landing targeted by revert commit `c`. -/
def commitRevertVersion (d : Dag) (c : CommitId) : Option (ChangeId × CommitId) :=
  (commitRevertTarget d c).bind (commitLanding d)

/-- Sync-revert creator if `c` is a sync-marked revert commit (`none` for human reverts / others). -/
def commitSyncRevertInfo (d : Dag) (c : CommitId) : Option (CommitId × MachineId) :=
  match d[c]? with
  | some n =>
    match n.kind with
    | .revert target (some m) => some (target, m)
    | _                       => none
  | none => none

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

theorem commitRevertTarget_prefix {d1 d2 : Dag} (hp : DagPrefix d1 d2) {c : CommitId}
    (hc : c < d1.length) : commitRevertTarget d2 c = commitRevertTarget d1 c := by
  unfold commitRevertTarget; rw [hp.2 c hc]

theorem commitVersionInfo_prefix {d1 d2 : Dag} (hp : DagPrefix d1 d2) {c : CommitId}
    (hc : c < d1.length) : commitVersionInfo d2 c = commitVersionInfo d1 c := by
  unfold commitVersionInfo; rw [hp.2 c hc]

theorem commitSyncRevertInfo_prefix {d1 d2 : Dag} (hp : DagPrefix d1 d2) {c : CommitId}
    (hc : c < d1.length) : commitSyncRevertInfo d2 c = commitSyncRevertInfo d1 c := by
  unfold commitSyncRevertInfo; rw [hp.2 c hc]

/-- Whether a specific landing commit `l` is reachable from `tip` and has no direct revert
commit reachable from `tip`. -/
def isCommitLive (d : Dag) (tip : CommitId) (l : CommitId) : Bool :=
  isAncestor d l tip && !(reachSet d tip).any (fun r => commitRevertTarget d r == some l)

/-- New commits brought into trunk history by step `cur` on the first-parent line after `prev?`. -/
def stepNewCommits (d : Dag) (prev? : Option CommitId) (cur : CommitId) : List CommitId :=
  match prev? with
  | none      => reachSet d cur
  | some prev => (reachSet d cur).filter (fun x => !isAncestor d x prev)

/-- Single first-parent-step transition for whether `(ch, ver)` is live-landed.
* Under the fixed rule (`naive = false`, Question 1 fix): a revert `r ∈ newCs` whose target
  landing `t` is ALSO in `newCs` only cancels `t` inside `newCs` and does NOT revert a landing
  of `(ch, ver)` that was already on trunk before this step.
* Under the draft naive rule (`naive = true`): any revert `r ∈ newCs` of any landing of
  `(ch, ver)` flips live status to `false` when no unreverted landing of `(ch, ver)` is in `newCs`. -/
def liveVersionStep (naive : Bool) (d : Dag) (ch : ChangeId) (ver : CommitId)
    (state : Option CommitId × Bool) (cur : CommitId) : Option CommitId × Bool :=
  let (prev?, isLive) := state
  let newCs := stepNewCommits d prev? cur
  let hasNetLiveLand := newCs.any fun l =>
    commitLanding d l == some (ch, ver) &&
    !newCs.any (fun r =>
      commitRevertTarget d r == some l ||
      (commitRevertVersion d r == some (ch, ver) && isAncestor d l r))
  let hasRevertingCommit :=
    if naive then
      newCs.any fun r => commitRevertVersion d r == some (ch, ver)
    else
      newCs.any fun r =>
        match commitRevertTarget d r with
        | some t => commitLanding d t == some (ch, ver) && !newCs.contains t
        | none   => false
  let isLive' :=
    if hasNetLiveLand then true
    else if hasRevertingCommit then false
    else isLive
  (some cur, isLive')

/-- Whether version `(ch, ver)` is currently live-landed in trunk `tip`. -/
def liveVersion (naive : Bool) (d : Dag) (tip : CommitId) (ch : ChangeId) (ver : CommitId) : Bool :=
  ((firstParentChain d tip).foldl (liveVersionStep naive d ch ver) (none, false)).2

/-- All landing commits for `ver` reachable from `tip`. -/
def landingCommitsFor (d : Dag) (tip : CommitId) (ver : CommitId) : List CommitId :=
  (reachSet d tip).filter fun c =>
    match commitLanding d c with
    | some (_, v) => v == ver
    | none        => false

/-- Recompute the local center's landing records purely from trunk `tip` and `knownVersions`
(`docs/plugins/multi-machine.md`: reachable landing commits whose version is in the center). -/
def computeLandings (naive : Bool) (d : Dag) (tip : CommitId) (knownVersions : List CommitId) :
    List LandingRec :=
  knownVersions.filterMap fun v =>
    let cs := landingCommitsFor d tip v
    if cs.isEmpty then none
    else
      match commitVersionInfo d v with
      | some (ch, _, _, _) =>
        some { ver := v, change := ch, live := liveVersion naive d tip ch v, commits := cs }
      | none => none

/-- Whether change `ch` has any currently live-landed version in `tip` among `knownVersions`. -/
def changeHasLiveLanding (naive : Bool) (d : Dag) (tip : CommitId)
    (knownVersions : List CommitId) (ch : ChangeId) : Bool :=
  (computeLandings naive d tip knownVersions).any fun r => r.change == ch && r.live

/-- Latest live landing commit of change `ch` reachable from `tip` (among `knownVersions`). -/
def latestLiveLandingOfChange (naive : Bool) (d : Dag) (tip : CommitId)
    (knownVersions : List CommitId) (ch : ChangeId) : Option CommitId :=
  let cands := (reachSet d tip).filter fun c =>
    match commitLanding d c with
    | some (ch', v) =>
      ch' == ch && knownVersions.contains v && isCommitLive d tip c && liveVersion naive d tip ch v
    | none => false
  cands.getLast?

/-- All revert commits reachable from `tip` that revert a landing of change `ch`. -/
def revertsOfChange (d : Dag) (tip : CommitId) (ch : ChangeId) : List CommitId :=
  (reachSet d tip).filter fun r =>
    match commitRevertVersion d r with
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

/-- First commit on `tip`'s first-parent chain that made `c` reachable (`none` if unreachable). -/
def entryCommitOnFirstParent (d : Dag) (tip c : CommitId) : Option CommitId :=
  (firstParentChain d tip).find? (fun fp => isAncestor d c fp)

/-- Insert a `(revCommit, targetLand, ver, entryCommit)` tuple into a list sorted ascending by
`targetLand`. -/
def insByTarget (item : CommitId × CommitId × CommitId × CommitId) :
    List (CommitId × CommitId × CommitId × CommitId) →
    List (CommitId × CommitId × CommitId × CommitId)
  | [] => [item]
  | x :: xs => if item.2.1 < x.2.1 then item :: x :: xs else x :: insByTarget item xs

/-- Sync-marked revert commits `(revCommit, targetLand, ver, mergeEntryCommit)` created by `m`
(or any machine when `ignoreOwner = true`) that are reachable from `localTip` (and also from
`sharedTip` when `requireShared = true`), sorted by original landing commit id (`targetLand`). -/
def pendingSyncReverts (ignoreOwner requireShared : Bool) (d : Dag)
    (sharedTip? : Option CommitId) (localTip : CommitId) (m : MachineId) :
    List (CommitId × CommitId × CommitId × CommitId) :=
  let raw := (reachSet d localTip).filterMap fun r =>
    match commitSyncRevertInfo d r with
    | some (target, creator) =>
      if !ignoreOwner && creator != m then none
      else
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
    | none => none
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

theorem mem_pendingSyncReverts_iff {ignoreOwner requireShared : Bool} {d : Dag}
    {sh? : Option CommitId} {tip : CommitId} {m : MachineId}
    {item : CommitId × CommitId × CommitId × CommitId} :
    item ∈ pendingSyncReverts ignoreOwner requireShared d sh? tip m ↔
    item ∈ (reachSet d tip).filterMap (fun r =>
      match commitSyncRevertInfo d r with
      | some (target, creator) =>
        if !ignoreOwner && creator != m then none
        else match commitLanding d target with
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
      | none => none) := by
  unfold pendingSyncReverts; dsimp only
  generalize ((reachSet d tip).filterMap _) = raw
  have hfold : ∀ (rs acc : List (CommitId × CommitId × CommitId × CommitId)),
      item ∈ rs.foldl (fun acc it => insByTarget it acc) acc ↔ item ∈ rs ∨ item ∈ acc := by
    intro rs
    induction rs with
    | nil => intro acc; simp
    | cons it rest ih =>
      intro acc; simp only [List.foldl_cons, ih, mem_insByTarget, List.mem_cons]
      constructor
      · intro h; rcases h with h1 | rfl | h2; exact Or.inl (Or.inr h1); exact Or.inl (Or.inl rfl); exact Or.inr h2
      · intro h; rcases h with (rfl | h1) | h2; exact Or.inr (Or.inl rfl); exact Or.inl h1; exact Or.inr (Or.inr h2)
  rw [hfold raw []]; simp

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
  | zero =>
    unfold firstParentChain firstParentChainFuel; rfl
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
    | nil =>
      simp at hlast
      subst hlast
      rfl
    | cons y ys =>
      simp only [List.foldl_cons]
      exact ih _ (by simpa using hlast)

theorem landingCommitsFor_prefix {d1 d2 : Dag} (hwf1 : DagWf d1) (hp : DagPrefix d1 d2)
    {tip ver : CommitId} (htip : tip < d1.length) :
    landingCommitsFor d2 tip ver = landingCommitsFor d1 tip ver := by
  unfold landingCommitsFor
  rw [reachSet_prefix hwf1 hp htip]
  apply List.filter_congr
  intro c hc
  have hle : c ≤ tip := isAncestor_le hwf1 ((mem_reachSet hwf1).1 hc)
  rw [commitLanding_prefix hp (Nat.lt_of_le_of_lt hle htip)]

theorem commitRevertVersion_prefix {d1 d2 : Dag} (hp : DagPrefix d1 d2)
    {c : CommitId} (hc : c < d1.length)
    (htarget : ∀ t, commitRevertTarget d1 c = some t → t < d1.length) :
    commitRevertVersion d2 c = commitRevertVersion d1 c := by
  unfold commitRevertVersion
  rw [commitRevertTarget_prefix hp hc]
  cases h : commitRevertTarget d1 c with
  | none => rfl
  | some t =>
    dsimp only [Option.bind]
    exact commitLanding_prefix hp (htarget t h)

/-- Every revert commit in `d` points to a target `< d.length`. -/
def RevertTargetsLt (d : Dag) : Prop :=
  ∀ c t, c < d.length → commitRevertTarget d c = some t → t < d.length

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

private theorem list_any_congr_h {α : Type} {l : List α} {f g : α → Bool}
    (h : ∀ x ∈ l, f x = g x) : l.any f = l.any g := by
  induction l with
  | nil => rfl
  | cons a xs ih =>
    simp only [List.any_cons, h a (List.Mem.head _), ih (fun x hx => h x (List.Mem.tail _ hx))]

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
    intro x hx
    unfold stepNewCommits at hx
    cases prev? with
    | none =>
      exact Nat.lt_of_le_of_lt (isAncestor_le hwf1 ((mem_reachSet hwf1).1 hx)) hcur
    | some p =>
      rw [List.mem_filter] at hx
      exact Nat.lt_of_le_of_lt (isAncestor_le hwf1 ((mem_reachSet hwf1).1 hx.1)) hcur
  dsimp only
  rw [hnew]
  have h1 : (stepNewCommits d1 prev? cur).any (fun l =>
      commitLanding d2 l == some (ch, ver) &&
      !(stepNewCommits d1 prev? cur).any (fun r =>
        commitRevertTarget d2 r == some l ||
        (commitRevertVersion d2 r == some (ch, ver) && isAncestor d2 l r))) =
    (stepNewCommits d1 prev? cur).any (fun l =>
      commitLanding d1 l == some (ch, ver) &&
      !(stepNewCommits d1 prev? cur).any (fun r =>
        commitRevertTarget d1 r == some l ||
        (commitRevertVersion d1 r == some (ch, ver) && isAncestor d1 l r))) := by
    apply list_any_congr_h
    intro l hl
    rw [commitLanding_prefix hp (hmemLt l hl)]
    congr 2
    apply list_any_congr_h
    intro r hr
    have hrlt := hmemLt r hr
    rw [commitRevertTarget_prefix hp hrlt,
        commitRevertVersion_prefix hp hrlt (fun t ht => hrt1 r t hrlt ht),
        isAncestor_prefix hwf1 hp hrlt]
  have h2 : (if naive then
      (stepNewCommits d1 prev? cur).any fun r => commitRevertVersion d2 r == some (ch, ver)
    else
      (stepNewCommits d1 prev? cur).any fun r =>
        match commitRevertTarget d2 r with
        | some t => commitLanding d2 t == some (ch, ver) && !(stepNewCommits d1 prev? cur).contains t
        | none   => false) =
    (if naive then
      (stepNewCommits d1 prev? cur).any fun r => commitRevertVersion d1 r == some (ch, ver)
    else
      (stepNewCommits d1 prev? cur).any fun r =>
        match commitRevertTarget d1 r with
        | some t => commitLanding d1 t == some (ch, ver) && !(stepNewCommits d1 prev? cur).contains t
        | none   => false) := by
    cases naive with
    | true =>
      simp only [↓reduceIte]
      apply list_any_congr_h
      intro r hr
      have hrlt := hmemLt r hr
      rw [commitRevertVersion_prefix hp hrlt (fun t ht => hrt1 r t hrlt ht)]
    | false =>
      simp only [Bool.false_eq_true, ↓reduceIte]
      apply list_any_congr_h
      intro r hr
      have hrlt := hmemLt r hr
      rw [commitRevertTarget_prefix hp hrlt]
      cases ht : commitRevertTarget d1 r with
      | none => rfl
      | some t =>
        dsimp only
        rw [commitLanding_prefix hp (hrt1 r t hrlt ht)]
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
      intro st hxs hst
      simp only [List.foldl_cons]
      have hxlt : x < d1.length := hxs x (List.Mem.head _)
      rw [liveVersionStep_prefix hwf1 hrt1 hp naive ch ver st x hxlt hst]
      exact ih _ (fun y hy => hxs y (List.Mem.tail _ hy))
        (fun p hp' => by simp [liveVersionStep] at hp'; subst hp'; exact hxlt)
  rw [hfold (firstParentChain d1 tip) (none, false)
        (fun x hx => firstParentChain_lt hwf1 htip hx)
        (fun _ h => by cases h)]

theorem computeLandings_prefix {d1 d2 : Dag} (hwf1 : DagWf d1) (hrt1 : RevertTargetsLt d1)
    (hp : DagPrefix d1 d2) (naive : Bool) {tip : CommitId} {vs : List CommitId}
    (htip : tip < d1.length) (hvs : ∀ v ∈ vs, v < d1.length) :
    computeLandings naive d2 tip vs = computeLandings naive d1 tip vs := by
  unfold computeLandings
  induction vs with
  | nil => rfl
  | cons v rest ih =>
    simp only [List.filterMap_cons]
    have hvlt : v < d1.length := hvs v (List.Mem.head _)
    rw [landingCommitsFor_prefix hwf1 hp htip, commitVersionInfo_prefix hp hvlt]
    cases hcs : (landingCommitsFor d1 tip v).isEmpty with
    | true =>
      simp only [↓reduceIte]
      exact ih (fun x hx => hvs x (List.Mem.tail _ hx))
    | false =>
      simp only [Bool.false_eq_true, ↓reduceIte]
      cases hv : commitVersionInfo d1 v with
      | none => exact ih (fun x hx => hvs x (List.Mem.tail _ hx))
      | some info =>
        rcases info with ⟨ch, seq, owner, base⟩
        dsimp only
        rw [liveVersion_prefix hwf1 hrt1 hp naive ch v htip]
        congr 1
        exact ih (fun x hx => hvs x (List.Mem.tail _ hx))

end Multi
