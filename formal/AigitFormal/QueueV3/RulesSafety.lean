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

/-- Once the targeted candidate becomes unmergeable, no late decision can be used or
written back against it. This holds before the rest of the pass runs. -/
theorem conflict_unused {c : Commit} (inv : Inv w.db)
    (found : w.db.wanted.find? (fun x => x.cand.map (·.commit) == some c) = some e)
    (bad : evaluate w e.kind = .conflict)
    (b : CheckName) (d : Option Decision) :
    writeVerdict w b c d = (finish w e (.rejected .conflict), false) := by
  have he := List.mem_of_find?_eq_some found
  have hc : e.cand.map (·.commit) = some c := by simpa using List.find?_some found
  obtain ⟨ec, hec, rfl⟩ := Option.map_eq_some_iff.mp hc
  have candidate : ec.commit.isCand = true := by
    rw [(inv.active_cand_wf _ he _ hec).1, mkCand_isCand]
  have fresh := inv.active_cand_not_in_db he hec
  let c := ec.commit
  have ht : target w c = finish w e (.rejected .conflict) := by
    simp [target, c, found, prepare, bad]
  have gone : ∀ x ∈ (target w c).db.wanted, x.cand.map (·.commit) ≠ some c := by
    rw [ht]
    intro x hx eq
    obtain ⟨xc, hxc, same⟩ := Option.map_eq_some_iff.mp eq
    have hxe := inv.active_cand_unique (List.mem_of_mem_erase hx) he hxc hec same
    have nd : w.db.wanted.Nodup :=
      List.Pairwise.of_map Entry.id (fun _ _ hn eq => hn (congrArg Entry.id eq)) inv.wanted_ids_nodup
    subst x
    exact nd.not_mem_erase hx
  have inactive : isActiveCand (target w c).db c = false := by
    exact List.any_eq_false.mpr fun x hx eq => gone x hx (beq_iff_eq.mp eq)
  have unused : isUsedCommit (target w c).db c = false := by
    apply List.any_eq_false.mpr
    intro x hx
    have hv : entryVersion x.kind ≠ some c := by
      cases x.kind <;> simp [entryVersion]
      intro eq
      have hcand : c.isCand = true := candidate
      rw [← eq] at hcand
      contradiction
    simp [gone x hx, hv]
  have hd : c ∉ (target w c).db.dbChain := by rw [ht]; exact fresh
  have htgt : isVerdictTarget (target w c).db c = false := by
    have hcand : c.isCand = true := candidate
    generalize c = k at hcand hd inactive ⊢
    cases k <;> simp [Commit.isCand] at hcand <;> simp [isVerdictTarget, inactive, hd]
  change writeVerdict w b c d = _
  simp only [writeVerdict, mutateVerdict, htgt, Bool.false_eq_true, ite_false, unused]
  rw [ht]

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

end QueueV3.Rules
