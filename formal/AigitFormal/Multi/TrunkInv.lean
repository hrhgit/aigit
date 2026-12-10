import AigitFormal.Multi.Safety

/-!
# Multi-machine protocol: Trunk ownership and sync-revert invariants (`TrunkInv`)

Proves the inductive invariant `TrunkInv` for `cfg = {}` under `Act.isNormal`:
* Unshared landing commits belong solely to their creating machine (`unsharedLandOwner`).
* Every landing commit on a machine that has already entered `remote.shared` is already in
  that machine's `sync.lastShared` (`sharedLandKnown`).
* Every unshared commit on `m.main` has a single parent (`unsharedMainSingleParent`).
* Every sync-marked revert `r` targeting landing `t` was created while `t` was unshared and
  not descending from some `sh0 ≤ remote.shared`, so `t` and `r` always enter
  `remote.shared`'s first-parent chain at the exact same merge step (`syncRevertInv`).
-/

namespace Multi

/-! ## Pure DAG ancestry & first-parent chain lemmas -/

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

/-- Inductive trunk ownership and sync-revert invariant for `cfg = {}` under `Act.isNormal`. -/
structure TrunkInv (s : State) : Prop extends FullBasicInv {} s where
  sharedSome : ∃ sh, s.remote.shared = some sh
  noForged : ∀ (c : CommitId) (n : CommitNode), s.dag[c]? = some n → ∀ m tag f, n.kind ≠ CommitKind.git m tag (some f)
  lastSharedAnc : ∀ m sh remSh,
    s.remote.shared = some remSh →
    (s.machines m).sync.lastShared = some sh →
    isAncestor s.dag sh remSh = true
  landCreatorMain : ∀ c ch ver creator,
    isLandKind s.dag c ch ver creator →
    isAncestor s.dag c (s.machines creator).main = true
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
  pendingMergeShape : ∀ m mc remSh,
    s.remote.shared = some remSh →
    (s.machines m).sync.pendingMerge = some mc →
    isAncestor s.dag mc (s.machines m).main = true ∨
    ∃ sh oldMain, parentsOf s.dag mc = [sh, oldMain] ∧
      isAncestor s.dag sh remSh = true ∧
      isAncestor s.dag oldMain (s.machines m).main = true ∧
      isAncestor s.dag sh oldMain = false
  syncRevertInv : ∀ r t creator remSh,
    s.remote.shared = some remSh →
    commitSyncRevertInfo s.dag r = some (t, creator) →
    isAncestor s.dag r (s.machines creator).main = true ∧
    isAncestor s.dag t r = true ∧
    (∃ ch ver, isLandKind s.dag t ch ver creator) ∧
    (∃ sh0, isAncestor s.dag sh0 remSh = true ∧ isAncestor s.dag sh0 t = false) ∧
    (∀ x ∈ firstParentChain s.dag remSh, isAncestor s.dag t x = true → isAncestor s.dag r x = true) ∧
    (∀ mc, (s.machines creator).sync.pendingMerge = some mc →
      isAncestor s.dag t mc = true → isAncestor s.dag r mc = true)

theorem initState_trunkInv : TrunkInv initState where
  toFullBasicInv := initState_fullBasicInv {}
  sharedSome := ⟨0, rfl⟩
  noForged := fun c n hn m tag f => by
    cases c with
    | zero => simp [initState, initDag] at hn; subst hn; intro h; cases h
    | succ _ => simp [initState, initDag] at hn
  lastSharedAnc := fun _ _ _ _ h => by cases h
  landCreatorMain := fun c _ _ _ ⟨n, hn, hk⟩ => by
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
  pendingMergeShape := fun _ _ _ _ h => by cases h
  syncRevertInv := fun r _ _ _ _ hr => by
    unfold commitSyncRevertInfo at hr
    cases r with
    | zero => simp [initState, initDag, initNode] at hr
    | succ _ => simp [initState, initDag] at hr

theorem isLocalReach_lt {cfg : Cfg} {s : State} (hb : BasicInv cfg s) {m : MachineId}
    {c : CommitId} (h : isLocalReach s m c) : c < s.dag.length := by
  rcases h with h1 | ⟨mc, hpm, h2⟩
  · exact Nat.lt_of_le_of_lt (isAncestor_le hb.dagWf h1) (hb.mainLt m)
  · exact Nat.lt_of_le_of_lt (isAncestor_le hb.dagWf h2) (hb.pendingMergeLt m mc hpm)

theorem isLandKind_lt {d : Dag} {c : CommitId} {ch : ChangeId} {ver : CommitId}
    {creator : MachineId} (h : isLandKind d c ch ver creator) : c < d.length := by
  rcases h with ⟨n, hn, _⟩
  exact List.getElem?_eq_some_iff.mp hn |>.1

private theorem commitSyncRevertInfo_lt {d : Dag} {r t : CommitId} {creator : MachineId}
    (h : commitSyncRevertInfo d r = some (t, creator)) : r < d.length := by
  unfold commitSyncRevertInfo at h
  cases hget : d[r]? with
  | none => rw [hget] at h; cases h
  | some _ => exact (List.getElem?_eq_some_iff.mp hget).1

/-! ## Generic preservation helpers for `TrunkInv` -/

