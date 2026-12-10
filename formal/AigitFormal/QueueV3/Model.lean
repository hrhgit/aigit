import AigitFormal.QueueV3.Types

/-!
# QueueV3 transition model: `pass`, `reconcile`, `step`, and crash-step

Implements the deterministic pass loop (`docs/plan-queue.md` steps 1–4), crash-recovery via
`reconcile` (reading trailers from `refChain` commits not yet in `dbChain`), and every
adversary action (`enqueue`, `cancel`, `cancelChange`, `verdict`, `advance`, `setChecks`,
`reconcile`), together with crash injection between `refs/aigit/main` update and SQLite commit.

Design choices that fix vulnerabilities found in `docs/plan-queue.md`:
1. `enqueue (land c v)` treats an already-landed (unreverted) version the same as an active
   same-version entry (no-op, returns existing), preventing double-landing and broken idempotency.
2. Landed candidates keep their verdicts (the candidate is now a main commit); non-landed and
   superseded candidates drop their verdicts; `verdict` on obsolete/nonexistent commits is
   accepted (`used = false`) without writing into `verdicts`.
3. `rollback (to, expectMain)` deduplicates active `(to, upto)` entries and pins `upto` to
   `expectMain`; `enqueue` deduplicates immediate `noop`/`conflict`/still-failing-version-`hook`
   entries at the same `dbMain`; `enqueue` settles `pass` before mutating if config just changed.
4. On any landing during `pass`, the scan immediately restarts from the head of `wanted` on the
   new `dbMain`, making crash-between-ref-and-DB + `reconcile` identical to normal `pass`.
-/

namespace QueueV3

/-! ## Recording a commit from `refChain` into SQLite (`commitLanding` / `reconcileOne`) -/

/-- Append `c` to `xs` unless already present. -/
def appendUnique [BEq α] (xs : List α) (c : α) : List α :=
  if xs.contains c then xs else xs ++ [c]

/-- Append each element of `ys` to `xs` unless already present. -/
def appendUniqueAll [BEq α] (xs ys : List α) : List α :=
  ys.foldl appendUnique xs

/-- Remove the first active entry matching `k` from `wanted`, returning `(removed?, kept)`. -/
def popEntryByKind (k : EntryKind) : List Entry → Option Entry × List Entry
  | []      => (none, [])
  | e :: es =>
    if e.kind == k then (some e, es)
    else
      let (found, rest) := popEntryByKind k es
      (found, e :: rest)

