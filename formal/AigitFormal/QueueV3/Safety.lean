import AigitFormal.QueueV3.Recorded

/-!
# QueueV3 safety proofs (Properties 1–4 of `docs/plan-queue.md`)

1. `live_version_unique`, `version_lands_at_most_once_without_revert`,
   `ref_cand_recorded_after_reconcile`, `recorded_stays_recorded`:
   no version has two live landings (and without revert lands at most once total); every candidate
   commit ever pointed to by `refMain` is recorded in SQLite after one `reconcile` and stays there.
2. `passScan_landing_sound`:
   at every landing, every required check said `pass` on the candidate or version, none said
   `fail` on either, and the candidate's parent is the current main.
3. `unrelated_verdicts_irrelevant`, `verdict_unrelated_no_landing`:
   arbitrarily altering verdicts on commits other than an entry's candidate and version does not
   change whether that entry lands, rejects, or stays; a verdict on an unrelated commit never
   triggers a landing on a quiescent queue.
4. `outcome_unique`, `outcome_immutable`, `canceled_never_lands`:
   each entry has at most one outcome, outcomes never change, and a canceled entry never lands in
   any future execution.
-/

namespace QueueV3

/-! ## Property 1: no version lands twice; every ref candidate is recorded in SQLite -/

/-- Property 1a: in any reachable state, a version `(c, v)` has at most one live (unreverted)
landing on main. -/
theorem live_version_unique {mf : MergeFn} {req0 : List CheckName} {s : State}
    (hr : Reachable mf req0 s) {l1 l2 : LandingRec}
    (h1 : l1 ∈ liveLandings s) (h2 : l2 ∈ liveLandings s)
    (hc : l1.change = l2.change) (hv : l1.ver = l2.ver) : l1 = l2 := by
  have hinv := reachable_inv hr
  obtain ⟨hl1, nr1⟩ := liveLandings_mem.1 h1
  obtain ⟨hl2, nr2⟩ := liveLandings_mem.1 h2
  have hcm := hinv.live_landings_unique l1 hl1 l2 hl2 nr1 nr2 hc hv
  cases l1; cases l2; simp only at hc hv hcm; subst hc; subst hv; subst hcm; rfl

private theorem filter_len_le_one {xs : List LandingRec} (hnd : (xs.map (·.commit)).Nodup)
    (p : LandingRec → Bool)
    (huniq : ∀ l1 ∈ xs, ∀ l2 ∈ xs, p l1 = true → p l2 = true → l1.commit = l2.commit) :
    (xs.filter p).length ≤ 1 := by
  induction xs with
  | nil => simp
  | cons x xs ih =>
    simp only [List.map_cons, List.nodup_cons] at hnd
    simp only [List.filter_cons]
    cases hp : p x
    · simp only [Bool.false_eq_true, ite_false]
      exact ih hnd.2 fun l1 h1 l2 h2 hp1 hp2 =>
        huniq l1 (List.mem_cons_of_mem _ h1) l2 (List.mem_cons_of_mem _ h2) hp1 hp2
    · simp only [ite_true, List.length_cons]
      have hempty : xs.filter p = [] := by
        apply List.filter_eq_nil_iff.2
        intro y hy hpy
        have heq := huniq x (List.mem_cons_self ..) y (List.mem_cons_of_mem _ hy) hp hpy
        exact hnd.1 (List.mem_map.2 ⟨y, hy, heq.symm⟩)
      simp [hempty]

/-- Property 1b: if no landing of `(c, v)` has been reverted, `(c, v)` appears at most once in
`s.landings` (total count ≤ 1). -/
theorem version_lands_at_most_once_without_revert {mf : MergeFn} {req0 : List CheckName} {s : State}
    (hr : Reachable mf req0 s) (c : ChangeId) (v : VerSeq)
    (hnoRev : ∀ l ∈ s.landings, l.change = c → l.ver = v → l.commit ∉ s.reverted) :
    (s.landings.filter fun l => l.change == c && l.ver == v).length ≤ 1 := by
  have hinv := reachable_inv hr
  apply filter_len_le_one hinv.landings_commit_nodup
  intro l1 h1 l2 h2 hp1 hp2
  simp only [Bool.and_eq_true, beq_iff_eq] at hp1 hp2
  exact hinv.live_landings_unique l1 h1 l2 h2
    (hnoRev l1 h1 hp1.1 hp1.2) (hnoRev l2 h2 hp2.1 hp2.2)
    (hp1.1.trans hp2.1.symm) (hp1.2.trans hp2.2.symm)