/-- Updating non-trunk fields of machine `m` (keeping `main`, `sync.lastShared`, `sync.pendingMerge`,
`dag`, `remote.shared`) trivially preserves `TrunkInv`. -/
theorem trunkInv_upd_meta {s : State} (ht : TrunkInv s) {m : MachineId} {ms' : MachineState}
    (hfb' : FullBasicInv {} { s with machines := updMachine s.machines m ms' })
    (hmain : ms'.main = (s.machines m).main)
    (hls : ms'.sync.lastShared = (s.machines m).sync.lastShared)
    (hpm : ms'.sync.pendingMerge = (s.machines m).sync.pendingMerge) :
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
    noForged := ht.noForged
    lastSharedAnc := fun x sh remSh hsh hx => by
      dsimp only at hx; rw [hlsAll x] at hx; exact ht.lastSharedAnc x sh remSh hsh hx
    landCreatorMain := fun c ch ver cr h => by
      dsimp only; rw [hmainAll cr]; exact ht.landCreatorMain c ch ver cr h
    unsharedLandOwner := fun x c ch ver cr remSh hsh hlr' hl hf =>
      ht.unsharedLandOwner x c ch ver cr remSh hsh ((hlr x c).mp hlr') hl hf
    sharedLandKnown := fun x sh remSh c ch ver cr hsh hx hlr' hl ha => by
      dsimp only at hx; rw [hlsAll x] at hx
      exact ht.sharedLandKnown x sh remSh c ch ver cr hsh hx ((hlr x c).mp hlr') hl ha
    unsharedMainSingleParent := fun x c remSh hsh hc1 hc2 => by
      dsimp only at hc1; rw [hmainAll x] at hc1
      exact ht.unsharedMainSingleParent x c remSh hsh hc1 hc2
    pendingMergeShape := fun x mc remSh hsh hpm' => by
      dsimp only at hpm' ⊢; rw [hpmAll x] at hpm'; rw [hmainAll x]
      exact ht.pendingMergeShape x mc remSh hsh hpm'
    syncRevertInv := fun r t cr remSh hsh hr => by
      dsimp only; rw [hmainAll cr, hpmAll cr]
      exact ht.syncRevertInv r t cr remSh hsh hr
  }

/-- Appending a version commit to `s.dag` (without changing any `main`, `sync`, or `remote.shared`)
preserves `TrunkInv`. -/
theorem trunkInv_add_version {s : State} (ht : TrunkInv s) {m : MachineId}
    {node : CommitNode} {ch : ChangeId} {seq : Nat} {ms' : MachineState}
    (hkind : node.kind = .version ch seq m)
    (hfb' : FullBasicInv {} { s with dag := (internCommit s.dag node).1, machines := updMachine s.machines m ms' })
    (hmain : ms'.main = (s.machines m).main)
    (hls : ms'.sync.lastShared = (s.machines m).sync.lastShared)
    (hpm : ms'.sync.pendingMerge = (s.machines m).sync.pendingMerge) :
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
      | some idx =>
        rw [hf] at hc; dsimp only at hc
        have hlen := (List.getElem?_eq_some_iff.mp hc).1
        exact absurd hlen hlt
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
      rw [parentsOf_prefix hp hclt]
      exact ht.unsharedMainSingleParent x c remSh hsh hc1 hc2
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
    syncRevertInv := fun r t cr remSh hsh hr => by
      have hrOld : r < s.dag.length ∧ commitSyncRevertInfo s.dag r = some (t, cr) := by
        unfold commitSyncRevertInfo at hr
        cases hget : (internCommit s.dag node).1[r]? with
        | none => rw [hget] at hr; cases hr
        | some n =>
          rw [hget] at hr
          rcases hnewNode r n hget with ⟨hlt, hold⟩ | rfl
          · exact ⟨hlt, by unfold commitSyncRevertInfo; rw [hold]; exact hr⟩
          · dsimp only at hr; rw [hkind] at hr; cases hr
      have ⟨h1, h2, ⟨ch', ver', h3⟩, ⟨sh0, h4a, h4b⟩, h5, h6⟩ := ht.syncRevertInv r t cr remSh hsh hrOld.2
      have htLt := isLandKind_lt h3
      dsimp only; rw [hmainAll cr, hpmAll cr]
      refine ⟨?_, ?_, ⟨ch', ver', (isLandKind_prefix hp htLt).mpr h3⟩, ⟨sh0, ?_, ?_⟩, ?_, ?_⟩
      · rw [isAncestor_prefix ht.dagWf hp (ht.mainLt cr)]; exact h1
      · rw [isAncestor_prefix ht.dagWf hp hrOld.1]; exact h2
      · rw [isAncestor_prefix ht.dagWf hp (ht.sharedLt remSh hsh)]; exact h4a
      · rw [isAncestor_prefix ht.dagWf hp htLt]; exact h4b
      · intro x hx htx
        rw [firstParentChain_prefix ht.dagWf hp (ht.sharedLt remSh hsh)] at hx
        have hxLt := Nat.lt_of_le_of_lt (isAncestor_le ht.dagWf (firstParentChain_mem_isAncestor ht.dagWf hx))
          (ht.sharedLt remSh hsh)
        rw [isAncestor_prefix ht.dagWf hp hxLt] at htx ⊢
        exact h5 x hx htx
      · intro mc hpmc htmc
        have hmcLt := ht.pendingMergeLt cr mc hpmc
        rw [isAncestor_prefix ht.dagWf hp hmcLt] at htmc ⊢
        exact h6 mc hpmc htmc
  }

end Multi
