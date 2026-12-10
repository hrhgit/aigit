import AigitFormal.QueueV3.Mono

/-!
# QueueV3 recorded-candidates invariant (`DbCandsRecorded`)

Proves `reachable_dbCandsRecorded`: every candidate commit on `dbChain` in any reachable state
has its corresponding `.landed` outcome in `s.outcomes`, and if its trailer is `.land ch v`,
has its corresponding record in `s.landings`. Used by `Safety.lean` for Property 1.
-/

namespace QueueV3

def DbCandsRecorded (s : State) : Prop :=
  ∀ c ∈ s.dbChain, c.isCand = true →
    (∃ o ∈ s.outcomes, o.outcome = .landed c) ∧
    (∀ ch v, commitTrailer c = some (.land ch v) →
      ∃ l ∈ s.landings, l.commit = c ∧ l.change = ch ∧ l.ver = v)

private theorem dbCandsRecorded_applyCommitToDb {s : State} {c : Commit}
    (hinv : Inv s) (href : s.refChain = c :: s.dbChain) (hrec : DbCandsRecorded s) :
    DbCandsRecorded (applyCommitToDb s c) := by
  have hmono := applyCommitToDb_mono s c
  obtain ⟨_, hcand_or⟩ := hinv.ref_pending_valid c href
  intro x hx hisC
  have hdb_eq : (applyCommitToDb s c).dbChain = c :: s.dbChain := by
    unfold applyCommitToDb; cases commitTrailer c <;> rfl
  rw [hdb_eq, List.mem_cons] at hx
  rcases hx with rfl | hx_old
  · rcases hcand_or with hfalse | ⟨e, he_mem, htr, he_cand⟩
    · rw [hisC] at hfalse; cases hfalse
    · obtain ⟨pfx, sfx, hw⟩ := List.append_of_mem he_mem
      have hpfx : ∀ y ∈ pfx, y.kind ≠ e.kind := by
        intro y hy hyk
        have hy_mem : y ∈ s.wanted := by rw [hw]; simp [hy]
        have hid := hinv.unique_active_kind y hy_mem e he_mem hyk
        have hnd := hinv.wanted_ids_nodup
        rw [hw, List.map_append, List.map_cons, List.nodup_append] at hnd
        exact hnd.2.2 y.id (List.mem_map.2 ⟨y, hy, rfl⟩) e.id (by simp) hid
      have hpop : popEntryByKind e.kind s.wanted = (some e, pfx ++ sfx) := by
        rw [hw]; exact popEntryByKind_of_unique rfl hpfx
      refine ⟨?_, ?_⟩
      · refine ⟨{ id := e.id, kind := e.kind, enqueuedAt := e.enqueuedAt,
                  mainAt := dbMain s, cand := some { commit := x, base := dbMain s },
                  outcome := .landed x }, ?_, rfl⟩
        simp [applyCommitToDb, htr, hpop]
      · intro ch v htr'
        have hkeq : e.kind = .land ch v := by rw [htr] at htr'; injection htr'
        refine ⟨{ commit := x, change := ch, ver := v }, ?_, rfl, rfl, rfl⟩
        simp [applyCommitToDb, htr, hkeq]
  · obtain ⟨⟨o, ho, hoc⟩, hland⟩ := hrec x hx_old hisC
    obtain ⟨so, hso⟩ := hmono.outcomes_pfx
    obtain ⟨sl, hsl⟩ := hmono.landings_pfx
    refine ⟨⟨o, by rw [hso]; exact List.mem_append_left _ ho, hoc⟩, ?_⟩
    intro ch v htr
    obtain ⟨l, hl, h1, h2, h3⟩ := hland ch v htr
    exact ⟨l, by rw [hsl]; exact List.mem_append_left _ hl, h1, h2, h3⟩

