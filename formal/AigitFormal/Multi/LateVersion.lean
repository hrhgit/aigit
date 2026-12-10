import AigitFormal.Multi.Safety

/-!
# Multi-machine protocol: Late-version landing recovery (Property 6, Rule 4 / F-09)

Proves `late_version_recovers_landing`: when a landing commit for `vr.ver` arrives on `m.main`
before `vr.ver` itself is received, running `doSyncReceiveVersions` recovers `vr.ver` into
`m.knownVersions` and recomputes its `LandingRec`, under the faithful precondition that `ch`
is not already closed on `m` (matching real `publish`, F-09).
-/

namespace Multi

theorem receiveOneVersion_known_mono {cfg : Cfg} {d : Dag} {m : MachineId}
    {ms : MachineState} {ver : CommitId} {fl : Bool} {v : CommitId}
    (hv : v ∈ ms.knownVersions) :
    v ∈ (receiveOneVersion cfg d m ms ver fl).knownVersions := by
  unfold receiveOneVersion; dsimp only
  cases commitVersionInfo d ver with
  | none => exact hv
  | some info =>
    dsimp only
    split
    · exact hv
    · cases findChange ms.changes info.1 with
      | none =>
        dsimp only [reconcileChangesOnMain]; unfold appendUnique
        split
        · exact hv
        · exact List.mem_append_left _ hv
      | some _ =>
        dsimp only
        split
        · exact hv
        · split
          · split
            · exact hv
            · dsimp only [reconcileChangesOnMain]; unfold appendUnique
              split
              · exact hv
              · exact List.mem_append_left _ hv
          · split
            · exact hv
            · dsimp only [reconcileChangesOnMain]; unfold appendUnique
              split
              · exact hv
              · exact List.mem_append_left _ hv

theorem receiveOneVersion_main_online_eq (cfg : Cfg) (d : Dag) (m : MachineId)
    (ms : MachineState) (ver : CommitId) (fl : Bool) :
    (receiveOneVersion cfg d m ms ver fl).main = ms.main ∧
    (receiveOneVersion cfg d m ms ver fl).online = ms.online := by
  unfold receiveOneVersion; dsimp only
  cases commitVersionInfo d ver with
  | none => exact ⟨rfl, rfl⟩
  | some info =>
    dsimp only
    split
    · exact ⟨rfl, rfl⟩
    · cases findChange ms.changes info.1 with
      | none => exact ⟨rfl, rfl⟩
      | some _ =>
        dsimp only
        split
        · exact ⟨rfl, rfl⟩
        · split
          · split <;> exact ⟨rfl, rfl⟩
          · split <;> exact ⟨rfl, rfl⟩

private theorem findChange_reconcile_open {cfg : Cfg} {d : Dag} {ms : MachineState}
    {ch : ChangeId} (hopen : ∀ e, findChange ms.changes ch = some e → e.closed = none) :
    ∀ e, findChange (reconcileChangesOnMain cfg d ms).changes ch = some e → e.closed = none := by
  unfold reconcileChangesOnMain findChange; dsimp only
  intro e he
  let f : ChangeEntry → ChangeEntry := fun x =>
    match x.closed with
    | none => x
    | some .landed =>
      let nowLive :=
        if cfg.literalCloseOnlyKnown then
          (computeLandings cfg.naiveDoubleLandRevert d ms.main ms.knownVersions).any
            fun r => r.change == x.id && r.live
        else changeHasAnyTrunkLiveLanding cfg.naiveDoubleLandRevert d ms.main x.id
      if !nowLive then { x with closed := none } else x
    | some .closed => x
  have hfid : ∀ x, (f x).id = x.id := fun x => by
    dsimp only [f]; cases x.closed with
    | none => rfl
    | some r => cases r with
      | closed => rfl
      | landed => dsimp only; split <;> (split <;> rfl)
  have hfnone : ∀ x, x.closed = none → f x = x := fun x hx => by
    dsimp only [f]; rw [hx]
  have haux : ∀ (cs : List ChangeEntry),
      (∀ e0, cs.find? (fun x => x.id == ch) = some e0 → e0.closed = none) →
      ∀ e1, (cs.map f).find? (fun x => x.id == ch) = some e1 → e1.closed = none := by
    intro cs; induction cs with
    | nil => intro _ _ h; cases h
    | cons x rest ih =>
      intro h0 e1 h1
      simp only [List.map_cons, List.find?_cons] at h0 h1
      rw [hfid x] at h1
      cases hx : (x.id == ch) with
      | true =>
        simp only [hx] at h0 h1
        have hx0 := h0 x rfl
        rw [hfnone x hx0] at h1
        injection h1 with heq; rw [← heq]; exact hx0
      | false =>
        simp only [hx] at h0 h1; exact ih h0 e1 h1
  exact haux ms.changes hopen e he

