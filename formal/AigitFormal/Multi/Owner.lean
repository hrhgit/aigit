import AigitFormal.Multi.Restart

/-!
# Multi-machine protocol: Property 7 (`改动开关跟归属走`)

Proves all facets of Property 7 (`docs/multi/testing.md`, `docs/multi/versions.md`, plus
Question 4 fixes):
* `missing_sheet_keeps_open` & `resetRemote_keeps_open`: when a remote status sheet is missing
  (or the remote is replaced with an empty repo), open changes are never closed.
* `stale_sheet_ignored` & `acceptRemoteSheet_seq_mono`: older/duplicate status sheets arriving
  out of order never overwrite a newer sheet or `.forgotten`.
* `forgotten_closes_all`: a `.forgotten` sheet closes all open changes owned by that machine.
* `landing_entry_closes_when_live` & `landing_entry_reverted_stays_open`: a `{ landing: L }`
  sheet entry closes the change with `.landed` iff `L` is currently live on `m.main`, and leaves
  it open when `L` was reverted by `抢输`.
* `change_open_follows_owner`: once converged to the same shared commit `sh` with `owner`'s
  status sheet pulled, `m`'s close state for every change owned by `owner` matches `owner`
  (open → stays open; closed `.landed` → closed `.landed`; closed `.closed` → closed `.closed`).
-/

namespace Multi

/-! ## Missing sheet & empty remote reset -/

/-- When `m` has no pulled status sheet for `e.owner`, `closeOneChange {}` leaves `e` unchanged. -/
theorem closeOneChange_missing_sheet (s : State) (m : MachineId) (ms : MachineState)
    (e : ChangeEntry) (hnone : findRemoteSheet ms.sync.pulledSheets e.owner = none) :
    closeOneChange {} s m ms e = e := by
  unfold closeOneChange
  by_cases h1 : (e.owner == m || e.closed.isSome) = true
  · simp [h1]
  · simp only [h1, Bool.false_eq_true, ↓reduceIte, hnone]

/-- When `m` has no pulled status sheet for `owner`, `doSyncCloseRemote {}` leaves every change
owned by `owner` untouched (in particular, open changes remain open). -/
theorem missing_sheet_keeps_open {s : State} {m owner : MachineId}
    (hnone : findRemoteSheet (s.machines m).sync.pulledSheets owner = none)
    {e : ChangeEntry} (he : e ∈ (s.machines m).changes) (hown : e.owner = owner) :
    e ∈ ((doSyncCloseRemote {} s m).machines m).changes := by
  unfold doSyncCloseRemote; dsimp only
  split
  · exact he
  · dsimp only; rw [updMachine_same, List.mem_map]
    refine ⟨e, he, closeOneChange_missing_sheet s m (s.machines m) e (hown ▸ hnone)⟩

