import AigitFormal.QueueV3.RulesHistory

/-! Local safety and progress laws for changing-rule passes. -/

namespace QueueV3.Rules

variable {w : World} {e : Entry}

theorem switch_only_rule (w : World) (on : Bool) :
    (step w (.setUnion on)).world = { w with union := on } := rfl

/-- With one hunk, switching the rule either preserves a clean result or changes
whether it is clean. Two different clean trees require another input to change. -/
theorem clean_unique {u v always : Bool} {base ours main a b : Lines}
    (ha : merge u always base ours main = .clean a)
    (hb : merge v always base ours main = .clean b) : a = b := by
  simp only [merge] at ha hb
  split at ha <;> split at hb <;> grind

theorem historical_match (w : World) (req : EnqReq) (o : EndedEntry)
    (ho : o ∈ (lookupState w req).outcomes) :
    o ∈ w.db.outcomes ∧ o.kind = requestKind req ∧ o.mainAt = dbMain w.db ∧
      (o.outcome = .noop → evaluate w o.kind = .noop) ∧
      (o.outcome = .rejected .conflict → evaluate w o.kind = .conflict) := by
  simp only [lookupState, List.mem_filter, Bool.and_eq_true, beq_iff_eq] at ho
  obtain ⟨hm, ⟨hk, hb⟩, ha⟩ := ho
  exact ⟨hm, hk, hb, fun he => by simpa [applicable, he] using ha,
    fun he => by simpa [applicable, he] using ha⟩

/-- When an ordinary land request reaches history lookup with no competing entry,
repeating a still-applicable empty/conflicting result is a complete no-op. -/
theorem retry_ended {ch : ChangeId} {v : VerSeq} {o : EndedEntry}
    (href : w.db.refChain = w.db.dbChain) (empty : w.db.wanted = [])
    (ho : o ∈ w.db.outcomes) (hk : o.kind = .land ch v) (hm : o.mainAt = dbMain w.db)
    (same : (o.outcome = .noop ∧ evaluate w o.kind = .noop) ∨
      (o.outcome = .rejected .conflict ∧ evaluate w o.kind = .conflict)) (t : Nat) :
    (step w (.enqueue (.land ch v) t)).world = w := by
  let lookup := lookupState w (.land ch v)
  have hkeep : applicable w o = true := by
    rcases same with ⟨h, he⟩ | ⟨h, he⟩ <;> simp [applicable, h, he]
  have hit : hasMatchingEnded lookup (.land ch v) = true := by
    apply List.any_eq_true.mpr
    refine ⟨o, ?_, ?_⟩
    · simp [lookup, lookupState, ho, hk, hm, requestKind, hkeep]
    · have he : dbMain lookup = dbMain w.db := rfl
      rcases same with ⟨h, _⟩ | ⟨h, _⟩ <;> simp [h, he, hk, hm]
  have hw : lookup.wanted = [] := empty
  have hmut : mutateEnqueue (.land ch v) t lookup = lookup := by
    simp [mutateEnqueue, hw, replaceInPlace, hit]
  have he : (enqueue w (.land ch v) t).1 = w := by
    simp only [enqueue]
    rw [show mutateEnqueue (.land ch v) t (lookupState w (.land ch v)) = lookup from hmut]
    rfl
  simp only [step, reconcile, href, beq_self_eq_true, ite_true]
  simp [he, postEnqueue, empty]

def Current (w : World) (e : Entry) : Prop :=
  let c := mkCand (dbMain w.db) e.id e.kind
  e.cand = some ⟨c, dbMain w.db⟩ ∧ evaluate w e.kind = .clean (contents w c)

/-- Rechecking identical material preserves the entire world, including the build
history (attempts), exact commit and all verdicts. -/
theorem reuse_current (h : Current w e) : prepare w e = (w, some e) := by
  obtain ⟨hc, he⟩ := h
  have same : { e with cand := some ⟨mkCand (dbMain w.db) e.id e.kind, dbMain w.db⟩ } = e := by
    rw [← hc]
  simp [prepare, he, install, same]