private theorem findChange_upsert_open {cs : List ChangeEntry} {entry : ChangeEntry} {ch : ChangeId}
    (hopen : ∀ e, findChange cs ch = some e → e.closed = none)
    (hent : entry.id = ch → entry.closed = none) :
    ∀ e, findChange (upsertChange cs entry) ch = some e → e.closed = none := by
  unfold findChange at hopen ⊢
  induction cs with
  | nil =>
    intro e he; simp only [upsertChange, List.find?_cons] at he
    cases h : (entry.id == ch)
    · simp only [h, List.find?_nil] at he; cases he
    · simp only [h, Option.some.injEq] at he; subst he; exact hent (beq_iff_eq.mp h)
  | cons x rest ih =>
    intro e he; unfold upsertChange at he
    cases hxe : (x.id == entry.id) with
    | true =>
      have hxeq : x.id = entry.id := beq_iff_eq.mp hxe
      simp only [hxe, ↓reduceIte, List.find?_cons] at he
      simp only [List.find?_cons] at hopen
      cases hec : (entry.id == ch)
      · rw [hxeq, hec] at hopen; rw [hec] at he; exact hopen e he
      · rw [hec] at he; injection he with h; subst h; exact hent (beq_iff_eq.mp hec)
    | false =>
      simp only [hxe, Bool.false_eq_true, ↓reduceIte, List.find?_cons] at he
      simp only [List.find?_cons] at hopen
      cases hxc : (x.id == ch)
      · rw [hxc] at hopen he; exact ih hopen e he
      · rw [hxc] at hopen he; injection he with h; subst h; exact hopen x rfl

private theorem receiveOneVersion_preserves_open {cfg : Cfg} {d : Dag} {m : MachineId}
    {ms : MachineState} {ver : CommitId} {fl : Bool} {ch : ChangeId}
    (hopen : ∀ e, findChange ms.changes ch = some e → e.closed = none) :
    ∀ e, findChange (receiveOneVersion cfg d m ms ver fl).changes ch = some e → e.closed = none := by
  unfold receiveOneVersion; dsimp only
  cases commitVersionInfo d ver with
  | none => exact hopen
  | some info =>
    dsimp only
    split
    · exact hopen
    · cases hfc : findChange ms.changes info.1 with
      | none =>
        apply findChange_reconcile_open
        exact findChange_upsert_open hopen (fun _ => rfl)
      | some e0 =>
        dsimp only
        split
        · exact hopen
        · rename_i hnotc
          have he0c : e0.closed = none := by
            cases h0 : e0.closed
            · rfl
            · simp [h0] at hnotc
          split
          · split
            · exact hopen
            · exact findChange_reconcile_open hopen
          · split
            · exact hopen
            · apply findChange_reconcile_open
              exact findChange_upsert_open hopen (fun _ => he0c)

private theorem receiveOneVersion_adds_fromLanding {cfg : Cfg} {d : Dag} {m : MachineId}
    {ms : MachineState} {ver : CommitId} {ch : ChangeId} {vs : Nat} {owner : MachineId}
    {base : CommitId}
    (hinfo : commitVersionInfo d ver = some (ch, vs, owner, base))
    (how : owner ≠ m) (hbase : isAncestor d base ms.main = true)
    (hopen : ∀ e, findChange ms.changes ch = some e → e.closed = none) :
    ver ∈ (receiveOneVersion cfg d m ms ver true).knownVersions := by
  unfold receiveOneVersion; rw [hinfo]
  have hcond : (owner == m || !isAncestor d base ms.main) = false := by
    simp [beq_false_of_ne how, hbase]
  simp only [hcond, Bool.false_eq_true, ↓reduceIte]
  cases hfc : findChange ms.changes ch with
  | none =>
    dsimp only [reconcileChangesOnMain]; unfold appendUnique
    split
    · rename_i hc; exact List.mem_of_elem_eq_true hc
    · exact List.mem_append_right _ (List.Mem.head _)
  | some e =>
    have hec : e.closed = none := hopen e hfc
    simp only [hec, Option.isSome_none, Bool.false_eq_true, ↓reduceIte]
    split
    · rename_i hc; exact List.mem_of_elem_eq_true hc
    · dsimp only [reconcileChangesOnMain]; unfold appendUnique
      split
      · rename_i hc; exact List.mem_of_elem_eq_true hc
      · exact List.mem_append_right _ (List.Mem.head _)

