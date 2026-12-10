import AigitFormal.Multi.Converge

/-!
# Multi-machine protocol: Fair Interleaving Invariant & Potential (`ConvergeFairAux.lean`)

Supports `ConvergeFair.lean` (F-18 arbitrary fair interleaving with `killSync` & `lostAnswer`):
* `TrunkMicroAct ms a`: any trunk-sync micro-step (`syncAsk`, `syncPull`, `syncComputeMerge`,
  `syncPush _ la`, `syncAdvanceLocal`, `killSync`) of any machine `m ∈ ms`.
* `FairClean s ms`: `TrunkInv s` + `UnsharedDisjoint s` + `SharedMainKnown s` +
  `PendingPushValid s` + every `m ∈ ms` is ready, has `preLandBlocksRollback = false`,
  and has no human commit in `(mergeBase..main]`.
* `fairPhi s sh ms : Nat × Nat × Nat`: lexicographic termination potential
  `(unsyncedCount, rollbackWork, behindCount)` — invariant under `killSync` and `lostAnswer`.
* `trunkMicroAct_step` & `trunkMicroAct_run`: EVERY `TrunkMicroAct ms a` preserves `FairClean`
  and never increases `fairPhi`.
-/

namespace Multi

/-- Micro-steps permitted during fair trunk convergence (arbitrary interleaving across `ms`,
including `killSync` and `syncPush _ true` lost answers). -/
def TrunkMicroAct (ms : List MachineId) (a : Act) : Prop :=
  ∃ m ∈ ms,
    a = .syncAsk m ∨ a = .syncPull m ∨ a = .syncComputeMerge m ∨
    (∃ la, a = .syncPush m la) ∨ a = .syncAdvanceLocal m ∨ a = .killSync m

theorem trunkMicroAct_isNormal {ms : List MachineId} {a : Act} (h : TrunkMicroAct ms a) :
    a.isNormal = true := by
  rcases h with ⟨_, _, rfl | rfl | rfl | ⟨_, rfl⟩ | rfl | rfl⟩ <;> rfl

/-- Distinct machines share no unshared commits above `remote.shared`. -/
def UnsharedDisjoint (s : State) : Prop :=
  ∀ remSh m1 m2 c, s.remote.shared = some remSh → m1 ≠ m2 →
    isAncestor s.dag c (s.machines m1).main = true →
    isAncestor s.dag c (s.machines m2).main = true →
    isAncestor s.dag c remSh = true

/-- Every shared commit on `m.main` is already covered by `m.sync.lastShared` when `some`. -/
def SharedMainKnown (s : State) : Prop :=
  ∀ m remSh sh0 c, s.remote.shared = some remSh → (s.machines m).sync.lastShared = some sh0 →
    isAncestor s.dag c (s.machines m).main = true →
    isAncestor s.dag c remSh = true →
    isAncestor s.dag c sh0 = true

/-- Any pushable `pendingMerge = some mc` (`mc` strict descendant of `remSh`) covers `m.main`,
which is itself not yet an ancestor of `remSh`. -/
def PendingPushValid (s : State) : Prop :=
  ∀ m mc remSh, s.remote.shared = some remSh → (s.machines m).sync.pendingMerge = some mc →
    isAncestor s.dag remSh mc = true → mc ≠ remSh →
    isAncestor s.dag (s.machines m).main mc = true ∧ isAncestor s.dag (s.machines m).main remSh = false

/-- Clean state invariant preserved by all `TrunkMicroAct`s. -/
def FairClean (s : State) (ms : List MachineId) : Prop :=
  TrunkInv s ∧ UnsharedDisjoint s ∧ SharedMainKnown s ∧ PendingPushValid s ∧
  (∀ m ∈ ms, machineReady s m ∧ (s.machines m).preLandBlocksRollback = false) ∧
  (∀ sh, s.remote.shared = some sh →
    ∀ m ∈ ms, hasHumanCommitInSegment s.dag (mergeBase s.dag sh (s.machines m).main) (s.machines m).main = false)

/-! ## Lexicographic order & list potential helpers -/

def lexLt (p q : Nat × Nat × Nat) : Prop :=
  p.1 < q.1 ∨ (p.1 = q.1 ∧ (p.2.1 < q.2.1 ∨ (p.2.1 = q.2.1 ∧ p.2.2 < q.2.2)))

def lexLe (p q : Nat × Nat × Nat) : Prop :=
  p = q ∨ lexLt p q

theorem lexLe_refl (p : Nat × Nat × Nat) : lexLe p p := Or.inl rfl

theorem lexLt_trans {a b c : Nat × Nat × Nat} (h1 : lexLt a b) (h2 : lexLt b c) : lexLt a c := by
  unfold lexLt at *; omega

theorem lexLe_trans {a b c : Nat × Nat × Nat} (h1 : lexLe a b) (h2 : lexLe b c) : lexLe a c := by
  rcases h1 with rfl | h1
  · exact h2
  · rcases h2 with rfl | h2
    · exact Or.inr h1
    · exact Or.inr (lexLt_trans h1 h2)

theorem lexLt_of_le_lt {a b c : Nat × Nat × Nat} (h1 : lexLe a b) (h2 : lexLt b c) : lexLt a c := by
  rcases h1 with rfl | h1; exact h2; exact lexLt_trans h1 h2

theorem lexLt_of_lt_le {a b c : Nat × Nat × Nat} (h1 : lexLt a b) (h2 : lexLe b c) : lexLt a c := by
  rcases h2 with rfl | h2; exact h1; exact lexLt_trans h1 h2

def unsyncedCount (s : State) (sh : CommitId) (ms : List MachineId) : Nat :=
  (ms.filter fun m => !isAncestor s.dag (s.machines m).main sh).length