private theorem filter_eq_singleton {α : Type} [DecidableEq α] {l : List α} {p : α → Bool}
    {e : α} (hnd : l.Nodup) (he : e ∈ l) (hp : p e = true)
    (huniq : ∀ x ∈ l, p x = true → x = e) : l.filter p = [e] := by
  induction l with
  | nil => cases he
  | cons x xs ih =>
    rw [List.nodup_cons] at hnd
    simp only [List.mem_cons] at he
    rcases he with rfl | hmem
    · simp only [List.filter_cons, hp, ite_true]
      congr 1
      apply List.filter_eq_nil_iff.mpr
      intro y hy hpy
      have hyx := huniq y (List.mem_cons_of_mem e hy) hpy
      subst hyx
      exact hnd.1 hy
    · have hne : x ≠ e := fun h => hnd.1 (h ▸ hmem)
      have hpx : p x = false := by
        cases h : p x
        · rfl
        · exact absurd (huniq x (by simp) h) hne
      simp only [List.filter_cons, hpx, Bool.false_eq_true, ite_false]
      exact ih hnd.2 hmem (fun y hy => huniq y (List.mem_cons_of_mem x hy))

private theorem matchesCommit_unique (inv : Inv w.db) {c : Commit} {e1 e2 : Entry}
    (h1 : e1 ∈ w.db.wanted) (h2 : e2 ∈ w.db.wanted)
    (m1 : matchesCommit c e1 = true) (m2 : matchesCommit c e2 = true) : e1 = e2 := by
  simp only [matchesCommit, Bool.or_eq_true, beq_iff_eq] at m1 m2
  rcases m1 with hc1 | hv1 <;> rcases m2 with hc2 | hv2
  · obtain ⟨ec1, hec1, rfl⟩ := Option.map_eq_some_iff.mp hc1
    obtain ⟨ec2, hec2, eq⟩ := Option.map_eq_some_iff.mp hc2
    exact inv.active_cand_unique h1 h2 hec1 hec2 eq.symm
  · obtain ⟨ec1, hec1, rfl⟩ := Option.map_eq_some_iff.mp hc1
    have hcand : ec1.commit.isCand = true := by
      rw [(inv.active_cand_wf e1 h1 ec1 hec1).1, mkCand_isCand]
    cases hk : e2.kind <;> simp [entryVersion, hk] at hv2
    rw [← hv2] at hcand
    simp [Commit.isCand] at hcand
  · obtain ⟨ec2, hec2, rfl⟩ := Option.map_eq_some_iff.mp hc2
    have hcand : ec2.commit.isCand = true := by
      rw [(inv.active_cand_wf e2 h2 ec2 hec2).1, mkCand_isCand]
    cases hk : e1.kind <;> simp [entryVersion, hk] at hv1
    rw [← hv1] at hcand
    simp [Commit.isCand] at hcand
  · cases hk1 : e1.kind <;> simp [entryVersion, hk1] at hv1
    cases hk2 : e2.kind <;> simp [entryVersion, hk2] at hv2
    have hkind : e1.kind = e2.kind := by
      rw [hk1, hk2]
      have heq : Commit.ver _ _ = Commit.ver _ _ := hv1.trans hv2.symm
      cases heq
      rfl
    exact inv.active_entry_eq_of_id h1 h2 (inv.unique_active_kind e1 h1 e2 h2 hkind)

theorem target_eq_prepare (inv : Inv w.db) {c : Commit}
    (he : e ∈ w.db.wanted) (hm : matchesCommit c e = true) :
    target w c = (prepare w e).1 := by
  have hnd : w.db.wanted.Nodup :=
    List.Pairwise.of_map Entry.id (fun _ _ hn eq => hn (congrArg Entry.id eq)) inv.wanted_ids_nodup
  have hfilt : w.db.wanted.filter (matchesCommit c) = [e] :=
    filter_eq_singleton hnd he hm (fun x hx hmx => matchesCommit_unique inv hx he hmx hm)
  simp [target, hfilt]