private theorem receiveLandedFromSheet_preserves {cfg : Cfg} {d : Dag} {m : MachineId}
    {sheet : StatusSheet} {allowNew : Bool} {ch : ChangeId} {acc : MachineState}
    (hopen : ∀ e, findChange acc.changes ch = some e → e.closed = none) :
    (receiveLandedFromSheet cfg d m acc sheet allowNew).main = acc.main ∧
    (receiveLandedFromSheet cfg d m acc sheet allowNew).online = acc.online ∧
    (∀ e, findChange (receiveLandedFromSheet cfg d m acc sheet allowNew).changes ch = some e → e.closed = none) := by
  unfold receiveLandedFromSheet; generalize sheet.landed = les
  induction les generalizing acc with
  | nil => exact ⟨rfl, rfl, hopen⟩
  | cons le rest ih =>
    simp only [List.foldl_cons]
    have hstep : let a1 := if (decide (le.ver < d.length) && !acc.knownVersions.contains le.ver) then
        if (match findChange acc.changes le.change with | some e => e.closed.isNone | none => allowNew) then
          receiveOneVersion cfg d m acc le.ver true else acc
        else acc
      a1.main = acc.main ∧ a1.online = acc.online ∧
      (∀ e, findChange a1.changes ch = some e → e.closed = none) := by
      dsimp only
      split
      · cases findChange acc.changes le.change <;> dsimp only <;>
          (split; exact ⟨(receiveOneVersion_main_online_eq ..).1, (receiveOneVersion_main_online_eq ..).2,
                         receiveOneVersion_preserves_open hopen⟩; exact ⟨rfl, rfl, hopen⟩)
      · exact ⟨rfl, rfl, hopen⟩
    have hres := ih hstep.2.2
    exact ⟨hres.1.trans hstep.1, hres.2.1.trans hstep.2.1, hres.2.2⟩

