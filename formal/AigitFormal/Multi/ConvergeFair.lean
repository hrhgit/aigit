import AigitFormal.Multi.ConvergeFairStep

/-!
# Multi-machine protocol: Property 2 (`靠拢`) under Arbitrary Fair Interleaving (F-18)

Proves `converge_fair_trunk`: for **EVERY** fair scheduler `sched : State → List Act` that
arbitrarily interleaves trunk-sync micro-steps across machines `ms` — including arbitrary
`killSync` crashes and `syncPush _ true` lost answers — starting from any clean state
`FairClean s ms`, `iterSched sched` converges in finitely many bursts to a single shared commit
`shFin` where every `m ∈ ms` has `m.main = shFin` and identical tree content `treeOf`.
-/

namespace Multi

/-- One fair scheduler burst from `(s, sh)` when not yet converged:
* `pushAttempt`: some unsynced machine `m ∈ ms` runs `syncPull → syncComputeMerge → syncPush _ false`
  with ARBITRARY `TrunkMicroAct ms` actions of ANY machines (including `killSync m` and `syncPush m true`)
  in `pre` and `post`, and ARBITRARY `TrunkMicroAct ms` actions of ALL other machines `m' ≠ m`
  interleaved in `mid1` and `mid2`.
* `advanceAttempt`: once all machines in `ms` are ancestors of `sh`, some behind machine `m ∈ ms`
  runs `syncPull → syncAdvanceLocal` with arbitrary interleaved micro-steps. -/
inductive FairStep (ms : List MachineId) (s : State) (sh : CommitId) : List Act → Prop where
  | pushAttempt (pre mid1 mid2 post : List Act) (m : MachineId)
      (hm : m ∈ ms)
      (huns : isAncestor s.dag (s.machines m).main sh = false)
      (hpre : ∀ a ∈ pre, TrunkMicroAct ms a)
      (hmid1 : ∀ a ∈ mid1, TrunkMicroAct ms a ∧ a.notOn m)
      (hmid2 : ∀ a ∈ mid2, TrunkMicroAct ms a ∧ a.notOn m)
      (hpost : ∀ a ∈ post, TrunkMicroAct ms a) :
      FairStep ms s sh
        (pre ++ [.syncPull m] ++ mid1 ++ [.syncComputeMerge m] ++ mid2 ++ [.syncPush m false] ++ post)
  | advanceAttempt (pre mid1 post : List Act) (m : MachineId)
      (hm : m ∈ ms)
      (hzero : unsyncedCount s sh ms = 0)
      (hbeh : (s.machines m).main ≠ sh)
      (hpre : ∀ a ∈ pre, TrunkMicroAct ms a)
      (hmid1 : ∀ a ∈ mid1, TrunkMicroAct ms a ∧ a.notOn m)
      (hpost : ∀ a ∈ post, TrunkMicroAct ms a) :
      FairStep ms s sh
        (pre ++ [.syncPull m] ++ mid1 ++ [.syncAdvanceLocal m] ++ post)

/-- Iterate a scheduler `sched` for `n` bursts. -/
def iterSched (sched : State → List Act) : Nat → State → State
  | 0, s => s
  | n + 1, s => iterSched sched n (run {} s (sched s))

/-! ## Monotonicity helpers when `remote.shared` does not move -/