theorem target_unmatched {c : Commit}
    (hnone : ∀ x ∈ w.db.wanted, matchesCommit c x = false) :
    target w c = w := by
  have hfilt : w.db.wanted.filter (matchesCommit c) = [] :=
    List.filter_eq_nil_iff.mpr (fun x hx hmx => by rw [hnone x hx] at hmx; cases hmx)
  simp [target, hfilt]

private theorem isUsedCommit_finish_false (inv : Inv w.db) {c : Commit}
    (he : e ∈ w.db.wanted) (hm : matchesCommit c e = true) (out : Outcome) :
    isUsedCommit (finish w e out).db c = false := by
  have hnd : w.db.wanted.Nodup :=
    List.Pairwise.of_map Entry.id (fun _ _ hn eq => hn (congrArg Entry.id eq)) inv.wanted_ids_nodup
  apply List.any_eq_false.mpr
  intro x hx
  change matchesCommit c x ≠ true
  intro hmx
  have hxe := matchesCommit_unique inv (List.mem_of_mem_erase hx) he hmx hm
  subst x
  exact hnd.not_mem_erase hx

/-- Once the targeted candidate becomes unmergeable, no late decision can be used or
written back against it. This holds before the rest of the pass runs. -/
theorem conflict_unused {c : Commit} (inv : Inv w.db)
    (found : w.db.wanted.find? (fun x => x.cand.map (·.commit) == some c) = some e)
    (bad : evaluate w e.kind = .conflict)
    (b : CheckName) (d : Option Decision) :
    writeVerdict w b c d = (finish w e (.rejected .conflict), false) := by
  have he := List.mem_of_find?_eq_some found
  have hc : e.cand.map (·.commit) = some c := by simpa using List.find?_some found
  have hm : matchesCommit c e = true := by simp [matchesCommit, hc]
  obtain ⟨ec, hec, rfl⟩ := Option.map_eq_some_iff.mp hc
  have candidate : ec.commit.isCand = true := by
    rw [(inv.active_cand_wf _ he _ hec).1, mkCand_isCand]
  have fresh := inv.active_cand_not_in_db he hec
  let c := ec.commit
  have ht : target w c = finish w e (.rejected .conflict) := by
    rw [target_eq_prepare inv he hm]
    simp [prepare, bad]
  have unused : isUsedCommit (target w c).db c = false := by
    rw [ht]; exact isUsedCommit_finish_false inv he hm _
  have inactive : isActiveCand (target w c).db c = false := by
    apply List.any_eq_false.mpr
    intro x hx eq
    have hmx : matchesCommit c x = true := by simp [matchesCommit, eq]
    have hfalse := List.any_eq_false.mp unused x hx
    exact hfalse (by simpa [matchesCommit] using hmx)
  have hd : c ∉ (target w c).db.dbChain := by rw [ht]; exact fresh
  have htgt : isVerdictTarget (target w c).db c = false := by
    have hcand : c.isCand = true := candidate
    generalize c = k at hcand hd inactive ⊢
    cases k <;> simp [Commit.isCand] at hcand <;> simp [isVerdictTarget, inactive, hd]
  change writeVerdict w b c d = _
  simp only [writeVerdict, mutateVerdict, htgt, Bool.false_eq_true, ite_false, unused]
  rw [ht]

private theorem version_ended_unused {ch : ChangeId} {v : VerSeq} (inv : Inv w.db)
    (he : e ∈ w.db.wanted) (hk : e.kind = .land ch v) {out : Outcome}
    (hprep : (prepare w e).1 = finish w e out)
    (b : CheckName) (d : Option Decision) :
    let ended := finish w e out
    writeVerdict w b (.ver ch v) d =
      ({ ended with db := { ended.db with verdicts := setVerdict ended.db.verdicts b (.ver ch v) d } },
       false) := by
  have hm : matchesCommit (.ver ch v) e = true := by simp [matchesCommit, hk, entryVersion]
  have ht : target w (.ver ch v) = finish w e out := by
    rw [target_eq_prepare inv he hm, hprep]
  have unused : isUsedCommit (finish w e out).db (.ver ch v) = false :=
    isUsedCommit_finish_false inv he hm out
  simp [writeVerdict, ht, mutateVerdict, isVerdictTarget, unused]

