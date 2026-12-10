import AigitFormal.QueueV3.Model

/-!
# QueueV3 core state invariant (`Inv`) and basic helper lemmas

Defines `StrictDepth`, `QuiescentEntry`, `Quiescent`, and the inductive state invariant `Inv`,
proves `Inv.init` and basic consequences used across the QueueV3 proofs.
-/

namespace QueueV3

/-! ## Strict depth ordering on commit chains -/

/-- A newest-first commit chain has strictly decreasing `commitDepth` from head to tail. -/
def StrictDepth : List Commit → Prop
  | []      => True
  | c :: cs => (∀ x ∈ cs, commitDepth x < commitDepth c) ∧ StrictDepth cs

theorem strictDepth_not_mem {c : Commit} {cs : List Commit}
    (h : StrictDepth (c :: cs)) : c ∉ cs := by
  intro hm
  have := h.1 c hm
  omega

theorem strictDepth_nodup : ∀ {cs : List Commit}, StrictDepth cs → cs.Nodup
  | [], _ => List.nodup_nil
  | _ :: _, ⟨hlt, htl⟩ =>
    List.nodup_cons.2 ⟨fun hm => by have := hlt _ hm; omega, strictDepth_nodup htl⟩

theorem strictDepth_le_head : ∀ {cs : List Commit}, cs ≠ [] → StrictDepth cs →
    ∀ x ∈ cs, commitDepth x ≤ commitDepth (chainHead cs)
  | [], hne, _ => absurd rfl hne
  | c :: cs, _, ⟨hlt, _⟩ => by
    intro x hx
    simp only [List.mem_cons] at hx
    rcases hx with rfl | hx
    · exact Nat.le_refl _
    · exact Nat.le_of_lt (hlt x hx)

theorem strictDepth_cons_of_parent {c : Commit} {cs : List Commit}
    (hne : cs ≠ []) (hsd : StrictDepth cs) (hdep : commitDepth c = commitDepth (chainHead cs) + 1) :
    StrictDepth (c :: cs) := by
  refine ⟨?_, hsd⟩
  intro x hx
  have hle := strictDepth_le_head hne hsd x hx
  omega

/-! ## Helper lemmas on `Verdicts`, `appendUnique`, `popEntryByKind` -/

theorem delCommitVerdicts_ne (v : Verdicts) (c x : Commit) (b : CheckName) (hne : x ≠ c) :
    delCommitVerdicts v c b x = v b x := by
  simp [delCommitVerdicts, hne]

theorem delCommitVerdicts_eq (v : Verdicts) (c : Commit) (b : CheckName) :
    delCommitVerdicts v c b c = none := by
  simp [delCommitVerdicts]

theorem delOptCandVerdicts_ne (v : Verdicts) (oc : Option Commit) (x : Commit) (b : CheckName)
    (hne : oc ≠ some x) : delOptCandVerdicts v oc b x = v b x := by
  cases oc with
  | none => rfl
  | some c =>
    have hxc : x ≠ c := fun h => hne (by rw [h])
    exact delCommitVerdicts_ne v c x b hxc

theorem effVerdict_eq_of_eq {v1 v2 : Verdicts} {by_ : CheckName} {cand ver : Option Commit}
    (hc : cand.bind (v1 by_) = cand.bind (v2 by_))
    (hv : ver.bind (v1 by_) = ver.bind (v2 by_)) :
    effVerdict v1 by_ cand ver = effVerdict v2 by_ cand ver := by
  simp [effVerdict, hc, hv]

theorem entryEffVerdict_delCommit_ne {v : Verdicts} {c : Commit} {by_ : CheckName} {e : Entry}
    (hc : e.cand.map (·.commit) ≠ some c) (hv : entryVersion e.kind ≠ some c) :
    entryEffVerdict (delCommitVerdicts v c) by_ e = entryEffVerdict v by_ e := by
  apply effVerdict_eq_of_eq
  · cases h : e.cand with
    | none => rfl
    | some ec =>
      have hne : ec.commit ≠ c := by intro heq; apply hc; simp [h, heq]
      simp [delCommitVerdicts, hne]
  · cases h : entryVersion e.kind with
    | none => rfl
    | some vc =>
      have hne : vc ≠ c := by intro heq; apply hv; simp [h, heq]
      simp [delCommitVerdicts, hne]

theorem entryEffVerdict_delCand_other {v : Verdicts} {c : Commit} {by_ : CheckName} {e : Entry}
    (hcand : c.isCand = true) (hc : e.cand.map (·.commit) ≠ some c) :
    entryEffVerdict (delCommitVerdicts v c) by_ e = entryEffVerdict v by_ e := by
  apply entryEffVerdict_delCommit_ne hc
  cases hk : e.kind <;> simp [entryVersion]
  intro heq; rw [← heq] at hcand; simp [Commit.isCand] at hcand