/-- Record one commit `c` that is already on `refChain` into the DB side of `s` (single
recovery path shared by normal landing and post-crash `reconcile`). -/
def applyCommitToDb (s : State) (c : Commit) : State :=
  let base := dbMain s
  let dbChain' := c :: s.dbChain
  match commitTrailer c with
  | none =>
    { s with dbChain := dbChain' }
  | some k =>
    let landings' := match k with
      | .land ch v => s.landings ++ [{ commit := c, change := ch, ver := v }]
      | _          => s.landings
    let reverted' := match k with
      | .revert l => appendUnique s.reverted l
      | .rollback to upto =>
        let seg := commitsBetween to upto s.dbChain
        let toRev := (s.landings.filter fun l => seg.contains l.commit).map (·.commit)
        appendUniqueAll s.reverted toRev
      | .land _ _ => s.reverted
    let (popped, wanted') := popEntryByKind k s.wanted
    let (outcomes', verdicts') := match popped with
      | none   => (s.outcomes, s.verdicts)
      | some e =>
        -- Drop any stale candidate verdicts if `e` somehow held an older candidate than `c`.
        let v' := match e.cand with
          | some ec => if ec.commit == c then s.verdicts else delCommitVerdicts s.verdicts ec.commit
          | none    => s.verdicts
        let ended : EndedEntry := {
          id         := e.id
          kind       := e.kind
          enqueuedAt := e.enqueuedAt
          mainAt     := base
          cand       := some { commit := c, base := base }
          outcome    := .landed c
        }
        (s.outcomes ++ [ended], v')
    { s with
      dbChain  := dbChain'
      wanted   := wanted'
      verdicts := verdicts'
      outcomes := outcomes'
      landings := landings'
      reverted := reverted' }

/-- Commits on `refChain` not yet recorded in `dbChain`, oldest first. -/
def pendingRefCommits (s : State) : List Commit :=
  (s.refChain.take (s.refChain.length - s.dbChain.length)).reverse

/-- Sync DB with `refChain` without running `pass` yet. -/
def syncDbFromRef (s : State) : State :=
  (pendingRefCommits s).foldl applyCommitToDb s

/-! ## Deterministic `pass` (steps 1–4 of `docs/plan-queue.md`) -/

/-- Result of scanning `wanted` once in queue order until either one entry lands or the scan
reaches the end of `wanted`. -/
inductive ScanRes where
  | done (s : State)
  | landed (sCrashed : State) (cand : Commit)

/-- Result of Step 1 for one entry: either a ready entry `(e1, v1)` with candidate on `dbMain`,
or an immediately ended entry (`conflict` / `noop`). -/
inductive Step1Res where
  | ready (e : Entry) (v : Verdicts)
  | ended (o : EndedEntry) (v : Verdicts)

/-- Whether a `revert` entry's target landing has already been reverted on main. -/
def isAlreadyReverted (s : State) : EntryKind → Bool
  | .revert l => s.reverted.contains l
  | _         => false

/-- Build a fresh candidate for `e` on `dbMain s`, using `v1` as the verdict table (after
deleting any superseded candidate's verdicts). -/
def buildNewCand (mf : MergeFn) (s : State) (e : Entry) (v1 : Verdicts) : Step1Res :=
  let curMain := dbMain s
  if isAlreadyReverted s e.kind then
    .ended { id := e.id, kind := e.kind, enqueuedAt := e.enqueuedAt,
             mainAt := curMain, cand := none, outcome := .noop } v1
  else
    match mf curMain e.kind with
    | .conflict =>
      .ended { id := e.id, kind := e.kind, enqueuedAt := e.enqueuedAt,
               mainAt := curMain, cand := none, outcome := .rejected .conflict } v1
    | .noop =>
      .ended { id := e.id, kind := e.kind, enqueuedAt := e.enqueuedAt,
               mainAt := curMain, cand := none, outcome := .noop } v1
    | .ok =>
      let c := mkCand curMain e.id e.kind
      .ready { e with cand := some { commit := c, base := curMain } } v1

/-- Step 1 of `pass`: keep existing candidate if built on `dbMain s`, otherwise rebuild it. -/
def ensureCand (mf : MergeFn) (s : State) (e : Entry) : Step1Res :=
  match e.cand with
  | some ec =>
    if ec.base == dbMain s then .ready e s.verdicts
    else buildNewCand mf s e (delCommitVerdicts s.verdicts ec.commit)
  | none =>
    buildNewCand mf s e s.verdicts

/-- Scan remaining entries `rem` with already-kept prefix `keptRev` (reversed). -/
def passScan (mf : MergeFn) (s : State) (keptRev : List Entry) : List Entry → ScanRes
  | [] => .done { s with wanted := keptRev.reverse }
  | e :: rest =>
    let curMain := dbMain s
    match ensureCand mf s e with
    | .ended ended v1 =>
      let s1 := { s with verdicts := v1, outcomes := s.outcomes ++ [ended] }
      passScan mf s1 keptRev rest
    | .ready e1 v1 =>
      let s1 := { s with verdicts := v1 }
      -- Step 2: any required check said `fail` on candidate or version → reject (`hook`).
      match firstFail s1.required s1.verdicts e1 with
      | some by_ =>
        let v2 := delOptCandVerdicts s1.verdicts (e1.cand.map (·.commit))
        let ended : EndedEntry := {
          id         := e1.id
          kind       := e1.kind
          enqueuedAt := e1.enqueuedAt
          mainAt     := curMain
          cand       := e1.cand
          outcome    := .rejected (.hook by_)
        }
        let s2 := { s1 with verdicts := v2, outcomes := s1.outcomes ++ [ended] }
        passScan mf s2 keptRev rest
      | none =>
        -- Step 3: every required check said `pass` on candidate or version → land!
        if allPass s1.required s1.verdicts e1 then
          match e1.cand with
          | some ec =>
            let sBeforeLand := { s1 with wanted := keptRev.reverse ++ (e1 :: rest) }
            let sCrashed := { sBeforeLand with refChain := ec.commit :: sBeforeLand.refChain }
            .landed sCrashed ec.commit
          | none =>
            passScan mf s1 (e1 :: keptRev) rest
        else
          -- Step 4: stay in queue.
          passScan mf s1 (e1 :: keptRev) rest

/-- One pass round: scans `s.wanted`; if an entry lands, moves `refChain`, commits to DB via
`applyCommitToDb`, and signals `true` so `pass` repeats from the head of `wanted`. -/
def passFuel (mf : MergeFn) : Nat → State → State
  | 0, s => s
  | fuel + 1, s =>
    match passScan mf s [] s.wanted with
    | .done s' => s'
    | .landed sCrashed cand => passFuel mf fuel (applyCommitToDb sCrashed cand)

/-- Full deterministic pass: repeats until no entry can land (`s.wanted.length + 1` bounds
rounds because each landing removes at least one entry from `wanted`). -/
def pass (mf : MergeFn) (s : State) : State :=
  passFuel mf (s.wanted.length + 1) s

/-- Pass that injects a crash at the `crashIdx`-th landing (0-indexed), stopping right after
`refChain` points to `cand` and before `applyCommitToDb` runs. If fewer than `crashIdx + 1`
landings occur, completes normally. -/
def passCrashFuel (mf : MergeFn) : Nat → Nat → State → State
  | 0, _, s => s
  | fuel + 1, crashIdx, s =>
    match passScan mf s [] s.wanted with
    | .done s' => s'
    | .landed sCrashed cand =>
      match crashIdx with
      | 0     => sCrashed
      | k + 1 => passCrashFuel mf fuel k (applyCommitToDb sCrashed cand)

def passCrash (mf : MergeFn) (crashIdx : Nat) (s : State) : State :=
  passCrashFuel mf (s.wanted.length + 1) crashIdx s

/-! ## Reconcile (`syncDbFromRef` + `pass` whenever main moved) -/

def reconcile (mf : MergeFn) (s : State) : State :=
  if (pendingRefCommits s).isEmpty then s
  else pass mf (syncDbFromRef s)

/-! ## Individual write actions (before their final `pass`) -/

/-- Replace the active `land` entry of `ch` in place with `(ch, v)`, keeping `id` and
`enqueuedAt`, invalidating its old candidate and deleting verdicts on the old candidate. -/
def replaceInPlace (ch : ChangeId) (v : VerSeq) (verds : Verdicts) :
    List Entry → Bool × List Entry × Verdicts
  | []      => (false, [], verds)
  | e :: es =>
    match e.kind with
    | .land c _ =>
      if c == ch then
        let v' := delOptCandVerdicts verds (e.cand.map (·.commit))
        (true, { e with kind := .land ch v, cand := none } :: es, v')
      else
        let (done, rest, v') := replaceInPlace ch v verds es
        (done, e :: rest, v')
    | _ =>
      let (done, rest, v') := replaceInPlace ch v verds es
      (done, e :: rest, v')

/-- Apply the DB write of `enqueue` on a reconciled, `pass`-quiescent state. -/
def mutateEnqueue (req : EnqReq) (at_ : Nat) (s : State) : State :=
  match req with
  | .land c v =>
    if s.closed.contains c then s
    else if s.wanted.any (fun e => e.kind == .land c v) then s
    else if isLiveLanded s c v then s
    else if hasNewerActiveOrLive s c v then s
    else
      let (replaced, wanted', v') := replaceInPlace c v s.verdicts s.wanted
      if replaced then
        { s with wanted := wanted', verdicts := v' }
      else if hasMatchingEnded s (.land c v) then s
      else
        let e : Entry := { id := s.nextId, kind := .land c v, enqueuedAt := at_, cand := none }
        { s with wanted := s.wanted ++ [e], nextId := s.nextId + 1 }
  | .revert l =>
    if !(s.landings.any fun r => r.commit == l) || s.reverted.contains l then s
    else if s.wanted.any (fun e => e.kind == .revert l) then s
    else if hasMatchingEnded s (.revert l) then s
    else
      let e : Entry := { id := s.nextId, kind := .revert l, enqueuedAt := at_, cand := none }
      { s with wanted := s.wanted ++ [e], nextId := s.nextId + 1 }
  | .rollback to expMain =>
    if dbMain s != expMain then s
    else if to == dbMain s || !s.dbChain.contains to then s
    else if s.wanted.any (fun e => e.kind == .rollback to expMain) then s
    else if hasMatchingEnded s (.rollback to expMain) then s
    else
      let e : Entry := { id := s.nextId, kind := .rollback to expMain, enqueuedAt := at_, cand := none }
      { s with wanted := s.wanted ++ [e], nextId := s.nextId + 1 }

/-- Cancel entry `id` (optionally requiring its land version to equal `expectVer`). -/
def cancelById (id : EntryId) (expectVer : Option VerSeq) (curMain : Commit) (verds : Verdicts) :
    List Entry → Option EndedEntry × List Entry × Verdicts
  | []      => (none, [], verds)
  | e :: es =>
    if e.id == id then
      let ok := match expectVer with
        | none   => true
        | some v => match e.kind with
          | .land _ v' => v == v'
          | _          => false
      if ok then
        let v' := delOptCandVerdicts verds (e.cand.map (·.commit))
        let ended : EndedEntry := {
          id         := e.id
          kind       := e.kind
          enqueuedAt := e.enqueuedAt
          mainAt     := curMain
          cand       := e.cand
          outcome    := .canceled
        }
        (some ended, es, v')
      else
        (none, e :: es, verds)
    else
      let (ended, rest, v') := cancelById id expectVer curMain verds es
      (ended, e :: rest, v')

/-- Cancel the active `land` entry of `ch` (used when closing a change; leaves `revert` alone). -/
def cancelByChange (ch : ChangeId) (curMain : Commit) (verds : Verdicts) :
    List Entry → Option EndedEntry × List Entry × Verdicts
  | []      => (none, [], verds)
  | e :: es =>
    match e.kind with
    | .land c _ =>
      if c == ch then
        let v' := delOptCandVerdicts verds (e.cand.map (·.commit))
        let ended : EndedEntry := {
          id         := e.id
          kind       := e.kind
          enqueuedAt := e.enqueuedAt
          mainAt     := curMain
          cand       := e.cand
          outcome    := .canceled
        }
        (some ended, es, v')
      else
        let (ended, rest, v') := cancelByChange ch curMain verds es
        (ended, e :: rest, v')
    | _ =>
      let (ended, rest, v') := cancelByChange ch curMain verds es
      (ended, e :: rest, v')

/-- Apply the DB write of `verdict` (setting `some d` or withdrawing with `none`): only
persists for versions, main commits, and active candidates; obsolete/nonexistent commits are
accepted (`used = false`) without polluting state. -/
def mutateVerdict (by_ : CheckName) (c : Commit) (dec : Option Decision) (s : State) : State :=
  if isVerdictTarget s c then { s with verdicts := setVerdict s.verdicts by_ c dec } else s

/-! ## Top-level transition relations: normal `step` and crash `stepCrash` -/

/-- One normal (crash-free) step of QueueV3. Every write reconciles `refMain` first; writes
that can enable landings run `pass` afterwards. -/
def step (mf : MergeFn) (s : State) : Act → State
  | .enqueue req at_ =>
    let s1 := pass mf (reconcile mf s)
    pass mf (mutateEnqueue req at_ s1)
  | .cancel id expectVer =>
    let s1 := reconcile mf s
    let (ended, wanted', v') := cancelById id expectVer (dbMain s1) s1.verdicts s1.wanted
    match ended with
    | none    => s1
    | some en => { s1 with wanted := wanted', verdicts := v', outcomes := s1.outcomes ++ [en] }
  | .cancelChange ch =>
    let s1 := reconcile mf s
    let closed' := appendUnique s1.closed ch
    let (ended, wanted', v') := cancelByChange ch (dbMain s1) s1.verdicts s1.wanted
    match ended with
    | none    => { s1 with closed := closed' }
    | some en =>
      { s1 with wanted := wanted', verdicts := v', outcomes := s1.outcomes ++ [en], closed := closed' }
  | .verdict by_ c dec =>
    let s1 := pass mf (reconcile mf s)
    pass mf (mutateVerdict by_ c dec s1)
  | .advance eid expMain =>
    let s1 := reconcile mf s
    let expOk := match expMain with
      | none   => true
      | some m => s1.dbChain.contains m
    if !expOk then s1
    else if hasExt s1.dbChain eid then pass mf s1
    else
      let c := Commit.ext eid (dbMain s1)
      pass mf { s1 with refChain := c :: s1.refChain, dbChain := c :: s1.dbChain }
  | .setChecks req =>
    { s with required := req }
  | .reconcile =>
    reconcile mf s

/-- Where a crash between `refChain` update and DB write may strike during a step. -/
inductive CrashPoint where
  /-- Crash during `pass` after the `idx`-th landing moves `refMain`, before DB commit. -/
  | passAt (idx : Nat)
  /-- Crash during the pre-enqueue config-catchup `pass` (after a `setChecks`). -/
  | passBeforeAt (idx : Nat)
  /-- Crash during `advance` after `refMain` moves to the external commit, before DB commit. -/
  | advanceRef
deriving Repr, DecidableEq

/-- One step that may crash between updating `refChain` and committing to SQLite. -/
def stepCrash (mf : MergeFn) (s : State) (act : Act) (cp : CrashPoint) : State :=
  match act, cp with
  | .enqueue req at_, .passAt idx =>
    let s1 := pass mf (reconcile mf s)
    passCrash mf idx (mutateEnqueue req at_ s1)
  | .enqueue _ _, .passBeforeAt idx =>
    passCrash mf idx (reconcile mf s)
  | .verdict by_ c dec, .passAt idx =>
    let s1 := pass mf (reconcile mf s)
    passCrash mf idx (mutateVerdict by_ c dec s1)
  | .verdict _ _ _, .passBeforeAt idx =>
    passCrash mf idx (reconcile mf s)
  | .advance eid expMain, .advanceRef =>
    let s1 := reconcile mf s
    let expOk := match expMain with
      | none   => true
      | some m => s1.dbChain.contains m
    if !expOk then s1
    else if hasExt s1.dbChain eid then pass mf s1
    else
      let c := Commit.ext eid (dbMain s1)
      { s1 with refChain := c :: s1.refChain }
  | .advance eid expMain, .passAt idx =>
    let s1 := reconcile mf s
    let expOk := match expMain with
      | none   => true
      | some m => s1.dbChain.contains m
    if !expOk then s1
    else if hasExt s1.dbChain eid then passCrash mf idx s1
    else
      let c := Commit.ext eid (dbMain s1)
      passCrash mf idx { s1 with refChain := c :: s1.refChain, dbChain := c :: s1.dbChain }
  | _, _ =>
    step mf s act

/-- An adversary transition is either a normal step or a crash step. -/
inductive Step (mf : MergeFn) : State → State → Prop where
  | normal (s : State) (act : Act) : Step mf s (step mf s act)
  | crash  (s : State) (act : Act) (cp : CrashPoint) : Step mf s (stepCrash mf s act cp)

/-- Multi-step reachability from an initial state. -/
inductive Reachable (mf : MergeFn) (req0 : List CheckName) : State → Prop where
  | init : Reachable mf req0 (initState req0)
  | step {s s' : State} : Reachable mf req0 s → Step mf s s' → Reachable mf req0 s'

end QueueV3