private theorem dbCandsRecorded_of_same_db {s s' : State} (hrec : DbCandsRecorded s)
    (hdb : s'.dbChain = s.dbChain) (hmono : Mono s s') : DbCandsRecorded s' := by
  intro c hc hisC
  rw [hdb] at hc
  obtain ⟨⟨o, ho, hoc⟩, hland⟩ := hrec c hc hisC
  obtain ⟨so, hso⟩ := hmono.outcomes_pfx
  obtain ⟨sl, hsl⟩ := hmono.landings_pfx
  refine ⟨⟨o, by rw [hso]; exact List.mem_append_left _ ho, hoc⟩, ?_⟩
  intro ch v htr
  obtain ⟨l, hl, h1, h2, h3⟩ := hland ch v htr
  exact ⟨l, by rw [hsl]; exact List.mem_append_left _ hl, h1, h2, h3⟩

private theorem dbCandsRecorded_passFuel (mf : MergeFn) :
    ∀ fuel s, Inv s → s.refChain = s.dbChain → s.wanted.length < fuel →
      DbCandsRecorded s → DbCandsRecorded (passFuel mf fuel s)
  | 0, _, _, _, hlt, _ => by omega
  | fuel + 1, s, hinv, href, hlt, hrec => by
    have hsc : ScanInv s [] s.wanted := ⟨hinv, href, by simp⟩
    have hscan := passScan_inv mf s.wanted [] s hsc
    have hm := passScan_mono mf s.wanted [] s
    dsimp only [passFuel]
    cases hres : passScan mf s [] s.wanted with
    | done s' =>
      rw [hres] at hscan hm
      exact dbCandsRecorded_of_same_db hrec hscan.2.2.1 hm
    | landed sCr cand =>
      rw [hres] at hscan hm
      obtain ⟨hcr_inv, hcr_ref, hisC, hdb, _, _, _, _, hlen⟩ := hscan
      have hrecCr := dbCandsRecorded_of_same_db hrec hdb hm
      have hrecDb := dbCandsRecorded_applyCommitToDb hcr_inv hcr_ref hrecCr
      obtain ⟨hinv', href'⟩ := hcr_inv.applyCommitToDb_cons hcr_ref
      have hlen' := applyCommitToDb_wanted_lt hcr_inv hcr_ref hisC
      simp at hlen
      exact dbCandsRecorded_passFuel mf fuel _ hinv' href' (by omega) hrecDb

private theorem dbCandsRecorded_passCrashFuel (mf : MergeFn) :
    ∀ fuel idx s, Inv s → s.refChain = s.dbChain → s.wanted.length < fuel →
      DbCandsRecorded s → DbCandsRecorded (passCrashFuel mf fuel idx s)
  | 0, _, _, _, _, hlt, _ => by omega
  | fuel + 1, idx, s, hinv, href, hlt, hrec => by
    have hsc : ScanInv s [] s.wanted := ⟨hinv, href, by simp⟩
    have hscan := passScan_inv mf s.wanted [] s hsc
    have hm := passScan_mono mf s.wanted [] s
    dsimp only [passCrashFuel]
    cases hres : passScan mf s [] s.wanted with
    | done s' =>
      rw [hres] at hscan hm
      exact dbCandsRecorded_of_same_db hrec hscan.2.2.1 hm
    | landed sCr cand =>
      rw [hres] at hscan hm
      obtain ⟨hcr_inv, hcr_ref, hisC, hdb, _, _, _, _, hlen⟩ := hscan
      have hrecCr := dbCandsRecorded_of_same_db hrec hdb hm
      cases idx with
      | zero => exact hrecCr
      | succ k =>
        have hrecDb := dbCandsRecorded_applyCommitToDb hcr_inv hcr_ref hrecCr
        obtain ⟨hinv', href'⟩ := hcr_inv.applyCommitToDb_cons hcr_ref
        have hlen' := applyCommitToDb_wanted_lt hcr_inv hcr_ref hisC
        simp at hlen
        exact dbCandsRecorded_passCrashFuel mf fuel k _ hinv' href' (by omega) hrecDb

theorem dbCandsRecorded_reconcile (mf : MergeFn) {s : State} (hinv : Inv s)
    (hrec : DbCandsRecorded s) : DbCandsRecorded (reconcile mf s) := by
  rcases hinv.ref_eq_or_cons with heq | ⟨c, hcons⟩
  · rw [reconcile_eq_of_eq mf heq]; exact hrec
  · rw [reconcile_cons mf hcons]
    obtain ⟨hinv', href'⟩ := hinv.applyCommitToDb_cons hcons
    exact dbCandsRecorded_passFuel mf _ _ hinv' href' (Nat.lt_succ_self _)
      (dbCandsRecorded_applyCommitToDb hinv hcons hrec)

private theorem dbCandsRecorded_step (mf : MergeFn) {s : State} (hinv : Inv s)
    (hrec : DbCandsRecorded s) (act : Act) : DbCandsRecorded (step mf s act) := by
  cases act with
  | enqueue req at_ =>
    obtain ⟨h1, href1⟩ := reconcile_inv mf hinv
    have hr1 := dbCandsRecorded_reconcile mf hinv hrec
    obtain ⟨h2, hq2⟩ := pass_inv mf h1 href1
    have hr2 := dbCandsRecorded_passFuel mf _ _ h1 href1 (Nat.lt_succ_self _) hr1
    obtain ⟨h3, href3⟩ := mutateEnqueue_inv req at_ h2 hq2.1
    have hr3 := dbCandsRecorded_of_same_db hr2 (mutateEnqueue_unchanged_db req at_ _).1
      (mutateEnqueue_mono req at_ _)
    exact dbCandsRecorded_passFuel mf _ _ h3 href3 (Nat.lt_succ_self _) hr3
  | cancel id exp =>
    have hr1 := dbCandsRecorded_reconcile mf hinv hrec
    dsimp only [step]
    cases cancelById id exp (dbMain (reconcile mf s)) (reconcile mf s).verdicts (reconcile mf s).wanted with
    | mk o pair =>
      rcases pair with ⟨w', v'⟩
      cases o with
      | none => dsimp only; exact hr1
      | some en =>
        dsimp only
        exact dbCandsRecorded_of_same_db hr1 rfl
          ⟨fun _ h => h, ⟨[en], rfl⟩, ⟨[], by simp⟩, fun _ h => h, fun _ h => h⟩
  | cancelChange ch =>
    have hr1 := dbCandsRecorded_reconcile mf hinv hrec
    dsimp only [step]
    cases cancelByChange ch (dbMain (reconcile mf s)) (reconcile mf s).verdicts (reconcile mf s).wanted with
    | mk o pair =>
      rcases pair with ⟨w', v'⟩
      cases o with
      | none => dsimp only; exact hr1
      | some en =>
        dsimp only
        exact dbCandsRecorded_of_same_db hr1 rfl
          ⟨fun _ h => h, ⟨[en], rfl⟩, ⟨[], by simp⟩, fun _ h => h,
           fun _ h => appendUnique_mem.2 (Or.inl h)⟩
  | verdict by_ c dec =>
    obtain ⟨h1, href1⟩ := reconcile_inv mf hinv
    have hr1 := dbCandsRecorded_reconcile mf hinv hrec
    obtain ⟨h2, hq2⟩ := pass_inv mf h1 href1
    have hr2 := dbCandsRecorded_passFuel mf _ _ h1 href1 (Nat.lt_succ_self _) hr1
    obtain ⟨h3, href3⟩ := mutateVerdict_inv by_ c dec h2 hq2.1
    have hr3 := dbCandsRecorded_of_same_db hr2 (mutateVerdict_unchanged_db by_ c dec _).1
      (mutateVerdict_mono by_ c dec _)
    exact dbCandsRecorded_passFuel mf _ _ h3 href3 (Nat.lt_succ_self _) hr3
  | advance eid exp =>
    dsimp only [step]
    obtain ⟨h1, href1⟩ := reconcile_inv mf hinv
    have hr1 := dbCandsRecorded_reconcile mf hinv hrec
    have hgo : DbCandsRecorded (if hasExt (reconcile mf s).dbChain eid = true
        then pass mf (reconcile mf s)
        else pass mf { reconcile mf s with
          refChain := Commit.ext eid (dbMain (reconcile mf s)) :: (reconcile mf s).refChain,
          dbChain := Commit.ext eid (dbMain (reconcile mf s)) :: (reconcile mf s).dbChain }) := by
      cases hasExt (reconcile mf s).dbChain eid
      · simp only [Bool.false_eq_true, ite_false]
        have hrExt : DbCandsRecorded { reconcile mf s with
          refChain := Commit.ext eid (dbMain (reconcile mf s)) :: (reconcile mf s).refChain,
          dbChain := Commit.ext eid (dbMain (reconcile mf s)) :: (reconcile mf s).dbChain } := by
          intro x hx hisC
          simp only [List.mem_cons] at hx
          rcases hx with rfl | hx
          · simp [Commit.isCand] at hisC
          · exact hr1 x hx hisC
        obtain ⟨h2, href2⟩ := inv_ext_both h1 href1 eid
        exact dbCandsRecorded_passFuel mf _ _ h2 href2 (Nat.lt_succ_self _) hrExt
      · simp only [ite_true]
        exact dbCandsRecorded_passFuel mf _ _ h1 href1 (Nat.lt_succ_self _) hr1
    cases exp with
    | none => simpa using hgo
    | some m =>
      by_cases hm : m ∈ (reconcile mf s).dbChain
      · simpa [hm] using hgo
      · simp [hm]; exact hr1
  | setChecks _ => exact hrec
  | reconcile => exact dbCandsRecorded_reconcile mf hinv hrec

private theorem dbCandsRecorded_stepCrash (mf : MergeFn) {s : State} (hinv : Inv s)
    (hrec : DbCandsRecorded s) (act : Act) (cp : CrashPoint) :
    DbCandsRecorded (stepCrash mf s act cp) := by
  cases act with
  | enqueue req at_ =>
    cases cp with
    | passAt idx =>
      dsimp only [stepCrash]
      obtain ⟨h1, href1⟩ := reconcile_inv mf hinv
      have hr1 := dbCandsRecorded_reconcile mf hinv hrec
      obtain ⟨h2, hq2⟩ := pass_inv mf h1 href1
      have hr2 := dbCandsRecorded_passFuel mf _ _ h1 href1 (Nat.lt_succ_self _) hr1
      obtain ⟨h3, href3⟩ := mutateEnqueue_inv req at_ h2 hq2.1
      have hr3 := dbCandsRecorded_of_same_db hr2 (mutateEnqueue_unchanged_db req at_ _).1
        (mutateEnqueue_mono req at_ _)
      exact dbCandsRecorded_passCrashFuel mf _ idx _ h3 href3 (Nat.lt_succ_self _) hr3
    | passBeforeAt idx =>
      dsimp only [stepCrash]
      obtain ⟨h1, href1⟩ := reconcile_inv mf hinv
      exact dbCandsRecorded_passCrashFuel mf _ idx _ h1 href1 (Nat.lt_succ_self _)
        (dbCandsRecorded_reconcile mf hinv hrec)
    | advanceRef => dsimp only [stepCrash]; exact dbCandsRecorded_step mf hinv hrec _
  | verdict by_ c dec =>
    cases cp with
    | passAt idx =>
      dsimp only [stepCrash]
      obtain ⟨h1, href1⟩ := reconcile_inv mf hinv
      have hr1 := dbCandsRecorded_reconcile mf hinv hrec
      obtain ⟨h2, hq2⟩ := pass_inv mf h1 href1
      have hr2 := dbCandsRecorded_passFuel mf _ _ h1 href1 (Nat.lt_succ_self _) hr1
      obtain ⟨h3, href3⟩ := mutateVerdict_inv by_ c dec h2 hq2.1
      have hr3 := dbCandsRecorded_of_same_db hr2 (mutateVerdict_unchanged_db by_ c dec _).1
        (mutateVerdict_mono by_ c dec _)
      exact dbCandsRecorded_passCrashFuel mf _ idx _ h3 href3 (Nat.lt_succ_self _) hr3
    | passBeforeAt idx =>
      dsimp only [stepCrash]
      obtain ⟨h1, href1⟩ := reconcile_inv mf hinv
      exact dbCandsRecorded_passCrashFuel mf _ idx _ h1 href1 (Nat.lt_succ_self _)
        (dbCandsRecorded_reconcile mf hinv hrec)
    | advanceRef => dsimp only [stepCrash]; exact dbCandsRecorded_step mf hinv hrec _
  | advance eid exp =>
    cases cp with
    | passAt idx =>
      dsimp only [stepCrash]
      obtain ⟨h1, href1⟩ := reconcile_inv mf hinv
      have hr1 := dbCandsRecorded_reconcile mf hinv hrec
      have hgo : DbCandsRecorded (if hasExt (reconcile mf s).dbChain eid = true
          then passCrash mf idx (reconcile mf s)
          else passCrash mf idx { reconcile mf s with
            refChain := Commit.ext eid (dbMain (reconcile mf s)) :: (reconcile mf s).refChain,
            dbChain := Commit.ext eid (dbMain (reconcile mf s)) :: (reconcile mf s).dbChain }) := by
        cases hasExt (reconcile mf s).dbChain eid
        · simp only [Bool.false_eq_true, ite_false]
          have hrExt : DbCandsRecorded { reconcile mf s with
            refChain := Commit.ext eid (dbMain (reconcile mf s)) :: (reconcile mf s).refChain,
            dbChain := Commit.ext eid (dbMain (reconcile mf s)) :: (reconcile mf s).dbChain } := by
            intro x hx hisC
            simp only [List.mem_cons] at hx
            rcases hx with rfl | hx
            · simp [Commit.isCand] at hisC
            · exact hr1 x hx hisC
          obtain ⟨h2, href2⟩ := inv_ext_both h1 href1 eid
          exact dbCandsRecorded_passCrashFuel mf _ idx _ h2 href2 (Nat.lt_succ_self _) hrExt
        · simp only [ite_true]
          exact dbCandsRecorded_passCrashFuel mf _ idx _ h1 href1 (Nat.lt_succ_self _) hr1
      cases exp with
      | none => simpa using hgo
      | some m =>
        by_cases hm : m ∈ (reconcile mf s).dbChain
        · simpa [hm] using hgo
        · simp [hm]; exact hr1
    | passBeforeAt _ => dsimp only [stepCrash]; exact dbCandsRecorded_step mf hinv hrec _
    | advanceRef =>
      dsimp only [stepCrash]
      obtain ⟨h1, href1⟩ := reconcile_inv mf hinv
      have hr1 := dbCandsRecorded_reconcile mf hinv hrec
      have hgo : DbCandsRecorded (if hasExt (reconcile mf s).dbChain eid = true
          then pass mf (reconcile mf s)
          else { reconcile mf s with
            refChain := Commit.ext eid (dbMain (reconcile mf s)) :: (reconcile mf s).refChain }) := by
        cases hasExt (reconcile mf s).dbChain eid
        · simp only [Bool.false_eq_true, ite_false]; exact hr1
        · simp only [ite_true]
          exact dbCandsRecorded_passFuel mf _ _ h1 href1 (Nat.lt_succ_self _) hr1
      cases exp with
      | none => simpa using hgo
      | some m =>
        by_cases hm : m ∈ (reconcile mf s).dbChain
        · simpa [hm] using hgo
        · simp [hm]; exact hr1
  | cancel _ _ => cases cp <;> (dsimp only [stepCrash]; exact dbCandsRecorded_step mf hinv hrec _)
  | cancelChange _ => cases cp <;> (dsimp only [stepCrash]; exact dbCandsRecorded_step mf hinv hrec _)
  | setChecks _ => cases cp <;> (dsimp only [stepCrash]; exact dbCandsRecorded_step mf hinv hrec _)
  | reconcile => cases cp <;> (dsimp only [stepCrash]; exact dbCandsRecorded_step mf hinv hrec _)

theorem reachable_dbCandsRecorded {mf : MergeFn} {req0 : List CheckName} {s : State}
    (hr : Reachable mf req0 s) : DbCandsRecorded s := by
  induction hr with
  | init => intro c hc hisC; simp [initState] at hc; subst hc; simp [Commit.isCand] at hisC
  | step hr0 hst ih =>
    cases hst with
    | normal act => exact dbCandsRecorded_step mf (reachable_inv hr0) ih act
    | crash act cp => exact dbCandsRecorded_stepCrash mf (reachable_inv hr0) ih act cp

end QueueV3
