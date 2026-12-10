import AigitFormal.QueueV3.InvStep

/-!
# QueueV3 multi-step closure (`Steps`), monotonicity (`Mono`), and `DbCandsRecorded`

Proves that `dbChain`, `outcomes`, `landings`, and `reverted` grow monotonically across every
`Step` (normal or crash), and that every candidate commit already on `dbChain` has a matching
`.landed` entry in `outcomes` and (for `land` trailers) a `LandingRec` in `landings`.
-/

namespace QueueV3

/-- Reflexive-transitive closure of `Step`. -/
inductive Steps (mf : MergeFn) : State → State → Prop where
  | refl (s : State) : Steps mf s s
  | tail {s1 s2 s3 : State} : Steps mf s1 s2 → Step mf s2 s3 → Steps mf s1 s3

theorem Steps.inv {mf : MergeFn} {s s' : State} (h : Inv s) (hs : Steps mf s s') : Inv s' := by
  induction hs with
  | refl => exact h
  | tail _ hst ih => exact Step_inv ih hst

theorem Steps.reachable {mf : MergeFn} {req0 : List CheckName} {s s' : State}
    (hr : Reachable mf req0 s) (hs : Steps mf s s') : Reachable mf req0 s' := by
  induction hs with
  | refl => exact hr
  | tail _ hst ih => exact Reachable.step ih hst

/-- Monotonicity predicate between two states: `dbChain` only grows at the head, while
`outcomes`, `landings`, and `reverted` only grow at the tail. -/
structure Mono (s s' : State) : Prop where
  db_sub       : ∀ c ∈ s.dbChain, c ∈ s'.dbChain
  outcomes_pfx : ∃ suf, s'.outcomes = s.outcomes ++ suf
  landings_pfx : ∃ suf, s'.landings = s.landings ++ suf
  reverted_sub : ∀ c ∈ s.reverted, c ∈ s'.reverted
  closed_sub   : ∀ ch ∈ s.closed, ch ∈ s'.closed

theorem Mono.refl (s : State) : Mono s s :=
  ⟨fun _ h => h, ⟨[], by simp⟩, ⟨[], by simp⟩, fun _ h => h, fun _ h => h⟩

theorem Mono.of_eq {s s' : State} (hdb : s'.dbChain = s.dbChain)
    (ho : s'.outcomes = s.outcomes) (hl : s'.landings = s.landings)
    (hr : s'.reverted = s.reverted) (hc : s'.closed = s.closed) : Mono s s' :=
  ⟨fun _ h => hdb ▸ h, ⟨[], by simp [ho]⟩, ⟨[], by simp [hl]⟩, fun _ h => hr ▸ h, fun _ h => hc ▸ h⟩

theorem Mono.trans {s1 s2 s3 : State} (h1 : Mono s1 s2) (h2 : Mono s2 s3) : Mono s1 s3 where
  db_sub := fun c hc => h2.db_sub c (h1.db_sub c hc)
  outcomes_pfx := by
    obtain ⟨a, ha⟩ := h1.outcomes_pfx
    obtain ⟨b, hb⟩ := h2.outcomes_pfx
    exact ⟨a ++ b, by rw [hb, ha, List.append_assoc]⟩
  landings_pfx := by
    obtain ⟨a, ha⟩ := h1.landings_pfx
    obtain ⟨b, hb⟩ := h2.landings_pfx
    exact ⟨a ++ b, by rw [hb, ha, List.append_assoc]⟩
  reverted_sub := fun c hc => h2.reverted_sub c (h1.reverted_sub c hc)
  closed_sub := fun ch hch => h2.closed_sub ch (h1.closed_sub ch hch)

theorem applyCommitToDb_mono (s : State) (c : Commit) : Mono s (applyCommitToDb s c) := by
  unfold applyCommitToDb
  cases htr : commitTrailer c with
  | none =>
    exact ⟨fun x hx => List.mem_cons_of_mem _ hx, ⟨[], by simp⟩, ⟨[], by simp⟩,
           fun _ h => h, fun _ h => h⟩
  | some k =>
    refine ⟨fun x hx => List.mem_cons_of_mem _ hx, ?_, ?_, ?_, fun _ h => h⟩
    · cases hpop : popEntryByKind k s.wanted with
      | mk o w' =>
        cases o with
        | none => exact ⟨[], by simp [hpop]⟩
        | some e => refine ⟨[{ id := e.id, kind := e.kind, enqueuedAt := e.enqueuedAt,
                               mainAt := dbMain s, cand := some { commit := c, base := dbMain s },
                               outcome := .landed c }], by simp [hpop]⟩
    · cases k with
      | land ch v => exact ⟨[{ commit := c, change := ch, ver := v }], rfl⟩
      | revert _ => exact ⟨[], by simp⟩
      | rollback _ _ => exact ⟨[], by simp⟩
    · intro x hx
      cases k with
      | land _ _ => exact hx
      | revert l => exact appendUnique_mem.2 (Or.inl hx)
      | rollback to up => exact appendUniqueAll_mem.2 (Or.inl hx)

theorem passScan_mono (mf : MergeFn) :
    ∀ (rem keptRev : List Entry) (s : State),
      match passScan mf s keptRev rem with
      | .done s'      => Mono s s'
      | .landed sCr _ => Mono s sCr
  | [], _, s => by
    simp only [passScan]
    exact Mono.of_eq rfl rfl rfl rfl rfl
  | e :: rest, keptRev, s => by
    dsimp only [passScan]
    cases ensureCand mf s e with
    | ended ended v1 =>
      dsimp only
      have hm1 : Mono s { s with verdicts := v1, outcomes := s.outcomes ++ [ended] } :=
        ⟨fun _ h => h, ⟨[ended], rfl⟩, ⟨[], by simp⟩, fun _ h => h, fun _ h => h⟩
      have ih := passScan_mono mf rest keptRev { s with verdicts := v1, outcomes := s.outcomes ++ [ended] }
      cases hres : passScan mf { s with verdicts := v1, outcomes := s.outcomes ++ [ended] } keptRev rest <;>
        (rw [hres] at ih; dsimp only; exact hm1.trans ih)
    | ready e1 v1 =>
      dsimp only
      cases firstFail s.required v1 e1 with
      | some by_ =>
        dsimp only
        let endedHook : EndedEntry := {
          id := e1.id, kind := e1.kind, enqueuedAt := e1.enqueuedAt,
          mainAt := dbMain s, cand := e1.cand, outcome := .rejected (.hook by_)
        }
        let s2 : State := { s with
          verdicts := delOptCandVerdicts v1 (e1.cand.map Candidate.commit),
          outcomes := s.outcomes ++ [endedHook] }
        have hm1 : Mono s s2 :=
          ⟨fun _ h => h, ⟨[endedHook], rfl⟩, ⟨[], by simp [s2]⟩, fun _ h => h, fun _ h => h⟩
        have ih := passScan_mono mf rest keptRev s2
        cases hres : passScan mf s2 keptRev rest <;> (rw [hres] at ih; exact hm1.trans ih)
      | none =>
        dsimp only
        cases allPass s.required v1 e1
        · simp only [Bool.false_eq_true, ite_false]
          have hm1 : Mono s { s with verdicts := v1 } := Mono.of_eq rfl rfl rfl rfl rfl
          have ih := passScan_mono mf rest (e1 :: keptRev) { s with verdicts := v1 }
          cases hres : passScan mf { s with verdicts := v1 } (e1 :: keptRev) rest <;>
            (rw [hres] at ih; dsimp only; exact hm1.trans ih)
        · simp only [↓reduceIte]
          cases e1.cand with
          | none =>
            dsimp only
            have hm1 : Mono s { s with verdicts := v1 } := Mono.of_eq rfl rfl rfl rfl rfl
            have ih := passScan_mono mf rest (e1 :: keptRev) { s with verdicts := v1 }
            cases hres : passScan mf { s with verdicts := v1 } (e1 :: keptRev) rest <;>
              (rw [hres] at ih; dsimp only; exact hm1.trans ih)
          | some ec =>
            dsimp only
            exact Mono.of_eq rfl rfl rfl rfl rfl

theorem passFuel_mono (mf : MergeFn) : ∀ fuel s, Mono s (passFuel mf fuel s)
  | 0, s => Mono.refl s
  | fuel + 1, s => by
    dsimp only [passFuel]
    have hsc := passScan_mono mf s.wanted [] s
    cases hres : passScan mf s [] s.wanted with
    | done s' => rw [hres] at hsc; exact hsc
    | landed sCr cand =>
      rw [hres] at hsc
      exact (hsc.trans (applyCommitToDb_mono sCr cand)).trans (passFuel_mono mf fuel _)

theorem passCrashFuel_mono (mf : MergeFn) : ∀ fuel idx s, Mono s (passCrashFuel mf fuel idx s)
  | 0, _, s => Mono.refl s
  | fuel + 1, idx, s => by
    dsimp only [passCrashFuel]
    have hsc := passScan_mono mf s.wanted [] s
    cases hres : passScan mf s [] s.wanted with
    | done s' => rw [hres] at hsc; exact hsc
    | landed sCr cand =>
      rw [hres] at hsc
      cases idx with
      | zero => exact hsc
      | succ k =>
        exact (hsc.trans (applyCommitToDb_mono sCr cand)).trans (passCrashFuel_mono mf fuel k _)

theorem reconcile_mono (mf : MergeFn) {s : State} (h : Inv s) : Mono s (reconcile mf s) := by
  rcases h.ref_eq_or_cons with heq | ⟨c, hcons⟩
  · rw [reconcile_eq_of_eq mf heq]; exact Mono.refl s
  · rw [reconcile_cons mf hcons]
    exact (applyCommitToDb_mono s c).trans (passFuel_mono mf _ _)

theorem mutateEnqueue_unchanged_db (req : EnqReq) (at_ : Nat) (s : State) :
    (mutateEnqueue req at_ s).dbChain = s.dbChain ∧
    (mutateEnqueue req at_ s).outcomes = s.outcomes ∧
    (mutateEnqueue req at_ s).landings = s.landings ∧
    (mutateEnqueue req at_ s).reverted = s.reverted ∧
    (mutateEnqueue req at_ s).closed = s.closed := by
  unfold mutateEnqueue
  cases req with
  | land c v =>
    dsimp only
    split
    · exact ⟨rfl, rfl, rfl, rfl, rfl⟩
    · split
      · exact ⟨rfl, rfl, rfl, rfl, rfl⟩
      · split
        · exact ⟨rfl, rfl, rfl, rfl, rfl⟩
        · split
          · exact ⟨rfl, rfl, rfl, rfl, rfl⟩
          · cases replaceInPlace c v s.verdicts s.wanted with
            | mk b pair =>
              rcases pair with ⟨w', v'⟩
              cases b
              · simp only [Bool.false_eq_true, ite_false]
                split <;> exact ⟨rfl, rfl, rfl, rfl, rfl⟩
              · simp only [↓reduceIte]; exact ⟨trivial, trivial, trivial, trivial, trivial⟩
  | revert l =>
    dsimp only
    split
    · exact ⟨rfl, rfl, rfl, rfl, rfl⟩
    · split
      · exact ⟨rfl, rfl, rfl, rfl, rfl⟩
      · split <;> exact ⟨rfl, rfl, rfl, rfl, rfl⟩
  | rollback to up =>
    dsimp only
    split
    · exact ⟨rfl, rfl, rfl, rfl, rfl⟩
    · split
      · exact ⟨rfl, rfl, rfl, rfl, rfl⟩
      · split
        · exact ⟨rfl, rfl, rfl, rfl, rfl⟩
        · split <;> exact ⟨rfl, rfl, rfl, rfl, rfl⟩

theorem mutateEnqueue_mono (req : EnqReq) (at_ : Nat) (s : State) :
    Mono s (mutateEnqueue req at_ s) := by
  obtain ⟨h1, h2, h3, h4, h5⟩ := mutateEnqueue_unchanged_db req at_ s
  exact Mono.of_eq h1 h2 h3 h4 h5

theorem mutateVerdict_unchanged_db (by_ : CheckName) (c : Commit) (dec : Option Decision) (s : State) :
    (mutateVerdict by_ c dec s).dbChain = s.dbChain ∧
    (mutateVerdict by_ c dec s).outcomes = s.outcomes ∧
    (mutateVerdict by_ c dec s).landings = s.landings ∧
    (mutateVerdict by_ c dec s).reverted = s.reverted ∧
    (mutateVerdict by_ c dec s).closed = s.closed := by
  unfold mutateVerdict
  split <;> exact ⟨rfl, rfl, rfl, rfl, rfl⟩

theorem mutateVerdict_mono (by_ : CheckName) (c : Commit) (dec : Option Decision) (s : State) :
    Mono s (mutateVerdict by_ c dec s) := by
  obtain ⟨h1, h2, h3, h4, h5⟩ := mutateVerdict_unchanged_db by_ c dec s
  exact Mono.of_eq h1 h2 h3 h4 h5

theorem step_mono (mf : MergeFn) {s : State} (h : Inv s) (act : Act) : Mono s (step mf s act) := by
  cases act with
  | enqueue req at_ =>
    exact ((reconcile_mono mf h).trans (passFuel_mono mf _ _)).trans
      ((mutateEnqueue_mono req at_ _).trans (passFuel_mono mf _ _))
  | cancel id exp =>
    dsimp only [step]
    have hm1 := reconcile_mono mf h
    cases cancelById id exp (dbMain (reconcile mf s)) (reconcile mf s).verdicts (reconcile mf s).wanted with
    | mk o pair =>
      rcases pair with ⟨w', v'⟩
      cases o with
      | none => exact hm1
      | some en =>
        exact hm1.trans ⟨fun _ h => h, ⟨[en], rfl⟩, ⟨[], by simp⟩, fun _ h => h, fun _ h => h⟩
  | cancelChange ch =>
    dsimp only [step]
    have hm1 := reconcile_mono mf h
    cases cancelByChange ch (dbMain (reconcile mf s)) (reconcile mf s).verdicts (reconcile mf s).wanted with
    | mk o pair =>
      rcases pair with ⟨w', v'⟩
      cases o with
      | none =>
        exact hm1.trans ⟨fun _ h => h, ⟨[], by simp⟩, ⟨[], by simp⟩, fun _ h => h,
                         fun _ h => appendUnique_mem.2 (Or.inl h)⟩
      | some en =>
        exact hm1.trans ⟨fun _ h => h, ⟨[en], rfl⟩, ⟨[], by simp⟩, fun _ h => h,
                         fun _ h => appendUnique_mem.2 (Or.inl h)⟩
  | verdict by_ c dec =>
    exact ((reconcile_mono mf h).trans (passFuel_mono mf _ _)).trans
      ((mutateVerdict_mono by_ c dec _).trans (passFuel_mono mf _ _))
  | advance eid exp =>
    dsimp only [step]
    have hm1 := reconcile_mono mf h
    have hgo : Mono (reconcile mf s) (if hasExt (reconcile mf s).dbChain eid = true
        then pass mf (reconcile mf s)
        else pass mf { reconcile mf s with
          refChain := Commit.ext eid (dbMain (reconcile mf s)) :: (reconcile mf s).refChain,
          dbChain := Commit.ext eid (dbMain (reconcile mf s)) :: (reconcile mf s).dbChain }) := by
      cases hasExt (reconcile mf s).dbChain eid
      · simp only [Bool.false_eq_true, ite_false]
        have hm2 : Mono (reconcile mf s) { reconcile mf s with
          refChain := Commit.ext eid (dbMain (reconcile mf s)) :: (reconcile mf s).refChain,
          dbChain := Commit.ext eid (dbMain (reconcile mf s)) :: (reconcile mf s).dbChain } :=
          ⟨fun _ hx => List.mem_cons_of_mem _ hx, ⟨[], by simp⟩, ⟨[], by simp⟩,
           fun _ hx => hx, fun _ hx => hx⟩
        exact hm2.trans (passFuel_mono mf _ _)
      · simp only [ite_true]; exact passFuel_mono mf _ _
    cases exp with
    | none => simpa using hm1.trans hgo
    | some m =>
      by_cases hm : m ∈ (reconcile mf s).dbChain
      · simpa [hm] using hm1.trans hgo
      · simp [hm]; exact hm1
  | setChecks req => exact Mono.of_eq rfl rfl rfl rfl rfl
  | reconcile => exact reconcile_mono mf h

theorem stepCrash_mono (mf : MergeFn) {s : State} (h : Inv s) (act : Act) (cp : CrashPoint) :
    Mono s (stepCrash mf s act cp) := by
  cases act with
  | enqueue req at_ =>
    cases cp with
    | passAt idx =>
      dsimp only [stepCrash]
      exact ((reconcile_mono mf h).trans (passFuel_mono mf _ _)).trans
        ((mutateEnqueue_mono req at_ _).trans (passCrashFuel_mono mf _ idx _))
    | passBeforeAt idx =>
      dsimp only [stepCrash]
      exact (reconcile_mono mf h).trans (passCrashFuel_mono mf _ idx _)
    | advanceRef => dsimp only [stepCrash]; exact step_mono mf h _
  | verdict by_ c dec =>
    cases cp with
    | passAt idx =>
      dsimp only [stepCrash]
      exact ((reconcile_mono mf h).trans (passFuel_mono mf _ _)).trans
        ((mutateVerdict_mono by_ c dec _).trans (passCrashFuel_mono mf _ idx _))
    | passBeforeAt idx =>
      dsimp only [stepCrash]
      exact (reconcile_mono mf h).trans (passCrashFuel_mono mf _ idx _)
    | advanceRef => dsimp only [stepCrash]; exact step_mono mf h _
  | advance eid exp =>
    cases cp with
    | passAt idx =>
      dsimp only [stepCrash]
      have hm1 := reconcile_mono mf h
      have hgo : Mono (reconcile mf s) (if hasExt (reconcile mf s).dbChain eid = true
          then passCrash mf idx (reconcile mf s)
          else passCrash mf idx { reconcile mf s with
            refChain := Commit.ext eid (dbMain (reconcile mf s)) :: (reconcile mf s).refChain,
            dbChain := Commit.ext eid (dbMain (reconcile mf s)) :: (reconcile mf s).dbChain }) := by
        cases hasExt (reconcile mf s).dbChain eid
        · simp only [Bool.false_eq_true, ite_false]
          have hm2 : Mono (reconcile mf s) { reconcile mf s with
            refChain := Commit.ext eid (dbMain (reconcile mf s)) :: (reconcile mf s).refChain,
            dbChain := Commit.ext eid (dbMain (reconcile mf s)) :: (reconcile mf s).dbChain } :=
            ⟨fun _ hx => List.mem_cons_of_mem _ hx, ⟨[], by simp⟩, ⟨[], by simp⟩,
             fun _ hx => hx, fun _ hx => hx⟩
          exact hm2.trans (passCrashFuel_mono mf _ idx _)
        · simp only [ite_true]; exact passCrashFuel_mono mf _ idx _
      cases exp with
      | none => simpa using hm1.trans hgo
      | some m =>
        by_cases hm : m ∈ (reconcile mf s).dbChain
        · simpa [hm] using hm1.trans hgo
        · simp [hm]; exact hm1
    | passBeforeAt _ => dsimp only [stepCrash]; exact step_mono mf h _
    | advanceRef =>
      dsimp only [stepCrash]
      have hm1 := reconcile_mono mf h
      have hgo : Mono (reconcile mf s) (if hasExt (reconcile mf s).dbChain eid = true
          then pass mf (reconcile mf s)
          else { reconcile mf s with
            refChain := Commit.ext eid (dbMain (reconcile mf s)) :: (reconcile mf s).refChain }) := by
        cases hasExt (reconcile mf s).dbChain eid
        · simp only [Bool.false_eq_true, ite_false]; exact Mono.of_eq rfl rfl rfl rfl rfl
        · simp only [ite_true]; exact passFuel_mono mf _ _
      cases exp with
      | none => simpa using hm1.trans hgo
      | some m =>
        by_cases hm : m ∈ (reconcile mf s).dbChain
        · simpa [hm] using hm1.trans hgo
        · simp [hm]; exact hm1
  | cancel _ _ => cases cp <;> (dsimp only [stepCrash]; exact step_mono mf h _)
  | cancelChange _ => cases cp <;> (dsimp only [stepCrash]; exact step_mono mf h _)
  | setChecks _ => cases cp <;> (dsimp only [stepCrash]; exact step_mono mf h _)
  | reconcile => cases cp <;> (dsimp only [stepCrash]; exact step_mono mf h _)

theorem Step_mono {mf : MergeFn} {s s' : State} (h : Inv s) (hst : Step mf s s') : Mono s s' := by
  cases hst with
  | normal act => exact step_mono mf h act
  | crash act cp => exact stepCrash_mono mf h act cp

theorem Steps_mono {mf : MergeFn} {s s' : State} (h : Inv s) (hs : Steps mf s s') : Mono s s' := by
  induction hs with
  | refl => exact Mono.refl s
  | tail hpre hst ih => exact ih.trans (Step_mono (Steps.inv h hpre) hst)

end QueueV3
