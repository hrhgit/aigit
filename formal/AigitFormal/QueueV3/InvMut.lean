import AigitFormal.QueueV3.InvPass

/-!
# QueueV3 mutation helpers and invariant preservation for `enqueue` and `verdict`

Proves structural characterizations of `replaceInPlace`, `cancelById`, and `cancelByChange`,
and proves `Inv` preservation for `mutateEnqueue` and `mutateVerdict`.
-/

namespace QueueV3

/-! ## Structural lemmas for `replaceInPlace`, `cancelById`, `cancelByChange` -/

theorem replaceInPlace_false {ch : ChangeId} {v : VerSeq} :
    ∀ {verds : Verdicts} {es : List Entry},
      (replaceInPlace ch v verds es).1 = false →
      (replaceInPlace ch v verds es).2.1 = es ∧
      (replaceInPlace ch v verds es).2.2 = verds ∧
      ∀ e ∈ es, ∀ v0, e.kind ≠ .land ch v0
  | _, [] => fun _ => ⟨rfl, rfl, by simp⟩
  | verds, e :: es => by
    simp only [replaceInPlace]
    cases hk : e.kind with
    | land c v0 =>
      dsimp only
      cases hcc : (c == ch)
      · simp only [Bool.false_eq_true, ite_false]
        intro hf
        obtain ⟨h1, h2, hall⟩ := replaceInPlace_false hf
        refine ⟨by simp [h1], h2, ?_⟩
        intro x hx vx
        simp only [List.mem_cons] at hx
        rcases hx with rfl | hx
        · intro heq; rw [hk] at heq; injection heq with hceq
          simp [hceq] at hcc
        · exact hall x hx vx
      · simp
    | revert _ =>
      dsimp only
      intro hf
      obtain ⟨h1, h2, hall⟩ := replaceInPlace_false hf
      refine ⟨by simp [h1], h2, ?_⟩
      intro x hx vx
      simp only [List.mem_cons] at hx
      rcases hx with rfl | hx
      · rw [hk]; simp
      · exact hall x hx vx
    | rollback _ _ =>
      dsimp only
      intro hf
      obtain ⟨h1, h2, hall⟩ := replaceInPlace_false hf
      refine ⟨by simp [h1], h2, ?_⟩
      intro x hx vx
      simp only [List.mem_cons] at hx
      rcases hx with rfl | hx
      · rw [hk]; simp
      · exact hall x hx vx

theorem replaceInPlace_true {ch : ChangeId} {v : VerSeq} :
    ∀ {verds : Verdicts} {es : List Entry} {es' : List Entry} {verds' : Verdicts},
      replaceInPlace ch v verds es = (true, es', verds') →
      ∃ pfx sfx e v0,
        es = pfx ++ e :: sfx ∧
        e.kind = .land ch v0 ∧
        es' = pfx ++ { e with kind := .land ch v, cand := none } :: sfx ∧
        verds' = delOptCandVerdicts verds (e.cand.map (·.commit)) ∧
        ∀ x ∈ pfx, ∀ vx, x.kind ≠ .land ch vx
  | _, [], _, _, h => by simp [replaceInPlace] at h
  | verds, e :: es, es', verds', h => by
    simp only [replaceInPlace] at h
    cases hk : e.kind with
    | land c v0 =>
      rw [hk] at h; dsimp only at h
      cases hcc : (c == ch)
      · rw [hcc] at h; simp only [Bool.false_eq_true, ite_false] at h
        cases hr : replaceInPlace ch v verds es with
        | mk b pair =>
          rcases pair with ⟨rest, v'⟩
          rw [hr] at h
          simp only [Prod.mk.injEq] at h
          obtain ⟨rfl, rfl, rfl⟩ := h
          obtain ⟨pfx, sfx, e0, v0', hes, hek, hrest, hv', hpfx⟩ := replaceInPlace_true hr
          refine ⟨e :: pfx, sfx, e0, v0', by simp [hes], hek, by simp [hrest], hv', ?_⟩
          intro x hx vx
          simp only [List.mem_cons] at hx
          rcases hx with rfl | hx
          · intro heq; rw [hk] at heq; injection heq with hceq
            simp [hceq] at hcc
          · exact hpfx x hx vx
      · rw [hcc] at h; simp only [ite_true, Prod.mk.injEq] at h
        obtain ⟨_, rfl, rfl⟩ := h
        have hc_eq : c = ch := beq_iff_eq.1 hcc
        exact ⟨[], es, e, v0, rfl, by rw [hk, hc_eq], rfl, rfl, by simp⟩
    | revert l =>
      rw [hk] at h; dsimp only at h
      cases hr : replaceInPlace ch v verds es with
      | mk b pair =>
        rcases pair with ⟨rest, v'⟩
        rw [hr] at h; simp only [Prod.mk.injEq] at h
        obtain ⟨rfl, rfl, rfl⟩ := h
        obtain ⟨pfx, sfx, e0, v0', hes, hek, hrest, hv', hpfx⟩ := replaceInPlace_true hr
        refine ⟨e :: pfx, sfx, e0, v0', by simp [hes], hek, by simp [hrest], hv', ?_⟩
        intro x hx vx
        simp only [List.mem_cons] at hx
        rcases hx with rfl | hx
        · rw [hk]; simp
        · exact hpfx x hx vx
    | rollback to up =>
      rw [hk] at h; dsimp only at h
      cases hr : replaceInPlace ch v verds es with
      | mk b pair =>
        rcases pair with ⟨rest, v'⟩
        rw [hr] at h; simp only [Prod.mk.injEq] at h
        obtain ⟨rfl, rfl, rfl⟩ := h
        obtain ⟨pfx, sfx, e0, v0', hes, hek, hrest, hv', hpfx⟩ := replaceInPlace_true hr
        refine ⟨e :: pfx, sfx, e0, v0', by simp [hes], hek, by simp [hrest], hv', ?_⟩
        intro x hx vx
        simp only [List.mem_cons] at hx
        rcases hx with rfl | hx
        · rw [hk]; simp
        · exact hpfx x hx vx

