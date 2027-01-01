import Std

/- One touched path. Values stand for complete entries (mode and object),
   or file contents. A crash loses the private copy. The journal can remain
   even if the next installation or ref move never happened. -/
namespace FollowWrite

inductive Phase where
  | sample | files | entries | refresh | install | branch | done
  deriving DecidableEq

inductive Journal where
  | none | files | index | branch
  deriving DecidableEq

structure State where
  phase : Phase
  file : Nat
  index : Nat
  head : Nat
  journal : Journal
  copy : Nat
  stat : Option Nat

def start (old : Nat) : State :=
  ⟨.sample, old, old, old, .none, old, none⟩

def sample (s : State) : State :=
  {s with phase := .files, journal := .files}

def write (s : State) (target : Nat) : State :=
  {s with phase := .entries, file := target}

def edit (s : State) (target : Nat) : State :=
  {s with phase := .refresh, copy := target, stat := none}

-- Dirty files are allowed. Refresh never stages their contents.
def refresh (s : State) (observed : Nat) : State :=
  {s with phase := .install, stat := if s.copy = observed then some observed else none}

def prepare (s : State) : State := {s with journal := .index}

-- The comparison and replacement are under index.lock. 'same' includes
-- identity, stamp, permissions and the full original bytes.
def install (s : State) (same : Bool) : State :=
  if same then {s with phase := .branch, index := s.copy} else s

def intent (s : State) : State := {s with journal := .branch}

def advance (s : State) (old target : Nat) (sameBranch : Bool) : State :=
  if sameBranch && s.head == old then {s with phase := .done, head := target} else s

-- An interruption between private operations has no public effect.
def visible (s : State) := (s.file, s.index, s.head, s.journal)

theorem private_cut (s : State) (target : Nat) :
    visible (edit s target) = visible s := rfl

inductive Outcome where
  | editedFailed | refreshFailed | clean | dirty

-- A failure at either private operation stops before the install intent.
def separate (s : State) (target observed : Nat) (result : Outcome) : Option State :=
  match result with
  | .editedFailed | .refreshFailed => none
  | .clean | .dirty => some (refresh (edit s target) observed)

def combined (s : State) (target observed : Nat) (result : Outcome) : Option State :=
  match result with
  | .editedFailed | .refreshFailed => none
  | .clean | .dirty => some {s with phase := .install, copy := target, stat := if target = observed then some observed else none}

theorem same_result (s : State) (target observed : Nat) (result : Outcome) :
    combined s target observed result = separate s target observed result := by
  cases result <;> rfl

theorem same_continuation (s : State) (target observed : Nat) (result : Outcome)
    (next : Option State → α) :
    next (combined s target observed result) = next (separate s target observed result) :=
  congrArg next (same_result s target observed result)

-- A failed check never publishes the index intent. A later failure after
-- installation leaves the installed entries and the ref witness to recovery.
def finish (old target : Nat) (sameIndex sameBranch : Bool) (s : State) : State :=
  if sameIndex then
    advance (intent (install (prepare s) true)) old target sameBranch
  else s

def follow (privateWrite : State → Nat → Nat → Outcome → Option State)
    (old target observed : Nat) (result : Outcome) (sameIndex sameBranch : Bool) : State :=
  let files := write (sample (start old)) target
  match privateWrite files target observed result with
  | none => files
  | some s => finish old target sameIndex sameBranch s

theorem whole_step (old target observed : Nat) (result : Outcome) (sameIndex sameBranch : Bool) :
    follow combined old target observed result sameIndex sameBranch =
    follow separate old target observed result sameIndex sameBranch := by
  simp [follow, same_result]

theorem failed_edit (old target observed : Nat) (result : Outcome)
    (h : result = .editedFailed ∨ result = .refreshFailed) (sameIndex sameBranch : Bool) :
    visible (follow combined old target observed result sameIndex sameBranch) =
    (target, old, old, Journal.files) := by
  rcases h with rfl | rfl <;> rfl

theorem installed_before_ref (old target observed : Nat) :
    visible (follow combined old target observed .clean true false) =
    (target, target, old, Journal.branch) := by
  simp [follow, combined, finish, advance, intent, install, prepare, visible, write, sample, start]

theorem dirty_never_staged (s : State) (target observed : Nat) (h : target ≠ observed) :
    combined s target observed .dirty = some {s with phase := .install, copy := target, stat := none} := by
  simp [combined, h]

theorem concurrent_stage (s : State) (user : Nat) :
    (install (prepare {s with index := user}) false).index = user := rfl

theorem concurrent_head (s : State) (old target user : Nat) (h : user ≠ old) :
    (advance (intent {s with head := user}) old target true).head = user := by
  simp [advance, intent, h]

