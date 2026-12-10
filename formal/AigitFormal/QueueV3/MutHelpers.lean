import AigitFormal.QueueV3.Model

/-!
# QueueV3 structural helper lemmas for queue list mutations

Structural characterizations of `replaceInPlace`, `cancelById`, and `cancelByChange` used by
`InvMut.lean`, `InvStep.lean`, `Idem.lean`, and `IdemEnqueue.lean`.
-/

namespace QueueV3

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

theorem cancelByChange_none {ch : ChangeId} {curMain : Commit} :
    ∀ {verds : Verdicts} {es : List Entry},
      (cancelByChange ch curMain verds es).1 = none →
      ∀ e ∈ es, ∀ v0, e.kind ≠ .land ch v0
  | _, [] => fun _ _ h => by simp at h
  | verds, e :: es => by
    simp only [cancelByChange]
    cases hk : e.kind with
    | land c v0 =>
      dsimp only
      cases hcc : (c == ch)
      · simp only [Bool.false_eq_true, ite_false]
        intro h x hx vx
        simp only [List.mem_cons] at hx
        rcases hx with rfl | hx
        · intro heq; rw [hk] at heq; injection heq with hceq
          simp [hceq] at hcc
        · exact cancelByChange_none h x hx vx
      · simp
    | revert _ =>
      dsimp only
      intro h x hx vx
      simp only [List.mem_cons] at hx
      rcases hx with rfl | hx
      · rw [hk]; simp
      · exact cancelByChange_none h x hx vx
    | rollback _ _ =>
      dsimp only
      intro h x hx vx
      simp only [List.mem_cons] at hx
      rcases hx with rfl | hx
      · rw [hk]; simp
      · exact cancelByChange_none h x hx vx

end QueueV3
