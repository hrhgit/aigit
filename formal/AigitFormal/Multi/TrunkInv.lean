import AigitFormal.Multi.Safety

/-!
# Multi-machine protocol: Trunk ownership, merge-base, and sync-revert invariants (`TrunkInv`)

Proves:
* Pure DAG lemmas: `isAncestor_cases`, `firstParentChain_self_mem`,
  `firstParentChain_mem_isAncestor`, `unshared_chain_descends`, and `singleParent_mergeBase`
  (every commit above `mergeBase` on a single-parent unshared branch lies on `firstParentChain`).
* The inductive invariant `TrunkInv` for `cfg = {}` under `Act.isNormal`:
  - `zeroAnc`: root `0` is an ancestor of every commit in `s.dag`.
  - `landCreatorMain` / `landCreatorKnown`: every landing's creator holds the landing on `main`
    and its version in `knownVersions`.
  - `unsharedLandOwner` / `sharedLandKnown`: unshared landings belong exclusively to their
    creator; shared landings on `m` are already in `m.sync.lastShared`.
  - `unsharedMainSingleParent` / `mainAboveLastSharedSingleParent`: every commit on `m.main`
    outside `remote.shared` or `m.sync.lastShared` has a single parent.
  - `syncRevertInv`: generalized to multi-target `commitSyncRevertTargets` (covering both
    `.rollback` and `.revert`).
-/

namespace Multi

/-! ## Pure DAG ancestry, first-parent chain, and merge-base lemmas -/

theorem isAncestor_cases {d : Dag} (hwf : DagWf d) {a b : CommitId}
    (h : isAncestor d a b = true) :
    a = b ∨ ∃ p ∈ parentsOf d b, isAncestor d a p = true := by
  by_cases hab : a = b
  · exact Or.inl hab
  · right
    rw [isAncestor_eq_fuel hwf] at h
    cases b with
    | zero =>
      have hle := isAncestorFuel_le hwf a 0 0 h
      exact absurd (Nat.eq_zero_of_le_zero hle) hab
    | succ k =>
      unfold isAncestorFuel at h
      have hne : (k + 1 == a) = false := beq_false_of_ne (Ne.symm hab)
      simp only [hne, Bool.false_eq_true, ↓reduceIte, List.any_eq_true] at h
      rcases h with ⟨p, hp, hrec⟩
      have hplt : p < k + 1 := parentsOf_lt hwf hp
      refine ⟨p, hp, ?_⟩
      rw [isAncestor_eq_fuel hwf]
      rw [isAncestorFuel_eq_of_ge hwf a p k p (Nat.le_of_lt_succ hplt) (Nat.le_refl _)] at hrec
      exact hrec

theorem firstParentChain_self_mem (d : Dag) (c : CommitId) :
    c ∈ firstParentChain d c := by
  unfold firstParentChain
  cases c with
  | zero => simp [firstParentChainFuel]
  | succ k =>
    unfold firstParentChainFuel
    cases firstParent d (k + 1) <;> simp

theorem firstParentChain_mem_anc {d : Dag} (hwf : DagWf d) :
    ∀ cur fuel x, x ∈ firstParentChainFuel d fuel cur → isAncestor d x cur = true := by
  intro cur
  induction cur using Nat.strongRecOn with
  | ind cur ih =>
    intro fuel x hx
    cases fuel with
    | zero =>
      simp only [firstParentChainFuel, List.mem_singleton] at hx
      subst hx; exact isAncestor_refl d x
    | succ k =>
      unfold firstParentChainFuel at hx
      cases hp : firstParent d cur with
      | none =>
        rw [hp] at hx; simp only [List.mem_singleton] at hx
        subst hx; exact isAncestor_refl d x
      | some p =>
        rw [hp] at hx; simp only [List.mem_append, List.mem_singleton] at hx
        rcases hx with hpre | rfl
        · have hpmem : p ∈ parentsOf d cur := List.mem_of_head? hp
          have hplt : p < cur := parentsOf_lt hwf hpmem
          exact isAncestor_step hwf hpmem (ih p hplt k x hpre)
        · exact isAncestor_refl d x

theorem firstParentChain_mem_isAncestor {d : Dag} (hwf : DagWf d) {c x : CommitId}
    (hx : x ∈ firstParentChain d c) : isAncestor d x c = true :=
  firstParentChain_mem_anc hwf c c x hx