/-- Once an active `land` entry becomes unmergeable under the current rule, a verdict on its
version commit ends that entry during target recheck and returns `used = false`, while still
recording the verdict on the version commit itself. -/
theorem version_conflict_unused {ch : ChangeId} {v : VerSeq} (inv : Inv w.db)
    (he : e ∈ w.db.wanted) (hk : e.kind = .land ch v)
    (bad : evaluate w e.kind = .conflict)
    (b : CheckName) (d : Option Decision) :
    let ended := finish w e (.rejected .conflict)
    writeVerdict w b (.ver ch v) d =
      ({ ended with db := { ended.db with verdicts := setVerdict ended.db.verdicts b (.ver ch v) d } },
       false) :=
  version_ended_unused inv he hk (by simp [prepare, bad]) b d

/-- Same when an active `land` entry's merge becomes `noop` under the current rule. -/
theorem version_noop_unused {ch : ChangeId} {v : VerSeq} (inv : Inv w.db)
    (he : e ∈ w.db.wanted) (hk : e.kind = .land ch v)
    (hnoop : evaluate w e.kind = .noop)
    (b : CheckName) (d : Option Decision) :
    let ended := finish w e .noop
    writeVerdict w b (.ver ch v) d =
      ({ ended with db := { ended.db with verdicts := setVerdict ended.db.verdicts b (.ver ch v) d } },
       false) :=
  version_ended_unused inv he hk (by simp [prepare, hnoop]) b d

/-- When the rule and material still produce the same clean candidate, a verdict on an active
`land` entry's version commit preserves the candidate and build count, returns `used = true`,
and records the version verdict before `runPass`. -/
theorem version_current_used {ch : ChangeId} {v : VerSeq} (inv : Inv w.db)
    (he : e ∈ w.db.wanted) (hk : e.kind = .land ch v)
    (hc : Current w e) (b : CheckName) (d : Option Decision) :
    writeVerdict w b (.ver ch v) d =
      ({ w with db := { w.db with verdicts := setVerdict w.db.verdicts b (.ver ch v) d } },
       true) := by
  have hm : matchesCommit (.ver ch v) e = true := by simp [matchesCommit, hk, entryVersion]
  have ht : target w (.ver ch v) = w := by
    rw [target_eq_prepare inv he hm, reuse_current hc]
  have used : isUsedCommit w.db (.ver ch v) = true :=
    List.any_eq_true.mpr ⟨e, he, by simpa [matchesCommit] using hm⟩
  simp [writeVerdict, ht, mutateVerdict, isVerdictTarget, used]

/-- A verdict on a version commit not matching any active `land` entry leaves queued entries
untouched during `target`, returns `used = false`, and still records the version verdict. -/
theorem other_version_unused {ch : ChangeId} {v : VerSeq} (inv : Inv w.db)
    (hno : ∀ x ∈ w.db.wanted, x.kind ≠ .land ch v)
    (b : CheckName) (d : Option Decision) :
    writeVerdict w b (.ver ch v) d =
      ({ w with db := { w.db with verdicts := setVerdict w.db.verdicts b (.ver ch v) d } },
       false) := by
  have hnone : ∀ x ∈ w.db.wanted, matchesCommit (.ver ch v) x = false := by
    intro x hx
    simp only [matchesCommit, Bool.or_eq_false_iff, beq_eq_false_iff_ne]
    constructor
    · intro eq
      obtain ⟨ec, hec, hce⟩ := Option.map_eq_some_iff.mp eq
      have hcand : ec.commit.isCand = true := by
        rw [(inv.active_cand_wf x hx ec hec).1, mkCand_isCand]
      rw [hce] at hcand
      simp [Commit.isCand] at hcand
    · cases hk : x.kind with
      | land c' v' =>
        simp only [entryVersion, ne_eq, Option.some.injEq, Commit.ver.injEq]
        rintro ⟨rfl, rfl⟩
        exact hno x hx hk
      | revert _ => simp [entryVersion]
      | rollback _ _ => simp [entryVersion]
  have ht : target w (.ver ch v) = w := target_unmatched hnone
  have unused : isUsedCommit w.db (.ver ch v) = false :=
    List.any_eq_false.mpr fun x hx => by
      have h := hnone x hx
      simp [matchesCommit] at h ⊢
      exact h
  simp [writeVerdict, ht, mutateVerdict, isVerdictTarget, unused]