private theorem trunkMicroAct_step_anc_mono {s : State} {ms : List MachineId} {a : Act}
    (hfc : FairClean s ms) (ha : TrunkMicroAct ms a) {sh : CommitId} (hrem : s.remote.shared = some sh)
    {m : MachineId} (hanc : isAncestor s.dag (s.machines m).main sh = true) :
    isAncestor (step {} s a).dag ((step {} s a).machines m).main sh = true := by
  have hp : DagPrefix s.dag (step {} s a).dag := step_dagPrefix {} s a
  have hshLt := hfc.1.sharedLt sh hrem
  rcases ha with ⟨m0, hm0, rfl | rfl | rfl | ⟨la, rfl⟩ | rfl | rfl⟩
  · have hmR := hfc.2.2.2.2.1 m0 hm0; rcases hmR.1 with ⟨hon, hnf, hnd, hself⟩
    have hinMain := (inspectSelfSheet_of_ready hself).2.1
    by_cases heq : m = m0
    · subst heq; unfold step doSyncAsk; simp only [hon, hnf, hnd, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte, updMachine_same, hinMain]; exact hanc
    · rw [trunkMicroAct_notOn_other ⟨m0, hm0, Or.inl rfl⟩ (Ne.symm heq), isAncestor_prefix hfc.1.dagWf hp hshLt]; exact hanc
  · have hmR := hfc.2.2.2.2.1 m0 hm0; rcases hmR.1 with ⟨hon, hnf, hnd, hself⟩
    have hin := inspectSelfSheet_of_ready hself
    by_cases heq : m = m0
    · subst heq; unfold step doSyncPull; simp only [hon, hnf, hnd, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte, hin.1, updMachine_same, hin.2.1]; exact hanc
    · rw [trunkMicroAct_notOn_other ⟨m0, hm0, Or.inr (Or.inl rfl)⟩ (Ne.symm heq), isAncestor_prefix hfc.1.dagWf hp hshLt]; exact hanc
  · by_cases heq : m = m0
    · subst heq; have hmR := hfc.2.2.2.2.1 m hm0; have hnf := hmR.1.2.1; have hnd := hmR.1.2.2.1
      unfold step doSyncComputeMerge; simp only [hnf, hnd, Bool.or_false, Bool.false_eq_true, ↓reduceIte]
      cases hls : (s.machines m).sync.lastShared with
      | none => simp only [updMachine_same]; exact hanc
      | some sh0 =>
        have hanc0 := hfc.2.2.1 m sh sh0 (s.machines m).main hrem hls (isAncestor_refl _ _) hanc
        dsimp only; split
        · simp only [updMachine_same]; exact hanc
        · split
          · simp only [updMachine_same]; exact hanc
          · simp only [↓reduceIte, Bool.false_and, Bool.false_eq_true, updMachine_same]; exact hanc
    · have hp' : DagPrefix s.dag (doSyncComputeMerge {} s m0).dag := hp
      change isAncestor (doSyncComputeMerge {} s m0).dag ((doSyncComputeMerge {} s m0).machines m).main sh = true
      rw [(doSyncComputeMerge_other heq).1, isAncestor_prefix hfc.1.dagWf hp' hshLt]; exact hanc
  · have hmR := hfc.2.2.2.2.1 m0 hm0; rcases hmR.1 with ⟨hon, hnf, hnd, hself⟩; have hin := inspectSelfSheet_of_ready hself
    by_cases heq : m = m0
    · subst heq; unfold step doSyncPush; simp only [hon, hnf, hnd, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte, hin.1]; split <;> simp only [updMachine_same, hin.2.1, hanc]
    · rw [trunkMicroAct_notOn_other ⟨m0, hm0, Or.inr (Or.inr (Or.inr (Or.inl ⟨la, rfl⟩)))⟩ (Ne.symm heq), isAncestor_prefix hfc.1.dagWf hp hshLt]; exact hanc
  · by_cases heq : m = m0
    · subst heq; unfold step doSyncAdvanceLocal; dsimp only; split
      · exact hanc
      · cases hls : (s.machines m).sync.lastShared with
        | none => exact hanc
        | some sh0 =>
          simp only [Bool.false_and, Bool.false_eq_true, ↓reduceIte]; unfold kernelAdvanceShared; dsimp only; split
          · exact hanc
          · simp only [updMachine_same, reconcileChangesOnMain]; exact hfc.1.lastSharedAnc m sh0 sh hrem hls
    · rw [trunkMicroAct_notOn_other ⟨m0, hm0, Or.inr (Or.inr (Or.inr (Or.inr (Or.inl rfl))))⟩ (Ne.symm heq), isAncestor_prefix hfc.1.dagWf hp hshLt]; exact hanc
  · by_cases heq : m = m0
    · subst heq; unfold step doKillSync; simp only [updMachine_same]; exact hanc
    · rw [trunkMicroAct_notOn_other ⟨m0, hm0, Or.inr (Or.inr (Or.inr (Or.inr (Or.inr rfl))))⟩ (Ne.symm heq), isAncestor_prefix hfc.1.dagWf hp hshLt]; exact hanc

private theorem trunkMicroAct_step_eq_mono {s : State} {ms : List MachineId} {a : Act}
    (hfc : FairClean s ms) (ha : TrunkMicroAct ms a) {sh : CommitId} (hrem : s.remote.shared = some sh)
    {m : MachineId} (heqSh : (s.machines m).main = sh) :
    ((step {} s a).machines m).main = sh := by
  have hanc' := trunkMicroAct_step_anc_mono hfc ha hrem (by rw [heqSh]; exact isAncestor_refl _ sh)
  have hfc' := (trunkMicroAct_step hfc ha hrem).1
  have hshAnc' : isAncestor (step {} s a).dag sh ((step {} s a).machines m).main = true := by
    have hmainMono : isAncestor (step {} s a).dag (s.machines m).main ((step {} s a).machines m).main = true := by
      rcases ha with ⟨m0, hm0, rfl | rfl | rfl | ⟨la, rfl⟩ | rfl | rfl⟩
      · have hmR := hfc.2.2.2.2.1 m0 hm0; rcases hmR.1 with ⟨hon, hnf, hnd, hself⟩; have hinMain := (inspectSelfSheet_of_ready hself).2.1
        by_cases heq : m = m0
        · subst heq; unfold step doSyncAsk; simp only [hon, hnf, hnd, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte, updMachine_same, hinMain]; exact isAncestor_refl _ _
        · rw [trunkMicroAct_notOn_other ⟨m0, hm0, Or.inl rfl⟩ (Ne.symm heq)]; exact isAncestor_refl _ _
      · have hmR := hfc.2.2.2.2.1 m0 hm0; rcases hmR.1 with ⟨hon, hnf, hnd, hself⟩; have hin := inspectSelfSheet_of_ready hself
        by_cases heq : m = m0
        · subst heq; unfold step doSyncPull; simp only [hon, hnf, hnd, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte, hin.1, updMachine_same, hin.2.1]; exact isAncestor_refl _ _
        · rw [trunkMicroAct_notOn_other ⟨m0, hm0, Or.inr (Or.inl rfl)⟩ (Ne.symm heq)]; exact isAncestor_refl _ _
      · by_cases heq : m = m0
        · subst heq; have hmR := hfc.2.2.2.2.1 m hm0; have hnf := hmR.1.2.1; have hnd := hmR.1.2.2.1
          unfold step doSyncComputeMerge; simp only [hnf, hnd, Bool.or_false, Bool.false_eq_true, ↓reduceIte]
          cases hls : (s.machines m).sync.lastShared with
          | none => simp only [updMachine_same]; exact isAncestor_refl _ _
          | some sh0 =>
            have hanc0 := hfc.2.2.1 m sh sh0 (s.machines m).main hrem hls (isAncestor_refl _ _)
              (by rw [heqSh]; exact isAncestor_refl _ sh)
            dsimp only; split
            · simp only [updMachine_same]; exact isAncestor_refl _ _
            · split
              · simp only [updMachine_same]; exact isAncestor_refl _ _
              · simp only [↓reduceIte, Bool.false_and, Bool.false_eq_true, updMachine_same]
                exact isAncestor_refl _ _
        · change isAncestor (doSyncComputeMerge {} s m0).dag (s.machines m).main ((doSyncComputeMerge {} s m0).machines m).main = true
          rw [(doSyncComputeMerge_other heq).1]; exact isAncestor_refl _ _
      · have hmR := hfc.2.2.2.2.1 m0 hm0; rcases hmR.1 with ⟨hon, hnf, hnd, hself⟩
        have hin := inspectSelfSheet_of_ready hself
        by_cases heq : m = m0
        · subst heq; unfold step doSyncPush
          simp only [hon, hnf, hnd, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte, hin.1]
          split <;> (simp only [updMachine_same, hin.2.1]; exact isAncestor_refl _ _)
        · rw [trunkMicroAct_notOn_other ⟨m0, hm0, Or.inr (Or.inr (Or.inr (Or.inl ⟨la, rfl⟩)))⟩ (Ne.symm heq)]
          exact isAncestor_refl _ _
      · by_cases heq : m = m0
        · subst heq; unfold step doSyncAdvanceLocal; dsimp only; split; · exact isAncestor_refl _ _
          cases hls : (s.machines m).sync.lastShared with
          | none => exact isAncestor_refl _ _
          | some sh0 =>
            simp only [Bool.false_and, Bool.false_eq_true, ↓reduceIte]
            unfold kernelAdvanceShared; dsimp only; split; · exact isAncestor_refl _ _
            rename_i hne
            have h0 : isAncestor s.dag (s.machines m).main sh0 = true := by
              cases h1 : isAncestor s.dag (s.machines m).main sh0; simp [h1] at hne; rfl
            simp only [updMachine_same, reconcileChangesOnMain]; exact h0
        · rw [trunkMicroAct_notOn_other ⟨m0, hm0, Or.inr (Or.inr (Or.inr (Or.inr (Or.inl rfl))))⟩ (Ne.symm heq)]
          exact isAncestor_refl _ _
      · by_cases heq : m = m0
        · subst heq; unfold step doKillSync; simp only [updMachine_same]; exact isAncestor_refl _ _
        · rw [trunkMicroAct_notOn_other ⟨m0, hm0, Or.inr (Or.inr (Or.inr (Or.inr (Or.inr rfl))))⟩ (Ne.symm heq)]
          exact isAncestor_refl _ _
    rwa [heqSh] at hmainMono
  exact isAncestor_antisymm hfc'.1.dagWf hanc' hshAnc'

private theorem trunkMicroAct_run_mono_of_eq_phi {s : State} {ms : List MachineId} {acts : List Act}
    (hfc : FairClean s ms) (hacts : ∀ a ∈ acts, TrunkMicroAct ms a)
    {sh sh' : CommitId} (hrem : s.remote.shared = some sh)
    (hrem' : (run {} s acts).remote.shared = some sh')
    (heqPhi : fairPhi (run {} s acts) sh' ms = fairPhi s sh ms) :
    sh' = sh ∧
    (∀ m ∈ ms, isAncestor s.dag (s.machines m).main sh = false →
      isAncestor (run {} s acts).dag ((run {} s acts).machines m).main sh = false) ∧
    (∀ m ∈ ms, (s.machines m).main ≠ sh → ((run {} s acts).machines m).main ≠ sh) := by
  induction acts generalizing s sh with
  | nil =>
    simp only [run, List.foldl_nil] at hrem'
    rw [hrem] at hrem'; injection hrem' with h; subst h
    exact ⟨rfl, fun _ _ h => h, fun _ _ h => h⟩
  | cons a rest ih =>
    have ha := hacts a (List.Mem.head _)
    have ⟨hfc1, sh1, hrem1, _, hle1, hne1⟩ := trunkMicroAct_step hfc ha hrem
    have ⟨_, sh2, hrem2, _, hle2, _⟩ := trunkMicroAct_run hfc1 (fun x hx => hacts x (List.Mem.tail _ hx)) hrem1
    rw [run, List.foldl_cons] at hrem' heqPhi
    change (run {} (step {} s a) rest).remote.shared = some sh' at hrem'
    change fairPhi (run {} (step {} s a) rest) sh' ms = fairPhi s sh ms at heqPhi
    rw [hrem2] at hrem'; injection hrem' with h2; subst h2
    have hphi1 : fairPhi (step {} s a) sh1 ms = fairPhi s sh ms := by
      rcases hle1 with heq1 | hlt1; exact heq1
      exfalso; have hlt := lexLt_of_le_lt hle2 hlt1
      rw [heqPhi] at hlt; unfold lexLt at hlt; omega
    have hsh1 : sh1 = sh := by
      by_cases h : sh1 = sh; exact h
      exfalso; have hlt := hne1 h; rw [hphi1] at hlt; unfold lexLt at hlt; omega
    rcases hsh1 with rfl
    have hrec := ih hfc1 (fun x hx => hacts x (List.Mem.tail _ hx)) hrem1 hrem2 (by rw [heqPhi, hphi1])
    refine ⟨hrec.1, fun m hm hnotAnc => hrec.2.1 m hm ?_, fun m hm hneSh => hrec.2.2 m hm ?_⟩
    · cases h0 : isAncestor (step {} s a).dag ((step {} s a).machines m).main sh1
      · rfl
      · exfalso
        have hltU : unsyncedCount (step {} s a) sh1 ms < unsyncedCount s sh1 ms := by
          unfold unsyncedCount
          refine filter_length_lt_of_imp hm (by simp [hnotAnc]) (by simp [h0]) (fun x _ hx => ?_)
          cases h1 : isAncestor s.dag (s.machines x).main sh1; rfl
          rw [trunkMicroAct_step_anc_mono hfc ha hrem h1] at hx; simp at hx
        have heqU : unsyncedCount (step {} s a) sh1 ms = unsyncedCount s sh1 ms := congrArg Prod.fst hphi1
        omega
    · intro hEq1
      have hltB : behindCount (step {} s a) sh1 ms < behindCount s sh1 ms := by
        unfold behindCount
        refine filter_length_lt_of_imp hm (bne_iff_ne.mpr hneSh) (by simp [hEq1]) (fun x _ hx => ?_)
        by_cases h1 : (s.machines x).main = sh1
        · rw [trunkMicroAct_step_eq_mono hfc ha hrem h1] at hx; simp at hx
        · exact bne_iff_ne.mpr h1
      have heqB : behindCount (step {} s a) sh1 ms = behindCount s sh1 ms := congrArg (fun p => p.2.2) hphi1
      omega

private theorem syncPull_props {s : State} {ms : List MachineId} {m : MachineId} {sh : CommitId}
    (hfc : FairClean s ms) (hm : m ∈ ms) (hrem : s.remote.shared = some sh) :
    let s2 := step {} s (.syncPull m)
    s2.dag = s.dag ∧ s2.remote = s.remote ∧ (s2.machines m).main = (s.machines m).main ∧
    (s2.machines m).sync.lastShared = some sh := by
  have hmR := hfc.2.2.2.2.1 m hm; rcases hmR.1 with ⟨hon, hnf, hnd, hself⟩
  have hin := inspectSelfSheet_of_ready hself
  unfold step doSyncPull
  simp only [hon, hnf, hnd, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte,
    hin.1, updMachine_same, hin.2.1, hrem]
  exact ⟨trivial, trivial, trivial, trivial⟩

/-! ## Strict decrease on every `FairStep` -/

theorem fairStep_decreases_phi {s : State} {ms : List MachineId} {sh : CommitId} {acts : List Act}
    (hfc : FairClean s ms) (hrem : s.remote.shared = some sh) (hfs : FairStep ms s sh acts) :
    let s' := run {} s acts
    FairClean s' ms ∧ ∃ sh', s'.remote.shared = some sh' ∧
      isAncestor s'.dag sh sh' = true ∧ lexLt (fairPhi s' sh' ms) (fairPhi s sh ms) := by
  cases hfs with
  | pushAttempt pre mid1 mid2 post m hm huns hpre hmid1 hmid2 hpost =>
    have hpullAct : TrunkMicroAct ms (.syncPull m) := ⟨m, hm, Or.inr (Or.inl rfl)⟩
    have hcmAct : TrunkMicroAct ms (.syncComputeMerge m) := ⟨m, hm, Or.inr (Or.inr (Or.inl rfl))⟩
    have hpushAct : TrunkMicroAct ms (.syncPush m false) := ⟨m, hm, Or.inr (Or.inr (Or.inr (Or.inl ⟨false, rfl⟩)))⟩
    have hallActs : ∀ a ∈ (pre ++ [.syncPull m] ++ mid1 ++ [.syncComputeMerge m] ++ mid2 ++ [.syncPush m false] ++ post),
        TrunkMicroAct ms a := by
      intro a ha; simp only [List.mem_append, List.mem_singleton] at ha
      rcases ha with (((((h | rfl) | h) | rfl) | h) | rfl) | h <;>
        first | exact hpre a ‹_› | exact hpullAct | exact (hmid1 a ‹_›).1 | exact hcmAct | exact (hmid2 a ‹_›).1 | exact hpushAct | exact hpost a ‹_›
    have ⟨hfcFin, shFin, hremFin, hancFin, _⟩ := trunkMicroAct_run hfc hallActs hrem
    refine ⟨hfcFin, shFin, hremFin, hancFin, ?_⟩
    let s1 := run {} s pre
    have ⟨hfc1, sh1, hrem1, _, hle1, _⟩ := trunkMicroAct_run hfc hpre hrem
    let tail1 := [.syncPull m] ++ mid1 ++ [.syncComputeMerge m] ++ mid2 ++ [.syncPush m false] ++ post
    have htail1 : ∀ a ∈ tail1, TrunkMicroAct ms a := fun a ha => hallActs a (by
      simp only [tail1, List.mem_append, List.mem_singleton] at ha ⊢
      rcases ha with ((((h | h) | h) | h) | h) | h <;> simp [h])
    have heqFin1 : run {} s1 tail1 = run {} s (pre ++ [.syncPull m] ++ mid1 ++ [.syncComputeMerge m] ++ mid2 ++ [.syncPush m false] ++ post) := by
      simp [s1, tail1, run_append, List.append_assoc]
    rcases hle1 with heq1 | hlt1
    · have ⟨hsh1, huns1, _⟩ := trunkMicroAct_run_mono_of_eq_phi hfc hpre hrem hrem1 heq1
      rcases hsh1.symm with rfl
      have hmUns1 : isAncestor s1.dag (s1.machines m).main sh = false := huns1 m hm huns
      let s2 := step {} s1 (.syncPull m)
      have ⟨hfc2, sh2, hrem2, _, hle2, _⟩ := trunkMicroAct_step hfc1 hpullAct hrem1
      have ⟨h2dag, h2rem, h2main, h2ls⟩ := syncPull_props hfc1 hm hrem1
      have hsh2 : sh = sh2 := by rw [h2rem, hrem1] at hrem2; injection hrem2 with h
      rcases hsh2 with rfl
      let s3 := run {} s2 mid1
      have ⟨hfc3, sh3, hrem3, _, hle3, hne3⟩ := trunkMicroAct_run hfc2 (fun a ha => (hmid1 a ha).1) hrem2
      let tail3 := [.syncComputeMerge m] ++ mid2 ++ [.syncPush m false] ++ post
      have htail3 : ∀ a ∈ tail3, TrunkMicroAct ms a := fun a ha => hallActs a (by
        simp only [tail3, List.mem_append, List.mem_singleton] at ha ⊢
        rcases ha with ((h | h) | h) | h <;> simp [h])
      have heqFin3 : run {} s3 tail3 = run {} s (pre ++ [.syncPull m] ++ mid1 ++ [.syncComputeMerge m] ++ mid2 ++ [.syncPush m false] ++ post) := by
        simp [s1, s2, s3, tail3, run, List.append_assoc]
      have ⟨_, shF3, hremF3, _, hleF3, _⟩ := trunkMicroAct_run hfc3 htail3 hrem3
      rw [heqFin3] at hremF3 hleF3; rw [hremFin] at hremF3; injection hremF3 with hf3; subst hf3
      rcases hle3 with heq3 | hlt3
      · have hsh3 : sh = sh3 := by
          by_cases h : sh3 = sh; exact h.symm
          exfalso; have hlt := hne3 h; rw [heq3] at hlt; unfold lexLt at hlt; omega
        rcases hsh3 with rfl
        have hm3Eq : s3.machines m = s2.machines m := trunkMicroAct_run_notOn hmid1
        have hp23 : DagPrefix s2.dag s3.dag := run_dagPrefix {} s2 mid1
        have hm3NotSh : isAncestor s3.dag (s3.machines m).main sh = false := by
          rw [hm3Eq, h2main, isAncestor_prefix hfc2.1.dagWf hp23 (hfc2.1.sharedLt sh hrem2), h2dag]; exact hmUns1
        have hm3Ls : (s3.machines m).sync.lastShared = some sh := by rw [hm3Eq, h2ls]
        have hm3NeSh : (s3.machines m).main ≠ sh := fun h => by rw [h, isAncestor_refl] at hm3NotSh; cases hm3NotSh
        let s4 := step {} s3 (.syncComputeMerge m)
        have ⟨hfc4, sh4, hrem4, _, hle4, _⟩ := trunkMicroAct_step hfc3 hcmAct hrem3
        let tail4 := mid2 ++ [.syncPush m false] ++ post
        have htail4 : ∀ a ∈ tail4, TrunkMicroAct ms a := fun a ha => hallActs a (by
          simp only [tail4, List.mem_append, List.mem_singleton] at ha ⊢
          rcases ha with (h | h) | h <;> simp [h])
        have heqFin4 : run {} s4 tail4 = run {} s (pre ++ [.syncPull m] ++ mid1 ++ [.syncComputeMerge m] ++ mid2 ++ [.syncPush m false] ++ post) := by
          simp [s1, s2, s3, s4, tail4, run, List.append_assoc]
        have ⟨_, shF4, hremF4, _, hleF4, _⟩ := trunkMicroAct_run hfc4 htail4 hrem4
        rw [heqFin4] at hremF4 hleF4; rw [hremFin] at hremF4; injection hremF4 with hf4; subst hf4
        rcases hle4 with heq4 | hlt4
        · have hsh4 : sh = sh4 := by
            have hr4 : s4.remote = s3.remote := (doSyncComputeMerge_self_meta (s := s3) (m := m)).2.2.2.2.2
            rw [hr4, hrem3] at hrem4; injection hrem4 with h
          rcases hsh4 with rfl
          have hpm4 : ∃ t, (s4.machines m).sync.pendingMerge = some t ∧ isAncestor s4.dag sh t = true ∧ t ≠ sh := by
            have hmR3 := hfc3.2.2.2.2.1 m hm
            have hnf3 : (s3.machines m).forgotten = false := hmR3.1.2.1
            have hnd3 : (s3.machines m).dupMachine = false := hmR3.1.2.2.1
            have hplb3 : (s3.machines m).preLandBlocksRollback = false := hmR3.2
            by_cases hancS : isAncestor s3.dag sh (s3.machines m).main = true
            · refine ⟨(s3.machines m).main, ?_, ?_, hm3NeSh⟩
              · change ((doSyncComputeMerge {} s3 m).machines m).sync.pendingMerge = some (s3.machines m).main
                unfold doSyncComputeMerge; dsimp only
                simp only [hnf3, hnd3, hm3Ls, beq_false_of_ne hm3NeSh, hancS, Bool.or_false,
                  Bool.false_eq_true, ↓reduceIte, updMachine_same]
              · change isAncestor (doSyncComputeMerge {} s3 m).dag sh (s3.machines m).main = true
                unfold doSyncComputeMerge; dsimp only
                simp only [hnf3, hnd3, hm3Ls, beq_false_of_ne hm3NeSh, hancS, Bool.or_false,
                  Bool.false_eq_true, ↓reduceIte]
            · have hancSF : isAncestor s3.dag sh (s3.machines m).main = false := Bool.eq_false_iff.mpr hancS
              cases hm3 : merge3Tree (treeOf s3.dag (mergeBase s3.dag sh (s3.machines m).main))
                  (treeOf s3.dag sh) (treeOf s3.dag (s3.machines m).main) with
              | ok mergedTree =>
                let node : CommitNode := { parents := [sh, (s3.machines m).main], kind := .merge m, tree := mergedTree }
                let d4 := (internCommit s3.dag node).1
                let mc := (internCommit s3.dag node).2
                have hwf4 : DagWf d4 := internCommit_wf hfc3.1.dagWf (fun p hp => by
                  simp only [node, List.mem_cons, List.not_mem_nil, or_false] at hp
                  rcases hp with h | h; rw [h]; exact hfc3.1.sharedLt sh hrem3; rw [h]; exact hfc3.1.mainLt m)
                have hshMc : isAncestor d4 sh mc = true :=
                  isAncestor_step hwf4 (by unfold parentsOf; rw [internCommit_node s3.dag node]; simp [node])
                    (isAncestor_refl d4 sh)
                have hmMc : isAncestor d4 (s3.machines m).main mc = true :=
                  isAncestor_step hwf4 (by unfold parentsOf; rw [internCommit_node s3.dag node]; simp [node])
                    (isAncestor_refl d4 _)
                have hmcNe : mc ≠ sh := fun h => by
                  rw [h, isAncestor_prefix hfc3.1.dagWf (internCommit_prefix s3.dag node) (hfc3.1.sharedLt sh hrem3)] at hmMc
                  rw [hmMc] at hm3NotSh; cases hm3NotSh
                refine ⟨mc, ?_, ?_, hmcNe⟩
                · change ((doSyncComputeMerge {} s3 m).machines m).sync.pendingMerge = some mc
                  unfold doSyncComputeMerge; dsimp only
                  simp only [hnf3, hnd3, hm3Ls, beq_false_of_ne hm3NeSh, hancSF, hm3NotSh, hm3,
                    Bool.or_false, Bool.false_eq_true, ↓reduceIte, updMachine_same]; rfl
                · change isAncestor (doSyncComputeMerge {} s3 m).dag sh mc = true
                  unfold doSyncComputeMerge; dsimp only
                  simp only [hnf3, hnd3, hm3Ls, beq_false_of_ne hm3NeSh, hancSF, hm3NotSh, hm3,
                    Bool.or_false, Bool.false_eq_true, ↓reduceIte]; exact hshMc
              | conflict cfiles =>
                exfalso
                have hrb := rollbackLostRace_exact_outcome hfc3.1 hm3Ls hancSF hm3NotSh hm3
                have hcmEq : s4 = rollbackLostRace {} s3 m sh (mergeBase s3.dag sh (s3.machines m).main) cfiles := by
                  change doSyncComputeMerge {} s3 m = _
                  unfold doSyncComputeMerge; dsimp only
                  simp only [hnf3, hnd3, hm3Ls, beq_false_of_ne hm3NeSh, hancSF, hm3NotSh, hm3,
                    Bool.or_false, Bool.false_eq_true, ↓reduceIte]
                dsimp only at hrb; rw [← hcmEq] at hrb
                rcases hrb with ⟨_, hoth4, _, _, _, _, _, _, _, _, hcase4⟩
                rcases hcase4 with ⟨_, _, _, _, hhum⟩ | ⟨_, _, _, _, hbl⟩ | ⟨_, _, _, _, hrbNotSh, _, _, hworkLt⟩
                · rw [hfc3.2.2.2.2.2 sh hrem3 m hm] at hhum; cases hhum
                · rw [hplb3] at hbl; cases hbl
                · have hp34 := step_dagPrefix {} s3 (.syncComputeMerge m)
                  have hflt : ms.filter (fun x => !isAncestor s4.dag (s4.machines x).main sh) =
                      ms.filter (fun x => !isAncestor s3.dag (s3.machines x).main sh) :=
                    filter_congr_eq ms (fun x _ => by
                      by_cases hx : x = m; subst hx; rw [hrbNotSh, hm3NotSh]
                      rw [hoth4 x hx, isAncestor_prefix hfc3.1.dagWf hp34 (hfc3.1.sharedLt sh hrem3)])
                  have hltW : rollbackWork s4 sh ms < rollbackWork s3 sh ms := by
                    unfold rollbackWork; rw [hflt]
                    refine foldl_add_lt _ _ 0 0 (Nat.le_refl 0)
                      (List.mem_filter.mpr ⟨hm, by simp [hm3NotSh]⟩) hworkLt (fun x _ => ?_)
                    by_cases hx : x = m; subst hx; exact Nat.le_of_lt hworkLt
                    rw [hoth4 x hx]
                    have hmbEq := mergeBase_prefix_eq hfc3.1.dagWf hp34 (hfc3.1.sharedLt sh hrem3) (hfc3.1.mainLt x)
                    have hmbLt : mergeBase s3.dag sh (s3.machines x).main < s3.dag.length := by
                      have hsp := singleParent_mergeBase hfc3.1.dagWf (s3.machines x).main
                        (hfc3.1.zeroAnc sh (hfc3.1.sharedLt sh hrem3)) (hfc3.1.zeroAnc _ (hfc3.1.mainLt x))
                        (fun c h1 h2 => hfc3.1.unsharedMainSingleParent x c sh hrem3 h1 h2)
                      exact Nat.lt_of_le_of_lt (isAncestor_le hfc3.1.dagWf hsp.2.1) (hfc3.1.sharedLt sh hrem3)
                    rw [machineWork_prefix hfc3.1.dagWf hp34 (hfc3.1.sharedLt sh hrem3) (hfc3.1.mainLt x) _ hmbEq hmbLt]
                    exact Nat.le_refl _
                  have heqW : rollbackWork s4 sh ms = rollbackWork s3 sh ms := congrArg (fun p => p.2.1) heq4
                  omega
          rcases hpm4 with ⟨t, hpm4t, hsh4t, htNeSh⟩
          let s5 := run {} s4 mid2
          have ⟨hfc5, sh5, hrem5, _, hle5, hne5⟩ := trunkMicroAct_run hfc4 (fun a ha => (hmid2 a ha).1) hrem4
          let tail5 := [.syncPush m false] ++ post
          have htail5 : ∀ a ∈ tail5, TrunkMicroAct ms a := fun a ha => hallActs a (by
            simp only [tail5, List.mem_append, List.mem_singleton] at ha ⊢
            rcases ha with h | h <;> simp [h])
          have heqFin5 : run {} s5 tail5 = run {} s (pre ++ [.syncPull m] ++ mid1 ++ [.syncComputeMerge m] ++ mid2 ++ [.syncPush m false] ++ post) := by
            simp [s1, s2, s3, s4, s5, tail5, run, List.append_assoc]
          have ⟨_, shF5, hremF5, _, hleF5, _⟩ := trunkMicroAct_run hfc5 htail5 hrem5
          rw [heqFin5] at hremF5 hleF5; rw [hremFin] at hremF5; injection hremF5 with hf5; subst hf5
          rcases hle5 with heq5 | hlt5
          · have hsh5 : sh = sh5 := by
              by_cases h : sh5 = sh; exact h.symm
              exfalso; have hlt := hne5 h; rw [heq5] at hlt; unfold lexLt at hlt; omega
            rcases hsh5 with rfl
            have hm5Eq : s5.machines m = s4.machines m := trunkMicroAct_run_notOn hmid2
            have hp45 : DagPrefix s4.dag s5.dag := run_dagPrefix {} s4 mid2
            have hpm5 : (s5.machines m).sync.pendingMerge = some t := by rw [hm5Eq, hpm4t]
            have hsh5t : isAncestor s5.dag sh t = true := by
              rwa [isAncestor_prefix hfc4.1.dagWf hp45 (hfc4.1.pendingMergeLt m t hpm4t)]
            let s6 := step {} s5 (.syncPush m false)
            have ⟨hfc6, sh6, hrem6, _, _, hne6⟩ := trunkMicroAct_step hfc5 hpushAct hrem5
            have hsh6Eq : t = sh6 := by
              have hpt5 : pushTargetOf s5 m = some t := by unfold pushTargetOf; dsimp only; rw [hpm5]
              have hmR5 := hfc5.2.2.2.2.1 m hm
              have hon : (s5.machines m).online = true := hmR5.1.1
              have hnf : (s5.machines m).forgotten = false := hmR5.1.2.1
              have hnd : (s5.machines m).dupMachine = false := hmR5.1.2.2.1
              have hinOk : (inspectSelfSheet {} s5 m (s5.machines m)).2 = true := (inspectSelfSheet_of_ready hmR5.1.2.2.2).1
              have hrem5' : s5.remote.shared = some sh := hrem5
              have h6r : s6.remote.shared = some t := by
                change (doSyncPush {} s5 m false).remote.shared = some t
                unfold doSyncPush; dsimp only
                simp only [hon, hnf, hnd, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte,
                  hinOk, hpt5, hrem5', hsh5t]
                split <;> rfl
              rw [h6r] at hrem6; injection hrem6 with h
            rcases hsh6Eq with rfl
            have hlt6 := hne6 htNeSh
            have ⟨_, shF6, hremF6, _, hleF6, _⟩ := trunkMicroAct_run hfc6 hpost hrem6
            have heqFin6 : run {} s6 post = run {} s (pre ++ [.syncPull m] ++ mid1 ++ [.syncComputeMerge m] ++ mid2 ++ [.syncPush m false] ++ post) := by
              simp [s1, s2, s3, s4, s5, s6, run, List.append_assoc]
            rw [heqFin6] at hremF6 hleF6; rw [hremFin] at hremF6; injection hremF6 with hf6; subst hf6
            exact lexLt_of_le_lt hleF6 (lexLt_of_lt_le hlt6 (lexLe_trans (Or.inl heq5)
              (lexLe_trans (Or.inl heq4) (lexLe_trans (Or.inl heq3) (lexLe_trans hle2 (Or.inl heq1))))))
          · exact lexLt_of_le_lt hleF5 (lexLt_of_lt_le hlt5
              (lexLe_trans (Or.inl heq4) (lexLe_trans (Or.inl heq3) (lexLe_trans hle2 (Or.inl heq1)))))
        · exact lexLt_of_le_lt hleF4 (lexLt_of_lt_le hlt4 (lexLe_trans (Or.inl heq3) (lexLe_trans hle2 (Or.inl heq1))))
      · exact lexLt_of_le_lt hleF3 (lexLt_of_lt_le hlt3 (lexLe_trans hle2 (Or.inl heq1)))
    · have ⟨_, shF1, hremF1, _, hleF1, _⟩ := trunkMicroAct_run hfc1 htail1 hrem1
      rw [heqFin1] at hremF1 hleF1; rw [hremFin] at hremF1; injection hremF1 with hf1; subst hf1
      exact lexLt_of_le_lt hleF1 hlt1
  | advanceAttempt pre mid1 post m hm hzero hbeh hpre hmid1 hpost =>
    have hpullAct : TrunkMicroAct ms (.syncPull m) := ⟨m, hm, Or.inr (Or.inl rfl)⟩
    have hadvAct : TrunkMicroAct ms (.syncAdvanceLocal m) := ⟨m, hm, Or.inr (Or.inr (Or.inr (Or.inr (Or.inl rfl))))⟩
    have hallActs : ∀ a ∈ (pre ++ [.syncPull m] ++ mid1 ++ [.syncAdvanceLocal m] ++ post),
        TrunkMicroAct ms a := by
      intro a ha; simp only [List.mem_append, List.mem_singleton] at ha
      rcases ha with (((h | rfl) | h) | rfl) | h <;> first | exact hpre a ‹_› | exact hpullAct | exact (hmid1 a ‹_›).1 | exact hadvAct | exact hpost a ‹_›
    have ⟨hfcFin, shFin, hremFin, hancFin, _⟩ := trunkMicroAct_run hfc hallActs hrem
    refine ⟨hfcFin, shFin, hremFin, hancFin, ?_⟩
    let s1 := run {} s pre
    have ⟨hfc1, sh1, hrem1, _, hle1, _⟩ := trunkMicroAct_run hfc hpre hrem
    let tail1 := [.syncPull m] ++ mid1 ++ [.syncAdvanceLocal m] ++ post
    have htail1 : ∀ a ∈ tail1, TrunkMicroAct ms a := fun a ha => hallActs a (by
      simp only [tail1, List.mem_append, List.mem_singleton] at ha ⊢
      rcases ha with ((h | h) | h) | h <;> simp [h])
    have heqFin1 : run {} s1 tail1 = run {} s (pre ++ [.syncPull m] ++ mid1 ++ [.syncAdvanceLocal m] ++ post) := by
      simp [s1, tail1, run_append, List.append_assoc]
    rcases hle1 with heq1 | hlt1
    · have ⟨hsh1, _, hbeh1⟩ := trunkMicroAct_run_mono_of_eq_phi hfc hpre hrem hrem1 heq1
      rcases hsh1.symm with rfl
      have hmNe1 : (s1.machines m).main ≠ sh := hbeh1 m hm hbeh
      let s2 := step {} s1 (.syncPull m)
      have ⟨hfc2, sh2, hrem2, _, hle2, _⟩ := trunkMicroAct_step hfc1 hpullAct hrem1
      have ⟨_, h2rem, h2main, h2ls⟩ := syncPull_props hfc1 hm hrem1
      have hsh2 : sh = sh2 := by rw [h2rem, hrem1] at hrem2; injection hrem2 with h
      rcases hsh2 with rfl
      let s3 := run {} s2 mid1
      have ⟨hfc3, sh3, hrem3, _, hle3, hne3⟩ := trunkMicroAct_run hfc2 (fun a ha => (hmid1 a ha).1) hrem2
      let tail3 := [.syncAdvanceLocal m] ++ post
      have htail3 : ∀ a ∈ tail3, TrunkMicroAct ms a := fun a ha => hallActs a (by
        simp only [tail3, List.mem_append, List.mem_singleton] at ha ⊢
        rcases ha with h | h <;> simp [h])
      have heqFin3 : run {} s3 tail3 = run {} s (pre ++ [.syncPull m] ++ mid1 ++ [.syncAdvanceLocal m] ++ post) := by
        simp [s1, s2, s3, tail3, run, List.append_assoc]
      have ⟨_, shF3, hremF3, _, hleF3, _⟩ := trunkMicroAct_run hfc3 htail3 hrem3
      rw [heqFin3] at hremF3 hleF3; rw [hremFin] at hremF3; injection hremF3 with hf3; subst hf3
      rcases hle3 with heq3 | hlt3
      · have hsh3 : sh = sh3 := by
          by_cases h : sh3 = sh; exact h.symm
          exfalso; have hlt := hne3 h; rw [heq3] at hlt; unfold lexLt at hlt; omega
        rcases hsh3 with rfl
        have hm3Eq : s3.machines m = s2.machines m := trunkMicroAct_run_notOn hmid1
        have hm3Ls : (s3.machines m).sync.lastShared = some sh := by rw [hm3Eq, h2ls]
        have hm3Ne : (s3.machines m).main ≠ sh := by rw [hm3Eq, h2main]; exact hmNe1
        have hzero3 : unsyncedCount s3 sh ms = 0 := by
          have hu1 : unsyncedCount s1 sh ms = 0 := by rw [← hzero]; exact congrArg Prod.fst heq1
          have hu2 : unsyncedCount s2 sh ms = 0 := by
            rcases hle2 with h | h
            · exact (congrArg Prod.fst h).trans hu1
            · rcases h with h1 | ⟨h1, _⟩
              · change unsyncedCount s2 sh ms < unsyncedCount s1 sh ms at h1; omega
              · change unsyncedCount s2 sh ms = unsyncedCount s1 sh ms at h1; exact h1.trans hu1
          exact (congrArg Prod.fst heq3).trans hu2
        have hm3Anc : isAncestor s3.dag (s3.machines m).main sh = true := by
          cases h0 : isAncestor s3.dag (s3.machines m).main sh
          · exfalso
            have hmem : m ∈ ms.filter (fun x => !isAncestor s3.dag (s3.machines x).main sh) :=
              List.mem_filter.mpr ⟨hm, by simp [h0]⟩
            have hpos := List.length_pos_of_mem hmem
            unfold unsyncedCount at hzero3; omega
          · rfl
        let s4 := step {} s3 (.syncAdvanceLocal m)
        have ⟨hfc4, sh4, hrem4, _, _, _⟩ := trunkMicroAct_step hfc3 hadvAct hrem3
        have hmR3 := hfc3.2.2.2.2.1 m hm
        have hnf3 : (s3.machines m).forgotten = false := hmR3.1.2.1
        have hnd3 : (s3.machines m).dupMachine = false := hmR3.1.2.2.1
        have hs4Props : s4.dag = s3.dag ∧ s4.remote = s3.remote ∧ (s4.machines m).main = sh ∧
            (∀ x, x ≠ m → s4.machines x = s3.machines x) := by
          change (doSyncAdvanceLocal {} s3 m).dag = s3.dag ∧ (doSyncAdvanceLocal {} s3 m).remote = s3.remote ∧
            ((doSyncAdvanceLocal {} s3 m).machines m).main = sh ∧
            (∀ x, x ≠ m → (doSyncAdvanceLocal {} s3 m).machines x = s3.machines x)
          unfold doSyncAdvanceLocal kernelAdvanceShared; dsimp only
          simp only [hnf3, hnd3, hm3Ls, beq_false_of_ne hm3Ne, hm3Anc, Bool.or_false,
            Bool.false_and, Bool.not_true, Bool.false_eq_true, ↓reduceIte]
          exact ⟨trivial, trivial, by simp [updMachine_same, reconcileChangesOnMain], fun x hne => updMachine_other hne⟩
        rcases hs4Props with ⟨h4dag, h4rem, h4main, h4oth⟩
        have hsh4 : sh = sh4 := by rw [h4rem, hrem3] at hrem4; injection hrem4 with h
        rcases hsh4 with rfl
        have hlt4 : lexLt (fairPhi s4 sh ms) (fairPhi s3 sh ms) := by
          have hflt4 : ms.filter (fun x => !isAncestor s4.dag (s4.machines x).main sh) =
              ms.filter (fun x => !isAncestor s3.dag (s3.machines x).main sh) :=
            filter_congr_eq ms (fun x _ => by
              by_cases hx : x = m
              · subst hx; rw [h4dag, h4main, isAncestor_refl, hm3Anc]
              · rw [h4dag, h4oth x hx])
          have hrw4 : rollbackWork s4 sh ms = rollbackWork s3 sh ms := by
            unfold rollbackWork; rw [hflt4]
            have hfl0 : ms.filter (fun x => !isAncestor s3.dag (s3.machines x).main sh) = [] := by
              unfold unsyncedCount at hzero3; exact List.eq_nil_of_length_eq_zero hzero3
            rw [hfl0]; rfl
          have hbh4 : behindCount s4 sh ms < behindCount s3 sh ms := by
            unfold behindCount
            refine filter_length_lt_of_imp hm (bne_iff_ne.mpr hm3Ne)
              (by rw [h4main]; simp) (fun x _ hx => ?_)
            by_cases hxEq : x = m
            · subst hxEq; rw [h4main] at hx; simp at hx
            · rwa [h4oth x hxEq] at hx
          exact Or.inr ⟨by unfold fairPhi unsyncedCount; rw [hflt4], Or.inr ⟨hrw4, hbh4⟩⟩
        have ⟨_, shF4, hremF4, _, hleF4, _⟩ := trunkMicroAct_run hfc4 hpost hrem4
        have heqFin4 : run {} s4 post = run {} s (pre ++ [.syncPull m] ++ mid1 ++ [.syncAdvanceLocal m] ++ post) := by
          simp [s1, s2, s3, s4, run, List.append_assoc]
        rw [heqFin4] at hremF4 hleF4; rw [hremFin] at hremF4; injection hremF4 with hf4; subst hf4
        exact lexLt_of_le_lt hleF4 (lexLt_of_lt_le hlt4 (lexLe_trans (Or.inl heq3) (lexLe_trans hle2 (Or.inl heq1))))
      · exact lexLt_of_le_lt hleF3 (lexLt_of_lt_le hlt3 (lexLe_trans hle2 (Or.inl heq1)))
    · have ⟨_, shF1, hremF1, _, hleF1, _⟩ := trunkMicroAct_run hfc1 htail1 hrem1
      rw [heqFin1] at hremF1 hleF1; rw [hremFin] at hremF1; injection hremF1 with hf1; subst hf1
      exact lexLt_of_le_lt hleF1 hlt1

/-! ## Scheduler-universal finite convergence (`converge_fair_trunk`, F-18) -/

private theorem lex3_ind (P : Nat × Nat × Nat → Prop)
    (hstep : ∀ p, (∀ q, lexLt q p → P q) → P p) : ∀ p, P p := by
  intro ⟨u, w, b⟩
  induction u using Nat.strongRecOn generalizing w b with
  | ind u ihu =>
    induction w using Nat.strongRecOn generalizing b with
    | ind w ihw =>
      induction b using Nat.strongRecOn with
      | ind b ihb =>
        apply hstep (u, w, b); intro ⟨u', w', b'⟩ hlt
        unfold lexLt at hlt; dsimp only at hlt
        rcases hlt with hu | ⟨rfl, hw | ⟨rfl, hb⟩⟩
        · exact ihu u' hu w' b'
        · exact ihw w' hw b'
        · exact ihb b' hb

private theorem iterSched_dagPrefix (sched : State → List Act) :
    ∀ n s, DagPrefix s.dag (iterSched sched n s).dag
  | 0, _ => ⟨Nat.le_refl _, fun _ _ => rfl⟩
  | n + 1, s =>
    let hp1 := run_dagPrefix {} s (sched s)
    let hp2 := iterSched_dagPrefix sched n (run {} s (sched s))
    ⟨Nat.le_trans hp1.1 hp2.1, fun c hc => (hp2.2 c (Nat.lt_of_lt_of_le hc hp1.1)).trans (hp1.2 c hc)⟩

/-- **Property 2 (`靠拢`, F-18 arbitrary fair interleaving)**: for EVERY fair scheduler `sched`
(arbitrary micro-step interleaving across `ms`, arbitrary `killSync`, arbitrary `lostAnswer = true`),
starting from any clean state `FairClean s ms`, `iterSched sched` converges in finitely many bursts
to a single shared commit `shFin` where every `m ∈ ms` has identical `main = shFin` and `treeOf`. -/
theorem converge_fair_trunk (ms : List MachineId) (sched : State → List Act)
    (hsched : ∀ s sh, FairClean s ms → s.remote.shared = some sh →
      (∃ m ∈ ms, (s.machines m).main ≠ sh) → FairStep ms s sh (sched s))
    {s : State} {sh : CommitId} (hfc : FairClean s ms) (hrem : s.remote.shared = some sh) :
    ∃ (n : Nat) (shFin : CommitId),
      let sFin := iterSched sched n s
      FairClean sFin ms ∧ sFin.remote.shared = some shFin ∧
      isAncestor sFin.dag sh shFin = true ∧
      ∀ m ∈ ms, (sFin.machines m).main = shFin ∧
        treeOf sFin.dag (sFin.machines m).main = treeOf sFin.dag shFin := by
  have hmain : ∀ p s sh, fairPhi s sh ms = p → FairClean s ms → s.remote.shared = some sh →
      ∃ (n : Nat) (shFin : CommitId),
        let sFin := iterSched sched n s
        FairClean sFin ms ∧ sFin.remote.shared = some shFin ∧
        isAncestor sFin.dag sh shFin = true ∧
        ∀ m ∈ ms, (sFin.machines m).main = shFin ∧
          treeOf sFin.dag (sFin.machines m).main = treeOf sFin.dag shFin := by
    refine lex3_ind (fun p => ∀ s sh, fairPhi s sh ms = p → FairClean s ms → s.remote.shared = some sh → _) ?_
    intro p ih s sh hp hfc0 hrem0
    by_cases hdone : ∀ m ∈ ms, (s.machines m).main = sh
    · exact ⟨0, sh, hfc0, hrem0, isAncestor_refl _ sh, fun m hm => ⟨hdone m hm, by dsimp only [iterSched]; rw [hdone m hm]⟩⟩
    · have hex : ∃ m ∈ ms, (s.machines m).main ≠ sh :=
        Classical.byContradiction (fun hno => hdone (fun m hm =>
          Classical.byContradiction (fun hne => hno ⟨m, hm, hne⟩)))
      have ⟨hfc1, sh1, hrem1, hanc1, hlt1⟩ := fairStep_decreases_phi hfc0 hrem0 (hsched s sh hfc0 hrem0 hex)
      rw [hp] at hlt1
      have ⟨n, shFin, hfcF, hremF, hancF, hallF⟩ := ih _ hlt1 (run {} s (sched s)) sh1 rfl hfc1 hrem1
      have hpF := iterSched_dagPrefix sched n (run {} s (sched s))
      refine ⟨n + 1, shFin, hfcF, hremF, ?_, hallF⟩
      exact isAncestor_trans hfcF.1.dagWf
        (by rwa [isAncestor_prefix hfc1.1.dagWf hpF (hfc1.1.sharedLt sh1 hrem1)]) hancF
  exact hmain (fairPhi s sh ms) s sh rfl hfc hrem

end Multi