theorem appendUnique_mem [BEq α] [LawfulBEq α] {xs : List α} {a x : α} :
    x ∈ appendUnique xs a ↔ x ∈ xs ∨ x = a := by
  unfold appendUnique
  cases h : xs.contains a
  · simp [List.mem_append]
  · simp only [ite_true]
    constructor
    · exact Or.inl
    · rintro (hx | rfl)
      · exact hx
      · exact List.contains_iff_mem.1 h

theorem appendUnique_self [BEq α] [LawfulBEq α] {xs : List α} {a : α} (h : a ∈ xs) :
    appendUnique xs a = xs := by
  unfold appendUnique
  simp [h]

theorem appendUniqueAll_mem [BEq α] [LawfulBEq α] :
    ∀ {xs ys : List α} {x : α}, x ∈ appendUniqueAll xs ys ↔ x ∈ xs ∨ x ∈ ys
  | _, [], _ => by simp [appendUniqueAll]
  | xs, y :: ys, x => by
    change x ∈ appendUniqueAll (appendUnique xs y) ys ↔ x ∈ xs ∨ x ∈ y :: ys
    rw [appendUniqueAll_mem, appendUnique_mem]
    simp only [List.mem_cons]
    constructor
    · rintro ((h | rfl) | h)
      · exact Or.inl h
      · exact Or.inr (Or.inl rfl)
      · exact Or.inr (Or.inr h)
    · rintro (h | rfl | h)
      · exact Or.inl (Or.inl h)
      · exact Or.inl (Or.inr rfl)
      · exact Or.inr h

theorem popEntryByKind_none : ∀ {k : EntryKind} {es : List Entry},
    (popEntryByKind k es).1 = none → (popEntryByKind k es).2 = es ∧ ∀ e ∈ es, e.kind ≠ k
  | _, [] => fun _ => ⟨rfl, by simp⟩
  | k, e :: es => by
    simp only [popEntryByKind]
    cases hk : (e.kind == k)
    · simp only [Bool.false_eq_true, ite_false]
      intro h
      obtain ⟨h2, hall⟩ := popEntryByKind_none h
      refine ⟨by simp [h2], ?_⟩
      intro x hx
      simp only [List.mem_cons] at hx
      rcases hx with rfl | hx
      · exact fun heq => by simp [heq] at hk
      · exact hall x hx
    · simp

theorem popEntryByKind_some : ∀ {k : EntryKind} {es : List Entry} {e : Entry} {rest : List Entry},
    popEntryByKind k es = (some e, rest) →
    e.kind = k ∧ ∃ pfx sfx, es = pfx ++ e :: sfx ∧ rest = pfx ++ sfx ∧ ∀ x ∈ pfx, x.kind ≠ k
  | _, [], _, _, h => by simp [popEntryByKind] at h
  | k, x :: xs, e, rest, h => by
    simp only [popEntryByKind] at h
    cases hk : (x.kind == k)
    · rw [hk] at h
      simp only [Bool.false_eq_true, ite_false] at h
      cases hp : popEntryByKind k xs with
      | mk found r =>
        rw [hp] at h
        simp only [Prod.mk.injEq] at h
        obtain ⟨rfl, rfl⟩ := h
        obtain ⟨hek, pfx, sfx, hxs, hr, hpfx⟩ := popEntryByKind_some hp
        refine ⟨hek, x :: pfx, sfx, by simp [hxs], by simp [hr], ?_⟩
        intro y hy
        simp only [List.mem_cons] at hy
        rcases hy with rfl | hy
        · exact fun heq => by simp [heq] at hk
        · exact hpfx y hy
    · rw [hk] at h
      simp only [ite_true, Prod.mk.injEq, Option.some.injEq] at h
      obtain ⟨rfl, rfl⟩ := h
      exact ⟨beq_iff_eq.1 hk, [], xs, rfl, rfl, by simp⟩

theorem popEntryByKind_of_unique {k : EntryKind} {pfx sfx : List Entry} {e : Entry}
    (hek : e.kind = k) (hpfx : ∀ x ∈ pfx, x.kind ≠ k) :
    popEntryByKind k (pfx ++ e :: sfx) = (some e, pfx ++ sfx) := by
  induction pfx with
  | nil => simp [popEntryByKind, hek]
  | cons x xs ih =>
    have hne : (x.kind == k) = false := beq_false_of_ne (hpfx x (by simp))
    simp only [List.cons_append, popEntryByKind, hne, Bool.false_eq_true, ite_false]
    rw [ih (fun y hy => hpfx y (by simp [hy]))]

theorem liveLandings_mem {s : State} {l : LandingRec} :
    l ∈ liveLandings s ↔ l ∈ s.landings ∧ l.commit ∉ s.reverted := by
  simp [liveLandings]

