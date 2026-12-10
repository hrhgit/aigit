import AigitFormal.QueueV3.InvPass

/-!
# QueueV3 counterexamples (Property 7)

Executable counterexamples (proved by induction and `decide`):
1. `candidate_verdict_starves`: when `required = ["ci"]`, the check always speaks on the
   candidate commit, and external `advance` keeps moving `main` ahead of the verdict, entry #1
   can starve forever (proved for ALL `n : Nat`, plus concrete rounds).
2. `version_verdict_lands_after_advance`: in the exact same scenario after `n` rounds of
   external `advance`, switching the check to speak `pass` on the version commit (`Commit.ver 1 1`)
   lands entry #1 on the very next pass.
3. `behind_lands_first`: when `[#1, #2]` are both waiting for `"ci"` and `"ci"` approves `#2`
   first, `#2` lands ahead of `#1` while `#1` remains queued (explicitly permitted by the rules).
-/

namespace QueueV3

/-- A merge function where every merge succeeds cleanly. -/
def mfAllOk : MergeFn := fun _ _ => .ok

/-! ## 1. Candidate-only verdicts starve under continuous external `advance` -/

/-- Starting state: `required = ["ci"]`, entry #1 (`land 1 1`) enqueued at `t = 0`. -/
def starveInit : State :=
  step mfAllOk (initState ["ci"]) (.enqueue (.land 1 1) 0)

/-- The `n`-th external main chain: `[ext n (...), ..., ext 1 init, init]`. -/
def extChain : Nat → List Commit
  | 0     => [.init]
  | n + 1 => Commit.ext (n + 1) (chainHead (extChain n)) :: extChain n

/-- The main commit after `n` external advances. -/
def extMain (n : Nat) : Commit := chainHead (extChain n)

/-- Entry #1 rebuilt against `extMain n`. -/
def starveEntry (n : Nat) : Entry :=
  { id := 1, kind := .land 1 1, enqueuedAt := 0,
    cand := some { commit := mkCand (extMain n) 1 (.land 1 1), base := extMain n } }

/-- Expected state after `n` starvation rounds. -/
def starveState (n : Nat) : State :=
  { refChain := extChain n
    dbChain  := extChain n
    wanted   := [starveEntry n]
    verdicts := emptyVerdicts
    required := ["ci"]
    outcomes := []
    landings := []
    reverted := []
    nextId   := 2 }

/-- One round of the starvation adversary: external `advance (n + 1)` moves main (invalidating
the candidate from round `n`), then `"ci"` posts `pass` on that now-stale candidate. -/
def starveRound (n : Nat) (s : State) : State :=
  let staleCand := mkCand (extMain n) 1 (.land 1 1)
  let s1 := step mfAllOk s (.advance (n + 1) none)
  step mfAllOk s1 (.verdict "ci" staleCand (some .pass))

/-- Run `n` rounds of the starvation adversary from `starveInit`. -/
def starveRun : Nat → State
  | 0     => starveInit
  | n + 1 => starveRound n (starveRun n)

private theorem hasExt_extChain_false : ∀ n m, n < m → hasExt (extChain n) m = false
  | 0, _, _ => rfl
  | n + 1, m, hlt => by
    simp only [extChain, hasExt, List.any_cons, Bool.or_eq_false_iff]
    exact ⟨beq_false_of_ne (Nat.ne_of_lt hlt), hasExt_extChain_false n m (Nat.lt_of_succ_lt hlt)⟩

private theorem extMain_depth : ∀ n, commitDepth (extMain n) = n
  | 0 => rfl
  | n + 1 => by
    change commitDepth (Commit.ext (n + 1) (extMain n)) = n + 1
    simp only [commitDepth, extMain_depth n]

private theorem extChain_not_mem_cand (c : Commit) (hc : c.isCand = true) :
    ∀ n, c ∉ extChain n
  | 0 => by
    simp only [extChain, List.mem_singleton]
    intro h; rw [h] at hc; simp [Commit.isCand] at hc
  | n + 1 => by
    simp only [extChain, List.mem_cons]
    intro h
    rcases h with rfl | htl
    · simp [Commit.isCand] at hc
    · exact extChain_not_mem_cand c hc n htl

