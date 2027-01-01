import AigitFormal.FollowWrite
import AigitFormal.FollowCost

/- A snapshot covers all relevant paths, including paths absent from the index.
   Entries encode both mode and object id. The model doesn't implement Git's
   path rules or stat cache. The premises for accepting their evidence are
   explicit. See docs/plan-native/follow-inside.md. -/
namespace FollowInside

abbrev Tree (Path : Type) := Path → Option Nat

variable {Path : Type}

-- Independently of how the scan is done, a clean answer means that there is
-- neither a missing tracked path nor a new local one, and all entries match.
def clean (seed disk : Tree Path) := ∀ p, seed p = disk p

theorem scan_complete (seed disk : Tree Path) (seen : Path → Prop)
    (cover : ∀ p, seed p ≠ none ∨ disk p ≠ none → seen p)
    (verified : ∀ p, seen p → seed p = disk p) : clean seed disk := by
  intro p
  by_cases h : seed p ≠ none ∨ disk p ≠ none
  · exact verified p (cover p h)
  · by_cases a : seed p = none
    · by_cases b : disk p = none
      · exact a.trans b.symm
      · exact False.elim (h (.inr b))
    · exact False.elim (h (.inl a))

-- An extra file can be ignored only when neither the sampled tree nor
-- the real index tracks it. In particular a forced add remains relevant.
def relevant (seed real : Tree Path) (excluded : Path → Bool) (p : Path) : Bool :=
  seed p != none || real p != none || !excluded p

def visible (seed real disk : Tree Path) (excluded : Path → Bool) : Tree Path :=
  fun p => if relevant seed real excluded p then disk p else none

theorem skip_excluded (seed real disk : Tree Path) (excluded : Path → Bool)
    (checked : ∀ p, seed p ≠ disk p →
      seed p = none ∧ real p = none ∧ excluded p = true) :
    clean seed (visible seed real disk excluded) := by
  intro p
  by_cases h : seed p = disk p
  · cases a : seed p <;> simp_all [visible, relevant]
  · obtain ⟨a,b,c⟩ := checked p h
    simp [visible, relevant, a,b,c]

theorem forced_add_visible (seed real disk : Tree Path) (excluded : Path → Bool)
    (p : Path) (forced : real p ≠ none) : visible seed real disk excluded p = disk p := by
  cases a : real p <;> simp_all [visible, relevant]

-- Any omitted path permits indistinguishable clean and dirty inputs, even
-- with the same incoming changes and no modification of any tracked file.
theorem missed_addition [DecidableEq Path] (seen : Path → Prop)
    (p : Path) (miss : ¬seen p) :
    ∃ a b : Tree Path, (∀ q, seen q → a q = b q) ∧ clean a a ∧ ¬clean a b := by
  refine ⟨fun _ => none, fun q => if q = p then some 1 else none, ?_, fun _ => rfl, ?_⟩
  · intro q h
    have ne : q ≠ p := by rintro rfl; exact miss h
    simp [ne]
  · intro h
    simpa using h p

-- A clean index can describe LF data while the checked-out file contains
-- CRLF. If the sole conversion removes CR bytes, testing the recorded size
-- against the old blob before writing the batch excludes every such change.
theorem no_cr_removed (disk stored removed : Nat)
    (normalizes : disk = stored + removed) (same : disk = stored) :
    removed = 0 := by omega

-- An earlier observation cannot authorize a later overwrite. Even a
-- complete first sample cannot distinguish these two later inputs.
def replace (before target current : Nat) : Nat :=
  if current = before then target else current

-- With lengths as observations, an unconverted check can defer a clean
-- write forever even in the absence of an editor.
theorem normalized_is_not_raw (stored incoming : Nat)
    (changes : incoming ≠ stored + 1) :
    replace stored incoming (stored + 1 - 1) = incoming ∧
    replace stored incoming (stored + 1) ≠ incoming := by
  simp [replace, Ne.symm changes]