theorem unshared_chain_descends {d : Dag} (hwf : DagWf d) {oldSh : CommitId} :
    ∀ tip, isAncestor d oldSh tip = true →
      (∀ c, isAncestor d c tip = true → isAncestor d c oldSh = false → (parentsOf d c).length = 1) →
      (∀ c, isAncestor d c tip = true → isAncestor d c oldSh = false → isAncestor d oldSh c = true) ∧
      ∃ suffix, firstParentChain d tip = firstParentChain d oldSh ++ suffix ∧
        ∀ x ∈ suffix, isAncestor d oldSh x = true ∧ isAncestor d x oldSh = false := by
  intro tip
  induction tip using Nat.strongRecOn with
  | ind tip ih =>
    intro hanc hsp
    by_cases heq : tip = oldSh
    · subst heq
      refine ⟨fun c hc1 hc2 => (by rw [hc1] at hc2; cases hc2), [], by simp, fun _ h => by cases h⟩
    · have hnotanc : isAncestor d tip oldSh = false := by
        cases h0 : isAncestor d tip oldSh
        · rfl
        · exact absurd (isAncestor_antisymm hwf h0 hanc) heq
      have hlen : (parentsOf d tip).length = 1 := hsp tip (isAncestor_refl d tip) hnotanc
      cases hps : parentsOf d tip with
      | nil => rw [hps] at hlen; cases hlen
      | cons p rest =>
        cases rest with
        | cons _ _ => rw [hps] at hlen; cases hlen
        | nil =>
          have hpmem : p ∈ parentsOf d tip := by rw [hps]; exact List.Mem.head _
          have hplt : p < tip := parentsOf_lt hwf hpmem
          have hfp : firstParent d tip = some p := by unfold firstParent; rw [hps]; rfl
          have holdp : isAncestor d oldSh p = true := by
            rcases isAncestor_cases hwf hanc with h1 | ⟨q, hq, hqp⟩
            · exact absurd h1.symm heq
            · rw [hps, List.mem_singleton] at hq; subst hq; exact hqp
          have hsp_p : ∀ c, isAncestor d c p = true → isAncestor d c oldSh = false →
              (parentsOf d c).length = 1 :=
            fun c hcp hco => hsp c (isAncestor_step hwf hpmem hcp) hco
          have ⟨hdesc_p, suf_p, hchain_p, hsuf_p⟩ := ih p hplt holdp hsp_p
          refine ⟨fun c hct hco => ?_, suf_p ++ [tip], ?_, ?_⟩
          · rcases isAncestor_cases hwf hct with rfl | ⟨q, hq, hqp⟩
            · exact hanc
            · rw [hps, List.mem_singleton] at hq; subst hq; exact hdesc_p c hqp hco
          · rw [firstParentChain_step hwf hfp, hchain_p, List.append_assoc]
          · intro x hx
            simp only [List.mem_append, List.mem_singleton] at hx
            rcases hx with h1 | rfl
            · exact hsuf_p x h1
            · exact ⟨hanc, hnotanc⟩

private theorem filter_range_getLastD_eq {n u : Nat} {p : Nat → Bool}
    (hu : u ≤ n) (hpu : p u = true) (hgt : ∀ c, u < c → c ≤ n → p c = false) :
    ((List.range (n + 1)).filter p).getLastD 0 = u := by
  induction n with
  | zero =>
    have hu0 : u = 0 := Nat.eq_zero_of_le_zero hu
    subst hu0; simp [hpu]
  | succ k ih =>
    rw [List.range_succ, List.filter_append]
    by_cases heq : u = k + 1
    · subst heq
      have hsing : List.filter p [k + 1] = [k + 1] := by simp [hpu]
      rw [hsing]
      have hlast : ∀ (xs : List Nat), (xs ++ [k + 1]).getLastD 0 = k + 1 := by
        intro xs; induction xs with
        | nil => rfl
        | cons x rest ihr => cases rest with | nil => rfl | cons _ _ => exact ihr
      exact hlast _
    · have huk : u ≤ k := Nat.le_of_lt_succ (Nat.lt_of_le_of_ne hu heq)
      have hpk1 : p (k + 1) = false := hgt (k + 1) (Nat.lt_of_le_of_ne hu heq) (Nat.le_refl _)
      have hsing : List.filter p [k + 1] = [] := by simp [hpk1]
      rw [hsing, List.append_nil]
      exact ih huk (fun c hc1 hc2 => hgt c hc1 (Nat.le_succ_of_le hc2))