/-- Property 1c: any candidate commit ever pointed to by `refChain` (even after a crash before
writing SQLite) is recorded in SQLite (`dbChain`, `outcomes`, and `landings`) after a single
`reconcile`. -/
theorem ref_cand_recorded_after_reconcile {mf : MergeFn} {req0 : List CheckName} {s : State}
    (hr : Reachable mf req0 s) {c : Commit} (hc : c ∈ s.refChain) (hisC : c.isCand = true) :
    let s' := reconcile mf s
    c ∈ s'.dbChain ∧
    (∃ o ∈ s'.outcomes, o.outcome = .landed c) ∧
    (∀ ch v, commitTrailer c = some (.land ch v) →
      ∃ l ∈ s'.landings, l.commit = c ∧ l.change = ch ∧ l.ver = v) := by
  intro s'
  have hinv := reachable_inv hr
  have hrec := reachable_dbCandsRecorded hr
  have hrec' := dbCandsRecorded_reconcile mf hinv hrec
  have hc_db : c ∈ s'.dbChain := by
    rcases hinv.ref_eq_or_cons with heq | ⟨c0, hcons⟩
    · simp only [s', reconcile_eq_of_eq mf heq]; rw [← heq]; exact hc
    · simp only [s', reconcile_cons mf hcons]
      have hm := passFuel_mono mf ((applyCommitToDb s c0).wanted.length + 1) (applyCommitToDb s c0)
      apply hm.db_sub
      have hdb0 : (applyCommitToDb s c0).dbChain = c0 :: s.dbChain := by
        unfold applyCommitToDb; cases commitTrailer c0 <;> rfl
      rw [hdb0, ← hcons]; exact hc
  exact ⟨hc_db, hrec' c hc_db hisC⟩

theorem recorded_stays_recorded {mf : MergeFn} {req0 : List CheckName} {s s' : State}
    (hr : Reachable mf req0 s) (hs : Steps mf s s') {c : Commit}
    (hc : c ∈ s.dbChain) (hisC : c.isCand = true) :
    c ∈ s'.dbChain ∧
    (∃ o ∈ s'.outcomes, o.outcome = .landed c) ∧
    (∀ ch v, commitTrailer c = some (.land ch v) →
      ∃ l ∈ s'.landings, l.commit = c ∧ l.change = ch ∧ l.ver = v) := by
  have hm := Steps_mono (reachable_inv hr) hs
  have hc' := hm.db_sub c hc
  exact ⟨hc', reachable_dbCandsRecorded (Steps.reachable hr hs) c hc' hisC⟩

/-! ## Property 2: at the moment of landing, all required checks pass, none fail, parent == main -/

/-- Exact landing precondition verified at the moment `passScan` moves `refMain` to `cand`. -/
def LandingChecksHold (sBefore : State) (e : Entry) (cand : Commit) : Prop :=
  e ∈ sBefore.wanted ∧
  e.cand = some { commit := cand, base := dbMain sBefore } ∧
  commitParent cand = some (dbMain sBefore) ∧
  ∀ by_ ∈ sBefore.required,
    (sBefore.verdicts by_ cand = some .pass ∨
      (entryVersion e.kind).bind (sBefore.verdicts by_) = some .pass) ∧
    sBefore.verdicts by_ cand ≠ some .fail ∧
    (entryVersion e.kind).bind (sBefore.verdicts by_) ≠ some .fail

/-- Property 2: whenever `passScan` lands a candidate `cand` (moving `refChain := cand :: dbChain`),
every required check said `pass` on `cand` or the entry's version, none said `fail` on either,
and `cand`'s parent is the current main (`dbMain sCrashed`). -/
theorem passScan_landing_sound (mf : MergeFn) :
    ∀ (rem keptRev : List Entry) (s : State),
      ScanInv s keptRev rem →
      ∀ sCr cand, passScan mf s keptRev rem = .landed sCr cand →
      ∃ e, LandingChecksHold sCr e cand
  | [], _, _, _, _, _, hres => by simp [passScan] at hres
  | e :: rest, keptRev, s, h, sCr, cand, hres => by
    have hs1 := scanInv_ensureCand (mf := mf) h
    dsimp only [passScan] at hres
    cases he1 : ensureCand mf s e with
    | ended ended v1 =>
      rw [he1] at hs1 hres; dsimp only at hres
      exact passScan_landing_sound mf rest keptRev _ hs1 sCr cand hres
    | ready e1 v1 =>
      rw [he1] at hs1 hres; dsimp only at hres
      obtain ⟨_, _, _, ⟨cand1, hcand1⟩, hsc1⟩ := hs1
      cases hff : firstFail s.required v1 e1 with
      | some by_ =>
        rw [hff] at hres; dsimp only at hres
        let endedHook : EndedEntry := {
          id := e1.id, kind := e1.kind, enqueuedAt := e1.enqueuedAt,
          mainAt := dbMain s, cand := e1.cand, outcome := .rejected (.hook by_)
        }
        have hv_sub : ∀ b x, delOptCandVerdicts v1 (e1.cand.map (·.commit)) b x ≠ none →
            v1 b x ≠ none ∧ e1.cand.map (·.commit) ≠ some x := by
          intro b x hv
          by_cases hx : e1.cand.map (·.commit) = some x
          · rw [hx] at hv; simp [delOptCandVerdicts, delCommitVerdicts] at hv
          · rw [delOptCandVerdicts_ne _ _ _ _ hx] at hv; exact ⟨hv, hx⟩
        have hv_other : ∀ b x, e1.cand.map (·.commit) ≠ some x →
            delOptCandVerdicts v1 (e1.cand.map (·.commit)) b x = v1 b x :=
          fun b x hx => delOptCandVerdicts_ne _ _ _ _ hx
        have hsc2 := scanInv_end_entry hsc1 endedHook rfl (by simp [endedHook]) (by simp [endedHook]) hv_sub hv_other
        exact passScan_landing_sound mf rest keptRev _ hsc2 sCr cand hres
      | none =>
        rw [hff] at hres; dsimp only at hres
        cases hap : allPass s.required v1 e1
        · rw [hap] at hres; simp only [Bool.false_eq_true, ite_false] at hres
          obtain ⟨hinv1, href1, hkept1⟩ := hsc1
          have hsc_next : ScanInv { s with verdicts := v1 } (e1 :: keptRev) rest := by
            have hw_eq : (e1 :: keptRev).reverse ++ rest = keptRev.reverse ++ e1 :: rest := by
              simp [List.reverse_cons, List.append_assoc]
            refine ⟨by dsimp only [ScanInv]; rw [hw_eq]; exact hinv1, href1, ?_⟩
            intro y hy
            simp only [List.mem_cons] at hy
            rcases hy with rfl | hy
            · exact ⟨⟨cand1, hcand1⟩, hff, hap⟩
            · simpa [hw_eq] using hkept1 y hy
          exact passScan_landing_sound mf rest (e1 :: keptRev) _ hsc_next sCr cand hres
        · rw [hap] at hres; simp only [ite_true, hcand1] at hres
          injection hres with hsCr hcandEq
          subst hsCr; subst hcandEq
          obtain ⟨hinv1, _, _⟩ := hsc1
          have he1_mem : e1 ∈ ({ s with verdicts := v1, wanted := keptRev.reverse ++ e1 :: rest } : State).wanted := by
            simp
          obtain ⟨hmk, _⟩ := hinv1.active_cand_wf e1 he1_mem _ hcand1
          dsimp only at hmk
          refine ⟨e1, by simp, hcand1, by rw [hmk, mkCand_parent]; rfl, ?_⟩
          intro by_ hby
          have hpass : entryEffVerdict v1 by_ e1 = some .pass :=
            beq_iff_eq.1 (List.all_eq_true.1 hap by_ hby)
          unfold entryEffVerdict effVerdict at hpass
          simp only [hcand1, Option.map_some, Option.bind_some] at hpass
          cases h1 : (v1 by_ cand1 == some .fail || (entryVersion e1.kind).bind (v1 by_) == some .fail)
          · rw [h1] at hpass; simp only [Bool.false_eq_true, ite_false] at hpass
            simp only [Bool.or_eq_false_iff, beq_eq_false_iff_ne] at h1
            cases h2 : (v1 by_ cand1 == some .pass || (entryVersion e1.kind).bind (v1 by_) == some .pass)
            · rw [h2] at hpass; simp only [Bool.false_eq_true, ite_false] at hpass
              split at hpass <;> cases hpass
            · simp only [Bool.or_eq_true, beq_iff_eq] at h2
              exact ⟨h2, h1.1, h1.2⟩
          · rw [h1] at hpass; simp at hpass

/-! ## Property 3: verdicts on unrelated commits do not affect whether an entry lands -/

/-- Property 3a: changing `verdicts` arbitrarily on all commits other than `e`'s candidate and
version leaves `firstFail`, `allPass`, and `computeActiveState` unchanged. -/
theorem unrelated_verdicts_irrelevant (req : List CheckName) (v1 v2 : Verdicts) (e : Entry)
    (hagree : ∀ by_ c, (e.cand.map (·.commit) = some c ∨ entryVersion e.kind = some c) →
      v1 by_ c = v2 by_ c) :
    firstFail req v1 e = firstFail req v2 e ∧
    allPass req v1 e = allPass req v2 e ∧
    computeActiveState req v1 e = computeActiveState req v2 e := by
  have heff : ∀ by_, entryEffVerdict v1 by_ e = entryEffVerdict v2 by_ e := by
    intro by_
    apply effVerdict_eq_of_eq
    · cases hc : e.cand with
      | none => rfl
      | some ec =>
        simp only [Option.map_some, Option.bind_some]
        exact hagree by_ ec.commit (Or.inl (by simp [hc]))
    · cases hv : entryVersion e.kind with
      | none => rfl
      | some vc =>
        simp only [Option.bind_some]
        exact hagree by_ vc (Or.inr hv)
  refine ⟨?_, ?_, ?_⟩
  · simp [firstFail, heff]
  · simp [allPass, heff]
  · simp [computeActiveState, heff]

/-- Property 3b: on a quiescent state, writing ANY verdict about a commit that is neither any
active entry's candidate nor any active entry's version triggers zero landings, rejections,
or queue changes. -/
theorem verdict_unrelated_no_landing (mf : MergeFn) {s : State} (hq : Quiescent s)
    (by_ : CheckName) (c : Commit) (dec : Option Decision) (hunused : isUsedCommit s c = false) :
    let s' := step mf s (.verdict by_ c dec)
    s'.refChain = s.refChain ∧ s'.dbChain = s.dbChain ∧
    s'.wanted = s.wanted ∧ s'.outcomes = s.outcomes ∧ s'.landings = s.landings := by
  have hrec : reconcile mf s = s := reconcile_eq_of_eq mf hq.1
  have hqMut : Quiescent (mutateVerdict by_ c dec s) := by
    unfold mutateVerdict
    split
    · refine ⟨hq.1, ?_⟩
      intro e he
      obtain ⟨⟨ce, hce⟩, hff, hap⟩ := hq.2 e he
      have hne_cand : e.cand.map (·.commit) ≠ some c := by
        intro hEq; apply Bool.false_ne_true (hunused.symm.trans ?_)
        exact List.any_eq_true.2 ⟨e, he, by simp [hEq]⟩
      have hne_ver : entryVersion e.kind ≠ some c := by
        intro hEq; apply Bool.false_ne_true (hunused.symm.trans ?_)
        exact List.any_eq_true.2 ⟨e, he, by simp [hEq]⟩
      have hagree : ∀ b x, (e.cand.map (·.commit) = some x ∨ entryVersion e.kind = some x) →
          setVerdict s.verdicts by_ c dec b x = s.verdicts b x := by
        intro b x hx
        have hxc : x ≠ c := by
          intro hEq; subst hEq
          rcases hx with hx | hx
          · exact hne_cand hx
          · exact hne_ver hx
        simp [setVerdict, hxc]
      obtain ⟨hff', hap', _⟩ := unrelated_verdicts_irrelevant s.required _ s.verdicts e hagree
      exact ⟨⟨ce, hce⟩, hff'.trans hff, hap'.trans hap⟩
    · exact hq
  dsimp only [step]
  rw [hrec, pass_of_quiescent mf hq, pass_of_quiescent mf hqMut]
  unfold mutateVerdict
  split <;> exact ⟨rfl, rfl, rfl, rfl, rfl⟩

/-! ## Property 4: one outcome per entry, immutable; a canceled entry never lands -/

/-- Property 4a: an entry id has at most one outcome in `s.outcomes`. -/
theorem outcome_unique {mf : MergeFn} {req0 : List CheckName} {s : State}
    (hr : Reachable mf req0 s) {o1 o2 : EndedEntry}
    (h1 : o1 ∈ s.outcomes) (h2 : o2 ∈ s.outcomes) (hid : o1.id = o2.id) : o1 = o2 := by
  have hnd := (reachable_inv hr).outcomes_ids_nodup
  generalize ho : s.outcomes = l at h1 h2 hnd
  clear ho hr
  induction l with
  | nil => cases h1
  | cons x xs ih =>
    simp only [List.map_cons, List.nodup_cons] at hnd
    simp only [List.mem_cons] at h1 h2
    rcases h1 with rfl | h1 <;> rcases h2 with rfl | h2
    · rfl
    · exfalso; exact hnd.1 (List.mem_map.2 ⟨o2, h2, hid.symm⟩)
    · exfalso; exact hnd.1 (List.mem_map.2 ⟨o1, h1, hid⟩)
    · exact ih h1 h2 hnd.2

/-- Property 4b: once an entry has an outcome `o ∈ s.outcomes`, that outcome remains forever
and no other outcome with the same `id` can ever appear. -/
theorem outcome_immutable {mf : MergeFn} {req0 : List CheckName} {s s' : State}
    (hr : Reachable mf req0 s) (hs : Steps mf s s') {o : EndedEntry} (ho : o ∈ s.outcomes) :
    o ∈ s'.outcomes ∧ ∀ o' ∈ s'.outcomes, o'.id = o.id → o' = o := by
  obtain ⟨suf, hsuf⟩ := (Steps_mono (reachable_inv hr) hs).outcomes_pfx
  have ho' : o ∈ s'.outcomes := by rw [hsuf]; exact List.mem_append_left _ ho
  exact ⟨ho', fun o' ho'm hid => outcome_unique (Steps.reachable hr hs) ho'm ho' hid⟩

/-- Property 4c: once an entry has outcome `.canceled` (answered "canceled"), in every future
state it stays `.canceled`, never re-enters `wanted`, and no candidate commit for it ever
appears on `refChain` (or `dbChain`). -/
theorem canceled_never_lands {mf : MergeFn} {req0 : List CheckName} {s s' : State}
    (hr : Reachable mf req0 s) (hs : Steps mf s s') {o : EndedEntry}
    (ho : o ∈ s.outcomes) (hcan : o.outcome = .canceled) :
    (∀ o' ∈ s'.outcomes, o'.id = o.id → o'.outcome = .canceled) ∧
    (∀ e ∈ s'.wanted, e.id ≠ o.id) ∧
    (∀ c ∈ s'.refChain, commitEntryId c ≠ some o.id) := by
  obtain ⟨ho', huniq⟩ := outcome_immutable hr hs ho
  have hinv' := reachable_inv (Steps.reachable hr hs)
  refine ⟨fun o' ho'm hid => by rw [huniq o' ho'm hid, hcan],
          fun e he => hinv'.wanted_outcomes_disjoint e he o ho',
          hinv'.canceled_not_on_ref o ho' hcan⟩

end QueueV3