def rollbackWork (s : State) (sh : CommitId) (ms : List MachineId) : Nat :=
  (ms.filter fun m => !isAncestor s.dag (s.machines m).main sh).foldl
    (fun acc m => acc + machineWork s.dag sh (s.machines m).main (s.machines m).knownVersions) 0

def behindCount (s : State) (sh : CommitId) (ms : List MachineId) : Nat :=
  (ms.filter fun m => (s.machines m).main != sh).length

def fairPhi (s : State) (sh : CommitId) (ms : List MachineId) : Nat × Nat × Nat :=
  (unsyncedCount s sh ms, rollbackWork s sh ms, behindCount s sh ms)

theorem filter_length_le_of_imp {α : Type} {p1 p2 : α → Bool} :
    ∀ l : List α, (∀ x ∈ l, p1 x = true → p2 x = true) → (l.filter p1).length ≤ (l.filter p2).length
  | [], _ => Nat.le_refl _
  | a :: rest, himp => by
    have hrec := filter_length_le_of_imp rest (fun x hx => himp x (List.Mem.tail _ hx))
    simp only [List.filter_cons]
    cases h1 : p1 a
    · cases h2 : p2 a <;> simp only [↓reduceIte, Bool.false_eq_true, List.length_cons] <;> omega
    · rw [himp a (List.Mem.head _) h1]; simp only [↓reduceIte, List.length_cons]; omega

theorem filter_length_lt_of_imp {α : Type} {p1 p2 : α → Bool} :
    ∀ {l : List α} {y : α}, y ∈ l → p2 y = true → p1 y = false →
      (∀ x ∈ l, p1 x = true → p2 x = true) → (l.filter p1).length < (l.filter p2).length
  | [], _, hy, _, _, _ => by cases hy
  | a :: rest, y, hy, hp2, hp1, himp => by
    simp only [List.mem_cons] at hy; simp only [List.filter_cons]
    rcases hy with rfl | hyRest
    · rw [hp1, hp2]; simp only [↓reduceIte, Bool.false_eq_true, List.length_cons]
      have := filter_length_le_of_imp rest (fun x hx => himp x (List.Mem.tail _ hx))
      omega
    · have hrec := filter_length_lt_of_imp hyRest hp2 hp1 (fun x hx => himp x (List.Mem.tail _ hx))
      cases h1 : p1 a
      · cases h2 : p2 a <;> simp only [↓reduceIte, Bool.false_eq_true, List.length_cons] <;> omega
      · rw [himp a (List.Mem.head _) h1]; simp only [↓reduceIte, List.length_cons]; omega

theorem filter_congr_eq {α : Type} {p1 p2 : α → Bool} :
    ∀ l : List α, (∀ x ∈ l, p1 x = p2 x) → l.filter p1 = l.filter p2
  | [], _ => rfl
  | a :: rest, heq => by
    simp only [List.filter_cons, heq a (List.Mem.head _),
      filter_congr_eq rest (fun x hx => heq x (List.Mem.tail _ hx))]

theorem foldl_add_le {α : Type} (f g : α → Nat) :
    ∀ (l : List α) (a b : Nat), a ≤ b → (∀ x ∈ l, f x ≤ g x) →
      l.foldl (fun acc x => acc + f x) a ≤ l.foldl (fun acc x => acc + g x) b
  | [], _, _, hab, _ => hab
  | x :: rest, a, b, hab, hfg =>
    foldl_add_le f g rest (a + f x) (b + g x) (Nat.add_le_add hab (hfg x (List.Mem.head _)))
      (fun y hy => hfg y (List.Mem.tail _ hy))

theorem foldl_add_lt {α : Type} (f g : α → Nat) :
    ∀ {l : List α} {y : α} (a b : Nat), a ≤ b → y ∈ l → f y < g y → (∀ x ∈ l, f x ≤ g x) →
      l.foldl (fun acc x => acc + f x) a < l.foldl (fun acc x => acc + g x) b
  | [], _, _, _, _, hy, _, _ => by cases hy
  | x :: rest, y, a, b, hab, hy, hlt, hfg => by
    simp only [List.mem_cons] at hy; simp only [List.foldl_cons]
    rcases hy with rfl | hyRest
    · have hlt' : a + f y < b + g y := by omega
      have hle' := foldl_add_le f g rest (a + f y + 1) (b + g y) hlt' (fun z hz => hfg z (List.Mem.tail _ hz))
      have hstep : ∀ (r : List α) (c : Nat), r.foldl (fun acc z => acc + f z) (c + 1) =
          r.foldl (fun acc z => acc + f z) c + 1 := by
        intro r; induction r with
        | nil => intro _; rfl
        | cons u us ih => intro c; simp only [List.foldl_cons]; rw [Nat.add_right_comm, ih]
      rw [hstep] at hle'; omega
    · exact foldl_add_lt f g (a + f x) (b + g x) (Nat.add_le_add hab (hfg x (List.Mem.head _)))
        hyRest hlt (fun z hz => hfg z (List.Mem.tail _ hz))

/-! ## Agreement between stale `lastShared = some sh0` and `remote.shared = some remSh` -/

theorem sharedMainKnown_anc_iff {s : State} (ht : TrunkInv s) (hsmk : SharedMainKnown s)
    {m : MachineId} {remSh sh0 : CommitId}
    (hrem : s.remote.shared = some remSh) (hls : (s.machines m).sync.lastShared = some sh0)
    {c : CommitId} (hcM : isAncestor s.dag c (s.machines m).main = true) :
    isAncestor s.dag c sh0 = true ↔ isAncestor s.dag c remSh = true :=
  ⟨fun h => isAncestor_trans ht.dagWf h (ht.lastSharedAnc m sh0 remSh hrem hls),
   fun h => hsmk m remSh sh0 c hrem hls hcM h⟩