theorem cancelById_some {id : EntryId} {exp : Option VerSeq} {curMain : Commit} :
    ∀ {verds : Verdicts} {es : List Entry} {ended : EndedEntry} {es' : List Entry} {verds' : Verdicts},
      cancelById id exp curMain verds es = (some ended, es', verds') →
      ∃ pfx sfx e,
        es = pfx ++ e :: sfx ∧
        e.id = id ∧
        es' = pfx ++ sfx ∧
        verds' = delOptCandVerdicts verds (e.cand.map (·.commit)) ∧
        ended = { id := e.id, kind := e.kind, enqueuedAt := e.enqueuedAt,
                  mainAt := curMain, cand := e.cand, outcome := .canceled }
  | _, [], _, _, _, h => by simp [cancelById] at h
  | verds, e :: es, ended, es', verds', h => by
    simp only [cancelById] at h
    cases hid : (e.id == id)
    · rw [hid] at h; simp only [Bool.false_eq_true, ite_false] at h
      cases hc : cancelById id exp curMain verds es with
      | mk o pair =>
        rcases pair with ⟨rest, v'⟩
        rw [hc] at h; simp only [Prod.mk.injEq] at h
        obtain ⟨rfl, rfl, rfl⟩ := h
        obtain ⟨pfx, sfx, e0, hes, heid, hrest, hv', hend⟩ := cancelById_some hc
        exact ⟨e :: pfx, sfx, e0, by simp [hes], heid, by simp [hrest], hv', hend⟩
    · rw [hid] at h; simp only [ite_true] at h
      cases exp with
      | none =>
        simp only [ite_true, Prod.mk.injEq, Option.some.injEq] at h
        obtain ⟨rfl, rfl, rfl⟩ := h
        exact ⟨[], es, e, rfl, beq_iff_eq.1 hid, rfl, rfl, rfl⟩
      | some v =>
        cases hk : e.kind with
        | land c v' =>
          rw [hk] at h; dsimp only at h
          cases hv : (v == v')
          · simp [hv] at h
          · simp [hv] at h
            obtain ⟨rfl, rfl, rfl⟩ := h
            exact ⟨[], es, e, rfl, beq_iff_eq.1 hid, rfl, rfl, by simp [hk]⟩
        | revert _ => rw [hk] at h; simp at h
        | rollback _ _ => rw [hk] at h; simp at h

theorem cancelByChange_some {ch : ChangeId} {curMain : Commit} :
    ∀ {verds : Verdicts} {es : List Entry} {ended : EndedEntry} {es' : List Entry} {verds' : Verdicts},
      cancelByChange ch curMain verds es = (some ended, es', verds') →
      ∃ pfx sfx e v0,
        es = pfx ++ e :: sfx ∧
        e.kind = .land ch v0 ∧
        es' = pfx ++ sfx ∧
        verds' = delOptCandVerdicts verds (e.cand.map (·.commit)) ∧
        ended = { id := e.id, kind := e.kind, enqueuedAt := e.enqueuedAt,
                  mainAt := curMain, cand := e.cand, outcome := .canceled }
  | _, [], _, _, _, h => by simp [cancelByChange] at h
  | verds, e :: es, ended, es', verds', h => by
    simp only [cancelByChange] at h
    cases hk : e.kind with
    | land c v0 =>
      rw [hk] at h; dsimp only at h
      cases hcc : (c == ch)
      · rw [hcc] at h; simp only [Bool.false_eq_true, ite_false] at h
        cases hc : cancelByChange ch curMain verds es with
        | mk o pair =>
          rcases pair with ⟨rest, v'⟩
          rw [hc] at h; simp only [Prod.mk.injEq] at h
          obtain ⟨rfl, rfl, rfl⟩ := h
          obtain ⟨pfx, sfx, e0, v0', hes, hek, hrest, hv', hend⟩ := cancelByChange_some hc
          exact ⟨e :: pfx, sfx, e0, v0', by simp [hes], hek, by simp [hrest], hv', hend⟩
      · rw [hcc] at h; simp only [ite_true, Prod.mk.injEq, Option.some.injEq] at h
        obtain ⟨rfl, rfl, rfl⟩ := h
        have hc_eq : c = ch := beq_iff_eq.1 hcc
        exact ⟨[], es, e, v0, rfl, by rw [hk, hc_eq], rfl, rfl, by simp [hk]⟩
    | revert _ =>
      rw [hk] at h; dsimp only at h
      cases hc : cancelByChange ch curMain verds es with
      | mk o pair =>
        rcases pair with ⟨rest, v'⟩
        rw [hc] at h; simp only [Prod.mk.injEq] at h
        obtain ⟨rfl, rfl, rfl⟩ := h
        obtain ⟨pfx, sfx, e0, v0', hes, hek, hrest, hv', hend⟩ := cancelByChange_some hc
        exact ⟨e :: pfx, sfx, e0, v0', by simp [hes], hek, by simp [hrest], hv', hend⟩
    | rollback _ _ =>
      rw [hk] at h; dsimp only at h
      cases hc : cancelByChange ch curMain verds es with
      | mk o pair =>
        rcases pair with ⟨rest, v'⟩
        rw [hc] at h; simp only [Prod.mk.injEq] at h
        obtain ⟨rfl, rfl, rfl⟩ := h
        obtain ⟨pfx, sfx, e0, v0', hes, hek, hrest, hv', hend⟩ := cancelByChange_some hc
        exact ⟨e :: pfx, sfx, e0, v0', by simp [hes], hek, by simp [hrest], hv', hend⟩

/-! ## Appending a fresh entry preserves `Inv` -/

private theorem inv_append_entry {s : State} (h : Inv s) (href : s.refChain = s.dbChain)
    (k : EntryKind) (at_ : Nat)
    (huniqK : ∀ e ∈ s.wanted, e.kind ≠ k)
    (huniqC : ∀ c v, k = .land c v → ∀ e ∈ s.wanted, ∀ v0, e.kind ≠ .land c v0)
    (hnewer : ∀ c v, k = .land c v → ∀ l ∈ s.landings, l.commit ∉ s.reverted → l.change = c → l.ver < v)
    (hrevDb : ∀ l, k = .revert l → l ∈ s.dbChain)
    (hrbDb : ∀ to up, k = .rollback to up → to ∈ s.dbChain ∧ up ∈ s.dbChain) :
    let e : Entry := { id := s.nextId, kind := k, enqueuedAt := at_, cand := none }
    let s' := { s with wanted := s.wanted ++ [e], nextId := s.nextId + 1 }
    Inv s' ∧ s'.refChain = s'.dbChain := by
  intro e s'
  refine ⟨{
    dbChain_nonempty := h.dbChain_nonempty
    ref_eq_or_cons := Or.inl href
    ref_strict_depth := h.ref_strict_depth
    ref_pending_valid := fun _ hcon => by
      have : s'.refChain = s'.dbChain := href
      rw [this] at hcon; have := congrArg List.length hcon; simp at this
    wanted_ids_lt := fun x hx => by
      simp only [s', List.mem_append, List.mem_singleton] at hx
      rcases hx with hx | rfl
      · exact Nat.lt_succ_of_lt (h.wanted_ids_lt x hx)
      · exact Nat.lt_succ_self s.nextId
    outcomes_ids_lt := fun o ho => Nat.lt_succ_of_lt (h.outcomes_ids_lt o ho)
    wanted_ids_nodup := by
      simp only [s', List.map_append, List.map_singleton, List.nodup_append]
      refine ⟨h.wanted_ids_nodup, by simp, ?_⟩
      intro a ha b hb
      simp only [List.mem_singleton] at hb; subst hb
      obtain ⟨x, hx, rfl⟩ := List.mem_map.1 ha
      exact Nat.ne_of_lt (h.wanted_ids_lt x hx)
    outcomes_ids_nodup := h.outcomes_ids_nodup
    wanted_outcomes_disjoint := fun x hx o ho => by
      simp only [s', List.mem_append, List.mem_singleton] at hx
      rcases hx with hx | rfl
      · exact h.wanted_outcomes_disjoint x hx o ho
      · exact (Nat.ne_of_lt (h.outcomes_ids_lt o ho)).symm
    one_land_per_change := fun e1 h1 e2 h2 c v1 v2 hk1 hk2 => by
      simp only [s', List.mem_append, List.mem_singleton] at h1 h2
      rcases h1 with h1 | rfl <;> rcases h2 with h2 | rfl
      · exact h.one_land_per_change e1 h1 e2 h2 c v1 v2 hk1 hk2
      · exfalso; exact huniqC c v2 hk2 e1 h1 v1 hk1
      · exfalso; exact huniqC c v1 hk1 e2 h2 v2 hk2
      · rfl
    unique_active_kind := fun e1 h1 e2 h2 hk => by
      simp only [s', List.mem_append, List.mem_singleton] at h1 h2
      rcases h1 with h1 | rfl <;> rcases h2 with h2 | rfl
      · exact h.unique_active_kind e1 h1 e2 h2 hk
      · exfalso; exact huniqK e1 h1 hk
      · exfalso; exact huniqK e2 h2 hk.symm
      · rfl
    active_land_newer_than_live := fun x hx c v hxk l hl hnr hlc => by
      simp only [s', List.mem_append, List.mem_singleton] at hx
      rcases hx with hx | rfl
      · exact h.active_land_newer_than_live x hx c v hxk l hl hnr hlc
      · exact hnewer c v hxk l hl hnr hlc
    live_landings_unique := h.live_landings_unique
    landings_commit_nodup := h.landings_commit_nodup
    landings_on_dbChain := h.landings_on_dbChain
    active_cand_wf := fun x hx ec hxc => by
      simp only [s', List.mem_append, List.mem_singleton] at hx
      rcases hx with hx | rfl
      · exact h.active_cand_wf x hx ec hxc
      · simp [e] at hxc
    db_cands_ended := fun c hc id' hid' => by
      obtain ⟨h1, h2⟩ := h.db_cands_ended c hc id' hid'
      refine ⟨fun x hx => ?_, Nat.lt_succ_of_lt h2⟩
      simp only [s', List.mem_append, List.mem_singleton] at hx
      rcases hx with hx | rfl
      · exact h1 x hx
      · exact (Nat.ne_of_lt h2).symm
    no_stale_cand_verdicts := fun by_ c hxc hv => by
      rcases h.no_stale_cand_verdicts by_ c hxc hv with hdb | hact
      · exact Or.inl hdb
      · right
        obtain ⟨y, hy, hyc⟩ := List.any_eq_true.1 hact
        exact List.any_eq_true.2 ⟨y, by simp [s', hy], hyc⟩
    canceled_not_on_ref := h.canceled_not_on_ref
    outcomes_landed_on_db := h.outcomes_landed_on_db
    active_targets_on_db := fun x hx => by
      simp only [s', List.mem_append, List.mem_singleton] at hx
      rcases hx with hx | rfl
      · exact h.active_targets_on_db x hx
      · exact ⟨fun l hl => hrevDb l hl, fun to up hrb => hrbDb to up hrb⟩
    reverted_on_dbChain := h.reverted_on_dbChain
  }, href⟩

/-! ## `mutateEnqueue` and `mutateVerdict` preserve `Inv` -/

theorem mutateEnqueue_inv (req : EnqReq) (at_ : Nat) {s : State}
    (h : Inv s) (href : s.refChain = s.dbChain) :
    Inv (mutateEnqueue req at_ s) ∧ (mutateEnqueue req at_ s).refChain = (mutateEnqueue req at_ s).dbChain := by
  unfold mutateEnqueue
  cases req with
  | land c v =>
    dsimp only
    split
    · exact ⟨h, href⟩
    · rename_i hnotSame
      split
      · exact ⟨h, href⟩
      · rename_i hnotLive
        split
        · exact ⟨h, href⟩
        · rename_i hnotNewer
          have hlt_live : ∀ l ∈ s.landings, l.commit ∉ s.reverted → l.change = c → l.ver < v := by
            intro l hl hnr hlc
            have hmemL : l ∈ liveLandings s := liveLandings_mem.2 ⟨hl, hnr⟩
            have hneV : l.ver ≠ v := by
              intro hveq; apply hnotLive
              exact List.any_eq_true.2 ⟨l, hmemL, by simp [hlc, hveq]⟩
            have hnotGt : ¬ v < l.ver := by
              intro hgt; apply hnotNewer
              simp only [hasNewerActiveOrLive, Bool.or_eq_true]
              exact Or.inr (List.any_eq_true.2 ⟨l, hmemL, by simp [hlc, hgt]⟩)
            exact Nat.lt_of_le_of_ne (Nat.le_of_not_lt hnotGt) hneV
          cases hrep : replaceInPlace c v s.verdicts s.wanted with
          | mk b pair =>
            rcases pair with ⟨wanted', v'⟩
            cases b
            · simp only [Bool.false_eq_true, ite_false]
              split
              · exact ⟨h, href⟩
              · have hf : (replaceInPlace c v s.verdicts s.wanted).1 = false := by rw [hrep]
                obtain ⟨_, _, hall⟩ := replaceInPlace_false hf
                refine inv_append_entry h href (.land c v) at_ ?_ ?_ ?_ (by intro _ h; cases h) (by intro _ _ h; cases h)
                · intro e he hEq; exact hall e he v hEq
                · intro c' v' hEq e he v0; injection hEq with hceq; subst hceq; exact hall e he v0
                · intro c' v' hEq; injection hEq with hceq hveq; subst hceq; subst hveq; exact hlt_live
            · simp only [ite_true]
              obtain ⟨pfx, sfx, e, v0, hw, hek, hw', hv', _⟩ := replaceInPlace_true hrep
              subst hw'; subst hv'
              let e1 : Entry := { e with kind := .land c v, cand := none }
              let s' : State := { s with wanted := pfx ++ e1 :: sfx,
                                         verdicts := delOptCandVerdicts s.verdicts (e.cand.map (·.commit)) }
              have he_mem : e ∈ s.wanted := by rw [hw]; simp
              have hmap_id : s'.wanted.map (·.id) = s.wanted.map (·.id) := by
                simp [s', hw, e1]
              have hnd := h.wanted_ids_nodup
              rw [hw, List.map_append, List.map_cons] at hnd
              have hnd' := List.nodup_append.1 hnd
              have hnot_id : ∀ x, (x ∈ pfx ∨ x ∈ sfx) → x.id ≠ e.id := by
                intro x hx hEq
                rcases hx with hx | hx
                · exact hnd'.2.2 x.id (List.mem_map.2 ⟨x, hx, rfl⟩) e.id (by simp) hEq
                · exact (List.nodup_cons.1 hnd'.2.1).1 (List.mem_map.2 ⟨x, hx, hEq⟩)
              have hsub_other : ∀ x, (x ∈ pfx ∨ x ∈ sfx) → x ∈ s.wanted := by
                intro x hx; rw [hw]; simp only [List.mem_append, List.mem_cons]
                rcases hx with hx | hx <;> simp [hx]
              have hno_other_c : ∀ x, (x ∈ pfx ∨ x ∈ sfx) → ∀ vx, x.kind ≠ .land c vx := by
                intro x hx vx hxk
                have hid := h.one_land_per_change x (hsub_other x hx) e he_mem c vx v0 hxk hek
                exact hnot_id x hx hid
              refine ⟨{
                dbChain_nonempty := h.dbChain_nonempty
                ref_eq_or_cons := Or.inl href
                ref_strict_depth := h.ref_strict_depth
                ref_pending_valid := fun _ hcon => by
                  rw [href] at hcon; have := congrArg List.length hcon; simp at this
                wanted_ids_lt := fun x hx => by
                  simp only [List.mem_append, List.mem_cons] at hx
                  rcases hx with hx | rfl | hx
                  · exact h.wanted_ids_lt x (hsub_other x (Or.inl hx))
                  · exact h.wanted_ids_lt e he_mem
                  · exact h.wanted_ids_lt x (hsub_other x (Or.inr hx))
                outcomes_ids_lt := h.outcomes_ids_lt
                wanted_ids_nodup := by rw [hmap_id]; exact h.wanted_ids_nodup
                outcomes_ids_nodup := h.outcomes_ids_nodup
                wanted_outcomes_disjoint := fun x hx o ho => by
                  simp only [List.mem_append, List.mem_cons] at hx
                  rcases hx with hx | rfl | hx
                  · exact h.wanted_outcomes_disjoint x (hsub_other x (Or.inl hx)) o ho
                  · exact h.wanted_outcomes_disjoint e he_mem o ho
                  · exact h.wanted_outcomes_disjoint x (hsub_other x (Or.inr hx)) o ho
                one_land_per_change := fun e1' h1 e2' h2 ch' v1 v2 hk1 hk2 => by
                  simp only [List.mem_append, List.mem_cons] at h1 h2
                  rcases h1 with h1 | h1 | h1 <;> rcases h2 with h2 | h2 | h2
                  · exact h.one_land_per_change e1' (hsub_other e1' (Or.inl h1)) e2' (hsub_other e2' (Or.inl h2)) ch' v1 v2 hk1 hk2
                  · subst h2; dsimp [e1] at hk2; injection hk2 with hceq; subst hceq
                    exfalso; exact hno_other_c e1' (Or.inl h1) v1 hk1
                  · exact h.one_land_per_change e1' (hsub_other e1' (Or.inl h1)) e2' (hsub_other e2' (Or.inr h2)) ch' v1 v2 hk1 hk2
                  · subst h1; dsimp [e1] at hk1; injection hk1 with hceq; subst hceq
                    exfalso; exact hno_other_c e2' (Or.inl h2) v2 hk2
                  · rw [h1, h2]
                  · subst h1; dsimp [e1] at hk1; injection hk1 with hceq; subst hceq
                    exfalso; exact hno_other_c e2' (Or.inr h2) v2 hk2
                  · exact h.one_land_per_change e1' (hsub_other e1' (Or.inr h1)) e2' (hsub_other e2' (Or.inl h2)) ch' v1 v2 hk1 hk2
                  · subst h2; dsimp [e1] at hk2; injection hk2 with hceq; subst hceq
                    exfalso; exact hno_other_c e1' (Or.inr h1) v1 hk1
                  · exact h.one_land_per_change e1' (hsub_other e1' (Or.inr h1)) e2' (hsub_other e2' (Or.inr h2)) ch' v1 v2 hk1 hk2
                unique_active_kind := fun e1' h1 e2' h2 hk => by
                  simp only [List.mem_append, List.mem_cons] at h1 h2
                  rcases h1 with h1 | h1 | h1 <;> rcases h2 with h2 | h2 | h2
                  · exact h.unique_active_kind e1' (hsub_other e1' (Or.inl h1)) e2' (hsub_other e2' (Or.inl h2)) hk
                  · subst h2; exfalso; exact hno_other_c e1' (Or.inl h1) v hk
                  · exact h.unique_active_kind e1' (hsub_other e1' (Or.inl h1)) e2' (hsub_other e2' (Or.inr h2)) hk
                  · subst h1; exfalso; exact hno_other_c e2' (Or.inl h2) v hk.symm
                  · rw [h1, h2]
                  · subst h1; exfalso; exact hno_other_c e2' (Or.inr h2) v hk.symm
                  · exact h.unique_active_kind e1' (hsub_other e1' (Or.inr h1)) e2' (hsub_other e2' (Or.inl h2)) hk
                  · subst h2; exfalso; exact hno_other_c e1' (Or.inr h1) v hk
                  · exact h.unique_active_kind e1' (hsub_other e1' (Or.inr h1)) e2' (hsub_other e2' (Or.inr h2)) hk
                active_land_newer_than_live := fun x hx ch' vx hxk l hl hnr hlc => by
                  simp only [List.mem_append, List.mem_cons] at hx
                  rcases hx with hx | rfl | hx
                  · exact h.active_land_newer_than_live x (hsub_other x (Or.inl hx)) ch' vx hxk l hl hnr hlc
                  · dsimp [e1] at hxk; injection hxk with hceq hveq; subst hceq; subst hveq
                    exact hlt_live l hl hnr hlc
                  · exact h.active_land_newer_than_live x (hsub_other x (Or.inr hx)) ch' vx hxk l hl hnr hlc
                live_landings_unique := h.live_landings_unique
                landings_commit_nodup := h.landings_commit_nodup
                landings_on_dbChain := h.landings_on_dbChain
                active_cand_wf := fun x hx ec hxc => by
                  simp only [List.mem_append, List.mem_cons] at hx
                  rcases hx with hx | rfl | hx
                  · exact h.active_cand_wf x (hsub_other x (Or.inl hx)) ec hxc
                  · simp at hxc
                  · exact h.active_cand_wf x (hsub_other x (Or.inr hx)) ec hxc
                db_cands_ended := fun c' hc id' hid' =>
                  let ⟨h1, h2⟩ := h.db_cands_ended c' hc id' hid'
                  ⟨fun x hx => by
                    simp only [List.mem_append, List.mem_cons] at hx
                    rcases hx with hx | rfl | hx
                    · exact h1 x (hsub_other x (Or.inl hx))
                    · exact h1 e he_mem
                    · exact h1 x (hsub_other x (Or.inr hx)), h2⟩
                no_stale_cand_verdicts := fun by_ x hxc hv => by
                  have hneE : e.cand.map (·.commit) ≠ some x := by
                    intro heq; dsimp only at hv; rw [heq] at hv
                    simp [delOptCandVerdicts, delCommitVerdicts] at hv
                  have hvOld : s.verdicts by_ x ≠ none := by
                    dsimp only at hv; rw [delOptCandVerdicts_ne _ _ _ _ hneE] at hv; exact hv
                  rcases h.no_stale_cand_verdicts by_ x hxc hvOld with hdb | hact
                  · exact Or.inl hdb
                  · right
                    obtain ⟨y, hy, hyc⟩ := List.any_eq_true.1 hact
                    rw [hw] at hy; simp only [List.mem_append, List.mem_cons] at hy
                    rcases hy with hy | rfl | hy
                    · exact List.any_eq_true.2 ⟨y, by simp [hy], hyc⟩
                    · exact absurd (beq_iff_eq.1 hyc) hneE
                    · exact List.any_eq_true.2 ⟨y, by simp [hy], hyc⟩
                canceled_not_on_ref := h.canceled_not_on_ref
                outcomes_landed_on_db := h.outcomes_landed_on_db
                active_targets_on_db := fun x hx => by
                  simp only [List.mem_append, List.mem_cons] at hx
                  rcases hx with hx | rfl | hx
                  · exact h.active_targets_on_db x (hsub_other x (Or.inl hx))
                  · exact ⟨by intro _ hc; simp at hc, by intro _ _ hc; simp at hc⟩
                  · exact h.active_targets_on_db x (hsub_other x (Or.inr hx))
                reverted_on_dbChain := h.reverted_on_dbChain
              }, href⟩
  | revert l =>
    dsimp only
    split
    · exact ⟨h, href⟩
    · rename_i hokRev
      split
      · exact ⟨h, href⟩
      · rename_i hnotAct
        split
        · exact ⟨h, href⟩
        · have hl_db : l ∈ s.dbChain := by
            simp only [Bool.or_eq_true, Bool.not_eq_true', not_or] at hokRev
            have hany : (s.landings.any fun r => r.commit == l) = true := by
              cases hq : (s.landings.any fun r => r.commit == l)
              · exact absurd hq hokRev.1
              · rfl
            obtain ⟨r, hr, hrc⟩ := List.any_eq_true.1 hany
            rw [← beq_iff_eq.1 hrc]; exact h.landings_on_dbChain r hr
          refine inv_append_entry h href (.revert l) at_ ?_ (by intro _ _ hEq; cases hEq)
            (by intro _ _ hEq; cases hEq)
            (by intro l' hEq; injection hEq with hEq; subst hEq; exact hl_db)
            (by intro _ _ hEq; cases hEq)
          intro e he hEq; apply hnotAct; exact List.any_eq_true.2 ⟨e, he, by simp [hEq]⟩
  | rollback to expMain =>
    dsimp only
    split
    · exact ⟨h, href⟩
    · rename_i hexp
      split
      · exact ⟨h, href⟩
      · rename_i hto
        split
        · exact ⟨h, href⟩
        · rename_i hnotAct
          split
          · exact ⟨h, href⟩
          · have hup_db : expMain ∈ s.dbChain := by
              have hmeq : dbMain s = expMain := by
                cases hne : (dbMain s == expMain)
                · simp [bne, hne] at hexp
                · exact beq_iff_eq.1 hne
              rw [← hmeq]
              cases hdb : s.dbChain with
              | nil => exact absurd hdb h.dbChain_nonempty
              | cons m ms => simp [dbMain, chainHead, hdb]
            have hto_db : to ∈ s.dbChain := by
              simp only [Bool.or_eq_true, Bool.not_eq_true', not_or] at hto
              have hc : s.dbChain.contains to = true := by
                cases hq : s.dbChain.contains to
                · exact absurd hq hto.2
                · rfl
              exact List.contains_iff_mem.1 hc
            refine inv_append_entry h href (.rollback to expMain) at_ ?_ (by intro _ _ hEq; cases hEq)
              (by intro _ _ hEq; cases hEq) (by intro _ hEq; cases hEq)
              (by intro to' up' hEq; injection hEq with h1 h2; subst h1; subst h2; exact ⟨hto_db, hup_db⟩)
            intro e he hEq; apply hnotAct; exact List.any_eq_true.2 ⟨e, he, by simp [hEq]⟩

theorem mutateVerdict_inv (by_ : CheckName) (c : Commit) (dec : Decision)
    {s : State} (h : Inv s) (href : s.refChain = s.dbChain) :
    Inv (mutateVerdict by_ c dec s) ∧ (mutateVerdict by_ c dec s).refChain = (mutateVerdict by_ c dec s).dbChain := by
  unfold mutateVerdict
  cases ht : isVerdictTarget s c
  · simp only [Bool.false_eq_true, ite_false]; exact ⟨h, href⟩
  · simp only [ite_true]
    refine ⟨{
      dbChain_nonempty := h.dbChain_nonempty
      ref_eq_or_cons := Or.inl href
      ref_strict_depth := h.ref_strict_depth
      ref_pending_valid := h.ref_pending_valid
      wanted_ids_lt := h.wanted_ids_lt
      outcomes_ids_lt := h.outcomes_ids_lt
      wanted_ids_nodup := h.wanted_ids_nodup
      outcomes_ids_nodup := h.outcomes_ids_nodup
      wanted_outcomes_disjoint := h.wanted_outcomes_disjoint
      one_land_per_change := h.one_land_per_change
      unique_active_kind := h.unique_active_kind
      active_land_newer_than_live := h.active_land_newer_than_live
      live_landings_unique := h.live_landings_unique
      landings_commit_nodup := h.landings_commit_nodup
      landings_on_dbChain := h.landings_on_dbChain
      active_cand_wf := h.active_cand_wf
      db_cands_ended := h.db_cands_ended
      no_stale_cand_verdicts := fun b x hxc hv => by
        by_cases hbx : b = by_ ∧ x = c
        · obtain ⟨_, rfl⟩ := hbx
          unfold isVerdictTarget at ht
          cases x <;> simp [Commit.isCand] at hxc
          all_goals
            simp only [Bool.or_eq_true, List.contains_iff_mem] at ht
            exact ht
        · have hfalse : (b == by_ && x == c) = false := by
            cases hb : (b == by_) <;> cases hx : (x == c) <;> simp
            exact hbx ⟨beq_iff_eq.1 hb, beq_iff_eq.1 hx⟩
          simp only [setVerdict, hfalse, Bool.false_eq_true, ite_false] at hv
          exact h.no_stale_cand_verdicts b x hxc hv
      canceled_not_on_ref := h.canceled_not_on_ref
      outcomes_landed_on_db := h.outcomes_landed_on_db
      active_targets_on_db := h.active_targets_on_db
      reverted_on_dbChain := h.reverted_on_dbChain
    }, href⟩

end QueueV3