theorem late_edit (before target edited : Nat)
    (newer : edited ≠ before) (different : edited ≠ target) :
    replace before target edited = edited ∧
    replace before target before ≠ replace before target edited := by
  simp [replace, newer, Ne.symm different]

-- At the later checkpoint the status of paths outside the write set is
-- immaterial to the write. They must stay as the user left them.
def checkout (base target now : Tree Path) : Tree Path :=
  fun p => if base p = target p then now p
    else if now p = base p then target p else now p

theorem checked_only_writes (base target now : Tree Path)
    (checked : ∀ p, base p ≠ target p → now p = base p) :
    checkout base target now =
    fun p => if base p = target p then now p else target p := by
  funext p
  by_cases h : base p = target p
  · simp [checkout, h]
  · simp [checkout, h, checked p h]

-- An exclusive creation leaves a late arrival alone, even if the bytes
-- happen to be the same as the incoming version.
def create (current : Option Nat) (incoming : Nat) : Option Nat × Bool :=
  if current.isSome then (current, false) else (some incoming, true)

theorem exclusive_creation (localFile incoming : Nat) :
    create (some localFile) incoming = (some localFile, false) ∧
    create none incoming = (some incoming, true) := by simp [create]

-- After a detected failure, reduce the journal to just the paths actually
-- written. This also covers cuts between two successful atomic installs.
def writtenTree (base target : Tree Path) (written : Path → Bool) : Tree Path :=
  fun p => if written p then target p else base p

def undo (base expected disk : Tree Path) : Tree Path :=
  fun p => if disk p = expected p then base p else disk p

theorem undo_untouched (base target disk : Tree Path) (written : Path → Bool)
    (p : Path) (untouched : written p = false) :
    undo base (writtenTree base target written) disk p = disk p := by
  by_cases h : disk p = base p <;> simp [undo, writtenTree, untouched, h]

theorem undo_edited (base target disk : Tree Path) (written : Path → Bool)
    (p : Path) (later : disk p ≠ target p) :
    undo base (writtenTree base target written) disk p = disk p := by
  cases h : written p
  · exact undo_untouched _ _ _ _ _ h
  · simp [undo, writtenTree, h, later]

theorem undo_completed_prefix (base target : Tree Path) (written : Path → Bool) :
    undo base (writtenTree base target written) (writtenTree base target written) = base := by
  funext p
  simp [undo]

theorem undoing_unwritten_add_loses_file :
    let empty : Tree Unit := fun _ => none
    let added : Tree Unit := fun _ => some 1
    undo empty added added () ≠ added () := by decide

-- The intended index is obtained by replaying the planned diff on the
-- real index, whereas a checkout starts from the private worktree sample.
def replay (base target real : Tree Path) : Tree Path :=
  fun p => if base p = target p then real p else target p

def install (candidate current : Tree Path) (originalUnchanged : Bool) :=
  if originalUnchanged then candidate else current

theorem reuse (base target real result current : Tree Path)
    (original : clean real base) (complete : clean result target) (same : Bool) :
    install result current same = install (replay base target real) current same := by
  have eq : result = replay base target real := by
    funext p
    rw [complete p]
    simp only [replay, original p]
    split <;> simp_all
  rw [eq]

theorem concurrent_stage (result current : Tree Path) : install result current false = current := rfl

-- The scratch location is private. No caller observes it until a reader
-- asks for the original, or a complete replacement has been prepared.
def scratch (original : Tree Path) (replacement : Option (Tree Path)) :=
  replacement.getD original

theorem defer_scratch (original current : Tree Path) (replacement : Option (Tree Path)) (same : Bool) :
    install (scratch original replacement) current same =
      match replacement with
      | some done => install done current same
      | none => install original current same := by
  cases replacement <;> rfl

theorem staged_would_be_lost :
    let base : Tree Bool := fun _ => some 0
    let target : Tree Bool := fun p => if p then some 1 else some 0
    let real : Tree Bool := fun p => if p then some 0 else some 2
    replay base target real false ≠ target false := by decide