theorem sharedMainKnown_mergeBase_eq {s : State} (ht : TrunkInv s) (hsmk : SharedMainKnown s)
    {m : MachineId} {remSh sh0 : CommitId}
    (hrem : s.remote.shared = some remSh) (hls : (s.machines m).sync.lastShared = some sh0) :
    mergeBase s.dag sh0 (s.machines m).main = mergeBase s.dag remSh (s.machines m).main := by
  have hsp0 := singleParent_mergeBase ht.dagWf (s.machines m).main
    (ht.zeroAnc sh0 (ht.lastSharedLt m sh0 hls)) (ht.zeroAnc _ (ht.mainLt m))
    (fun c h1 h2 => ht.mainAboveLastSharedSingleParent m sh0 c hls h1 h2)
  have hspR := singleParent_mergeBase ht.dagWf (s.machines m).main
    (ht.zeroAnc remSh (ht.sharedLt remSh hrem)) (ht.zeroAnc _ (ht.mainLt m))
    (fun c h1 h2 => ht.unsharedMainSingleParent m c remSh hrem h1 h2)
  have hle1 : isAncestor s.dag (mergeBase s.dag sh0 (s.machines m).main)
      (mergeBase s.dag remSh (s.machines m).main) = true :=
    (hspR.2.2.2.1 _ hsp0.2.2.1).mp ((sharedMainKnown_anc_iff ht hsmk hrem hls hsp0.2.2.1).mp hsp0.2.1)
  have hle2 : isAncestor s.dag (mergeBase s.dag remSh (s.machines m).main)
      (mergeBase s.dag sh0 (s.machines m).main) = true :=
    (hsp0.2.2.2.1 _ hspR.2.2.1).mp ((sharedMainKnown_anc_iff ht hsmk hrem hls hspR.2.2.1).mpr hspR.2.1)
  exact isAncestor_antisymm ht.dagWf hle1 hle2

theorem sharedMainKnown_machineWork_eq {s : State} (ht : TrunkInv s) (hsmk : SharedMainKnown s)
    {m : MachineId} {remSh sh0 : CommitId}
    (hrem : s.remote.shared = some remSh) (hls : (s.machines m).sync.lastShared = some sh0) :
    machineWork s.dag sh0 (s.machines m).main (s.machines m).knownVersions =
    machineWork s.dag remSh (s.machines m).main (s.machines m).knownVersions := by
  unfold machineWork
  rw [sharedMainKnown_mergeBase_eq ht hsmk hrem hls]
  congr 1; unfold localOnlyLiveLandings
  rw [filter_congr_eq (reachSet s.dag (s.machines m).main)]
  intro c hc
  have hcM := (mem_reachSet ht.dagWf).mp hc
  have hiff := sharedMainKnown_anc_iff ht hsmk hrem hls hcM
  cases h0 : isAncestor s.dag c sh0 <;> cases h1 : isAncestor s.dag c remSh
  · rfl
  · rw [hiff.mpr h1] at h0; cases h0
  · rw [hiff.mp h0] at h1; cases h1
  · rfl