/-- Key merge-base theorem for single-parent local branches: if every commit on `tip` outside `sh`
has a single parent, then `mb := mergeBase d sh tip` lies on `firstParentChain d tip`, is a common
ancestor of `sh` and `tip`, captures ALL common ancestors of `sh` and `tip`, and every commit on
`tip` outside `mb` lies on `firstParentChain d tip` strictly above `mb` with a single parent. -/
theorem singleParent_mergeBase {d : Dag} (hwf : DagWf d) {sh : CommitId} :
    ∀ tip, isAncestor d 0 sh = true → isAncestor d 0 tip = true →
      (∀ c, isAncestor d c tip = true → isAncestor d c sh = false → (parentsOf d c).length = 1) →
      let mb := mergeBase d sh tip
      mb ∈ firstParentChain d tip ∧
      isAncestor d mb sh = true ∧
      isAncestor d mb tip = true ∧
      (∀ c, isAncestor d c tip = true → (isAncestor d c sh = true ↔ isAncestor d c mb = true)) ∧
      (∀ c, isAncestor d c tip = true → isAncestor d c mb = false →
        c ∈ firstParentChain d tip ∧ isAncestor d mb c = true ∧ (parentsOf d c).length = 1) := by
  intro tip
  induction tip using Nat.strongRecOn with
  | ind tip ih =>
    intro h0sh h0tip hsp
    cases hts : isAncestor d tip sh with
    | true =>
      have hmb : mergeBase d sh tip = tip := mergeBase_eq_right_of_anc hwf hts
      dsimp only; rw [hmb]
      refine ⟨firstParentChain_self_mem d tip, hts, isAncestor_refl d tip,
        fun c hct => ⟨fun _ => hct, fun _ => isAncestor_trans hwf hct hts⟩,
        fun c hct hcf => by rw [hct] at hcf; cases hcf⟩
    | false =>
      have hlen : (parentsOf d tip).length = 1 := hsp tip (isAncestor_refl d tip) hts
      cases hps : parentsOf d tip with
      | nil => rw [hps] at hlen; cases hlen
      | cons p rest =>
        cases rest with
        | cons _ _ => rw [hps] at hlen; cases hlen
        | nil =>
          have hpmem : p ∈ parentsOf d tip := by rw [hps]; exact List.Mem.head _
          have hplt : p < tip := parentsOf_lt hwf hpmem
          have hfp : firstParent d tip = some p := by unfold firstParent; rw [hps]; rfl
          have h0p : isAncestor d 0 p = true := by
            rcases isAncestor_cases hwf h0tip with h0eq | ⟨q, hq, h0q⟩
            · subst h0eq; rw [h0sh] at hts; cases hts
            · rw [hps, List.mem_singleton] at hq; subst hq; exact h0q
          have hsp_p : ∀ c, isAncestor d c p = true → isAncestor d c sh = false →
              (parentsOf d c).length = 1 :=
            fun c hcp hcs => hsp c (isAncestor_step hwf hpmem hcp) hcs
          have ⟨hmbFp, hmbSh, hmbP, hiffP, haboveP⟩ := ih p hplt h0sh h0p hsp_p
          let u := mergeBase d sh p
          have hmbEq : mergeBase d sh tip = u := by
            unfold mergeBase
            have huLe : u ≤ min sh tip :=
              Nat.le_min.mpr ⟨isAncestor_le hwf hmbSh,
                Nat.le_trans (isAncestor_le hwf hmbP) (Nat.le_of_lt hplt)⟩
            have hpu : ((reachSet d sh).contains u && (reachSet d tip).contains u) = true := by
              simp only [Bool.and_eq_true, List.contains_iff_mem, mem_reachSet hwf]
              exact ⟨hmbSh, isAncestor_step hwf hpmem hmbP⟩
            apply filter_range_getLastD_eq huLe hpu
            intro c huc _
            cases hcsh : (reachSet d sh).contains c
            · rfl
            · cases hctip : (reachSet d tip).contains c
              · simp
              · exfalso
                have hcShA : isAncestor d c sh = true := (mem_reachSet hwf).mp (List.contains_iff_mem.mp hcsh)
                have hcTipA : isAncestor d c tip = true := (mem_reachSet hwf).mp (List.contains_iff_mem.mp hctip)
                rcases isAncestor_cases hwf hcTipA with rfl | ⟨q, hq, hcq⟩
                · rw [hcShA] at hts; cases hts
                · rw [hps, List.mem_singleton] at hq; subst hq
                  have hcu : isAncestor d c u = true := (hiffP c hcq).mp hcShA
                  exact Nat.not_lt_of_ge (isAncestor_le hwf hcu) huc
          dsimp only; rw [hmbEq]
          have huTip : isAncestor d u tip = true := isAncestor_step hwf hpmem hmbP
          have hchain := firstParentChain_step hwf hfp
          refine ⟨by rw [hchain, List.mem_append]; exact Or.inl hmbFp, hmbSh, huTip, ?_, ?_⟩
          · intro c hct
            rcases isAncestor_cases hwf hct with rfl | ⟨q, hq, hcq⟩
            · constructor
              · intro h; rw [h] at hts; cases hts
              · intro h; exact isAncestor_trans hwf h hmbSh
            · rw [hps, List.mem_singleton] at hq; subst hq; exact hiffP c hcq
          · intro c hct hcu
            rcases isAncestor_cases hwf hct with rfl | ⟨q, hq, hcq⟩
            · exact ⟨firstParentChain_self_mem d c, huTip, hlen⟩
            · rw [hps, List.mem_singleton] at hq; subst hq
              have ⟨h1, h2, h3⟩ := haboveP c hcq hcu
              exact ⟨by rw [hchain, List.mem_append]; exact Or.inl h1, h2, h3⟩