def Waiting (w : World) (e : Entry) : Prop :=
  Current w e ∧ firstFail w.db.required w.db.verdicts e = none ∧
    allPass w.db.required w.db.verdicts e = false

private theorem scan_waiting (p q : List Entry) (hp : ∀ x ∈ p, Waiting w x) :
    scan w (p ++ q) = scan w q := by
  induction p with
  | nil => rfl
  | cons x xs ih =>
    obtain ⟨hc, hf, ha⟩ := hp x (by simp)
    simp [scan, reuse_current hc, review, hf, hc.1, ha,
      ih (fun y hy => hp y (List.mem_cons_of_mem x hy))]

theorem queue_quiescent (href : w.db.refChain = w.db.dbChain)
    (hq : ∀ x ∈ w.db.wanted, Waiting w x) : (step w .queue).world = w := by
  have hscan := scan_waiting _ [] hq
  rw [List.append_nil, scan] at hscan
  simp [step, reconcile, href, runPass, rounds, hscan]

/-- Retrying the same queued version on a stable, waiting queue preserves all state. -/
theorem retry_active (href : w.db.refChain = w.db.dbChain)
    (hq : ∀ x ∈ w.db.wanted, Waiting w x) {ch : ChangeId} {v : VerSeq}
    (open_ : ch ∉ w.db.closed) (he : e ∈ w.db.wanted) (hk : e.kind = .land ch v) (t : Nat) :
    (step w (.enqueue (.land ch v) t)).world = w := by
  have ha : w.db.wanted.any (·.kind == .land ch v) = true :=
    List.any_eq_true.mpr ⟨e, he, by simp [hk]⟩
  have hpass : runPass w = w := by simpa [step, reconcile, href] using queue_quiescent href hq
  have hm : enqueue w (.land ch v) t = (w, "already_queued") := by
    simp [enqueue, enqueueNote, lookupState, mutateEnqueue, open_, ha]
  simp [step, reconcile, href, hm, postEnqueue, requestKind, ha, hpass]

def Approved (s : State) (x : Entry) : Prop :=
  ∀ b ∈ s.required,
    ((x.cand.map (·.commit)).bind (s.verdicts b) = some .pass ∨
      (entryVersion x.kind).bind (s.verdicts b) = some .pass) ∧
    (x.cand.map (·.commit)).bind (s.verdicts b) ≠ some .fail ∧
    (entryVersion x.kind).bind (s.verdicts b) ≠ some .fail

private theorem approved_of_allPass {s : State} (h : allPass s.required s.verdicts e = true) :
    Approved s e := by
  intro b hb
  have he := beq_iff_eq.mp (List.all_eq_true.mp h b hb)
  simp only [entryEffVerdict, effVerdict] at he
  split at he
  · contradiction
  · rename_i hf
    split at he
    · rename_i hp
      simp only [Bool.or_eq_true, beq_iff_eq, not_or] at hp hf
      exact ⟨hp, hf⟩
    · split at he <;> contradiction

def SoundLanding (w after : World) (entries : List Entry) : Prop :=
    ∃ before checked x y lines,
      x ∈ entries ∧ y.kind = x.kind ∧
      prepare before x = (checked, some y) ∧
      evaluate before x.kind = .clean lines ∧
      y.cand = some ⟨mkCand (dbMain before.db) x.id x.kind, dbMain before.db⟩ ∧
      Approved after.db y ∧ after.db.required = w.db.required ∧
      after.db.refChain = mkCand (dbMain w.db) x.id x.kind :: w.db.refChain ∧
      before.union = w.union ∧ before.db.dbChain = w.db.dbChain ∧
      before.db.required = w.db.required

