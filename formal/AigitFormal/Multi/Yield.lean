import AigitFormal.Multi.Coalesce

/-!
Model the conflict branch of trunk_segment.rs. The input is the complete
first-parent segment after the merge base, oldest first. Classification,
ancestry, file overlap and authorship must be checked on real objects.
The queue verifies the expected local tip before it accepts the rollback.
The outcome describes an accepted rollback and the information needed to
recover it. Notification to the host is a separate obligation.
-/
namespace Multi.Yield

inductive Origin where
  | landing (site : Nat) (versionMatches : Bool)
  | rollback (site : Nat)
  | other
  deriving DecidableEq, Repr

structure Entry where
  commit : Nat
  author : Nat
  origin : Origin
  shared : Bool := false
  touches : Bool := false
  live : Bool := true
  deriving DecidableEq, Repr

def allowed (site : Nat) (e : Entry) : Bool :=
  !e.shared && match e.origin with
  | .landing owner versionMatches => owner == site && versionMatches
  | .rollback owner => owner == site
  | .other => false

structure Context where
  site : Nat
  baseLinked : Bool := true
  sameTree : Bool := false
  pending : Bool := false
  prepared : Bool := true
  tip : Nat
  expected : Nat
  reason : Nat

def cut (ctx : Context) (xs : List Entry) : Option Nat :=
  if xs.isEmpty || !ctx.baseLinked || !(xs.all (allowed ctx.site)) || ctx.pending ||
      !ctx.prepared || ctx.expected != ctx.tip then none
  else if xs.any (fun e => e.origin == .rollback ctx.site) then
    if ctx.sameTree then none else some 0
  else if xs.any Entry.touches then some (xs.takeWhile (!·.touches)).length else some 0

theorem admitted (ctx : Context) (xs : List Entry) (n : Nat) (ok : cut ctx xs = some n) :
    xs ≠ [] ∧ ctx.baseLinked ∧ ctx.pending = false ∧ ctx.prepared ∧ ctx.expected = ctx.tip ∧
      ∀ e ∈ xs, e.shared = false ∧
        (e.origin = .landing ctx.site true ∨ e.origin = .rollback ctx.site) := by
  unfold cut at ok
  split at ok
  · contradiction
  · rename_i ready
    simp at ready
    refine ⟨by grind, by grind, by grind, by grind, by grind, ?_⟩
    intro e mem
    have eligible : allowed ctx.site e = true := by grind
    cases h : e.origin <;> simp_all [allowed] <;> grind

theorem blocked (ctx : Context) (xs : List Entry)
    (bad : ctx.expected ≠ ctx.tip ∨ ctx.pending = true ∨ ctx.prepared = false ∨
      ∃ e ∈ xs, e.shared = true ∨ e.origin = .other ∨
        (∃ k, e.origin = .landing k false) ∨ (∃ k, k ≠ ctx.site ∧
          (e.origin = .landing k true ∨ e.origin = .rollback k))) :
    cut ctx xs = none := by
  cases h : cut ctx xs with
  | none => rfl
  | some n =>
    obtain ⟨_, _, _, _, _, all⟩ := admitted ctx xs n h
    grind

/-- On the first conflict with a known overlap, retain the longest prefix
    permitted by the existing whole-suffix rule. Other rules can do better. -/
theorem longest_prefix (ctx : Context) (xs : List Entry) (n : Nat) (ok : cut ctx xs = some n)
    (first : xs.any (fun e => e.origin == .rollback ctx.site) = false)
    (hit : xs.any Entry.touches = true) :
    (∀ e ∈ xs.take n, e.touches = false) ∧
      ∀ m ≤ xs.length, (∀ e ∈ xs.take m, e.touches = false) → m ≤ n := by
  have eq : n = (xs.takeWhile (!·.touches)).length := by
    unfold cut at ok
    split at ok
    · contradiction
    · simpa [first, hit, eq_comm] using ok
  rw [eq]
  clear ok first hit eq
  induction xs with
  | nil => simp
  | cons e xs ih =>
    cases h : e.touches
    · simp [List.takeWhile, h, List.take_succ_cons]
      refine ⟨ih.1, ?_⟩
      intro m
      cases m with
      | zero => simp
      | succ m => simpa [h] using ih.2 m
    · simp [List.takeWhile, h]
      intro m
      cases m <;> simp [h]

theorem second_conflict (ctx : Context) (xs : List Entry)
    (again : xs.any (fun e => e.origin == .rollback ctx.site) = true) :
    cut ctx xs = none ∨ (ctx.sameTree = false ∧ cut ctx xs = some 0) := by
  unfold cut
  split <;> simp <;> grind

structure Notice where
  author : Nat
  commit : Nat
  reason : Nat
  deriving DecidableEq, Repr

def affected (site : Nat) (e : Entry) := e.live && e.origin == .landing site true

def notices (ctx : Context) (xs : List Entry) (n : Nat) :=
  ((xs.drop n).filter (affected ctx.site)).map fun e => Notice.mk e.author e.commit ctx.reason

theorem recoverable (ctx : Context) (xs : List Entry) (n : Nat) (ok : cut ctx xs = some n) :
    let b := Exchange.prepare ctx.tip (xs.map Entry.commit) n
    b.live ++ b.withdrawn = xs.map Entry.commit ∧
      ∀ e ∈ xs.drop n, e.live = true → e.origin ≠ .rollback ctx.site →
        e.commit ∈ b.withdrawn ∧ ⟨e.author, e.commit, ctx.reason⟩ ∈ notices ctx xs n := by
  refine ⟨(Exchange.accounted _ _ _).1, ?_⟩
  intro e mem live landing
  have own := ((admitted ctx xs n ok).2.2.2.2.2 e (List.mem_of_mem_drop mem)).2.resolve_right landing
  constructor
  · simp only [Exchange.prepare, ← List.map_drop]
    exact List.mem_map_of_mem mem
  · exact List.mem_map.mpr ⟨e, List.mem_filter.mpr ⟨mem, by simp [affected, live, own]⟩, rfl⟩

theorem accurate (ctx : Context) (xs : List Entry) (n : Nat) (r : Notice) :
    r ∈ notices ctx xs n ↔ ∃ e ∈ xs.drop n,
      e.live ∧ e.origin = .landing ctx.site true ∧ r = ⟨e.author, e.commit, ctx.reason⟩ := by
  simp [notices, affected, List.mem_map]
  grind

/-- The trunk decision has no vote in independent, verified messages.
    They still require their own transfer and service opportunities. -/
def round {S E : Type} (apply : S → E → S) (journal : List E) (owner : Nat)
    (s : Option Nat × Coalesce.Receiver S) (a : Context × List Entry × Coalesce.Frame) :=
  (cut a.1 a.2.1, Coalesce.receive apply journal owner s.2 a.2.2)

theorem independent {S E : Type} (apply : S → E → S) (journal : List E) (owner : Nat)
    (rounds : List (Context × List Entry × Coalesce.Frame)) (trunk : Option Nat)
    (s : Coalesce.Receiver S) :
    (rounds.foldl (round apply journal owner) (trunk,s)).2 =
      (rounds.map (·.2.2)).foldl (Coalesce.receive apply journal owner) s := by
  induction rounds generalizing trunk s with
  | nil => rfl
  | cons a _ ih => exact ih _ _

end Multi.Yield