/-! ## `TrunkInv`: Trunk ownership and sync-revert invariants -/

/-- Commit `c` is reachable from machine `m`'s `main` or its `sync.pendingMerge`. -/
def isLocalReach (s : State) (m : MachineId) (c : CommitId) : Prop :=
  isAncestor s.dag c (s.machines m).main = true ∨
  ∃ mc, (s.machines m).sync.pendingMerge = some mc ∧ isAncestor s.dag c mc = true

def isLandKind (d : Dag) (c : CommitId) (ch : ChangeId) (ver : CommitId) (creator : MachineId) : Prop :=
  ∃ n, d[c]? = some n ∧ n.kind = .land ch ver creator

theorem isLandKind_prefix {d1 d2 : Dag} (hp : DagPrefix d1 d2) {c : CommitId} (hc : c < d1.length)
    {ch : ChangeId} {ver : CommitId} {creator : MachineId} :
    isLandKind d2 c ch ver creator ↔ isLandKind d1 c ch ver creator := by
  unfold isLandKind; rw [hp.2 c hc]

theorem isLandKind_lt {d : Dag} {c : CommitId} {ch : ChangeId} {ver : CommitId}
    {creator : MachineId} (h : isLandKind d c ch ver creator) : c < d.length := by
  rcases h with ⟨n, hn, _⟩; exact (List.getElem?_eq_some_iff.mp hn).1

/-- Inductive trunk ownership and sync-revert invariant for `cfg = {}` under `Act.isNormal`. -/
structure TrunkInv (s : State) : Prop extends FullBasicInv {} s where
  sharedSome : ∃ sh, s.remote.shared = some sh
  zeroAnc : ∀ c, c < s.dag.length → isAncestor s.dag 0 c = true
  noForged : ∀ (c : CommitId) (n : CommitNode), s.dag[c]? = some n → ∀ m tag f, n.kind ≠ CommitKind.git m tag (some f)
  lastSharedAnc : ∀ m sh remSh,
    s.remote.shared = some remSh →
    (s.machines m).sync.lastShared = some sh →
    isAncestor s.dag sh remSh = true
  landCreatorMain : ∀ c ch ver creator,
    isLandKind s.dag c ch ver creator →
    isAncestor s.dag c (s.machines creator).main = true
  landCreatorKnown : ∀ c ch ver creator,
    isLandKind s.dag c ch ver creator →
    ver ∈ (s.machines creator).knownVersions
  unsharedLandOwner : ∀ m c ch ver creator remSh,
    s.remote.shared = some remSh →
    isLocalReach s m c →
    isLandKind s.dag c ch ver creator →
    isAncestor s.dag c remSh = false →
    creator = m
  sharedLandKnown : ∀ m sh remSh c ch ver creator,
    s.remote.shared = some remSh →
    (s.machines m).sync.lastShared = some sh →
    isLocalReach s m c →
    isLandKind s.dag c ch ver creator →
    isAncestor s.dag c remSh = true →
    isAncestor s.dag c sh = true
  unsharedMainSingleParent : ∀ m c remSh,
    s.remote.shared = some remSh →
    isAncestor s.dag c (s.machines m).main = true →
    isAncestor s.dag c remSh = false →
    (parentsOf s.dag c).length = 1
  mainAboveLastSharedSingleParent : ∀ m sh c,
    (s.machines m).sync.lastShared = some sh →
    isAncestor s.dag c (s.machines m).main = true →
    isAncestor s.dag c sh = false →
    (parentsOf s.dag c).length = 1
  pendingMergeShape : ∀ m mc remSh,
    s.remote.shared = some remSh →
    (s.machines m).sync.pendingMerge = some mc →
    isAncestor s.dag mc (s.machines m).main = true ∨
    ∃ sh oldMain, parentsOf s.dag mc = [sh, oldMain] ∧
      isAncestor s.dag sh remSh = true ∧
      isAncestor s.dag oldMain (s.machines m).main = true ∧
      isAncestor s.dag sh oldMain = false
  syncRevertInv : ∀ r ts creator remSh,
    s.remote.shared = some remSh →
    commitSyncRevertTargets s.dag r = some (ts, creator) →
    isAncestor s.dag r (s.machines creator).main = true ∧
    ∀ t ∈ ts,
      isAncestor s.dag t r = true ∧
      (∃ ch ver, isLandKind s.dag t ch ver creator) ∧
      (∃ sh0, isAncestor s.dag sh0 remSh = true ∧ isAncestor s.dag sh0 t = false) ∧
      (∀ x ∈ firstParentChain s.dag remSh, isAncestor s.dag t x = true → isAncestor s.dag r x = true) ∧
      (∀ mc, (s.machines creator).sync.pendingMerge = some mc →
        isAncestor s.dag t mc = true → isAncestor s.dag r mc = true)