/-- Any scan that updates the reference first obtained a clean result for the
current main and rule and checked *that* commit and version under the current list. -/
theorem scan_landing_sound (entries : List Entry) {after : World}
    (moved : scan w entries = (after, true)) : SoundLanding w after entries := by
  induction entries generalizing w with
  | nil => cases moved
  | cons e es ih =>
    have later (next : World) (hu : next.union = w.union) (href : next.db.refChain = w.db.refChain)
        (hm : next.db.dbChain = w.db.dbChain) (hr : next.db.required = w.db.required)
        (hs : scan next es = (after, true)) : SoundLanding w after (e :: es) := by
      obtain ⟨a, b, x, y, ls, hx, hrest⟩ := ih hs
      simp only [hu, hm, hr, href, dbMain] at hrest
      exact ⟨a, b, x, y, ls, List.mem_cons_of_mem e hx, hrest⟩
    rw [scan] at moved
    cases hp : prepare w e with
    | mk next ready =>
      rw [hp] at moved
      have stable : next.union = w.union ∧ next.db.refChain = w.db.refChain ∧
          next.db.dbChain = w.db.dbChain ∧
          next.db.required = w.db.required := by
        simp only [prepare, install] at hp
        split at hp
        · cases hp; exact ⟨rfl, rfl, rfl, rfl⟩
        · cases hp; exact ⟨rfl, rfl, rfl, rfl⟩
        · split at hp <;> cases hp <;> exact ⟨rfl, rfl, rfl, rfl⟩
      obtain ⟨hu, href, hm, hr⟩ := stable
      cases ready with
      | none => exact later next hu href hm hr moved
      | some y =>
        obtain ⟨_, hk, hc, _, _, lines, he⟩ := prepared_commit hp
        simp only [review, hc] at moved
        cases hf : firstFail next.db.required next.db.verdicts y with
        | some b =>
          rw [hf] at moved
          exact later (finish next y (.rejected (.hook b))) hu href hm hr moved
        | none =>
          rw [hf] at moved
          dsimp only at moved
          split at moved
          · rename_i ha
            simp only [Bool.and_eq_true] at ha
            cases moved
            exact ⟨w, next, e, y, lines, by simp, hk, hp, he, hc, approved_of_allPass ha.2,
              hr, congrArg (List.cons _) href, rfl, rfl, rfl⟩
          · exact later next hu href hm hr moved

/-- At a stable observation, a ready entry after a waiting prefix moves the ref
in the next scan, regardless of the suffix. This is a local progress result. -/
theorem ready_progress {p q : List Entry} (hp : ∀ x ∈ p, Waiting w x)
    (hc : Current w e) (hf : firstFail w.db.required w.db.verdicts e = none)
    (ha : allPass w.db.required w.db.verdicts e = true) :
    scan w (p ++ e :: q) =
      ({ w with db := { w.db with
          refChain := mkCand (dbMain w.db) e.id e.kind :: w.db.refChain } }, true) := by
  rw [scan_waiting _ _ hp]
  simp [scan, reuse_current hc, review, hf, hc.1, ha]

/-! ## Counterexamples (candidate-only `target` vs fixed `target`) and controls -/

/-- Buggy candidate-only `target` that omitted `land` version commits before verdict writes. -/
def candOnlyTarget (w : World) (c : Commit) : World :=
  match w.db.wanted.find? (fun e => e.cand.map (·.commit) == some c) with
  | none => w
  | some e => (prepare w e).1

def candOnlyWriteVerdict (w : World) (by_ : CheckName) (c : Commit) (d : Option Decision) :
    World × Bool :=
  let checked := candOnlyTarget w c
  ({ checked with db := mutateVerdict by_ c d checked.db }, isUsedCommit checked.db c)

def candOnlyVerdictStep (before : World) (by_ : CheckName) (c : Commit) (d : Option Decision) :
    Reply :=
  let (next, used) := candOnlyWriteVerdict (reconcile before) by_ c d
  { world := runPass next false, note := "ok", used := some used }

/-- Land `1:1`, require `ci`, enable `union`, enqueue `2:2`, disable `union`, then read `main`. -/
def versionConflictState : World :=
  run { db := initState [] } [
    .enqueue (.land 1 1) 0, .setChecks ["ci"], .setUnion true,
    .enqueue (.land 2 2) 1, .setUnion false, .main
  ]