private theorem starveInit_eq : starveInit = starveState 0 := by
  simp [starveInit, starveState, starveEntry, extChain, extMain, initState, step,
    reconcile, pendingRefCommits, pass, passFuel, passScan,
    mutateEnqueue, isLiveLanded, liveLandings, hasNewerActiveOrLive, replaceInPlace,
    hasMatchingEnded, ensureCand, buildNewCand, isAlreadyReverted, mfAllOk,
    firstFail, allPass, entryEffVerdict, effVerdict, emptyVerdicts, dbMain, chainHead,
    mkCand, entryVersion]

private theorem delCommitVerdicts_empty (c : Commit) :
    delCommitVerdicts emptyVerdicts c = emptyVerdicts := by
  funext b x; unfold delCommitVerdicts emptyVerdicts; split <;> rfl

private theorem starve_pass_quiescent (n : Nat) : pass mfAllOk (starveState n) = starveState n := by
  unfold pass passFuel
  simp [starveState, passScan, ensureCand, starveEntry, dbMain, extMain, firstFail, allPass,
    entryEffVerdict, effVerdict, emptyVerdicts, entryVersion]

private theorem starveRound_step (n : Nat) :
    starveRound n (starveState n) = starveState (n + 1) := by
  have hhe : hasExt (extChain n) (n + 1) = false :=
    hasExt_extChain_false n (n + 1) (Nat.lt_succ_self n)
  have hbaseNe : (extMain n == extMain (n + 1)) = false := by
    apply beq_false_of_ne
    intro hEq
    have := congrArg commitDepth hEq
    rw [extMain_depth n, extMain_depth (n + 1)] at this
    omega
  have hcandNe : (mkCand (extMain (n + 1)) 1 (.land 1 1) == mkCand (extMain n) 1 (.land 1 1)) = false := by
    apply beq_false_of_ne
    intro hEq
    have h1 := (mkCand_inj hEq).1
    have h2 := congrArg commitDepth h1
    rw [extMain_depth (n + 1), extMain_depth n] at h2
    omega
  have hnotIn : (extChain (n + 1)).contains (mkCand (extMain n) 1 (.land 1 1)) = false := by
    cases h0 : (extChain (n + 1)).contains (mkCand (extMain n) 1 (.land 1 1))
    · rfl
    · exact absurd (List.contains_iff_mem.1 h0)
        (extChain_not_mem_cand _ (mkCand_isCand _ _ _) (n + 1))
  have hrecN : reconcile mfAllOk (starveState n) = starveState n :=
    reconcile_eq_of_eq mfAllOk rfl
  have hstep1 : step mfAllOk (starveState n) (.advance (n + 1) none) = starveState (n + 1) := by
    dsimp only [step]
    rw [hrecN]
    simp only [Bool.not_true, Bool.false_eq_true, ite_false]
    change (if hasExt (extChain n) (n + 1) = true then pass mfAllOk (starveState n)
      else pass mfAllOk { starveState n with
        refChain := Commit.ext (n + 1) (extMain n) :: extChain n
        dbChain  := Commit.ext (n + 1) (extMain n) :: extChain n }) = starveState (n + 1)
    rw [hhe]; simp only [Bool.false_eq_true, ite_false]
    have hneMain : ∀ c : Commit, c ≠ Commit.ext (n + 1) c := fun c hEq => by
      have h := congrArg commitDepth hEq
      simp [commitDepth] at h
    unfold pass passFuel
    simp [starveState, passScan, ensureCand, starveEntry, dbMain, extChain, extMain, chainHead,
      buildNewCand, isAlreadyReverted, mfAllOk, delCommitVerdicts_empty,
      firstFail, allPass, entryEffVerdict, effVerdict, emptyVerdicts, entryVersion, hneMain]
  unfold starveRound
  rw [hstep1]
  have hrecN1 : reconcile mfAllOk (starveState (n + 1)) = starveState (n + 1) :=
    reconcile_eq_of_eq mfAllOk rfl
  have htFalse : isVerdictTarget (starveState (n + 1)) (mkCand (extMain n) 1 (.land 1 1)) = false := by
    unfold isVerdictTarget isActiveCand
    simp only [mkCand, starveState, starveEntry, List.any_cons, List.any_nil, Bool.or_false,
      Option.map_some]
    have hnotIn' : (extChain (n + 1)).contains (Commit.candLand (extMain n) 1 1 1) = false := hnotIn
    have hcandNe' : (some (Commit.candLand (extMain (n + 1)) 1 1 1) ==
      some (Commit.candLand (extMain n) 1 1 1)) = false := by
      simpa [mkCand] using hcandNe
    rw [hnotIn', hcandNe']; rfl
  dsimp only [step]
  rw [hrecN1, starve_pass_quiescent (n + 1)]
  simp only [mutateVerdict, htFalse, Bool.false_eq_true, ite_false]
  exact starve_pass_quiescent (n + 1)

