import AigitFormal.Multi.Types

/-!
# Multi-machine protocol: commit DAG structure and 3-way merge algebra

Provides:
* Algebraic lemmas on `merge3Val` / `merge3Tree` (`merge3Tree_same_right`, `merge3Tree_same_left`,
  `merge3Tree_idemp`).
* `DagWf` (parents have strictly smaller `CommitId`, node `0` is `init`) and `DagPrefix`
  (append-only growth of `Dag`).
* `internCommit` (append-only commit creation preserving `DagWf` and `DagPrefix`).
-/

namespace Multi

/-! ## Tree helper lemmas and 3-way merge algebra -/

theorem treeGet_empty (f : FileId) : treeGet [] f = 0 := rfl

theorem merge3Val_same_left (b t : Val) : merge3Val b b t = some t := by
  simp [merge3Val]

theorem merge3Val_same_right (b o : Val) : merge3Val b o b = some o := by
  unfold merge3Val
  by_cases h : o == b
  · simp [eq_of_beq h]
  · simp [h]

theorem merge3Val_idemp (b o : Val) : merge3Val b o o = some o := by
  unfold merge3Val
  by_cases h : o == b
  · simp [h]
  · simp [h]

private theorem merge3Tree_go_no_conflict (base ours theirs : Tree)
    (h : ∀ f, ∃ v, merge3Val (treeGet base f) (treeGet ours f) (treeGet theirs f) = some v)
    (ks : List FileId) (acc : Tree) :
    ∃ t, merge3Tree.go base ours theirs ks acc [] = .ok t := by
  induction ks generalizing acc with
  | nil => exact ⟨acc, rfl⟩
  | cons f rest ih =>
    rcases h f with ⟨v, hv⟩
    unfold merge3Tree.go
    rw [hv]
    exact ih (treeSet acc f v)

/-- Merging `ours` with `theirs = base` always succeeds cleanly (no conflicts). -/
theorem merge3Tree_same_right (base ours : Tree) :
    ∃ t, merge3Tree base ours base = .ok t := by
  unfold merge3Tree
  exact merge3Tree_go_no_conflict base ours base
    (fun f => ⟨treeGet ours f, merge3Val_same_right _ _⟩) _ []

/-- Merging `ours = base` with `theirs` always succeeds cleanly (no conflicts). -/
theorem merge3Tree_same_left (base theirs : Tree) :
    ∃ t, merge3Tree base base theirs = .ok t := by
  unfold merge3Tree
  exact merge3Tree_go_no_conflict base base theirs
    (fun f => ⟨treeGet theirs f, merge3Val_same_left _ _⟩) _ []

/-- Same change applied on both sides (`ours = theirs`) merges cleanly with one copy. -/
theorem merge3Tree_idemp (base ours : Tree) :
    ∃ t, merge3Tree base ours ours = .ok t := by
  unfold merge3Tree
  exact merge3Tree_go_no_conflict base ours ours
    (fun f => ⟨treeGet ours f, merge3Val_idemp _ _⟩) _ []

/-! ## DAG structure, well-formedness, and append-only growth -/

/-- Well-formedness of the append-only commit DAG: node `0` is `init`, and every commit's
parents have strictly smaller `CommitId`s (acyclicity by construction). -/
structure DagWf (d : Dag) : Prop where
  nonempty : 0 < d.length
  root     : d[0]? = some initNode
  parentsLt : ∀ (i : Nat) (node : CommitNode), d[i]? = some node → ∀ p ∈ node.parents, p < i

/-- `d2` extends `d1` by appending commits only (existing commit ids never change). -/
def DagPrefix (d1 d2 : Dag) : Prop :=
  d1.length ≤ d2.length ∧ ∀ i, i < d1.length → d2[i]? = d1[i]?

theorem DagPrefix.refl (d : Dag) : DagPrefix d d :=
  ⟨Nat.le_refl _, fun _ _ => rfl⟩

theorem DagPrefix.trans {d1 d2 d3 : Dag} (h12 : DagPrefix d1 d2) (h23 : DagPrefix d2 d3) :
    DagPrefix d1 d3 :=
  ⟨Nat.le_trans h12.1 h23.1, fun i hi => by
    rw [h23.2 i (Nat.lt_of_lt_of_le hi h12.1), h12.2 i hi]⟩

