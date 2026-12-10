import AigitFormal.QueueV3.Safety

/-!
# QueueV3 idempotency (Property 5): `cancel`, `cancelChange`, `advance`

Proves that repeating `cancel`, `cancelChange`, or `advance` twice yields the exact same state
as doing it once, and that crashing between `refMain` update and SQLite commit during `advance`
then retrying `advance` yields the exact same state as doing it without crashing.
(`verdict` is in `IdemVerdict.lean`; `enqueue` and unified theorems are in `IdemEnqueue.lean`.)
-/

namespace QueueV3

/-! ## `cancel` and `cancelChange` idempotency -/

private theorem cancelById_none_of_not_mem {id : EntryId} {exp : Option VerSeq}
    {curMain : Commit} {verds : Verdicts} :
    ∀ {es : List Entry}, (∀ e ∈ es, e.id ≠ id) →
      (cancelById id exp curMain verds es).1 = none
  | [], _ => rfl
  | e :: es, hall => by
    have hne : (e.id == id) = false := beq_false_of_ne (hall e (by simp))
    simp only [cancelById, hne, Bool.false_eq_true, ite_false]
    exact cancelById_none_of_not_mem fun x hx => hall x (by simp [hx])

private theorem cancelByChange_none_of_not_mem {ch : ChangeId}
    {curMain : Commit} {verds : Verdicts} :
    ∀ {es : List Entry}, (∀ e ∈ es, ∀ v0, e.kind ≠ .land ch v0) →
      (cancelByChange ch curMain verds es).1 = none
  | [], _ => rfl
  | e :: es, hall => by
    simp only [cancelByChange]
    cases hk : e.kind with
    | land c v0 =>
      have hne : (c == ch) = false := beq_false_of_ne fun hEq =>
        hall e (by simp) v0 (by rw [hk, hEq])
      simp only [hne, Bool.false_eq_true, ite_false]
      exact cancelByChange_none_of_not_mem fun x hx => hall x (by simp [hx])
    | revert _ => exact cancelByChange_none_of_not_mem fun x hx => hall x (by simp [hx])
    | rollback _ _ => exact cancelByChange_none_of_not_mem fun x hx => hall x (by simp [hx])