-- In the uncommitted case only undo entries still carrying our write.
-- An ambiguous history keeps the scene. A proven receipt keeps the result.
inductive Verdict where
  | undo | received | unknown

def undo (old target current : Nat) := if current = target then old else current

def recover (s : State) (old target : Nat) (v : Verdict) : State :=
  match v with
  | .unknown | .received => s
  | .undo => {s with
      file := if s.journal = .none then s.file else undo old target s.file
      index := if s.journal = .index ∨ s.journal = .branch then undo old target s.index else s.index}

theorem keep_user (s : State) (old target : Nat) (v : Verdict)
    (hf : s.file ≠ target) (hi : s.index ≠ target) :
    visible (recover s old target v) = visible s := by
  cases v <;> simp [recover, visible, undo, hf, hi]

theorem before_install (s : State) (old target : Nat) (h : s.journal = .files) :
    (recover (edit s target) old target .undo).index = s.index := by
  simp [recover, edit, h]

theorem restore_installed (s : State) (old target : Nat) (h : s.copy = target) :
    (recover (install (prepare s) true) old target .undo).index = old := by
  simp [recover, prepare, install, undo, h]

theorem recover_failed_edit (old target observed : Nat) (result : Outcome)
    (h : result = .editedFailed ∨ result = .refreshFailed) :
    let s := recover (follow combined old target observed result true true) old target .undo
    (s.file, s.index, s.head) = (old, old, old) := by
  rcases h with rfl | rfl <;> simp [follow, combined, recover, write, sample, start, undo]

theorem recovery_repeat (s : State) (old target : Nat) (v : Verdict) :
    recover (recover s old target v) old target v = recover s old target v := by
  have twice (x : Nat) : undo old target (undo old target x) = undo old target x := by
    by_cases h : x = target <;> simp [undo, h]
  cases v <;> simp [recover]
  split <;> split <;> simp_all

-- The other cuts separate a saved file intent, a new checked copy, and
-- the ref witness. Removing them exposes an unrecorded write or stale data.
theorem files_need_intent (old target : Nat) (h : old ≠ target) :
    visible (recover (write (start old) target) old target .undo) ≠
    visible (recover (write (sample (start old)) target) old target .undo) := by
  simp [recover, visible, write, start, sample, undo, Ne.symm h]

theorem snapshot_not_index (s : State) (localEdit target : Nat) (h : localEdit ≠ target) :
    (install (prepare {s with copy := localEdit}) true).index ≠
    (install (prepare (edit s target)) true).index := h

theorem ref_needs_install (s : State) (old target : Nat) (h : s.head = old) (ne : old ≠ target) :
    (advance (intent (install (prepare s) false)) old target true).head ≠
    (install (prepare s) false).head := by
  simp [advance, intent, install, prepare, h, Ne.symm ne]

-- A plan partitions five successive operations by keeping or removing
-- each cut. Mandatory cuts are between sample/files, files/edit, refresh/ref.
structure Cuts where
  beforeFiles : Bool
  beforeEdit : Bool
  beforeRefresh : Bool
  beforeRef : Bool

def launches (c : Cuts) : Nat :=
  1 + c.beforeFiles.toNat + c.beforeEdit.toNat + c.beforeRefresh.toNat + c.beforeRef.toNat

def legal (c : Cuts) (canCombine : Bool) :=
  c.beforeFiles = true ∧ c.beforeEdit = true ∧ c.beforeRef = true ∧
    (canCombine = false → c.beforeRefresh = true)

def best (canCombine : Bool) : Cuts := ⟨true, true, !canCombine, true⟩

theorem least (c : Cuts) (canCombine : Bool) (h : legal c canCombine) :
    launches (best canCombine) ≤ launches c := by
  rcases h with ⟨a,b,d,e⟩
  cases canCombine <;> simp [launches, best, a,b,d, e]

theorem attained (canCombine : Bool) :
    legal (best canCombine) canCombine ∧
    launches (best canCombine) = 4 + (!canCombine).toNat := by
  cases canCombine <;> simp [legal, best, launches]

theorem total (n eligible : Nat) (h : eligible ≤ n) :
    eligible * launches (best true) + (n - eligible) * launches (best false) =
    5 * n - eligible := by
  simp [launches, best]
  omega

-- No fixed CPU saving follows from a launch count. These are measured
-- costs for the same input, including any extra work inside the combined call.
theorem cpu (other editCost refreshCost combinedCost : Nat) :
    other + combinedCost < other + editCost + refreshCost ↔
    combinedCost < editCost + refreshCost := by omega

end FollowWrite