theorem initDag_wf : DagWf initDag where
  nonempty := by decide
  root := rfl
  parentsLt := by
    intro i node h p hp
    cases i with
    | zero =>
      simp [initDag, initNode] at h
      subst h
      cases hp
    | succ k =>
      simp [initDag] at h

def nodeOf (d : Dag) (c : CommitId) : Option CommitNode := d[c]?

def parentsOf (d : Dag) (c : CommitId) : List CommitId :=
  match d[c]? with
  | some n => n.parents
  | none   => []

def firstParent (d : Dag) (c : CommitId) : Option CommitId :=
  (parentsOf d c).head?

def treeOf (d : Dag) (c : CommitId) : Tree :=
  match d[c]? with
  | some n => n.tree
  | none   => []

def kindOf (d : Dag) (c : CommitId) : Option CommitKind :=
  (d[c]?).map (·.kind)

/-- Intern a commit node into the append-only DAG: if an identical node already exists, return its
existing `CommitId`; otherwise append it at `d.length`. -/
def internCommit (d : Dag) (node : CommitNode) : Dag × CommitId :=
  match d.findIdx? (· == node) with
  | some idx => (d, idx)
  | none     => (d ++ [node], d.length)

theorem internCommit_prefix (d : Dag) (node : CommitNode) :
    DagPrefix d (internCommit d node).1 := by
  unfold internCommit
  split
  · exact DagPrefix.refl d
  · refine ⟨by simp, fun i hi => ?_⟩
    rw [List.getElem?_append_left hi]

theorem internCommit_id_lt (d : Dag) (node : CommitNode) :
    (internCommit d node).2 < (internCommit d node).1.length := by
  unfold internCommit
  cases h : d.findIdx? (· == node) with
  | none => simp
  | some idx =>
    dsimp only
    rw [List.findIdx?_eq_some_iff_getElem] at h
    exact h.1

theorem internCommit_wf {d : Dag} (hwf : DagWf d) {node : CommitNode}
    (hp : ∀ p ∈ node.parents, p < d.length) :
    DagWf (internCommit d node).1 := by
  unfold internCommit
  split
  · exact hwf
  · refine ⟨Nat.lt_trans hwf.nonempty (by simp), ?_, ?_⟩
    · rw [List.getElem?_append_left hwf.nonempty]; exact hwf.root
    · intro i n hi p hpm
      by_cases hlt : i < d.length
      · rw [List.getElem?_append_left hlt] at hi
        exact hwf.parentsLt i n hi p hpm
      · have hge : d.length ≤ i := Nat.le_of_not_lt hlt
        rw [List.getElem?_append_right hge] at hi
        cases hsub : i - d.length with
        | zero =>
          rw [hsub] at hi
          simp at hi
          subst hi
          have heq : i = d.length := by omega
          rw [heq]
          exact hp p hpm
        | succ k =>
          rw [hsub] at hi
          simp at hi

theorem internCommit_node (d : Dag) (node : CommitNode) :
    (internCommit d node).1[(internCommit d node).2]? = some node := by
  unfold internCommit
  cases h : d.findIdx? (· == node) with
  | none => simp
  | some idx =>
    dsimp only
    rw [List.findIdx?_eq_some_iff_getElem] at h
    rcases h with ⟨hlt, hpred, _⟩
    rw [List.getElem?_eq_getElem hlt]
    congr 1
    exact eq_of_beq hpred

theorem parentsOf_prefix {d1 d2 : Dag} (hp : DagPrefix d1 d2) {c : CommitId} (hc : c < d1.length) :
    parentsOf d2 c = parentsOf d1 c := by
  unfold parentsOf
  rw [hp.2 c hc]

theorem treeOf_prefix {d1 d2 : Dag} (hp : DagPrefix d1 d2) {c : CommitId} (hc : c < d1.length) :
    treeOf d2 c = treeOf d1 c := by
  unfold treeOf
  rw [hp.2 c hc]

theorem parentsOf_lt {d : Dag} (hwf : DagWf d) {c p : CommitId} (hp : p ∈ parentsOf d c) :
    p < c := by
  unfold parentsOf at hp
  cases h : d[c]? with
  | none => rw [h] at hp; cases hp
  | some n =>
    rw [h] at hp
    exact hwf.parentsLt c n h p hp

theorem parentsOf_lt_length {d : Dag} (hwf : DagWf d) {c p : CommitId}
    (hc : c < d.length) (hp : p ∈ parentsOf d c) : p < d.length :=
  Nat.lt_trans (parentsOf_lt hwf hp) hc

end Multi