theorem cancel_idemp (mf : MergeFn) {s : State} (h : Inv s) (id : EntryId) (exp : Option VerSeq) :
    step mf (step mf s (.cancel id exp)) (.cancel id exp) = step mf s (.cancel id exp) := by
  obtain ⟨h1, href1⟩ := reconcile_inv mf h
  let s1 := reconcile mf s
  dsimp only [step]
  cases hc : cancelById id exp (dbMain s1) s1.verdicts s1.wanted with
  | mk o pair =>
    rcases pair with ⟨wanted', v'⟩
    cases o with
    | none =>
      dsimp only
      rw [reconcile_eq_of_eq mf href1, hc]
    | some ended =>
      dsimp only
      obtain ⟨pfx, sfx, e, hw, heid, rfl, rfl, rfl⟩ := cancelById_some hc
      let en : EndedEntry :=
        { id := e.id, kind := e.kind, enqueuedAt := e.enqueuedAt
          mainAt := dbMain s1, cand := e.cand, outcome := .canceled }
      let s' : State :=
        { s1 with
          wanted := pfx ++ sfx
          verdicts := delOptCandVerdicts s1.verdicts (e.cand.map (·.commit))
          outcomes := s1.outcomes ++ [en] }
      have hrec' : reconcile mf s' = s' := reconcile_eq_of_eq mf href1
      have hnd := h1.wanted_ids_nodup
      rw [hw, List.map_append, List.map_cons] at hnd
      have hnd' := List.nodup_append.1 hnd
      have hno : ∀ x ∈ pfx ++ sfx, x.id ≠ id := by
        intro x hx hEq
        rw [← heid] at hEq
        simp only [List.mem_append] at hx
        rcases hx with hx | hx
        · exact hnd'.2.2 x.id (List.mem_map.2 ⟨x, hx, rfl⟩) e.id (by simp) hEq
        · exact (List.nodup_cons.1 hnd'.2.1).1 (List.mem_map.2 ⟨x, hx, hEq⟩)
      have hnone := cancelById_none_of_not_mem (exp := exp) (curMain := dbMain s')
        (verds := s'.verdicts) hno
      change (let s2 := reconcile mf s'
        let x := cancelById id exp (dbMain s2) s2.verdicts s2.wanted
        match x.1 with
        | none => s2
        | some en' => { s2 with wanted := x.2.1, verdicts := x.2.2, outcomes := s2.outcomes ++ [en'] }) = s'
      rw [hrec']
      dsimp only
      cases hc2 : cancelById id exp (dbMain s') s'.verdicts s'.wanted with
      | mk o2 pair2 =>
        rcases pair2 with ⟨w2, v2⟩
        have ho2 : o2 = none := by rw [hc2] at hnone; exact hnone
        subst ho2; rfl

theorem cancelChange_idemp (mf : MergeFn) {s : State} (h : Inv s) (ch : ChangeId) :
    step mf (step mf s (.cancelChange ch)) (.cancelChange ch) = step mf s (.cancelChange ch) := by
  obtain ⟨h1, href1⟩ := reconcile_inv mf h
  let s1 := reconcile mf s
  have hcl_idem : appendUnique (appendUnique s1.closed ch) ch = appendUnique s1.closed ch :=
    appendUnique_self (appendUnique_mem.2 (Or.inr rfl))
  dsimp only [step]
  cases hc : cancelByChange ch (dbMain s1) s1.verdicts s1.wanted with
  | mk o pair =>
    rcases pair with ⟨wanted', v'⟩
    cases o with
    | none =>
      dsimp only
      let s' : State := { s1 with closed := appendUnique s1.closed ch }
      have hrec' : reconcile mf s' = s' := reconcile_eq_of_eq mf href1
      change (let s2 := reconcile mf s'
        let closed' := appendUnique s2.closed ch
        let x := cancelByChange ch (dbMain s2) s2.verdicts s2.wanted
        match x.1 with
        | none => { s2 with closed := closed' }
        | some en' => { s2 with wanted := x.2.1, verdicts := x.2.2,
                                outcomes := s2.outcomes ++ [en'], closed := closed' }) = s'
      rw [hrec']
      have hdb' : dbMain s' = dbMain s1 := rfl
      change (match (cancelByChange ch (dbMain s') s'.verdicts s'.wanted).1 with
        | none => { s' with closed := appendUnique s'.closed ch }
        | some en' => { s' with wanted := (cancelByChange ch (dbMain s') s'.verdicts s'.wanted).2.1,
                                verdicts := (cancelByChange ch (dbMain s') s'.verdicts s'.wanted).2.2,
                                outcomes := s'.outcomes ++ [en'],
                                closed := appendUnique s'.closed ch }) = s'
      rw [hdb']
      dsimp only [s']
      rw [hc, hcl_idem]
    | some ended =>
      dsimp only
      obtain ⟨pfx, sfx, e, v0, hw, hek, rfl, rfl, rfl⟩ := cancelByChange_some hc
      let en : EndedEntry :=
        { id := e.id, kind := e.kind, enqueuedAt := e.enqueuedAt
          mainAt := dbMain s1, cand := e.cand, outcome := .canceled }
      let s' : State :=
        { s1 with
          wanted := pfx ++ sfx
          verdicts := delOptCandVerdicts s1.verdicts (e.cand.map (·.commit))
          outcomes := s1.outcomes ++ [en]
          closed := appendUnique s1.closed ch }
      have hrec' : reconcile mf s' = s' := reconcile_eq_of_eq mf href1
      have he_mem : e ∈ s1.wanted := by rw [hw]; simp
      have hnd := h1.wanted_ids_nodup
      rw [hw, List.map_append, List.map_cons] at hnd
      have hnd' := List.nodup_append.1 hnd
      have hno : ∀ x ∈ pfx ++ sfx, ∀ vx, x.kind ≠ .land ch vx := by
        intro x hx vx hxk
        have hx_mem : x ∈ s1.wanted := by
          rw [hw]; simp only [List.mem_append, List.mem_cons] at hx ⊢
          rcases hx with hx | hx <;> simp [hx]
        have hid := h1.one_land_per_change x hx_mem e he_mem ch vx v0 hxk hek
        simp only [List.mem_append] at hx
        rcases hx with hx | hx
        · exact hnd'.2.2 x.id (List.mem_map.2 ⟨x, hx, rfl⟩) e.id (by simp) hid
        · exact (List.nodup_cons.1 hnd'.2.1).1 (List.mem_map.2 ⟨x, hx, hid⟩)
      have hnone := cancelByChange_none_of_not_mem (curMain := dbMain s') (verds := s'.verdicts) hno
      change (let s2 := reconcile mf s'
        let closed' := appendUnique s2.closed ch
        let x := cancelByChange ch (dbMain s2) s2.verdicts s2.wanted
        match x.1 with
        | none => { s2 with closed := closed' }
        | some en' => { s2 with wanted := x.2.1, verdicts := x.2.2,
                                outcomes := s2.outcomes ++ [en'], closed := closed' }) = s'
      rw [hrec']
      dsimp only
      cases hc2 : cancelByChange ch (dbMain s') s'.verdicts s'.wanted with
      | mk o2 pair2 =>
        rcases pair2 with ⟨w2, v2⟩
        have ho2 : o2 = none := by rw [hc2] at hnone; exact hnone
        subst ho2
        dsimp only [s']
        rw [hcl_idem]

/-! ## `advance` idempotency and crash-retry -/

private def expMatches (exp : Option Commit) (db : List Commit) : Bool :=
  match exp with
  | none   => true
  | some m => db.contains m

private def advancePost (mf : MergeFn) (eid : ExtId) (s1 : State) : State :=
  if hasExt s1.dbChain eid then pass mf s1
  else
    let c := Commit.ext eid (dbMain s1)
    pass mf { s1 with refChain := c :: s1.refChain, dbChain := c :: s1.dbChain }

private theorem step_advance_eq (mf : MergeFn) (s : State) (eid : ExtId) (exp : Option Commit) :
    step mf s (.advance eid exp) =
      let s1 := reconcile mf s
      if !expMatches exp s1.dbChain then s1 else advancePost mf eid s1 := by
  cases exp <;> rfl

private theorem expMatches_mono {exp : Option Commit} {db1 db2 : List Commit}
    (hsub : ∀ m ∈ db1, m ∈ db2) (hok : expMatches exp db1 = true) :
    expMatches exp db2 = true := by
  cases exp with
  | none => rfl
  | some m => exact List.contains_iff_mem.2 (hsub m (List.contains_iff_mem.1 hok))

private theorem advancePost_props (mf : MergeFn) (eid : ExtId) {s1 : State}
    (h1 : Inv s1) (href1 : s1.refChain = s1.dbChain) :
    (∀ m ∈ s1.dbChain, m ∈ (advancePost mf eid s1).dbChain) ∧
    hasExt (advancePost mf eid s1).dbChain eid = true ∧
    Quiescent (advancePost mf eid s1) := by
  unfold advancePost
  cases hext : hasExt s1.dbChain eid
  · simp only [Bool.false_eq_true, ite_false]
    let sExt : State :=
      { s1 with
        refChain := Commit.ext eid (dbMain s1) :: s1.refChain
        dbChain  := Commit.ext eid (dbMain s1) :: s1.dbChain }
    obtain ⟨h2, href2⟩ := inv_ext_both h1 href1 eid
    obtain ⟨_, hq'⟩ := pass_inv mf h2 href2
    have hm := passFuel_mono mf (sExt.wanted.length + 1) sExt
    refine ⟨fun m hm0 => hm.db_sub m (List.mem_cons_of_mem _ hm0), ?_, hq'⟩
    have he_mem : Commit.ext eid (dbMain s1) ∈ (pass mf sExt).dbChain :=
      hm.db_sub _ (List.mem_cons_self ..)
    exact List.any_eq_true.2 ⟨Commit.ext eid (dbMain s1), he_mem, by simp⟩
  · simp only [ite_true]
    obtain ⟨_, hq'⟩ := pass_inv mf h1 href1
    have hm := passFuel_mono mf (s1.wanted.length + 1) s1
    obtain ⟨x, hx, hxe⟩ := List.any_eq_true.1 hext
    exact ⟨fun m hm0 => hm.db_sub m hm0, List.any_eq_true.2 ⟨x, hm.db_sub x hx, hxe⟩, hq'⟩

private theorem advancePost_of_hasExt (mf : MergeFn) (eid : ExtId) {s : State}
    (hext : hasExt s.dbChain eid = true) :
    advancePost mf eid s = pass mf s := by
  simp [advancePost, hext]

private theorem step_advance_on_advancePost (mf : MergeFn) {s1 : State}
    (h1 : Inv s1) (href1 : s1.refChain = s1.dbChain) (eid : ExtId) (exp : Option Commit)
    (hok : expMatches exp s1.dbChain = true) :
    step mf (advancePost mf eid s1) (.advance eid exp) = advancePost mf eid s1 := by
  obtain ⟨hsub, hext', hq'⟩ := advancePost_props mf eid h1 href1
  rw [step_advance_eq]
  dsimp only
  rw [reconcile_eq_of_eq mf hq'.1, expMatches_mono hsub hok]
  simp only [Bool.not_true, Bool.false_eq_true, ite_false]
  rw [advancePost_of_hasExt mf eid hext']
  exact pass_of_quiescent mf hq'

theorem advance_idemp (mf : MergeFn) {s : State} (h : Inv s)
    (eid : ExtId) (exp : Option Commit) :
    step mf (step mf s (.advance eid exp)) (.advance eid exp) = step mf s (.advance eid exp) := by
  obtain ⟨h1, href1⟩ := reconcile_inv mf h
  rw [step_advance_eq mf s]
  dsimp only
  cases hok : expMatches exp (reconcile mf s).dbChain
  · simp only [Bool.not_false, ite_true]
    rw [step_advance_eq]
    dsimp only
    rw [reconcile_eq_of_eq mf href1, hok]
    rfl
  · simp only [Bool.not_true, Bool.false_eq_true, ite_false]
    exact step_advance_on_advancePost mf h1 href1 eid exp hok

private theorem stepCrash_advance_passAt (mf : MergeFn) (s : State) (eid : ExtId)
    (exp : Option Commit) (idx : Nat) :
    stepCrash mf s (.advance eid exp) (.passAt idx) =
      let s1 := reconcile mf s
      if !expMatches exp s1.dbChain then s1
      else if hasExt s1.dbChain eid then passCrash mf idx s1
      else
        let c := Commit.ext eid (dbMain s1)
        passCrash mf idx { s1 with refChain := c :: s1.refChain, dbChain := c :: s1.dbChain } := by
  cases exp <;> rfl

private theorem stepCrash_advance_ref (mf : MergeFn) (s : State) (eid : ExtId)
    (exp : Option Commit) :
    stepCrash mf s (.advance eid exp) .advanceRef =
      let s1 := reconcile mf s
      if !expMatches exp s1.dbChain then s1
      else if hasExt s1.dbChain eid then pass mf s1
      else
        let c := Commit.ext eid (dbMain s1)
        { s1 with refChain := c :: s1.refChain } := by
  cases exp <;> rfl

theorem advance_crash_retry (mf : MergeFn) {s : State} (h : Inv s)
    (eid : ExtId) (exp : Option Commit) (cp : CrashPoint) :
    step mf (stepCrash mf s (.advance eid exp) cp) (.advance eid exp) =
    step mf s (.advance eid exp) := by
  obtain ⟨h1, href1⟩ := reconcile_inv mf h
  let s1 := reconcile mf s
  cases cp with
  | passBeforeAt _ =>
    dsimp only [stepCrash]
    exact advance_idemp mf h eid exp
  | passAt idx =>
    rw [stepCrash_advance_passAt, step_advance_eq mf s]
    dsimp only
    cases hok : expMatches exp (reconcile mf s).dbChain
    · simp only [Bool.not_false, ite_true]
      rw [step_advance_eq]; dsimp only
      rw [reconcile_eq_of_eq mf href1, hok]; rfl
    · simp only [Bool.not_true, Bool.false_eq_true, ite_false]
      cases hext : hasExt (reconcile mf s).dbChain eid
      · simp only [Bool.false_eq_true, ite_false]
        obtain ⟨h2, href2⟩ := inv_ext_both h1 href1 eid
        rw [step_advance_eq]; dsimp only
        rw [reconcile_passCrash mf idx h2 href2]
        have hpost : pass mf { reconcile mf s with
            refChain := Commit.ext eid (dbMain (reconcile mf s)) :: (reconcile mf s).refChain,
            dbChain  := Commit.ext eid (dbMain (reconcile mf s)) :: (reconcile mf s).dbChain } =
          advancePost mf eid (reconcile mf s) := by
          simp [advancePost, hext]
        rw [hpost]
        have hstep := step_advance_on_advancePost mf h1 href1 eid exp hok
        rw [step_advance_eq] at hstep; dsimp only at hstep
        have hq' := (advancePost_props mf eid h1 href1).2.2
        rw [reconcile_eq_of_eq mf hq'.1] at hstep
        exact hstep
      · simp only [ite_true]
        rw [step_advance_eq]; dsimp only
        rw [reconcile_passCrash mf idx h1 href1]
        have hpost : pass mf (reconcile mf s) = advancePost mf eid (reconcile mf s) := by
          simp [advancePost, hext]
        rw [hpost]
        have hstep := step_advance_on_advancePost mf h1 href1 eid exp hok
        rw [step_advance_eq] at hstep; dsimp only at hstep
        have hq' := (advancePost_props mf eid h1 href1).2.2
        rw [reconcile_eq_of_eq mf hq'.1] at hstep
        exact hstep
  | advanceRef =>
    rw [stepCrash_advance_ref, step_advance_eq mf s]
    dsimp only
    cases hok : expMatches exp (reconcile mf s).dbChain
    · simp only [Bool.not_false, ite_true]
      rw [step_advance_eq]; dsimp only
      rw [reconcile_eq_of_eq mf href1, hok]; rfl
    · simp only [Bool.not_true, Bool.false_eq_true, ite_false]
      cases hext : hasExt (reconcile mf s).dbChain eid
      · simp only [Bool.false_eq_true, ite_false]
        let c := Commit.ext eid (dbMain s1)
        let sCr : State := { s1 with refChain := c :: s1.refChain }
        have hrefC : sCr.refChain = c :: sCr.dbChain := by
          dsimp only [sCr, s1]; rw [href1]
        have happ : applyCommitToDb sCr c =
            { s1 with refChain := c :: s1.refChain, dbChain := c :: s1.dbChain } := by
          simp [sCr, c, applyCommitToDb, commitTrailer]
        rw [step_advance_eq]
        change (if !expMatches exp (reconcile mf sCr).dbChain then reconcile mf sCr
          else advancePost mf eid (reconcile mf sCr)) = advancePost mf eid s1
        rw [reconcile_cons mf hrefC, happ]
        have hpost : pass mf { s1 with refChain := c :: s1.refChain, dbChain := c :: s1.dbChain } =
            advancePost mf eid s1 := by
          simp [advancePost, s1, hext, c]
        rw [hpost]
        have hstep := step_advance_on_advancePost mf h1 href1 eid exp hok
        rw [step_advance_eq] at hstep; dsimp only at hstep
        have hq' := (advancePost_props mf eid h1 href1).2.2
        rw [reconcile_eq_of_eq mf hq'.1] at hstep
        exact hstep
      · simp only [ite_true]
        have hpost : pass mf (reconcile mf s) = advancePost mf eid (reconcile mf s) := by
          simp [advancePost, hext]
        rw [hpost]
        exact step_advance_on_advancePost mf h1 href1 eid exp hok

end QueueV3