theorem initState_trunkInv : TrunkInv initState where
  toFullBasicInv := initState_fullBasicInv {}
  sharedSome := ⟨0, rfl⟩
  zeroAnc := fun c hc => by
    cases c with
    | zero => exact isAncestor_refl _ 0
    | succ _ => simp [initState, initDag] at hc
  noForged := fun c n hn m tag f => by
    cases c with
    | zero => simp [initState, initDag] at hn; subst hn; intro h; cases h
    | succ _ => simp [initState, initDag] at hn
  lastSharedAnc := fun _ _ _ _ h => by cases h
  landCreatorMain := fun c _ _ _ ⟨n, hn, hk⟩ => by
    cases c with
    | zero => simp [initState, initDag] at hn; subst hn; cases hk
    | succ _ => simp [initState, initDag] at hn
  landCreatorKnown := fun c _ _ _ ⟨n, hn, hk⟩ => by
    cases c with
    | zero => simp [initState, initDag] at hn; subst hn; cases hk
    | succ _ => simp [initState, initDag] at hn
  unsharedLandOwner := fun _ c _ _ _ _ _ _ ⟨n, hn, hk⟩ _ => by
    cases c with
    | zero => simp [initState, initDag] at hn; subst hn; cases hk
    | succ _ => simp [initState, initDag] at hn
  sharedLandKnown := fun _ _ _ _ _ _ _ _ h => by cases h
  unsharedMainSingleParent := fun _ c remSh hsh hc1 hc2 => by
    simp [initState] at hsh hc1 hc2; subst hsh; rw [hc1] at hc2; cases hc2
  mainAboveLastSharedSingleParent := fun _ _ _ h => by cases h
  pendingMergeShape := fun _ _ _ _ h => by cases h
  syncRevertInv := fun r _ _ _ _ hr => by
    unfold commitSyncRevertTargets at hr
    cases r with
    | zero => simp [initState, initDag, initNode] at hr
    | succ _ => simp [initState, initDag] at hr

theorem isLocalReach_lt {cfg : Cfg} {s : State} (hb : BasicInv cfg s) {m : MachineId}
    {c : CommitId} (h : isLocalReach s m c) : c < s.dag.length := by
  rcases h with h1 | ⟨mc, hpm, h2⟩
  · exact Nat.lt_of_le_of_lt (isAncestor_le hb.dagWf h1) (hb.mainLt m)
  · exact Nat.lt_of_le_of_lt (isAncestor_le hb.dagWf h2) (hb.pendingMergeLt m mc hpm)