theorem local_would_be_staged :
    let base : Tree Bool := fun _ => some 0
    let target : Tree Bool := fun p => if p then some 1 else some 0
    let localFile : Tree Bool := fun p => if p then some 0 else some 2
    checkout base target localFile false ≠ replay base target base false := by decide

-- Git may have to examine contents if a path timestamp reaches the index
-- timestamp. A copy must not silently move this boundary forward.
def racy (fileTime indexTime : Nat) := fileTime ≥ indexTime

theorem preserve_racy (a b : Nat) :
    (∀ t, racy t a → racy t b) ↔ b ≤ a := by
  constructor
  · exact fun h => h a (Nat.le_refl a)
  · exact fun h _ ht => Nat.le_trans h ht

theorem later_copy_misses_edit (a b : Nat) (later : a < b) :
    ∃ t, racy t a ∧ ¬racy t b := ⟨a, Nat.le_refl a, Nat.not_le.mpr later⟩

-- After a complete scan, every previously racy entry is either still
-- racy or was read back in that scan. Backdate to at most the new file
-- time too, without assuming a particular filesystem tick size.
theorem refreshed_boundary (old first written t : Nat) (readBack : Nat → Prop)
    (checked : ∀ x, racy x old → x < first → readBack x) (need : racy t old) :
    (readBack t ∨ racy t (min first written)) ∧ racy written (min first written) := by
  refine ⟨?_, Nat.min_le_right _ _⟩
  by_cases h : t < first
  · exact Or.inl (checked t need h)
  · exact Or.inr (Nat.le_trans (Nat.min_le_left _ _) (Nat.le_of_not_lt h))

-- Distinct local and shared histories are observed by Git. A ref move
-- takes the name and old value from the locked state, not from the scan.
structure Refs where
  name : Nat
  tip : Nat
  localLog : List (Nat × Nat)
  sharedLog : List (Nat × Nat)
  deriving DecidableEq

def move (r : Refs) (branch old target : Nat) : Refs :=
  if r.name = branch ∧ r.tip = old then
    { r with tip := target, localLog := (old,target) :: r.localLog,
             sharedLog := (old,target) :: r.sharedLog }
  else r

theorem moved_while_waiting (r : Refs) (branch old target : Nat)
    (changed : r.name ≠ branch ∨ r.tip ≠ old) : move r branch old target = r := by
  rcases changed with h | h <;> simp [move, h]

theorem same_tip_wrong_branch (r : Refs) (branch target : Nat) (other : r.name ≠ branch) :
    move r branch r.tip target = r := moved_while_waiting _ _ _ _ (.inl other)

theorem both_histories (r : Refs) (target : Nat) :
    let result := move r r.name r.tip target
    result.localLog = (r.tip, target) :: r.localLog ∧
    result.sharedLog = (r.tip, target) :: r.sharedLog ∧ result.tip = target := by
  simp [move]

theorem partial_log_retry_duplicates (r : Refs) (target : Nat) :
    let cut := {r with sharedLog := (r.tip,target) :: r.sharedLog}
    (move cut r.name r.tip target).sharedLog ≠ (move r r.name r.tip target).sharedLog := by
  intro cut h
  have lengths := congrArg List.length h
  simp [cut, move] at lengths

-- Once the same entries are authorized, both routes go through the same
-- locked install, branch check and recovery at each journal boundary.
open FollowWrite in
theorem same_recovery (s : State) (old target candidate : Nat)
    (checked : candidate = target) (sameIndex sameBranch : Bool) (v : Verdict) :
    recover (finish old target sameIndex sameBranch {s with copy := candidate}) old target v =
    recover (finish old target sameIndex sameBranch {s with copy := target}) old target v := by
  rw [checked]