/-- If a landing commit for version `vr.ver` already arrived on `m.main` before `vr.ver` was
received, and change `ch` is not already closed on `m` (Rule 4 / F-09), running
`doSyncReceiveVersions` recovers `vr.ver` into `m.knownVersions` and recomputes its `LandingRec`. -/
theorem late_version_recovers_landing {cfg : Cfg} {s : State} (hi : FullBasicInv cfg s)
    {m : MachineId} {vr : VersionRef} {ch : ChangeId} {vs : Nat} {owner : MachineId}
    {base : CommitId}
    (hon : (s.machines m).online = true)
    (hnotf : (s.machines m).forgotten = false)
    (hnotd : (s.machines m).dupMachine = false)
    (hvr : vr ∈ s.remote.versionRefs)
    (hvrOwn : vr.owner ≠ m) (hvrCh : vr.change = ch)
    (hlanded : (landingCommitsFor s.dag (s.machines m).main ch vr.ver).isEmpty = false)
    (hinfo : commitVersionInfo s.dag vr.ver = some (ch, vs, owner, base))
    (how : owner ≠ m) (hbase : isAncestor s.dag base (s.machines m).main = true)
    (hopen : ∀ e, findChange (s.machines m).changes ch = some e → e.closed = none) :
    let s' := doSyncReceiveVersions cfg s m
    vr.ver ∈ (s'.machines m).knownVersions ∧
    (s'.machines m).cachedLandings.find? (fun r => r.ver == vr.ver) =
      some { ver := vr.ver, change := ch,
             live := liveVersion cfg.naiveDoubleLandRevert s'.dag (s'.machines m).main ch vr.ver,
             commits := landingCommitsFor s'.dag (s'.machines m).main ch vr.ver } := by
  have hi' := doSyncReceiveVersions_fullBasicInv hi m
  have hstep1 : ∀ (ps : List (MachineId × RemoteSheet)) (acc : MachineState),
      (∀ e, findChange acc.changes ch = some e → e.closed = none) →
      let a1 := ps.foldl (fun acc p =>
        if p.1 == m then acc
        else match p.2 with
          | .forgotten _ => acc
          | .active sheet =>
            let accA := sheet.changes.foldl (fun acc2 c =>
              if c.2 < s.dag.length then receiveOneVersion cfg s.dag m acc2 c.2 false else acc2) acc
            receiveLandedFromSheet cfg s.dag m accA sheet true) acc
      a1.main = acc.main ∧ a1.online = acc.online ∧
      (∀ e, findChange a1.changes ch = some e → e.closed = none) := by
    intro ps; induction ps with
    | nil => intro _ h; exact ⟨rfl, rfl, h⟩
    | cons p rest ih =>
      intro acc h; simp only [List.foldl_cons]
      have hp1 : let a0 := if p.1 == m then acc
        else match p.2 with
          | .forgotten _ => acc
          | .active sheet =>
            let accA := sheet.changes.foldl (fun acc2 c =>
              if c.2 < s.dag.length then receiveOneVersion cfg s.dag m acc2 c.2 false else acc2) acc
            receiveLandedFromSheet cfg s.dag m accA sheet true
        a0.main = acc.main ∧ a0.online = acc.online ∧
        (∀ e, findChange a0.changes ch = some e → e.closed = none) := by
        dsimp only
        split
        · exact ⟨rfl, rfl, h⟩
        · cases p.2 with
          | forgotten _ => exact ⟨rfl, rfl, h⟩
          | active sheet =>
            have hch : ∀ (cs : List (ChangeId × CommitId)) (a0 : MachineState),
                (∀ e, findChange a0.changes ch = some e → e.closed = none) →
                let a' := cs.foldl (fun acc2 c =>
                  if c.2 < s.dag.length then receiveOneVersion cfg s.dag m acc2 c.2 false else acc2) a0
                a'.main = a0.main ∧ a'.online = a0.online ∧
                (∀ e, findChange a'.changes ch = some e → e.closed = none) := by
              intro cs; induction cs with
              | nil => intro _ ho; exact ⟨rfl, rfl, ho⟩
              | cons c crest ih2 =>
                intro a0 ho; simp only [List.foldl_cons]
                have hc1 : let b := if c.2 < s.dag.length then receiveOneVersion cfg s.dag m a0 c.2 false else a0
                  b.main = a0.main ∧ b.online = a0.online ∧
                  (∀ e, findChange b.changes ch = some e → e.closed = none) := by
                  dsimp only
                  split
                  · exact ⟨(receiveOneVersion_main_online_eq ..).1, (receiveOneVersion_main_online_eq ..).2,
                           receiveOneVersion_preserves_open ho⟩
                  · exact ⟨rfl, rfl, ho⟩
                have hr := ih2 _ hc1.2.2
                exact ⟨hr.1.trans hc1.1, hr.2.1.trans hc1.2.1, hr.2.2⟩
            have hA := hch sheet.changes acc h
            have hB := receiveLandedFromSheet_preserves (cfg := cfg) (d := s.dag) (m := m)
              (sheet := sheet) (allowNew := true) hA.2.2
            exact ⟨hB.1.trans hA.1, hB.2.1.trans hA.2.1, hB.2.2⟩
      have hres := ih _ hp1.2.2
      exact ⟨hres.1.trans hp1.1, hres.2.1.trans hp1.2.1, hres.2.2⟩
  have hstep2Mono : ∀ (vrs : List VersionRef) (acc : MachineState) (v : CommitId),
      v ∈ acc.knownVersions →
      v ∈ (vrs.foldl (fun acc x =>
        if x.owner == m then acc
        else if !(landingCommitsFor s.dag acc.main x.change x.ver).isEmpty then
          receiveOneVersion cfg s.dag m acc x.ver true
        else acc) acc).knownVersions := by
    intro vrs; induction vrs with
    | nil => intro _ _ hv; exact hv
    | cons x rest ih =>
      intro acc v hv; simp only [List.foldl_cons]; apply ih
      split
      · exact hv
      · split
        · exact receiveOneVersion_known_mono hv
        · exact hv
  have hstep2Main : ∀ (vrs : List VersionRef) (acc : MachineState),
      (vrs.foldl (fun acc x =>
        if x.owner == m then acc
        else if !(landingCommitsFor s.dag acc.main x.change x.ver).isEmpty then
          receiveOneVersion cfg s.dag m acc x.ver true
        else acc) acc).main = acc.main := by
    intro vrs; induction vrs with
    | nil => intro _; rfl
    | cons x rest ih =>
      intro acc; simp only [List.foldl_cons]; rw [ih]
      split
      · rfl
      · split
        · exact (receiveOneVersion_main_online_eq ..).1
        · rfl
  have hstep2Add : ∀ (vrs : List VersionRef) (acc : MachineState),
      vr ∈ vrs → acc.main = (s.machines m).main →
      (∀ e, findChange acc.changes ch = some e → e.closed = none) →
      vr.ver ∈ (vrs.foldl (fun acc x =>
        if x.owner == m then acc
        else if !(landingCommitsFor s.dag acc.main x.change x.ver).isEmpty then
          receiveOneVersion cfg s.dag m acc x.ver true
        else acc) acc).knownVersions := by
    intro vrs; induction vrs with
    | nil => intro _ h; cases h
    | cons x rest ih =>
      intro acc hmem hma hopenA
      simp only [List.foldl_cons, List.mem_cons] at hmem ⊢
      rcases hmem with rfl | hrest
      · apply hstep2Mono
        have h1 : (vr.owner == m) = false := beq_false_of_ne hvrOwn
        have h2 : (!(landingCommitsFor s.dag acc.main vr.change vr.ver).isEmpty) = true := by
          rw [hma, hvrCh, hlanded]; rfl
        simp only [h1, Bool.false_eq_true, ↓reduceIte, h2]
        exact receiveOneVersion_adds_fromLanding hinfo how (hma ▸ hbase) hopenA
      · apply ih _ hrest
        · split
          · exact hma
          · split
            · rw [(receiveOneVersion_main_online_eq ..).1]; exact hma
            · exact hma
        · split
          · exact hopenA
          · split
            · exact receiveOneVersion_preserves_open hopenA
            · exact hopenA
  have hs1 := hstep1 (s.machines m).acceptedSheets (s.machines m) hopen
  have hguard : ((s.machines m).forgotten || (s.machines m).dupMachine) = false := by
    simp [hnotf, hnotd]
  have hon1 : ((s.machines m).acceptedSheets.foldl (fun acc x =>
      if x.1 == m then acc
      else match x.2 with
        | .forgotten _ => acc
        | .active sheet =>
          receiveLandedFromSheet cfg s.dag m
            (sheet.changes.foldl (fun acc2 c =>
              if c.2 < s.dag.length then receiveOneVersion cfg s.dag m acc2 c.2 false else acc2) acc)
            sheet true) (s.machines m)).online = true :=
    hs1.2.1.trans hon
  have hkv : vr.ver ∈ ((doSyncReceiveVersions cfg s m).machines m).knownVersions := by
    unfold doSyncReceiveVersions; dsimp only
    simp only [hguard, Bool.false_eq_true, ↓reduceIte, updMachine_same]
    split
    · exact hstep2Add s.remote.versionRefs _ hvr hs1.1 hs1.2.2
    · rename_i hno; exact absurd hon1 hno
  have hmainEq : ((doSyncReceiveVersions cfg s m).machines m).main = (s.machines m).main := by
    unfold doSyncReceiveVersions; dsimp only
    simp only [hguard, Bool.false_eq_true, ↓reduceIte, updMachine_same]
    split
    · rw [hstep2Main]; exact hs1.1
    · exact hs1.1
  have hdagEq : (doSyncReceiveVersions cfg s m).dag = s.dag := by
    unfold doSyncReceiveVersions; dsimp only; simp only [hguard, Bool.false_eq_true, ↓reduceIte]
  refine ⟨hkv, ?_⟩
  rw [hi'.landingsMatch m, find_computeLandings _ _ _ vr.ver _ hkv]
  unfold landingRecFor; dsimp only
  rw [hdagEq, hmainEq, hinfo]; dsimp only; rw [hlanded]; rfl

end Multi