theorem internCommit_zeroAnc {d : Dag} (hwf : DagWf d) (hza : ∀ c < d.length, isAncestor d 0 c = true)
    {node : CommitNode} {p : CommitId} (hp : p ∈ node.parents) (hplt : p < d.length)
    (hwf' : DagWf (internCommit d node).1) :
    ∀ c < (internCommit d node).1.length, isAncestor (internCommit d node).1 0 c = true := by
  have hpre := internCommit_prefix d node
  intro c hc
  by_cases hlt : c < d.length
  · rw [isAncestor_prefix hwf hpre hlt]; exact hza c hlt
  · have hcid : c = (internCommit d node).2 := by
      unfold internCommit at hc ⊢
      cases hf : d.findIdx? (· == node) with
      | some _ => rw [hf] at hc; exact absurd hc hlt
      | none =>
        rw [hf] at hc; dsimp only at hc ⊢
        rw [List.length_append, List.length_singleton] at hc
        exact Nat.le_antisymm (Nat.le_of_lt_succ hc) (Nat.le_of_not_lt hlt)
    subst hcid
    have hpmem : p ∈ parentsOf (internCommit d node).1 (internCommit d node).2 := by
      unfold parentsOf; rw [internCommit_node d node]; exact hp
    have h0p : isAncestor (internCommit d node).1 0 p = true := by
      rw [isAncestor_prefix hwf hpre hplt]; exact hza p hplt
    exact isAncestor_step hwf' hpmem h0p

/-! ## Generic preservation helpers for `TrunkInv` -/

theorem trunkInv_upd_meta {s : State} (ht : TrunkInv s) {m : MachineId} {ms' : MachineState}
    (hfb' : FullBasicInv {} { s with machines := updMachine s.machines m ms' })
    (hmain : ms'.main = (s.machines m).main)
    (hls : ms'.sync.lastShared = (s.machines m).sync.lastShared)
    (hpm : ms'.sync.pendingMerge = (s.machines m).sync.pendingMerge)
    (hkv : ∀ v, v ∈ (s.machines m).knownVersions → v ∈ ms'.knownVersions) :
    TrunkInv { s with machines := updMachine s.machines m ms' } := by
  have hmainAll : ∀ x, (updMachine s.machines m ms' x).main = (s.machines x).main := fun x => by
    by_cases hxm : x = m
    · subst hxm; rw [updMachine_same]; exact hmain
    · rw [updMachine_other hxm]
  have hlsAll : ∀ x, (updMachine s.machines m ms' x).sync.lastShared = (s.machines x).sync.lastShared := fun x => by
    by_cases hxm : x = m
    · subst hxm; rw [updMachine_same]; exact hls
    · rw [updMachine_other hxm]
  have hpmAll : ∀ x, (updMachine s.machines m ms' x).sync.pendingMerge = (s.machines x).sync.pendingMerge := fun x => by
    by_cases hxm : x = m
    · subst hxm; rw [updMachine_same]; exact hpm
    · rw [updMachine_other hxm]
  have hlr : ∀ x c, isLocalReach { s with machines := updMachine s.machines m ms' } x c ↔
      isLocalReach s x c := fun x c => by
    unfold isLocalReach; dsimp only; rw [hmainAll x, hpmAll x]
  refine {
    toFullBasicInv := hfb'
    sharedSome := ht.sharedSome
    zeroAnc := ht.zeroAnc
    noForged := ht.noForged
    lastSharedAnc := fun x sh remSh hsh hx => by
      dsimp only at hx; rw [hlsAll x] at hx; exact ht.lastSharedAnc x sh remSh hsh hx
    landCreatorMain := fun c ch ver cr h => by
      dsimp only; rw [hmainAll cr]; exact ht.landCreatorMain c ch ver cr h
    landCreatorKnown := fun c ch ver cr h => by
      dsimp only; by_cases hcm : cr = m
      · subst hcm; rw [updMachine_same]; exact hkv ver (ht.landCreatorKnown c ch ver cr h)
      · rw [updMachine_other hcm]; exact ht.landCreatorKnown c ch ver cr h
    unsharedLandOwner := fun x c ch ver cr remSh hsh hlr' hl hf =>
      ht.unsharedLandOwner x c ch ver cr remSh hsh ((hlr x c).mp hlr') hl hf
    sharedLandKnown := fun x sh remSh c ch ver cr hsh hx hlr' hl ha => by
      dsimp only at hx; rw [hlsAll x] at hx
      exact ht.sharedLandKnown x sh remSh c ch ver cr hsh hx ((hlr x c).mp hlr') hl ha
    unsharedMainSingleParent := fun x c remSh hsh hc1 hc2 => by
      dsimp only at hc1; rw [hmainAll x] at hc1
      exact ht.unsharedMainSingleParent x c remSh hsh hc1 hc2
    mainAboveLastSharedSingleParent := fun x sh c hx hc1 hc2 => by
      dsimp only at hx hc1; rw [hlsAll x] at hx; rw [hmainAll x] at hc1
      exact ht.mainAboveLastSharedSingleParent x sh c hx hc1 hc2
    pendingMergeShape := fun x mc remSh hsh hpm' => by
      dsimp only at hpm' ⊢; rw [hpmAll x] at hpm'; rw [hmainAll x]
      exact ht.pendingMergeShape x mc remSh hsh hpm'
    syncRevertInv := fun r ts cr remSh hsh hr => by
      dsimp only; rw [hmainAll cr, hpmAll cr]
      exact ht.syncRevertInv r ts cr remSh hsh hr
  }

theorem trunkInv_add_version {s : State} (ht : TrunkInv s) {m : MachineId}
    {node : CommitNode} {ch : ChangeId} {seq : Nat} {base : CommitId} {ms' : MachineState}
    (hkind : node.kind = .version ch seq m)
    (hpars : node.parents = [base]) (hbaseLt : base < s.dag.length)
    (hfb' : FullBasicInv {} { s with dag := (internCommit s.dag node).1, machines := updMachine s.machines m ms' })
    (hmain : ms'.main = (s.machines m).main)
    (hls : ms'.sync.lastShared = (s.machines m).sync.lastShared)
    (hpm : ms'.sync.pendingMerge = (s.machines m).sync.pendingMerge)
    (hkv : ∀ v, v ∈ (s.machines m).knownVersions → v ∈ ms'.knownVersions) :
    TrunkInv { s with dag := (internCommit s.dag node).1, machines := updMachine s.machines m ms' } := by
  have hp := internCommit_prefix s.dag node
  have hmainAll : ∀ x, (updMachine s.machines m ms' x).main = (s.machines x).main := fun x => by
    by_cases hxm : x = m
    · subst hxm; rw [updMachine_same]; exact hmain
    · rw [updMachine_other hxm]
  have hlsAll : ∀ x, (updMachine s.machines m ms' x).sync.lastShared = (s.machines x).sync.lastShared := fun x => by
    by_cases hxm : x = m
    · subst hxm; rw [updMachine_same]; exact hls
    · rw [updMachine_other hxm]
  have hpmAll : ∀ x, (updMachine s.machines m ms' x).sync.pendingMerge = (s.machines x).sync.pendingMerge := fun x => by
    by_cases hxm : x = m
    · subst hxm; rw [updMachine_same]; exact hpm
    · rw [updMachine_other hxm]
  have hnewNode : ∀ c n, (internCommit s.dag node).1[c]? = some n →
      (c < s.dag.length ∧ s.dag[c]? = some n) ∨ n = node := by
    intro c n hc
    by_cases hlt : c < s.dag.length
    · rw [hp.2 c hlt] at hc; exact Or.inl ⟨hlt, hc⟩
    · unfold internCommit at hc
      cases hf : s.dag.findIdx? (· == node) with
      | some _ => rw [hf] at hc; exact absurd (List.getElem?_eq_some_iff.mp hc).1 hlt
      | none =>
        rw [hf] at hc; dsimp only at hc
        rw [List.getElem?_append_right (Nat.le_of_not_lt hlt)] at hc
        cases hd : c - s.dag.length with
        | zero => rw [hd] at hc; simp at hc; exact Or.inr hc.symm
        | succ _ => rw [hd] at hc; simp at hc
  have hlr : ∀ x c, isLocalReach { s with dag := (internCommit s.dag node).1, machines := updMachine s.machines m ms' } x c ↔
      isLocalReach s x c := fun x c => by
    unfold isLocalReach; dsimp only; rw [hmainAll x, hpmAll x]
    constructor
    · intro h; rcases h with h1 | ⟨mc, hpmx, h2⟩
      · rw [isAncestor_prefix ht.dagWf hp (ht.mainLt x)] at h1; exact Or.inl h1
      · rw [isAncestor_prefix ht.dagWf hp (ht.pendingMergeLt x mc hpmx)] at h2; exact Or.inr ⟨mc, hpmx, h2⟩
    · intro h; rcases h with h1 | ⟨mc, hpmx, h2⟩
      · rw [isAncestor_prefix ht.dagWf hp (ht.mainLt x)]; exact Or.inl h1
      · exact Or.inr ⟨mc, hpmx, by rw [isAncestor_prefix ht.dagWf hp (ht.pendingMergeLt x mc hpmx)]; exact h2⟩
  have hlandOld : ∀ c ch' ver' cr', isLandKind (internCommit s.dag node).1 c ch' ver' cr' →
      c < s.dag.length ∧ isLandKind s.dag c ch' ver' cr' := fun c ch' ver' cr' ⟨n, hn, hk⟩ => by
    rcases hnewNode c n hn with ⟨hlt, hold⟩ | rfl
    · exact ⟨hlt, n, hold, hk⟩
    · rw [hkind] at hk; cases hk
  refine {
    toFullBasicInv := hfb'
    sharedSome := ht.sharedSome
    zeroAnc := internCommit_zeroAnc ht.dagWf ht.zeroAnc (by rw [hpars]; exact List.Mem.head _) hbaseLt hfb'.dagWf
    noForged := fun c n hn x tag f => by
      rcases hnewNode c n hn with ⟨_, hold⟩ | rfl
      · exact ht.noForged c n hold x tag f
      · rw [hkind]; intro h; cases h
    lastSharedAnc := fun x sh remSh hsh hx => by
      dsimp only at hx; rw [hlsAll x] at hx
      rw [isAncestor_prefix ht.dagWf hp (ht.sharedLt remSh hsh)]
      exact ht.lastSharedAnc x sh remSh hsh hx
    landCreatorMain := fun c ch' ver' cr' hl => by
      dsimp only; rw [hmainAll cr', isAncestor_prefix ht.dagWf hp (ht.mainLt cr')]
      exact ht.landCreatorMain c ch' ver' cr' (hlandOld c ch' ver' cr' hl).2
    landCreatorKnown := fun c ch' ver' cr' hl => by
      have hl' := (hlandOld c ch' ver' cr' hl).2
      dsimp only; by_cases hcm : cr' = m
      · subst hcm; rw [updMachine_same]; exact hkv ver' (ht.landCreatorKnown c ch' ver' cr' hl')
      · rw [updMachine_other hcm]; exact ht.landCreatorKnown c ch' ver' cr' hl'
    unsharedLandOwner := fun x c ch' ver' cr' remSh hsh hlr' hl hf => by
      rw [isAncestor_prefix ht.dagWf hp (ht.sharedLt remSh hsh)] at hf
      exact ht.unsharedLandOwner x c ch' ver' cr' remSh hsh ((hlr x c).mp hlr')
        (hlandOld c ch' ver' cr' hl).2 hf
    sharedLandKnown := fun x sh remSh c ch' ver' cr' hsh hx hlr' hl ha => by
      dsimp only at hx; rw [hlsAll x] at hx
      rw [isAncestor_prefix ht.dagWf hp (ht.sharedLt remSh hsh)] at ha
      rw [isAncestor_prefix ht.dagWf hp (ht.lastSharedLt x sh hx)]
      exact ht.sharedLandKnown x sh remSh c ch' ver' cr' hsh hx ((hlr x c).mp hlr')
        (hlandOld c ch' ver' cr' hl).2 ha
    unsharedMainSingleParent := fun x c remSh hsh hc1 hc2 => by
      dsimp only at hc1; rw [hmainAll x, isAncestor_prefix ht.dagWf hp (ht.mainLt x)] at hc1
      rw [isAncestor_prefix ht.dagWf hp (ht.sharedLt remSh hsh)] at hc2
      have hclt := Nat.lt_of_le_of_lt (isAncestor_le ht.dagWf hc1) (ht.mainLt x)
      rw [parentsOf_prefix hp hclt]; exact ht.unsharedMainSingleParent x c remSh hsh hc1 hc2
    mainAboveLastSharedSingleParent := fun x sh c hx hc1 hc2 => by
      dsimp only at hx hc1; rw [hlsAll x] at hx
      rw [hmainAll x, isAncestor_prefix ht.dagWf hp (ht.mainLt x)] at hc1
      rw [isAncestor_prefix ht.dagWf hp (ht.lastSharedLt x sh hx)] at hc2
      have hclt := Nat.lt_of_le_of_lt (isAncestor_le ht.dagWf hc1) (ht.mainLt x)
      rw [parentsOf_prefix hp hclt]; exact ht.mainAboveLastSharedSingleParent x sh c hx hc1 hc2
    pendingMergeShape := fun x mc remSh hsh hpm' => by
      dsimp only at hpm' ⊢; rw [hpmAll x] at hpm'; rw [hmainAll x]
      have hmcLt := ht.pendingMergeLt x mc hpm'
      rcases ht.pendingMergeShape x mc remSh hsh hpm' with h1 | ⟨sh, om, hps, h1, h2, h3⟩
      · rw [isAncestor_prefix ht.dagWf hp (ht.mainLt x)]; exact Or.inl h1
      · right
        have homLt := Nat.lt_of_le_of_lt (isAncestor_le ht.dagWf h2) (ht.mainLt x)
        refine ⟨sh, om, by rw [parentsOf_prefix hp hmcLt]; exact hps,
          by rw [isAncestor_prefix ht.dagWf hp (ht.sharedLt remSh hsh)]; exact h1,
          by rw [isAncestor_prefix ht.dagWf hp (ht.mainLt x)]; exact h2,
          by rw [isAncestor_prefix ht.dagWf hp homLt]; exact h3⟩
    syncRevertInv := fun r ts cr remSh hsh hr => by
      have hrOld : r < s.dag.length ∧ commitSyncRevertTargets s.dag r = some (ts, cr) := by
        unfold commitSyncRevertTargets at hr
        cases hget : (internCommit s.dag node).1[r]? with
        | none => rw [hget] at hr; cases hr
        | some n =>
          rw [hget] at hr
          rcases hnewNode r n hget with ⟨hlt, hold⟩ | rfl
          · exact ⟨hlt, by unfold commitSyncRevertTargets; rw [hold]; exact hr⟩
          · dsimp only at hr; rw [hkind] at hr; cases hr
      have ⟨h1, hall⟩ := ht.syncRevertInv r ts cr remSh hsh hrOld.2
      dsimp only; rw [hmainAll cr, hpmAll cr]
      refine ⟨by rw [isAncestor_prefix ht.dagWf hp (ht.mainLt cr)]; exact h1, fun t htMem => ?_⟩
      have ⟨h2, ⟨ch', ver', h3⟩, ⟨sh0, h4a, h4b⟩, h5, h6⟩ := hall t htMem
      have htLt := isLandKind_lt h3
      refine ⟨by rw [isAncestor_prefix ht.dagWf hp hrOld.1]; exact h2,
        ⟨ch', ver', (isLandKind_prefix hp htLt).mpr h3⟩,
        ⟨sh0, by rw [isAncestor_prefix ht.dagWf hp (ht.sharedLt remSh hsh)]; exact h4a,
              by rw [isAncestor_prefix ht.dagWf hp htLt]; exact h4b⟩, ?_, ?_⟩
      · intro x hx htx
        rw [firstParentChain_prefix ht.dagWf hp (ht.sharedLt remSh hsh)] at hx
        have hxLt := Nat.lt_of_le_of_lt (isAncestor_le ht.dagWf (firstParentChain_mem_isAncestor ht.dagWf hx))
          (ht.sharedLt remSh hsh)
        rw [isAncestor_prefix ht.dagWf hp hxLt] at htx ⊢; exact h5 x hx htx
      · intro mc hpmc htmc
        have hmcLt := ht.pendingMergeLt cr mc hpmc
        rw [isAncestor_prefix ht.dagWf hp hmcLt] at htmc ⊢; exact h6 mc hpmc htmc
  }

end Multi