/-! ## Core state invariant `Inv` and quiescence `Quiescent` -/

/-- A single active entry is quiescent w.r.t. `dbMain`, `required`, and `verdicts`:
its candidate is up to date on `dbMain`, no required check fails it, and not all pass it. -/
def QuiescentEntry (s : State) (e : Entry) : Prop :=
  (∃ c, e.cand = some { commit := c, base := dbMain s }) ∧
  firstFail s.required s.verdicts e = none ∧
  allPass s.required s.verdicts e = false

/-- Full state is quiescent: DB matches ref and every active entry is quiescent. -/
def Quiescent (s : State) : Prop :=
  s.refChain = s.dbChain ∧ ∀ e ∈ s.wanted, QuiescentEntry s e

/-- Core inductive invariant satisfied by every reachable `QueueV3` state. -/
structure Inv (s : State) : Prop where
  dbChain_nonempty : s.dbChain ≠ []
  ref_eq_or_cons :
    s.refChain = s.dbChain ∨ ∃ c, s.refChain = c :: s.dbChain
  ref_strict_depth : StrictDepth s.refChain
  ref_pending_valid : ∀ c, s.refChain = c :: s.dbChain →
    commitParent c = some (dbMain s) ∧
    (c.isCand = false ∨
      ∃ e ∈ s.wanted, commitTrailer c = some e.kind ∧ e.cand = some { commit := c, base := dbMain s })
  wanted_ids_lt : ∀ e ∈ s.wanted, e.id < s.nextId
  outcomes_ids_lt : ∀ o ∈ s.outcomes, o.id < s.nextId
  wanted_ids_nodup : (s.wanted.map (·.id)).Nodup
  outcomes_ids_nodup : (s.outcomes.map (·.id)).Nodup
  wanted_outcomes_disjoint : ∀ e ∈ s.wanted, ∀ o ∈ s.outcomes, e.id ≠ o.id
  one_land_per_change : ∀ e1 ∈ s.wanted, ∀ e2 ∈ s.wanted, ∀ c v1 v2,
    e1.kind = .land c v1 → e2.kind = .land c v2 → e1.id = e2.id
  unique_active_kind : ∀ e1 ∈ s.wanted, ∀ e2 ∈ s.wanted,
    e1.kind = e2.kind → e1.id = e2.id
  active_land_newer_than_live : ∀ e ∈ s.wanted, ∀ c v, e.kind = .land c v →
    ∀ l ∈ s.landings, l.commit ∉ s.reverted → l.change = c → l.ver < v
  live_landings_unique : ∀ l1 ∈ s.landings, ∀ l2 ∈ s.landings,
    l1.commit ∉ s.reverted → l2.commit ∉ s.reverted →
    l1.change = l2.change → l1.ver = l2.ver → l1.commit = l2.commit
  landings_commit_nodup : (s.landings.map (·.commit)).Nodup
  landings_on_dbChain : ∀ l ∈ s.landings, l.commit ∈ s.dbChain
  active_cand_wf : ∀ e ∈ s.wanted, ∀ ec, e.cand = some ec →
    ec.commit = mkCand ec.base e.id e.kind ∧ ec.base ∈ s.dbChain
  db_cands_ended : ∀ c ∈ s.dbChain, ∀ id, commitEntryId c = some id →
    (∀ e ∈ s.wanted, e.id ≠ id) ∧ id < s.nextId
  no_stale_cand_verdicts : ∀ by_ c, c.isCand = true → s.verdicts by_ c ≠ none →
    c ∈ s.dbChain ∨ isActiveCand s c = true
  canceled_not_on_ref : ∀ o ∈ s.outcomes, o.outcome = .canceled →
    ∀ c ∈ s.refChain, commitEntryId c ≠ some o.id
  outcomes_landed_on_db : ∀ o ∈ s.outcomes, ∀ c, o.outcome = .landed c →
    c ∈ s.dbChain ∧ commitEntryId c = some o.id
  active_targets_on_db : ∀ e ∈ s.wanted,
    (∀ l, e.kind = .revert l → l ∈ s.dbChain) ∧
    (∀ to up, e.kind = .rollback to up → to ∈ s.dbChain ∧ up ∈ s.dbChain)
  reverted_on_dbChain : ∀ r ∈ s.reverted, r ∈ s.dbChain
  closed_no_active_land : ∀ ch ∈ s.closed, ∀ e ∈ s.wanted, ∀ v, e.kind ≠ .land ch v

theorem Inv.db_strict_depth {s : State} (h : Inv s) : StrictDepth s.dbChain := by
  have hsd := h.ref_strict_depth
  rcases h.ref_eq_or_cons with heq | ⟨_, heq⟩
  · rw [← heq]; exact hsd
  · rw [heq] at hsd; exact hsd.2