/-- Property 7a: for every `n : Nat`, after `n` rounds of external `advance` + stale candidate
`verdict`, entry #1 is still queued and has never landed. -/
theorem candidate_verdict_starves (n : Nat) :
    starveRun n = starveState n ∧
    (starveRun n).wanted.length = 1 ∧
    (starveRun n).landings = [] := by
  have heq : starveRun n = starveState n := by
    induction n with
    | zero => exact starveInit_eq
    | succ k ih => simp only [starveRun, ih, starveRound_step]
  refine ⟨heq, ?_, ?_⟩
  · rw [heq]; rfl
  · rw [heq]; rfl

/-! ## 2. Same scenario with a version verdict: lands on the very next pass -/

/-- Property 7b: in the exact same scenario after `n` external advances, recording `pass` on
the version commit (`Commit.ver 1 1`) lands entry #1 immediately in the very next pass. -/
theorem version_verdict_lands_after_advance (n : Nat) :
    let s' := step mfAllOk (starveRun n) (.verdict "ci" (.ver 1 1) (some .pass))
    s'.wanted = [] ∧
    s'.landings = [{ commit := mkCand (extMain n) 1 (.land 1 1), change := 1, ver := 1 }] := by
  have heq := (candidate_verdict_starves n).1
  dsimp only
  rw [heq]
  have hrecN : reconcile mfAllOk (starveState n) = starveState n :=
    reconcile_eq_of_eq mfAllOk rfl
  dsimp only [step]
  rw [hrecN, starve_pass_quiescent n]
  simp only [mutateVerdict, isVerdictTarget, ↓reduceIte]
  unfold pass
  simp [starveState, passFuel, passScan, ensureCand, starveEntry, dbMain, extMain, firstFail,
    allPass, entryEffVerdict, effVerdict, setVerdict, emptyVerdicts, entryVersion,
    applyCommitToDb, commitTrailer, popEntryByKind, mkCand]

/-- Concrete check (`n = 2`): two rounds of starvation keep `#1` unlanded; one version verdict
lands `#1` immediately. -/
theorem starve_then_version_concrete :
    (starveRun 2).wanted.length = 1 ∧
    (starveRun 2).landings.length = 0 ∧
    (step mfAllOk (starveRun 2) (.verdict "ci" (.ver 1 1) (some .pass))).wanted.length = 0 ∧
    (step mfAllOk (starveRun 2) (.verdict "ci" (.ver 1 1) (some .pass))).landings.length = 1 := by
  decide

/-! ## 3. A later entry in `wanted` can land before an earlier entry -/

/-- Concrete scenario: enqueue `#1` (`land 1 1`) then `#2` (`land 2 1`) with `required = ["ci"]`,
then `"ci"` passes `#2`'s candidate first. -/
def behindTrace : State :=
  let s0 := initState ["ci"]
  let s1 := step mfAllOk s0 (.enqueue (.land 1 1) 0)
  let s2 := step mfAllOk s1 (.enqueue (.land 2 1) 1)
  let cand2 := mkCand .init 2 (.land 2 1)
  step mfAllOk s2 (.verdict "ci" cand2 (some .pass))

/-- Property 7c: entry `#2` (behind `#1` in `wanted`) lands first, while `#1` remains queued
with its candidate rebuilt on top of `#2`'s landed commit. -/
theorem behind_lands_first :
    behindTrace.landings = [{ commit := mkCand .init 2 (.land 2 1), change := 2, ver := 1 }] ∧
    behindTrace.wanted.map (·.id) = [1] ∧
    behindTrace.wanted.map (·.cand.map (·.base)) = [some (mkCand .init 2 (.land 2 1))] := by
  decide

end QueueV3