-- Four ordered effects remain; an external Git is necessary exactly where
-- the environment or the selected implementation requires that command.
-- Extra callbacks and recovery are outside this successful-path cost.
structure Plan where
  scan : Bool
  files : Bool
  index : Bool
  branch : Bool

def legal (need run : Plan) :=
  (need.scan → run.scan) ∧ (need.files → run.files) ∧
  (need.index → run.index) ∧ (need.branch → run.branch)

def starts (p : Plan) := p.scan.toNat + p.files.toNat + p.index.toNat + p.branch.toNat

theorem lower_bound (need run : Plan) (ok : legal need run) :
    starts need ≤ starts run := by
  have mono (a b : Bool) (h : a → b) : a.toNat ≤ b.toNat := by
    cases a <;> cases b <;> simp_all
  exact Nat.add_le_add
    (Nat.add_le_add (Nat.add_le_add (mono _ _ ok.1) (mono _ _ ok.2.1))
      (mono _ _ ok.2.2.1)) (mono _ _ ok.2.2.2)

theorem attainable (need : Plan) : legal need need := by simp [legal]

theorem cost (n : Nat) :
    n * starts ⟨true, true, false, true⟩ = 3*n ∧
    n * starts ⟨false, true, false, true⟩ = 2*n ∧
    n * starts ⟨false, false, false, true⟩ = n ∧
    n * starts ⟨false, false, false, false⟩ = 0 := by
  simp [starts, Nat.mul_comm]

-- Git may have to supply the default identity. Reuse just the name
-- and address across equal inputs. Every history entry needs its own time.
theorem shared_identity {Key : Type} (resolve : Key → Nat) (keys : Nat → Key)
    (time : Nat → Nat) (same : ∀ i, keys i = keys 0) :
    (fun i => (resolve (keys 0), time i)) = (fun i => (resolve (keys i), time i)) := by
  funext i
  rw [same i]

theorem unknown_identity (a b : Nat) (different : a ≠ b) :
    ¬ ∃ guess, guess = a ∧ guess = b := by
  rintro ⟨guess, ha, hb⟩
  exact different (ha.symm.trans hb)

theorem batch_cost (n : Nat) (unknown : Bool) :
    (if n = 0 then 0 else unknown.toNat) ≤ n * unknown.toNat := by
  cases unknown <;> simp <;> split <;> omega

-- A batch may mix different kinds of worktrees. Each pair is (necessary
-- external effects, actual external effects). Each unresolved identity key
-- needs a Git observation, possibly shared. No earlier observations, no
-- other channel for resolving it, one independent key per observation.
open Cleanup.Accounting (Query)

theorem batch_minimum (steps : List (Plan × Plan))
    (ok : ∀ pair ∈ steps, legal pair.1 pair.2)
    (requests keys : List Nat) (cover : requests ⊆ keys) (used : keys ⊆ requests)
    (unique : keys.Nodup) :
    let ask := FollowCost.gather requests (fun _ => 0) keys
    let effects := (steps.map (fun p => starts p.1)).sum
    (∀ world, (ask.run world).1 = requests.map world ∧
      effects + (ask.run world).2.length = effects + keys.length) ∧
    ∀ q : Query (List Nat), (∀ w, (q.run w).1 = requests.map w) →
      ∀ world, effects + keys.length ≤
        (steps.map (fun p => starts p.2)).sum + (q.run world).2.length := by
  intro ask effects
  constructor
  · intro world
    dsimp only [ask]
    rw [FollowCost.shared requests keys world cover]
    exact ⟨rfl, rfl⟩
  · intro q correct world
    apply Nat.add_le_add
    · dsimp only [effects]
      induction steps with
      | nil => exact Nat.le_refl _
      | cons p ps ih =>
        simp only [List.map_cons, List.sum_cons]
        exact Nat.add_le_add (lower_bound _ _ (ok p (by simp)))
          (ih fun a ha => ok a (by simp [ha]))
    · exact unique.length_le_of_subset
        (fun _ hk => FollowCost.required requests world q correct (used hk))

end FollowInside