theorem Inv.active_entry_eq_of_id {s : State} (h : Inv s) {e1 e2 : Entry}
    (h1 : e1 ∈ s.wanted) (h2 : e2 ∈ s.wanted) (hid : e1.id = e2.id) : e1 = e2 := by
  have hnd := h.wanted_ids_nodup
  generalize hw : s.wanted = l at h1 h2 hnd
  clear hw h
  induction l with
  | nil => cases h1
  | cons x xs ih =>
    simp only [List.map_cons, List.nodup_cons] at hnd
    simp only [List.mem_cons] at h1 h2
    rcases h1 with rfl | h1 <;> rcases h2 with rfl | h2
    · rfl
    · exfalso; exact hnd.1 (List.mem_map.2 ⟨e2, h2, hid.symm⟩)
    · exfalso; exact hnd.1 (List.mem_map.2 ⟨e1, h1, hid⟩)
    · exact ih h1 h2 hnd.2

theorem Inv.active_cand_not_in_db {s : State} (h : Inv s) {e : Entry} {ec : Candidate}
    (he : e ∈ s.wanted) (hc : e.cand = some ec) : ec.commit ∉ s.dbChain := by
  obtain ⟨hmk, _⟩ := h.active_cand_wf e he ec hc
  intro hmem
  have hid : commitEntryId ec.commit = some e.id := by rw [hmk, mkCand_entryId]
  exact (h.db_cands_ended ec.commit hmem e.id hid).1 e he rfl

theorem Inv.active_cand_unique {s : State} (h : Inv s) {e1 e2 : Entry} {ec1 ec2 : Candidate}
    (h1 : e1 ∈ s.wanted) (h2 : e2 ∈ s.wanted)
    (hc1 : e1.cand = some ec1) (hc2 : e2.cand = some ec2)
    (heq : ec1.commit = ec2.commit) : e1 = e2 := by
  obtain ⟨hmk1, _⟩ := h.active_cand_wf e1 h1 ec1 hc1
  obtain ⟨hmk2, _⟩ := h.active_cand_wf e2 h2 ec2 hc2
  rw [hmk1, hmk2] at heq
  obtain ⟨_, hid, _⟩ := mkCand_inj heq
  exact h.active_entry_eq_of_id h1 h2 hid

theorem Inv.mkCand_not_in_db {s : State} (h : Inv s) (id : EntryId) (k : EntryKind) :
    mkCand (dbMain s) id k ∉ s.dbChain := by
  intro hm
  have hle := strictDepth_le_head h.dbChain_nonempty h.db_strict_depth _ hm
  rw [mkCand_depth] at hle
  unfold dbMain at hle
  omega

theorem Inv.fresh_cand_no_verdict {s : State} (h : Inv s) {id : EntryId} {k : EntryKind}
    (hnotAct : isActiveCand s (mkCand (dbMain s) id k) = false) (by_ : CheckName) :
    s.verdicts by_ (mkCand (dbMain s) id k) = none := by
  cases hv : s.verdicts by_ (mkCand (dbMain s) id k) with
  | none => rfl
  | some d =>
    exfalso
    have hne : s.verdicts by_ (mkCand (dbMain s) id k) ≠ none := by rw [hv]; simp
    rcases h.no_stale_cand_verdicts by_ _ (mkCand_isCand _ _ _) hne with hdb | hact
    · exact h.mkCand_not_in_db id k hdb
    · rw [hnotAct] at hact; cases hact

theorem Inv.init (req : List CheckName) : Inv (initState req) where
  dbChain_nonempty := by simp [initState]
  ref_eq_or_cons := Or.inl rfl
  ref_strict_depth := by simp [initState, StrictDepth]
  ref_pending_valid := by intro c hc; simp [initState] at hc
  wanted_ids_lt := by simp [initState]
  outcomes_ids_lt := by simp [initState]
  wanted_ids_nodup := by simp [initState]
  outcomes_ids_nodup := by simp [initState]
  wanted_outcomes_disjoint := by simp [initState]
  one_land_per_change := by simp [initState]
  unique_active_kind := by simp [initState]
  active_land_newer_than_live := by simp [initState]
  live_landings_unique := by simp [initState]
  landings_commit_nodup := by simp [initState]
  landings_on_dbChain := by simp [initState]
  active_cand_wf := by simp [initState]
  db_cands_ended := by intro c hc id hid; simp [initState] at hc; subst hc; simp [commitEntryId] at hid
  no_stale_cand_verdicts := by intro _ _ _ h; simp [initState, emptyVerdicts] at h
  canceled_not_on_ref := by simp [initState]
  outcomes_landed_on_db := by simp [initState]
  active_targets_on_db := by simp [initState]
  reverted_on_dbChain := by simp [initState]
  closed_no_active_land := by simp [initState]

end QueueV3