/-- Same setup with `union` kept enabled (unchanged-rule control). -/
def versionUnchangedState : World :=
  run { db := initState [] } [
    .enqueue (.land 1 1) 0, .setChecks ["ci"], .setUnion true,
    .enqueue (.land 2 2) 1, .main
  ]

/-- Two-entry setup: `#2` (`revert first`) is ready after dropping `lint`, while `#3` (`land 2 2`)
conflicts on `first` once `union` is disabled and `main` is read. -/
def versionBeforePassState : World :=
  let first := mkCand .init 1 (.land 1 1)
  let rev := mkCand first 2 (.revert first)
  run { db := initState [] } [
    .enqueue (.land 1 1) 0, .setChecks ["ci", "lint"], .enqueue (.revert first) 1,
    .verdict "ci" rev (some .pass), .setUnion true, .enqueue (.land 2 2) 2,
    .setChecks ["ci"], .setUnion false, .main
  ]

/-- Counterexample 1: for all four verdict values on the conflicting `land` version commit,
candidate-only `target` wrongly returns `used = true`, whereas fixed `step` returns `used = false`,
ends `#2` as conflict, and still records `d` on `Commit.ver 2 2`. -/
theorem candOnly_version_conflict_counterexample :
    ∀ d ∈ [some Decision.pass, some .fail, some .pending, none],
      (candOnlyVerdictStep versionConflictState "ci" (.ver 2 2) d).used = some true ∧
      (step versionConflictState (.verdict "ci" (.ver 2 2) d)).used = some false ∧
      (step versionConflictState (.verdict "ci" (.ver 2 2) d)).world.db.wanted = [] ∧
      (step versionConflictState (.verdict "ci" (.ver 2 2) d)).world.db.verdicts "ci" (.ver 2 2) = d := by
  decide

/-- Counterexample 2: with an earlier ready `revert` ahead of conflicting `#3` (`land 2 2`),
candidate-only `target` on `Commit.ver 2 2` wrongly returns `used = true` and lets `#3` survive on
top of the revert, whereas fixed `step` (matching `pass.rs::recheck_target`) rechecks `#3` first,
returns `used = false`, and ends `#3` as conflict before `#2` lands. -/
theorem candOnly_target_before_pass_counterexample :
    let buggy := candOnlyVerdictStep versionBeforePassState "lint" (.ver 2 2) (some .pass)
    let fixed := step versionBeforePassState (.verdict "lint" (.ver 2 2) (some .pass))
    buggy.used = some true ∧ buggy.world.db.wanted.map (·.id) = [3] ∧
    fixed.used = some false ∧ fixed.world.db.wanted = [] ∧
    (fixed.world.db.outcomes.filter (·.id == 3)).map (·.outcome) = [.rejected .conflict] := by
  decide

/-- Different-version control: a verdict on `Commit.ver 2 1` does not touch `#3` (`land 2 2`) on
`versionBeforePassState` (so `#3` survives on top of `#2`) and returns `used = false` without
landing `#2` on `versionUnchangedState`. -/
theorem other_version_control_concrete :
    let r1 := step versionBeforePassState (.verdict "lint" (.ver 2 1) (some .pass))
    let r2 := step versionUnchangedState (.verdict "ci" (.ver 2 1) (some .pass))
    r1.used = some false ∧ r1.world.db.wanted.map (·.id) = [3] ∧
    r2.used = some false ∧ r2.world.db.wanted.map (·.id) = [2] := by
  decide

/-- Unchanged-rule control: when `union` stays enabled, a `pass` verdict on `Commit.ver 2 2`
returns `used = true`, reuses the existing candidate without extra builds, and lands `#2`. -/
theorem unchanged_rule_control_concrete :
    let r := step versionUnchangedState (.verdict "ci" (.ver 2 2) (some .pass))
    r.used = some true ∧ r.world.db.wanted = [] ∧
    r.world.builds.length = versionUnchangedState.builds.length ∧
    r.world.db.landings.length = 2 := by
  decide

end QueueV3.Rules