/-- After the remote is wiped (`resetRemote`), killing `m`'s sync and running `syncPull` +
`syncCloseRemote` leaves every change of `m` untouched (no open change is falsely closed). -/
theorem resetRemote_keeps_open (s : State) (m : MachineId) :
    let s' := run {} s [.resetRemote, .killSync m, .syncPull m, .syncCloseRemote m]
    (s'.machines m).changes = (s.machines m).changes := by
  dsimp only [run, List.foldl_cons, List.foldl_nil, step,
              doResetRemote, doKillSync, doSyncPull, doSyncCloseRemote]
  have hmap : ∀ (s1 : State) (ms1 : MachineState), ms1.sync.pulledSheets = [] →
      ms1.changes.map (closeOneChange {} s1 m ms1) = ms1.changes := by
    intro s1 ms1 hps
    exact List.map_id'' (fun e =>
      closeOneChange_missing_sheet s1 m ms1 e (by unfold findRemoteSheet; rw [hps]; rfl)) ms1.changes
  cases hon : (s.machines m).online <;> cases hfg : (s.machines m).forgotten
  · simp only [updMachine_same, Bool.not_false, Bool.true_or, Bool.false_eq_true, ↓reduceIte]
    apply hmap; rfl
  · simp [updMachine_same]
  · simp only [updMachine_same, Bool.not_true, Bool.false_or, Bool.false_eq_true, ↓reduceIte,
               findRemoteSheet, List.find?, Option.map_none, reduceCtorEq, beq_iff_eq]
    apply hmap; rfl
  · simp [updMachine_same]

/-! ## Stale sheet monotonicity (`seq`) -/

private theorem findRemoteSheet_upsert_same (sheets : List (MachineId × RemoteSheet))
    (m : MachineId) (rs : RemoteSheet) :
    findRemoteSheet (upsertRemoteSheet sheets m rs) m = some rs := by
  induction sheets with
  | nil => simp [upsertRemoteSheet, findRemoteSheet]
  | cons p rest ih =>
    rcases p with ⟨k, v⟩
    unfold upsertRemoteSheet
    by_cases hkm : k = m
    · subst hkm; simp [findRemoteSheet]
    · have hne : (k == m) = false := beq_false_of_ne hkm
      simp only [hne, Bool.false_eq_true, ↓reduceIte, findRemoteSheet, List.find?]
      exact ih

private theorem findRemoteSheet_upsert_other (sheets : List (MachineId × RemoteSheet))
    {m x : MachineId} (hne : x ≠ m) (rs : RemoteSheet) :
    findRemoteSheet (upsertRemoteSheet sheets m rs) x = findRemoteSheet sheets x := by
  induction sheets with
  | nil =>
    have hf : (m == x) = false := beq_false_of_ne hne.symm
    simp [upsertRemoteSheet, findRemoteSheet, hf]
  | cons p rest ih =>
    rcases p with ⟨k, v⟩
    unfold upsertRemoteSheet
    by_cases hkm : k = m
    · subst hkm
      have hf : (k == x) = false := beq_false_of_ne hne.symm
      simp [findRemoteSheet, hf]
    · have hkmF : (k == m) = false := beq_false_of_ne hkm
      simp only [hkmF, Bool.false_eq_true, ↓reduceIte, findRemoteSheet, List.find?]
      by_cases hkx : k = x
      · subst hkx; simp
      · have hkxF : (k == x) = false := beq_false_of_ne hkx
        simp only [hkxF]
        exact ih

/-- Delivering a stale active status sheet (`sheet.seq ≤ cur.seq`) never overwrites `cur`. -/
theorem stale_sheet_ignored {s : State} {m other : MachineId} {cur sheet : StatusSheet}
    (hcur : findRemoteSheet (s.machines m).sync.pulledSheets other = some (.active cur))
    (hle : sheet.seq ≤ cur.seq) :
    ((doDeliverStaleSheet {} s m other sheet).machines m).sync.pulledSheets =
      (s.machines m).sync.pulledSheets := by
  unfold doDeliverStaleSheet; dsimp only
  split
  · rfl
  · dsimp only; rw [updMachine_same]
    unfold acceptRemoteSheet
    simp only [Bool.false_eq_true, ↓reduceIte, hcur]
    have hnotLt : ¬ cur.seq < sheet.seq := Nat.not_lt.mpr hle
    simp [hnotLt]

/-- `acceptRemoteSheet {}` never lowers the `seq` of an existing active sheet and never replaces
`.forgotten` with `.active`. -/
theorem acceptRemoteSheet_seq_mono (pulled : List (MachineId × RemoteSheet))
    (other : MachineId) (rs : RemoteSheet) :
    (∀ cur, findRemoteSheet pulled other = some (.active cur) →
      findRemoteSheet (acceptRemoteSheet {} pulled other rs) other = some .forgotten ∨
      ∃ nxt, findRemoteSheet (acceptRemoteSheet {} pulled other rs) other = some (.active nxt) ∧
        cur.seq ≤ nxt.seq) ∧
    (findRemoteSheet pulled other = some .forgotten →
      findRemoteSheet (acceptRemoteSheet {} pulled other rs) other = some .forgotten) := by
  constructor
  · intro cur hcur
    unfold acceptRemoteSheet
    cases rs with
    | forgotten =>
      left; exact findRemoteSheet_upsert_same pulled other .forgotten
    | active sh =>
      simp only [Bool.false_eq_true, ↓reduceIte, hcur]
      by_cases hlt : cur.seq < sh.seq
      · simp only [hlt, ↓reduceIte]
        right; exact ⟨sh, findRemoteSheet_upsert_same pulled other (.active sh), Nat.le_of_lt hlt⟩
      · simp only [hlt, ↓reduceIte]
        right; exact ⟨cur, hcur, Nat.le_refl _⟩
  · intro hfg
    unfold acceptRemoteSheet
    cases rs with
    | forgotten => exact findRemoteSheet_upsert_same pulled other .forgotten
    | active sh => simp only [Bool.false_eq_true, ↓reduceIte, hfg]

/-! ## Forgotten machine & `landing` entry behavior -/

/-- When `owner`'s sheet is `.forgotten`, `closeOneChange {}` closes every open change of `owner ≠ m`. -/
theorem forgotten_closes_all {s : State} {m : MachineId} {e : ChangeEntry}
    (hownNe : e.owner ≠ m) (hopen : e.closed = none)
    (hfg : findRemoteSheet (s.machines m).sync.pulledSheets e.owner = some .forgotten) :
    (closeOneChange {} s m (s.machines m) e).closed = some .closed := by
  unfold closeOneChange
  simp [beq_false_of_ne hownNe, hopen, hfg]

/-- A `{ landing: landC }` sheet entry closes an open remote change with `.landed` as soon as
`landC` is live on `m.main` (closing Question 4 Hole 1). -/
theorem landing_entry_closes_when_live {s : State} {m : MachineId} {e : ChangeEntry}
    {sheet : StatusSheet} {landC : CommitId}
    (hownNe : e.owner ≠ m) (hopen : e.closed = none)
    (hsh : findRemoteSheet (s.machines m).sync.pulledSheets e.owner = some (.active sheet))
    (hent : sheet.entries.find? (fun p => p.1 == e.id) = some (e.id, .landing landC))
    (hliveC : isCommitLive s.dag (s.machines m).main landC = true)
    (hliveCh : changeHasLiveLanding false s.dag (s.machines m).main (s.machines m).knownVersions e.id = true) :
    (closeOneChange {} s m (s.machines m) e).closed = some .landed := by
  unfold closeOneChange
  simp [beq_false_of_ne hownNe, hopen, hsh, hent, hliveC, hliveCh]

/-- If `landC` in a `{ landing: landC }` sheet entry is NOT live (e.g. reverted by `抢输`),
`closeOneChange {}` leaves the change open. -/
theorem landing_entry_reverted_stays_open {s : State} {m : MachineId} {e : ChangeEntry}
    {sheet : StatusSheet} {landC : CommitId}
    (hownNe : e.owner ≠ m) (hopen : e.closed = none)
    (hsh : findRemoteSheet (s.machines m).sync.pulledSheets e.owner = some (.active sheet))
    (hent : sheet.entries.find? (fun p => p.1 == e.id) = some (e.id, .landing landC))
    (hnotLiveC : isCommitLive s.dag (s.machines m).main landC = false) :
    closeOneChange {} s m (s.machines m) e = e := by
  unfold closeOneChange
  simp [beq_false_of_ne hownNe, hopen, hsh, hent, hnotLiveC]

/-! ## Main Property 7: Open/closed status follows the owning machine upon convergence -/

private theorem find_filterMap_by_id {α : Type} (f : ChangeEntry → Option (ChangeId × α))
    (hf : ∀ e p, f e = some p → p.1 = e.id)
    (ch : ChangeId) :
    ∀ (cs : List ChangeEntry),
      (∀ e1 e2, e1 ∈ cs → e2 ∈ cs → e1.id = ch → e2.id = ch → e1 = e2) →
      (cs.filterMap f).find? (fun p => p.1 == ch) =
      match findChange cs ch with
      | some e => f e
      | none   => none := by
  intro cs
  induction cs with
  | nil => intro _; rfl
  | cons e rest ih =>
    intro huniq
    simp only [List.filterMap_cons, findChange, List.find?]
    by_cases hid : e.id = ch
    · subst hid
      simp only [beq_self_eq_true]
      cases hfe : f e with
      | some p =>
        have hp1 : p.1 = e.id := hf e p hfe
        simp only [List.find?, hp1, beq_self_eq_true]
      | none =>
        have hnoneRest : ∀ xs : List ChangeEntry, (∀ x ∈ xs, x.id = e.id → f x = none) →
            (xs.filterMap f).find? (fun p => p.1 == e.id) = none := by
          intro xs
          induction xs with
          | nil => intro _; rfl
          | cons y ys ihy =>
            intro hy
            simp only [List.filterMap_cons]
            cases hfy : f y with
            | none => exact ihy (fun z hz => hy z (List.Mem.tail _ hz))
            | some p =>
              have hp1 : p.1 = y.id := hf y p hfy
              have hne : y.id ≠ e.id := fun h => by
                have := hy y (List.Mem.head _) h
                rw [this] at hfy; cases hfy
              simp only [List.find?, hp1, beq_false_of_ne hne]
              exact ihy (fun z hz => hy z (List.Mem.tail _ hz))
        exact hnoneRest rest (fun x hx hxeq => by
          have := huniq x e (List.Mem.tail _ hx) (List.Mem.head _) hxeq rfl
          rw [this]; exact hfe)
    · have hne : (e.id == ch) = false := beq_false_of_ne hid
      simp only [hne]
      have huniq' : ∀ e1 e2, e1 ∈ rest → e2 ∈ rest → e1.id = ch → e2.id = ch → e1 = e2 :=
        fun e1 e2 h1 h2 => huniq e1 e2 (List.Mem.tail _ h1) (List.Mem.tail _ h2)
      cases hfe : f e with
      | none => exact ih huniq'
      | some p =>
        have hp1 : p.1 = e.id := hf e p hfe
        simp only [List.find?, hp1, hne]
        exact ih huniq'

/-- **Property 7 (`改动开关跟归属走`)**: Once `owner` and `m` (`owner ≠ m`) have converged to
the same trunk commit `sh` (with `lastShared = some sh`) and `m` has pulled `owner`'s status
sheet built at `sh`, running `closeOneChange {}` on an open change `e_m` owned by `owner`
matches `owner`'s entry `e_ow`:
* open on `owner` (`e_ow.closed = none`) → stays open on `m`;
* closed `.landed` on `owner` (with live landing on `sh`) → closed `.landed` on `m`;
* closed `.closed` on `owner` (with no live landing on `sh`) → closed `.closed` on `m`. -/
theorem change_open_follows_owner {s : State} (hwf : DagWf s.dag)
    {owner m : MachineId} {sh : CommitId} {ch : ChangeId}
    {e_ow e_m : ChangeEntry}
    (hne : owner ≠ m)
    (howMain : (s.machines owner).main = sh)
    (hmMain : (s.machines m).main = sh)
    (howLs : (s.machines owner).sync.lastShared = some sh)
    (hmLs : (s.machines m).sync.lastShared = some sh)
    (hsheet : findRemoteSheet (s.machines m).sync.pulledSheets owner =
      some (.active (buildStatusSheet {} s.dag owner (s.machines owner))))
    (huniqOw : ∀ e1 e2, e1 ∈ (s.machines owner).changes → e2 ∈ (s.machines owner).changes →
      e1.id = ch → e2.id = ch → e1 = e2)
    (hfindOw : findChange (s.machines owner).changes ch = some e_ow)
    (howOwn : e_ow.owner = owner)
    (hmId : e_m.id = ch) (hmOwn : e_m.owner = owner) (hmOpen : e_m.closed = none) :
    let e' := closeOneChange {} s m (s.machines m) e_m
    (e_ow.closed = none → e'.closed = none) ∧
    (e_ow.closed = some .landed →
      changeHasLiveLanding false s.dag sh (s.machines m).knownVersions ch = true →
      e'.closed = some .landed) ∧
    (e_ow.closed = some .closed →
      changeHasLiveLanding false s.dag sh (s.machines m).knownVersions ch = false →
      e'.closed = some .closed) := by
  let sheet := buildStatusSheet {} s.dag owner (s.machines owner)
  have hsyncSh : sheet.syncedShared = sh := by
    dsimp only [sheet]; unfold buildStatusSheet
    rw [howLs, howMain]
    exact mergeBase_eq_left_of_anc hwf (isAncestor_refl s.dag sh)
  have hfindSheet : sheet.entries.find? (fun p => p.1 == ch) =
      match e_ow.closed with
      | none => some (ch, .latest e_ow.latest)
      | some .landed => none
      | some .closed => none := by
    dsimp only [sheet]; unfold buildStatusSheet
    dsimp only
    have hidOw : e_ow.id = ch := by
      unfold findChange at hfindOw
      have := List.find?_some hfindOw
      exact beq_iff_eq.mp this
    rw [find_filterMap_by_id _ (fun e p h => by
      split at h
      · cases h
      · cases hcl : e.closed with
        | none => rw [hcl] at h; injection h with heq; rw [← heq]
        | some r => cases r with
          | closed => rw [hcl] at h; cases h
          | landed =>
            rw [hcl] at h; simp only [Bool.false_eq_true, ↓reduceIte] at h
            cases hlat : latestLiveLandingOfChange false s.dag (s.machines owner).main (s.machines owner).knownVersions e.id with
            | none => rw [hlat] at h; cases h
            | some lc =>
              rw [hlat, howLs] at h; dsimp only at h
              split at h
              · injection h with heq; rw [← heq]
              · cases h) ch (s.machines owner).changes huniqOw]
    rw [hfindOw]; dsimp only
    rw [howOwn, bne_self_eq_false]
    simp only [Bool.false_eq_true, ↓reduceIte, hidOw, howLs, howMain]
    cases e_ow.closed with
    | none => rfl
    | some r => cases r with
      | closed => rfl
      | landed =>
        dsimp only
        cases hlat : latestLiveLandingOfChange false s.dag sh (s.machines owner).knownVersions ch with
        | none => rfl
        | some lc =>
          have hlcAnc : isAncestor s.dag lc sh = true := by
            unfold latestLiveLandingOfChange at hlat
            have hmem := List.mem_of_getLast? hlat
            rw [List.mem_filter] at hmem
            exact (mem_reachSet hwf).mp hmem.1
          have hmb : mergeBase s.dag sh sh = sh := mergeBase_eq_left_of_anc hwf (isAncestor_refl s.dag sh)
          simp [hmb, hlcAnc]
  have hrevAllOld : ((revertsOfChange s.dag sh ch).any fun r => !isAncestor s.dag r sh) = false := by
    cases h0 : (revertsOfChange s.dag sh ch).any (fun r => !isAncestor s.dag r sh)
    · rfl
    · exfalso
      rw [List.any_eq_true] at h0
      rcases h0 with ⟨r, hrMem, hrNot⟩
      unfold revertsOfChange at hrMem
      rw [List.mem_filter] at hrMem
      have hrAnc := (mem_reachSet hwf).mp hrMem.1
      simp [hrAnc] at hrNot
  dsimp only [sheet] at hsyncSh hfindSheet
  refine ⟨?_, ?_, ?_⟩
  · intro hopen
    unfold closeOneChange
    simp only [hmOwn, hmOpen, Option.isSome_none, Bool.or_false, beq_false_of_ne hne,
               Bool.false_eq_true, ↓reduceIte, hsheet, hmId, hfindSheet, hopen]
  · intro hland hlive
    unfold closeOneChange
    simp only [hmOwn, hmOpen, Option.isSome_none, Bool.or_false, beq_false_of_ne hne,
               Bool.false_eq_true, ↓reduceIte, hsheet, hmId, hfindSheet, hland, hsyncSh, hmMain, hmLs,
               isAncestor_refl s.dag sh, Bool.not_true, hlive]
  · intro hcl hnotLive
    unfold closeOneChange
    simp only [hmOwn, hmOpen, Option.isSome_none, Bool.or_false, beq_false_of_ne hne,
               Bool.false_eq_true, ↓reduceIte, hsheet, hmId, hfindSheet, hcl, hsyncSh, hmMain, hmLs,
               isAncestor_refl s.dag sh, Bool.not_true, hnotLive, hrevAllOld]

end Multi