theorem machineWork_prefix {d d' : Dag} (hwf : DagWf d) (hp : DagPrefix d d')
    {sh main : CommitId} (hshLt : sh < d.length) (hmLt : main < d.length) (kv : List CommitId)
    (hmbEq : mergeBase d' sh main = mergeBase d sh main)
    (hmbLt : mergeBase d sh main < d.length) :
    machineWork d' sh main kv = machineWork d sh main kv := by
  unfold machineWork; rw [hmbEq]
  have htrM : treeOf d' main = treeOf d main := by unfold treeOf; rw [hp.2 main hmLt]
  have htrB : treeOf d' (mergeBase d sh main) = treeOf d (mergeBase d sh main) := by
    unfold treeOf; rw [hp.2 _ hmbLt]
  rw [htrM, htrB]; congr 1
  have hlocEq : localOnlyLiveLandings d' sh main kv = localOnlyLiveLandings d sh main kv := by
    unfold localOnlyLiveLandings
    have hrEq : reachSet d' main = reachSet d main := reachSet_prefix hwf hp hmLt
    rw [hrEq]; apply filter_congr_eq; intro c hc
    have hcAnc := (mem_reachSet hwf).mp hc
    have hcLt := Nat.lt_of_le_of_lt (isAncestor_le hwf hcAnc) hmLt
    rw [isAncestor_prefix hwf hp hshLt, isCommitLive_prefix hwf hp hmLt, commitLanding_prefix hp hcLt]
  rw [hlocEq]

/-! ## Step preservation for `doSyncComputeMerge` and `doSyncPush` -/

theorem mergeBase_prefix_eq {d d' : Dag} (hwf : DagWf d) (hp : DagPrefix d d')
    {a b : CommitId} (haLt : a < d.length) (hbLt : b < d.length) :
    mergeBase d' a b = mergeBase d a b := by
  unfold mergeBase
  rw [reachSet_prefix hwf hp haLt, reachSet_prefix hwf hp hbLt]

theorem fairClean_step_computeMerge {s : State} {ms : List MachineId} {m0 : MachineId}
    (hfc : FairClean s ms) (hm0 : m0 ∈ ms) {sh : CommitId} (hrem : s.remote.shared = some sh) :
    let s' := doSyncComputeMerge {} s m0
    FairClean s' ms ∧ s'.remote.shared = some sh ∧
      lexLe (fairPhi s' sh ms) (fairPhi s sh ms) := by
  rcases hfc with ⟨ht, hud, hsmk, hppv, hready, hnoHum⟩
  have ht' : TrunkInv (doSyncComputeMerge {} s m0) := step_trunkInv ht (a := .syncComputeMerge m0) rfl
  have hmeta := doSyncComputeMerge_self_meta (s := s) (m := m0)
  have hrem' : (doSyncComputeMerge {} s m0).remote.shared = some sh := by rw [hmeta.2.2.2.2.2, hrem]
  have hm0R := hready m0 hm0
  have hnf0 : (s.machines m0).forgotten = false := hm0R.1.2.1
  have hnd0 : (s.machines m0).dupMachine = false := hm0R.1.2.2.1
  have hplb0 : (s.machines m0).preLandBlocksRollback = false := hm0R.2
  have hpDag : DagPrefix s.dag (doSyncComputeMerge {} s m0).dag := step_dagPrefix {} s (.syncComputeMerge m0)
  have hready' : ∀ m ∈ ms, machineReady (doSyncComputeMerge {} s m0) m ∧
      ((doSyncComputeMerge {} s m0).machines m).preLandBlocksRollback = false := by
    intro m hm; by_cases heq : m = m0
    · subst heq
      exact ⟨⟨hmeta.1.trans hm0R.1.1, hmeta.2.1.trans hnf0, hmeta.2.2.1.trans hnd0,
        fun rs hrs => by rw [hmeta.2.2.2.2.2] at hrs; rw [hmeta.2.2.2.1]; exact hm0R.1.2.2.2 rs hrs⟩,
        hmeta.2.2.2.2.1.trans hplb0⟩
    · have hoth := (doSyncComputeMerge_other (s := s) (m := m0) (m' := m) heq).1
      have hmR := hready m hm
      exact ⟨⟨by rw [hoth]; exact hmR.1.1, by rw [hoth]; exact hmR.1.2.1,
        by rw [hoth]; exact hmR.1.2.2.1,
        fun rs hrs => by rw [hmeta.2.2.2.2.2] at hrs; rw [hoth]; exact hmR.1.2.2.2 rs hrs⟩,
        by rw [hoth]; exact hmR.2⟩
  have hnoopCase : ∀ (s' : State), s' = doSyncComputeMerge {} s m0 →
      (s'.machines m0).main = (s.machines m0).main →
      (s'.machines m0).knownVersions = (s.machines m0).knownVersions →
      (s'.machines m0).sync.lastShared = (s.machines m0).sync.lastShared →
      PendingPushValid s' →
      FairClean s' ms ∧ s'.remote.shared = some sh ∧ lexLe (fairPhi s' sh ms) (fairPhi s sh ms) := by
    intro s' hs' hmain0 hkv0 hls0 hppv'
    subst hs'
    have hmainAll : ∀ m, ((doSyncComputeMerge {} s m0).machines m).main = (s.machines m).main := fun m => by
      by_cases heq : m = m0; subst heq; exact hmain0
      exact congrArg MachineState.main (doSyncComputeMerge_other heq).1
    have hkvAll : ∀ m, ((doSyncComputeMerge {} s m0).machines m).knownVersions = (s.machines m).knownVersions := fun m => by
      by_cases heq : m = m0; subst heq; exact hkv0
      exact congrArg MachineState.knownVersions (doSyncComputeMerge_other heq).1
    have hud' : UnsharedDisjoint (doSyncComputeMerge {} s m0) := fun r m1 m2 c hr hne h1 h2 => by
      rw [hmeta.2.2.2.2.2] at hr; rw [hmainAll] at h1 h2
      rw [isAncestor_prefix ht.dagWf hpDag (ht.mainLt m1)] at h1
      rw [isAncestor_prefix ht.dagWf hpDag (ht.mainLt m2)] at h2
      rw [isAncestor_prefix ht.dagWf hpDag (ht.sharedLt r hr)]
      exact hud r m1 m2 c hr hne h1 h2
    have hsmk' : SharedMainKnown (doSyncComputeMerge {} s m0) := fun m r sh0 c hr hls h1 h2 => by
      rw [hmeta.2.2.2.2.2] at hr
      have hlsS : (s.machines m).sync.lastShared = some sh0 := by
        by_cases heq : m = m0; subst heq; rwa [← hls0]
        rwa [(doSyncComputeMerge_other heq).1] at hls
      rw [hmainAll, isAncestor_prefix ht.dagWf hpDag (ht.mainLt m)] at h1
      rw [isAncestor_prefix ht.dagWf hpDag (ht.sharedLt r hr)] at h2
      rw [isAncestor_prefix ht.dagWf hpDag (ht.lastSharedLt m sh0 hlsS)]
      exact hsmk m r sh0 c hr hlsS h1 h2
    have hnoHum' : ∀ r, (doSyncComputeMerge {} s m0).remote.shared = some r →
        ∀ m ∈ ms, hasHumanCommitInSegment (doSyncComputeMerge {} s m0).dag
          (mergeBase (doSyncComputeMerge {} s m0).dag r ((doSyncComputeMerge {} s m0).machines m).main)
          ((doSyncComputeMerge {} s m0).machines m).main = false := by
      intro r hr m hm
      rw [hmeta.2.2.2.2.2] at hr; rw [hmainAll]
      rw [mergeBase_prefix_eq ht.dagWf hpDag (ht.sharedLt r hr) (ht.mainLt m)]
      have hmbLt : mergeBase s.dag r (s.machines m).main < s.dag.length := by
        have hsp := singleParent_mergeBase ht.dagWf (s.machines m).main
          (ht.zeroAnc r (ht.sharedLt r hr)) (ht.zeroAnc _ (ht.mainLt m))
          (fun c h1 h2 => ht.unsharedMainSingleParent m c r hr h1 h2)
        exact Nat.lt_of_le_of_lt (isAncestor_le ht.dagWf hsp.2.1) (ht.sharedLt r hr)
      rw [hasHumanCommitInSegment_prefix ht.dagWf ht'.dagWf hpDag hmbLt (ht.mainLt m)]
      exact hnoHum r hr m hm
    have hphiEq : fairPhi (doSyncComputeMerge {} s m0) sh ms = fairPhi s sh ms := by
      unfold fairPhi unsyncedCount rollbackWork behindCount
      have hflt : ms.filter (fun m => !isAncestor (doSyncComputeMerge {} s m0).dag
            ((doSyncComputeMerge {} s m0).machines m).main sh) =
          ms.filter (fun m => !isAncestor s.dag (s.machines m).main sh) :=
        filter_congr_eq ms (fun m _ => by rw [hmainAll, isAncestor_prefix ht.dagWf hpDag (ht.sharedLt sh hrem)])
      have hbh : ms.filter (fun m => ((doSyncComputeMerge {} s m0).machines m).main != sh) =
          ms.filter (fun m => (s.machines m).main != sh) :=
        filter_congr_eq ms (fun m _ => by rw [hmainAll])
      rw [hflt, hbh]
      have hfoldEq : ∀ (l : List MachineId) (a : Nat),
          l.foldl (fun acc m => acc + machineWork (doSyncComputeMerge {} s m0).dag sh
              ((doSyncComputeMerge {} s m0).machines m).main ((doSyncComputeMerge {} s m0).machines m).knownVersions) a =
          l.foldl (fun acc m => acc + machineWork s.dag sh (s.machines m).main (s.machines m).knownVersions) a := by
        intro l; induction l with
        | nil => intro _; rfl
        | cons x xs ih =>
          intro a; simp only [List.foldl_cons]
          have hmbEq := mergeBase_prefix_eq ht.dagWf hpDag (ht.sharedLt sh hrem) (ht.mainLt x)
          have hmbLt : mergeBase s.dag sh (s.machines x).main < s.dag.length := by
            have hsp := singleParent_mergeBase ht.dagWf (s.machines x).main
              (ht.zeroAnc sh (ht.sharedLt sh hrem)) (ht.zeroAnc _ (ht.mainLt x))
              (fun c h1 h2 => ht.unsharedMainSingleParent x c sh hrem h1 h2)
            exact Nat.lt_of_le_of_lt (isAncestor_le ht.dagWf hsp.2.1) (ht.sharedLt sh hrem)
          rw [hmainAll x, hkvAll x, machineWork_prefix ht.dagWf hpDag (ht.sharedLt sh hrem) (ht.mainLt x) _ hmbEq hmbLt]
          exact ih _
      rw [hfoldEq]
    exact ⟨⟨ht', hud', hsmk', hppv', hready', hnoHum'⟩, hrem', by rw [hphiEq]; exact lexLe_refl _⟩
  cases hls0 : (s.machines m0).sync.lastShared with
  | none =>
    have hcm : doSyncComputeMerge {} s m0 =
        { s with machines := updMachine s.machines m0 { s.machines m0 with sync := { (s.machines m0).sync with pendingMerge := some (s.machines m0).main, mainConflict := false, preLandBlocked := false, rolledBackOnce := false } } } := by
      unfold doSyncComputeMerge; simp only [hnf0, hnd0, hls0, Bool.or_false, Bool.false_eq_true, ↓reduceIte]
    refine hnoopCase _ rfl (by rw [hcm]; simp [updMachine_same])
      (by rw [hcm]; simp [updMachine_same]) (by rw [hcm]; simp [updMachine_same]) ?_
    intro m mc r hr hpm hanc hne; rw [hcm] at hr hpm hanc ⊢
    by_cases heq : m = m0
    · subst heq; simp only [updMachine_same] at hpm ⊢
      injection hpm with hmc; subst hmc
      exact ⟨isAncestor_refl _ _, by
        cases h0 : isAncestor s.dag (s.machines m).main r; rfl
        exact absurd (isAncestor_antisymm ht.dagWf hanc h0) hne.symm⟩
    · simp only [updMachine_other heq] at hpm ⊢; exact hppv m mc r hr hpm hanc hne
  | some sh0 =>
    by_cases hmeq : (s.machines m0).main = sh0
    · have hcm : doSyncComputeMerge {} s m0 =
          { s with machines := updMachine s.machines m0 { s.machines m0 with sync := { (s.machines m0).sync with pendingMerge := none, mainConflict := false, preLandBlocked := false, rolledBackOnce := false } } } := by
        unfold doSyncComputeMerge
        simp only [hnf0, hnd0, hls0, hmeq, beq_self_eq_true, Bool.or_false, Bool.false_eq_true, ↓reduceIte]
      refine hnoopCase _ rfl (by rw [hcm]; simp [updMachine_same])
        (by rw [hcm]; simp [updMachine_same]) (by rw [hcm]; simp [updMachine_same]) ?_
      intro m mc r hr hpm hanc hne; rw [hcm] at hr hpm hanc ⊢
      by_cases heq : m = m0
      · subst heq; simp only [updMachine_same] at hpm; cases hpm
      · simp only [updMachine_other heq] at hpm ⊢; exact hppv m mc r hr hpm hanc hne
    · by_cases hancS : isAncestor s.dag sh0 (s.machines m0).main = true
      · have hcm : doSyncComputeMerge {} s m0 =
            { s with machines := updMachine s.machines m0 { s.machines m0 with sync := { (s.machines m0).sync with pendingMerge := some (s.machines m0).main, mainConflict := false, preLandBlocked := false, rolledBackOnce := false } } } := by
          unfold doSyncComputeMerge
          simp only [hnf0, hnd0, hls0, beq_false_of_ne hmeq, hancS, Bool.or_false, Bool.false_eq_true, ↓reduceIte]
        refine hnoopCase _ rfl (by rw [hcm]; simp [updMachine_same])
          (by rw [hcm]; simp [updMachine_same]) (by rw [hcm]; simp [updMachine_same]) ?_
        intro m mc r hr hpm hanc hne; rw [hcm] at hr hpm hanc ⊢
        by_cases heq : m = m0
        · subst heq; simp only [updMachine_same] at hpm ⊢
          injection hpm with hmc; subst hmc
          exact ⟨isAncestor_refl _ _, by
            cases h0 : isAncestor s.dag (s.machines m).main r; rfl
            exact absurd (isAncestor_antisymm ht.dagWf hanc h0) hne.symm⟩
        · simp only [updMachine_other heq] at hpm ⊢; exact hppv m mc r hr hpm hanc hne
      · have hancSF : isAncestor s.dag sh0 (s.machines m0).main = false := Bool.eq_false_iff.mpr hancS
        by_cases hancM : isAncestor s.dag (s.machines m0).main sh0 = true
        · have hcm : doSyncComputeMerge {} s m0 =
              { s with machines := updMachine s.machines m0 { s.machines m0 with sync := { (s.machines m0).sync with pendingMerge := none, mainConflict := false, preLandBlocked := false, rolledBackOnce := false } } } := by
            unfold doSyncComputeMerge
            simp only [hnf0, hnd0, hls0, beq_false_of_ne hmeq, hancSF, hancM, Bool.or_false,
              Bool.false_and, Bool.false_eq_true, ↓reduceIte]
          refine hnoopCase _ rfl (by rw [hcm]; simp [updMachine_same])
            (by rw [hcm]; simp [updMachine_same]) (by rw [hcm]; simp [updMachine_same]) ?_
          intro m mc r hr hpm hanc hne; rw [hcm] at hr hpm hanc ⊢
          by_cases heq : m = m0
          · subst heq; simp only [updMachine_same] at hpm; cases hpm
          · simp only [updMachine_other heq] at hpm ⊢; exact hppv m mc r hr hpm hanc hne
        · have hancMF : isAncestor s.dag (s.machines m0).main sh0 = false := Bool.eq_false_iff.mpr hancM
          have hnotRem0 : isAncestor s.dag (s.machines m0).main sh = false := by
            cases h0 : isAncestor s.dag (s.machines m0).main sh; rfl
            rw [(sharedMainKnown_anc_iff ht hsmk hrem hls0 (isAncestor_refl _ _)).mpr h0] at hancMF; cases hancMF
          cases hm3 : merge3Tree (treeOf s.dag (mergeBase s.dag sh0 (s.machines m0).main))
              (treeOf s.dag sh0) (treeOf s.dag (s.machines m0).main) with
          | ok mergedTree =>
            let node : CommitNode := { parents := [sh0, (s.machines m0).main], kind := .merge m0, tree := mergedTree }
            let d2 := (internCommit s.dag node).1
            let mc := (internCommit s.dag node).2
            have hcm : doSyncComputeMerge {} s m0 =
                { s with dag := d2, machines := updMachine s.machines m0 { s.machines m0 with sync := { (s.machines m0).sync with pendingMerge := some mc, mainConflict := false, preLandBlocked := false, rolledBackOnce := false } } } := by
              unfold doSyncComputeMerge
              simp only [hnf0, hnd0, hls0, beq_false_of_ne hmeq, hancSF, hancMF, hm3,
                Bool.or_false, Bool.false_eq_true, ↓reduceIte]; rfl
            refine hnoopCase _ rfl (by rw [hcm]; simp [updMachine_same])
              (by rw [hcm]; simp [updMachine_same]) (by rw [hcm]; simp [updMachine_same]) ?_
            intro m mc' r hr hpm hanc hne
            have hrS : s.remote.shared = some r := by rw [hcm] at hr; exact hr
            have hrEq : r = sh := by rw [hrem] at hrS; injection hrS with h; exact h.symm
            subst hrEq
            have hp2 := internCommit_prefix s.dag node
            have hwf2 : DagWf d2 := internCommit_wf ht.dagWf (fun p hp => by
              simp only [node, List.mem_cons, List.not_mem_nil, or_false] at hp
              rcases hp with h | h
              · rw [h]; exact ht.lastSharedLt m0 sh0 hls0
              · rw [h]; exact ht.mainLt m0)
            by_cases heq : m = m0
            · subst heq; rw [hcm] at hpm ⊢; simp only [updMachine_same] at hpm ⊢
              injection hpm with heqMc; subst heqMc
              refine ⟨isAncestor_step hwf2 (by unfold parentsOf; rw [internCommit_node s.dag node]; simp [node])
                (isAncestor_refl d2 _), ?_⟩
              rw [isAncestor_prefix ht.dagWf hp2 (ht.sharedLt r hrem)]; exact hnotRem0
            · rw [hcm] at hpm hanc ⊢; simp only [updMachine_other heq] at hpm ⊢
              have hmcLt := ht.pendingMergeLt m mc' hpm
              rw [isAncestor_prefix ht.dagWf hp2 hmcLt] at hanc
              have ⟨ha, hb⟩ := hppv m mc' r hrem hpm hanc hne
              exact ⟨by rwa [isAncestor_prefix ht.dagWf hp2 hmcLt],
                     by rwa [isAncestor_prefix ht.dagWf hp2 (ht.sharedLt r hrem)]⟩
          | conflict cfiles =>
            have hcmEq : doSyncComputeMerge {} s m0 =
                rollbackLostRace {} s m0 sh0 (mergeBase s.dag sh0 (s.machines m0).main) cfiles := by
              unfold doSyncComputeMerge
              simp only [hnf0, hnd0, hls0, beq_false_of_ne hmeq, hancSF, hancMF, hm3,
                Bool.or_false, Bool.false_eq_true, ↓reduceIte]
            have hrb := rollbackLostRace_exact_outcome ht hls0 hancSF hancMF hm3
            dsimp only at hrb; rw [← hcmEq] at hrb
            rcases hrb with ⟨_, hoth, _, _, _, _, _, hkv', hls', hpm', hcase⟩
            have hmbEq0 : mergeBase s.dag sh0 (s.machines m0).main = mergeBase s.dag sh (s.machines m0).main :=
              sharedMainKnown_mergeBase_eq ht hsmk hrem hls0
            have hnoHum0 := hnoHum sh hrem m0 hm0
            rcases hcase with ⟨_, _, _, _, hhum⟩ | ⟨_, _, _, _, hbl⟩ |
                ⟨_, _, hparRb, _, _, hmbRb0, hnoHRb0, hworkLt0⟩
            · rw [hmbEq0, hnoHum0] at hhum; cases hhum
            · rw [hplb0] at hbl; cases hbl
            · let s' := doSyncComputeMerge {} s m0
              have hparAnc : isAncestor s'.dag (s.machines m0).main (s'.machines m0).main = true :=
                isAncestor_step ht'.dagWf (by rw [hparRb]; exact List.Mem.head _) (isAncestor_refl _ _)
              have hrbNotSh : isAncestor s'.dag (s'.machines m0).main sh = false := by
                cases h0 : isAncestor s'.dag (s'.machines m0).main sh; rfl
                have h1 := isAncestor_trans ht'.dagWf hparAnc h0
                rw [isAncestor_prefix ht.dagWf hpDag (ht.sharedLt sh hrem)] at h1
                rw [h1] at hnotRem0; cases hnotRem0
              have hancRb_iff : ∀ c, isAncestor s'.dag c (s'.machines m0).main = true →
                  c = (s'.machines m0).main ∨ isAncestor s.dag c (s.machines m0).main = true := by
                intro c hc
                rcases isAncestor_cases ht'.dagWf hc with rfl | ⟨q, hq, hcq⟩
                · exact Or.inl rfl
                · rw [hparRb, List.mem_singleton] at hq; subst hq
                  exact Or.inr (by rwa [isAncestor_prefix ht.dagWf hpDag (ht.mainLt m0)] at hcq)
              have hud' : UnsharedDisjoint s' := fun r m1 m2 c hr hne h1 h2 => by
                have hrEq : r = sh := by rw [hrem'] at hr; injection hr with h; exact h.symm
                subst hrEq
                have hnotRbOnOther : ∀ mx, mx ≠ m0 → isAncestor s'.dag (s'.machines m0).main (s'.machines mx).main = false := by
                  intro mx hneX; cases h0 : isAncestor s'.dag (s'.machines m0).main (s'.machines mx).main; rfl
                  have h1' := isAncestor_trans ht'.dagWf hparAnc h0
                  rw [hoth mx hneX, isAncestor_prefix ht.dagWf hpDag (ht.mainLt mx)] at h1'
                  have h2' := hud r m0 mx (s.machines m0).main hrem hneX.symm (isAncestor_refl _ _) h1'
                  rw [h2'] at hnotRem0; cases hnotRem0
                by_cases h10 : m1 = m0
                · subst h10
                  rcases hancRb_iff c h1 with rfl | hcM
                  · rw [hnotRbOnOther m2 hne.symm] at h2; cases h2
                  · rw [hoth m2 hne.symm, isAncestor_prefix ht.dagWf hpDag (ht.mainLt m2)] at h2
                    rw [isAncestor_prefix ht.dagWf hpDag (ht.sharedLt r hrem)]
                    exact hud r m1 m2 c hrem hne hcM h2
                · by_cases h20 : m2 = m0
                  · subst h20
                    rcases hancRb_iff c h2 with rfl | hcM
                    · rw [hnotRbOnOther m1 h10] at h1; cases h1
                    · rw [hoth m1 h10, isAncestor_prefix ht.dagWf hpDag (ht.mainLt m1)] at h1
                      rw [isAncestor_prefix ht.dagWf hpDag (ht.sharedLt r hrem)]
                      exact hud r m1 m2 c hrem hne h1 hcM
                  · rw [hoth m1 h10, isAncestor_prefix ht.dagWf hpDag (ht.mainLt m1)] at h1
                    rw [hoth m2 h20, isAncestor_prefix ht.dagWf hpDag (ht.mainLt m2)] at h2
                    rw [isAncestor_prefix ht.dagWf hpDag (ht.sharedLt r hrem)]
                    exact hud r m1 m2 c hrem hne h1 h2
              have hsmk' : SharedMainKnown s' := fun m r shX c hr hls h1 h2 => by
                have hrEq : r = sh := by rw [hrem'] at hr; injection hr with h; exact h.symm
                subst hrEq
                by_cases heq : m = m0
                · subst heq
                  have hshX : shX = sh0 := by rw [hls'] at hls; injection hls with h; exact h.symm
                  rw [hshX]
                  rcases hancRb_iff c h1 with rfl | hcM
                  · rw [h2] at hrbNotSh; cases hrbNotSh
                  · rw [isAncestor_prefix ht.dagWf hpDag (ht.sharedLt r hrem)] at h2
                    rw [isAncestor_prefix ht.dagWf hpDag (ht.lastSharedLt m sh0 hls0)]
                    exact hsmk m r sh0 c hrem hls0 hcM h2
                · rw [hoth m heq] at hls h1
                  rw [isAncestor_prefix ht.dagWf hpDag (ht.mainLt m)] at h1
                  rw [isAncestor_prefix ht.dagWf hpDag (ht.sharedLt r hrem)] at h2
                  rw [isAncestor_prefix ht.dagWf hpDag (ht.lastSharedLt m shX hls)]
                  exact hsmk m r shX c hrem hls h1 h2
              have hppv' : PendingPushValid s' := fun m mc r hr hpm hanc hne => by
                have hrEq : r = sh := by rw [hrem'] at hr; injection hr with h; exact h.symm
                subst hrEq
                by_cases heq : m = m0
                · subst heq; rw [hpm'] at hpm; cases hpm
                · rw [hoth m heq] at hpm ⊢
                  have hmcLt := ht.pendingMergeLt m mc hpm
                  rw [isAncestor_prefix ht.dagWf hpDag hmcLt] at hanc
                  have ⟨ha, hb⟩ := hppv m mc r hrem hpm hanc hne
                  exact ⟨by rwa [isAncestor_prefix ht.dagWf hpDag hmcLt],
                         by rwa [isAncestor_prefix ht.dagWf hpDag (ht.sharedLt r hrem)]⟩
              have hnoHum' : ∀ r, s'.remote.shared = some r → ∀ m ∈ ms,
                  hasHumanCommitInSegment s'.dag (mergeBase s'.dag r (s'.machines m).main) (s'.machines m).main = false := by
                intro r hr m hm
                have hrEq : r = sh := by rw [hrem'] at hr; injection hr with h; exact h.symm
                subst hrEq
                by_cases heq : m = m0
                · subst heq
                  rw [← sharedMainKnown_mergeBase_eq ht' hsmk' hrem' hls', hmbRb0]
                  exact hnoHRb0 (by rw [hmbEq0]; exact hnoHum0)
                · rw [hoth m heq, mergeBase_prefix_eq ht.dagWf hpDag (ht.sharedLt r hrem) (ht.mainLt m)]
                  have hmbLt : mergeBase s.dag r (s.machines m).main < s.dag.length := by
                    have hsp := singleParent_mergeBase ht.dagWf (s.machines m).main
                      (ht.zeroAnc r (ht.sharedLt r hrem)) (ht.zeroAnc _ (ht.mainLt m))
                      (fun c h1 h2 => ht.unsharedMainSingleParent m c r hrem h1 h2)
                    exact Nat.lt_of_le_of_lt (isAncestor_le ht.dagWf hsp.2.1) (ht.sharedLt r hrem)
                  rw [hasHumanCommitInSegment_prefix ht.dagWf ht'.dagWf hpDag hmbLt (ht.mainLt m)]
                  exact hnoHum r hrem m hm
              have hflt : ms.filter (fun m => !isAncestor s'.dag (s'.machines m).main sh) =
                  ms.filter (fun m => !isAncestor s.dag (s.machines m).main sh) :=
                filter_congr_eq ms (fun m _ => by
                  by_cases heq : m = m0
                  · subst heq; rw [hrbNotSh, hnotRem0]
                  · rw [hoth m heq, isAncestor_prefix ht.dagWf hpDag (ht.sharedLt sh hrem)])
              have hworkM0 : machineWork s'.dag sh (s'.machines m0).main (s'.machines m0).knownVersions <
                  machineWork s.dag sh (s.machines m0).main (s.machines m0).knownVersions := by
                rw [← sharedMainKnown_machineWork_eq ht' hsmk' hrem' hls',
                  ← sharedMainKnown_machineWork_eq ht hsmk hrem hls0]
                exact hworkLt0
              have hworkLt : rollbackWork s' sh ms < rollbackWork s sh ms := by
                unfold rollbackWork; rw [hflt]
                refine foldl_add_lt _ _ 0 0 (Nat.le_refl 0)
                  (List.mem_filter.mpr ⟨hm0, by simp [hnotRem0]⟩) hworkM0 (fun x _ => ?_)
                by_cases heq : x = m0
                · subst heq; exact Nat.le_of_lt hworkM0
                · rw [hoth x heq]
                  have hmbEq := mergeBase_prefix_eq ht.dagWf hpDag (ht.sharedLt sh hrem) (ht.mainLt x)
                  have hmbLt : mergeBase s.dag sh (s.machines x).main < s.dag.length := by
                    have hsp := singleParent_mergeBase ht.dagWf (s.machines x).main
                      (ht.zeroAnc sh (ht.sharedLt sh hrem)) (ht.zeroAnc _ (ht.mainLt x))
                      (fun c h1 h2 => ht.unsharedMainSingleParent x c sh hrem h1 h2)
                    exact Nat.lt_of_le_of_lt (isAncestor_le ht.dagWf hsp.2.1) (ht.sharedLt sh hrem)
                  rw [machineWork_prefix ht.dagWf hpDag (ht.sharedLt sh hrem) (ht.mainLt x) _ hmbEq hmbLt]
                  exact Nat.le_refl _
              exact ⟨⟨ht', hud', hsmk', hppv', hready', hnoHum'⟩, hrem',
                Or.inr (Or.inr ⟨by unfold fairPhi unsyncedCount; rw [hflt], Or.inl hworkLt⟩)⟩

end Multi

