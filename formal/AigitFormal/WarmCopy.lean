/-!
# Building from a copied directory: same result as a clean build, and when it costs no more

`docs/plan-native/warm-copy.md`. A directory's build cache is copied to another directory, the
sources are brought to the target version, and the build runs there.

A build has units (`Nat`), each depending on smaller ones. Compiling a unit reads its own source,
its settings (features, profile, toolchain, tracked environment), the artifacts it depends on, and,
for some units, the directory path. A cached entry keeps the artifact and a record of what it was
compiled from. The compiler (`compile`) and the reuse rule are arbitrary functions.

* `build_eq_clean`: if every entry's record is true (`Faithful`), the path is recorded wherever it
  matters (`PathRecorded`) and an entry is reused only when its record matches (`Sound`), the build
  equals a clean build in that directory, wherever the cache came from. `same_verdict` follows for
  any test. `build_faithful`: the result is again a faithful cache, so copies of copies are fine.
* `old_path_false_pass`, `unrecorded_path_false_pass`: without the path check, or with a path the
  record misses, a broken directory passes its test. The first is what the Mac trial saw.
* `rebuilds_least`: what Cargo rebuilds, the stale units and everything above them.
* `copy_le_own`: a copy costs no more than the directory's own cache if everything stale in the
  copy is rebuilt with the own cache too. `copy_can_cost_more`: that condition is needed.
* `pick_le`: taking the cheapest of the own cache and all candidates never costs more than the own
  cache. `move_all_le`: so for any number of directories following the trunk, the total is no more.
* `per_unit_le_pick`: choosing for each unit separately costs no more than any whole copy.

Not modelled: compilers that give different output for equal input, tests that read things outside
their directory, and how records are kept on disk. Those are the assumptions to check in practice.
-/

namespace WarmCopy

/-- The dependency graph: a unit depends only on smaller units, so there is no cycle. -/
structure Graph where
  deps : Nat → List Nat
  lt : ∀ u d, d ∈ deps u → d < u

/-- What is being built, and where. -/
structure World (Src Cfg Dir : Type) where
  src : Nat → Src
  cfg : Nat → Cfg
  dir : Dir

/-- One cached artifact and the record of what it was compiled from. -/
structure Entry (Src Cfg Dir Art : Type) where
  src : Src
  cfg : Cfg
  /-- the directory, for units recorded as depending on it -/
  path : Option Dir
  deps : List Art
  /-- the directory it was really compiled in, which the reuse rule cannot see -/
  madeIn : Dir
  art : Art

section Correct

variable {Src Cfg Dir Art : Type}

/-- The compiler: any function of source, settings, directory and dependency artifacts. -/
abbrev Compiler (Src Cfg Dir Art : Type) := Nat → Src → Cfg → Dir → List Art → Art

variable (g : Graph) (compile : Compiler Src Cfg Dir Art) (marks : Nat → Bool)

/-- The path the record keeps: only for units marked as depending on it. -/
def recPath (u : Nat) (d : Dir) : Option Dir := if marks u then some d else none

/-- Building everything from nothing in this directory. -/
def clean (w : World Src Cfg Dir) (u : Nat) : Art :=
  compile u (w.src u) (w.cfg u) w.dir ((g.deps u).attach.map fun d => clean w d.1)
termination_by u
decreasing_by exact g.lt u d.1 d.2

theorem clean_eq (w : World Src Cfg Dir) (u : Nat) :
    clean g compile w u
      = compile u (w.src u) (w.cfg u) w.dir ((g.deps u).map (clean g compile w)) := by
  rw [clean]
  congr 1
  exact List.attach_map_val (l := g.deps u) (f := clean g compile w)

/-- Compiling a unit that is not marked gives the same artifact in every directory. This is what
"the compiler records every place it used the path" means. -/
def PathRecorded : Prop :=
  ∀ u, marks u = false → ∀ s c d d' as, compile u s c d as = compile u s c d' as

abbrev Cache (Src Cfg Dir Art : Type) := Nat → Option (Entry Src Cfg Dir Art)

/-- Every record is true: compiling what it says, where it was made, gives the artifact. -/
def Faithful (c : Cache Src Cfg Dir Art) : Prop :=
  ∀ u e, c u = some e →
    e.art = compile u e.src e.cfg e.madeIn e.deps ∧ e.path = recPath marks u e.madeIn

/-- A reuse rule sees the entry's record and the current inputs. -/
abbrev Rule (Src Cfg Dir Art : Type) :=
  Nat → Entry Src Cfg Dir Art → Src → Cfg → Option Dir → List Art → Bool

/-- The rule reuses only when the whole record matches. It may refuse more often than needed. -/
def Sound (r : Rule Src Cfg Dir Art) : Prop :=
  ∀ u e s c p as, r u e s c p as = true → e.src = s ∧ e.cfg = c ∧ e.path = p ∧ e.deps = as

variable (r : Rule Src Cfg Dir Art)

/-- One unit, given what its dependencies turned out to be. -/
def step (w : World Src Cfg Dir) (c : Cache Src Cfg Dir Art) (u : Nat) (as : List Art) :
    Entry Src Cfg Dir Art :=
  let fresh : Entry Src Cfg Dir Art :=
    { src := w.src u, cfg := w.cfg u, path := recPath marks u w.dir, deps := as,
      madeIn := w.dir, art := compile u (w.src u) (w.cfg u) w.dir as }
  match c u with
  | some e => if r u e (w.src u) (w.cfg u) (recPath marks u w.dir) as then e else fresh
  | none => fresh

/-- Building in directory `w.dir`, starting from the cache `c`. -/
def build (w : World Src Cfg Dir) (c : Cache Src Cfg Dir Art) (u : Nat) : Entry Src Cfg Dir Art :=
  step compile marks r w c u ((g.deps u).attach.map fun d => (build w c d.1).art)
termination_by u
decreasing_by exact g.lt u d.1 d.2

theorem build_eq (w : World Src Cfg Dir) (c : Cache Src Cfg Dir Art) (u : Nat) :
    build g compile marks r w c u
      = step compile marks r w c u
          ((g.deps u).map fun d => (build g compile marks r w c d).art) := by
  rw [build]
  congr 1
  exact List.attach_map_val (l := g.deps u) (f := fun d => (build g compile marks r w c d).art)

variable {compile marks r}

theorem step_art (hp : PathRecorded compile marks) (hr : Sound r)
    {c : Cache Src Cfg Dir Art} (hc : Faithful compile marks c)
    (w : World Src Cfg Dir) (u : Nat) (as : List Art) :
    (step compile marks r w c u as).art = compile u (w.src u) (w.cfg u) w.dir as := by
  unfold step
  cases hcu : c u with
  | none => rfl
  | some e =>
    dsimp only
    split
    · rename_i hreuse
      obtain ⟨hs, hcfg, hpath, hdeps⟩ := hr _ _ _ _ _ _ hreuse
      obtain ⟨hart, hrec⟩ := hc u e hcu
      rw [hart, hs, hcfg, hdeps]
      cases hm : marks u with
      | false => exact hp u hm _ _ _ _ _
      | true =>
        have : e.madeIn = w.dir := by
          have h := hrec.symm.trans hpath
          simpa [recPath, hm] using h
        rw [this]
    · rfl

/-- **Same result as a clean build**, whatever directory the cache was copied from. -/
theorem build_eq_clean (hp : PathRecorded compile marks) (hr : Sound r)
    {c : Cache Src Cfg Dir Art} (hc : Faithful compile marks c) (w : World Src Cfg Dir) (u : Nat) :
    (build g compile marks r w c u).art = clean g compile w u := by
  induction u using Nat.strongRecOn with
  | ind u ih =>
    rw [build_eq, step_art hp hr hc, clean_eq]
    congr 1
    exact List.map_congr_left fun d hd => ih d (g.lt u d hd)

/-- Any test, as a function of the artifacts and the directory's sources, gives the same verdict. -/
theorem same_verdict (hp : PathRecorded compile marks) (hr : Sound r)
    {c : Cache Src Cfg Dir Art} (hc : Faithful compile marks c) (w : World Src Cfg Dir)
    (test : (Nat → Art) → World Src Cfg Dir → Bool) :
    test (fun u => (build g compile marks r w c u).art) w = test (clean g compile w) w := by
  congr 1
  exact funext fun u => build_eq_clean g hp hr hc w u

/-- The result is a faithful cache again, so a copy can be copied, and so on. -/
theorem build_faithful {c : Cache Src Cfg Dir Art} (hc : Faithful compile marks c)
    (w : World Src Cfg Dir) :
    Faithful compile marks fun u => some (build g compile marks r w c u) := by
  intro u e he
  cases he
  rw [build_eq]
  unfold step
  cases hcu : c u with
  | none => exact ⟨rfl, rfl⟩
  | some e =>
    dsimp only
    split
    · exact hc u e hcu
    · exact ⟨rfl, rfl⟩

end Correct

/-! ## What goes wrong without the path check

One unit, a test program that looks up a document in the directory it was compiled in. Directory 0
is fine, directory 1 is broken. The artifact is the directory the program reads. -/

section Counterexamples

def oneUnit : Graph := ⟨fun _ => [], fun _ _ h => nomatch h⟩

/-- The program remembers the directory it was compiled in. -/
def embed : Compiler Unit Unit Nat Nat := fun _ _ _ d _ => d

def there : World Unit Unit Nat := ⟨fun _ => (), fun _ => (), 1⟩

/-- Built in directory 0. -/
def donor (marks : Nat → Bool) : Cache Unit Unit Nat Nat :=
  fun u => some ⟨(), (), recPath marks u 0, [], 0, 0⟩

/-- The test passes when the directory it reads is not the broken one. -/
def test (arts : Nat → Nat) (_ : World Unit Unit Nat) : Bool := arts 0 != 1

/-- Compares everything in the record. -/
def full : Rule Unit Unit Nat Nat := fun _ e _ _ p as => e.path == p && e.deps == as

/-- Ignores the path, as Cargo does today. -/
def noPath : Rule Unit Unit Nat Nat := fun _ e _ _ _ as => e.deps == as

theorem full_sound : Sound full := by
  intro u e s c p as h
  simp only [full, Bool.and_eq_true, beq_iff_eq] at h
  exact ⟨rfl, rfl, h.1, h.2⟩

theorem donor_faithful (marks : Nat → Bool) : Faithful embed marks (donor marks) := by
  intro u e he
  cases he
  exact ⟨rfl, rfl⟩

theorem embed_recorded : PathRecorded embed fun _ => true := fun _ h => nomatch h

/-- The copied test passes although a clean build fails it: the path is recorded, not compared. -/
theorem old_path_false_pass :
    test (fun u => (build oneUnit embed (fun _ => true) noPath there (donor fun _ => true) u).art)
        there = true
      ∧ test (clean oneUnit embed there) there = false := by
  have h : (build oneUnit embed (fun _ => true) noPath there (donor fun _ => true) 0).art = 0 := by
    rw [build_eq]; rfl
  constructor
  · simp [test, h]
  · simp [test, clean_eq, embed, there]

/-- The same happens with the full check if the record misses the path. -/
theorem unrecorded_path_false_pass :
    test (fun u => (build oneUnit embed (fun _ => false) full there (donor fun _ => false) u).art)
        there = true
      ∧ test (clean oneUnit embed there) there = false := by
  have h : (build oneUnit embed (fun _ => false) full there (donor fun _ => false) 0).art = 0 := by
    rw [build_eq]; rfl
  constructor
  · simp [test, h]
  · simp [test, clean_eq, embed, there]

/-- With the path recorded and compared, the broken directory is caught. -/
theorem checked_path_fails :
    test (fun u => (build oneUnit embed (fun _ => true) full there (donor fun _ => true) u).art)
        there = false := by
  exact (same_verdict oneUnit embed_recorded full_sound (donor_faithful _) there test).trans
    old_path_false_pass.2

end Counterexamples

/-! ## What it costs -/

section Cost

variable (g : Graph)

/-- Cargo rebuilds a stale unit and everything above it. -/
inductive Rebuilds (stale : Nat → Prop) : Nat → Prop where
  | self {u} : stale u → Rebuilds stale u
  | above {u d} : d ∈ g.deps u → Rebuilds stale d → Rebuilds stale u

variable {g}

/-- It is the least set containing the stale units and closed upwards. -/
theorem rebuilds_least {stale S : Nat → Prop} (h : ∀ u, stale u → S u)
    (up : ∀ u d, d ∈ g.deps u → S d → S u) : ∀ u, Rebuilds g stale u → S u := by
  intro u hu
  induction hu with
  | self hs => exact h _ hs
  | above hd _ ih => exact up _ _ hd ih

/-- If everything stale in one cache is rebuilt from the other, so is everything it rebuilds. -/
theorem rebuilds_sub {a b : Nat → Prop} (h : ∀ u, a u → Rebuilds g b u) :
    ∀ u, Rebuilds g a u → Rebuilds g b u :=
  rebuilds_least h fun _ _ hd hs => .above hd hs

open Classical in
/-- The compile time of the units in `S`, among units `0 … n-1`. -/
noncomputable def cost (w : Nat → Nat) (S : Nat → Prop) : Nat → Nat
  | 0 => 0
  | n + 1 => cost w S n + if S n then w n else 0

theorem cost_mono {w : Nat → Nat} {S T : Nat → Prop} (h : ∀ u, S u → T u) (n : Nat) :
    cost w S n ≤ cost w T n := by
  induction n with
  | zero => exact Nat.le_refl _
  | succ n ih =>
    unfold cost
    refine Nat.add_le_add ih ?_
    by_cases hs : S n
    · simp [hs, h n hs]
    · simp [hs]

/-- Compile time of building from a cache in which exactly the units in `stale` do not match. -/
noncomputable def work (g : Graph) (w : Nat → Nat) (n : Nat) (stale : Nat → Prop) : Nat :=
  cost w (Rebuilds g stale) n

/-- **When a copy costs no more than the own cache.** `diff`: units whose source or settings differ
between the copied directory and the target. `path`: units holding the copied directory's path.
Both must be rebuilt with the own cache too. -/
theorem copy_le_own {w : Nat → Nat} {n : Nat} {diff path own : Nat → Prop}
    (hd : ∀ u, diff u → Rebuilds g own u) (hp : ∀ u, path u → Rebuilds g own u) :
    work g w n (fun u => diff u ∨ path u) ≤ work g w n own :=
  cost_mono (rebuilds_sub fun u h => h.elim (hd u) (hp u)) n

/-- Without that condition a copy can cost more, even one of exactly the target version: the own
cache is up to date, the copy still has to rebuild what holds the old path. -/
theorem copy_can_cost_more :
    work oneUnit (fun _ => 1) 1 (fun _ => False)
      < work oneUnit (fun _ => 1) 1 (fun u => False ∨ u = 0) := by
  have h0 : ¬ Rebuilds oneUnit (fun _ => False) 0 := by
    intro h
    exact rebuilds_least (S := fun _ => False) (fun _ h => h) (fun _ _ _ h => h) 0 h
  have h1 : Rebuilds oneUnit (fun u => False ∨ u = 0) 0 := .self (.inr rfl)
  simp only [work, cost, ite_eq_right h0, ite_eq_left h1]
  decide

/-- A way to start: what is stale, and what it costs to get there (copying). -/
structure Start where
  stale : Nat → Prop
  copy : Nat

noncomputable def total (g : Graph) (w : Nat → Nat) (n : Nat) (s : Start) : Nat :=
  s.copy + work g w n s.stale

/-- The cheapest of the own cache and the candidates. -/
noncomputable def pick (f : Start → Nat) (own : Start) : List Start → Start
  | [] => own
  | s :: ss => if f s < f (pick f own ss) then s else pick f own ss

/-- **Never worse than the own cache, nor than any candidate.** -/
theorem pick_le (f : Start → Nat) (own : Start) (cands : List Start) :
    f (pick f own cands) ≤ f own ∧ ∀ s ∈ cands, f (pick f own cands) ≤ f s := by
  induction cands with
  | nil => exact ⟨Nat.le_refl _, fun _ h => nomatch h⟩
  | cons s ss ih =>
    unfold pick
    split
    · rename_i hlt
      refine ⟨Nat.le_trans (Nat.le_of_lt hlt) ih.1, fun t ht => ?_⟩
      cases ht with
      | head => exact Nat.le_refl _
      | tail _ ht => exact Nat.le_trans (Nat.le_of_lt hlt) (ih.2 t ht)
    · rename_i hge
      refine ⟨ih.1, fun t ht => ?_⟩
      cases ht with
      | head => exact Nat.le_of_not_lt hge
      | tail _ ht => exact ih.2 t ht

/-- Any number of directories, each with its own cache and its own candidates (say the directories
that already moved): the total is no more than if each used its own cache. No warm base has to be
built first, so there is no number of tasks to break even at. -/
theorem move_all_le (f : Start → Nat) (dirs : List (Start × List Start)) :
    (dirs.map fun d => f (pick f d.1 d.2)).sum ≤ (dirs.map fun d => f d.1).sum := by
  induction dirs with
  | nil => exact Nat.le_refl _
  | cons d ds ih =>
    simp only [List.map_cons, List.sum_cons]
    exact Nat.add_le_add (pick_le f d.1 d.2).1 ih

/-- **The floor for whole copies.** If each unit could come from whichever directory has it, only
units that every directory would rebuild are compiled: no more than with any one of them. -/
theorem per_unit_le_pick {w : Nat → Nat} {n : Nat} {starts : List Start} {s : Start}
    (hs : s ∈ starts) :
    cost w (fun u => ∀ t ∈ starts, Rebuilds g t.stale u) n ≤ work g w n s.stale :=
  cost_mono (fun _ h => h s hs) n

/-- It can be strictly less: two directories, each lacking a different unit. -/
theorem per_unit_can_be_less :
    let a : Start := ⟨fun u => u = 0, 0⟩
    let b : Start := ⟨fun u => u = 1, 0⟩
    cost (fun _ => 1) (fun u => ∀ t ∈ [a, b], Rebuilds oneUnit t.stale u) 2 = 0
      ∧ work oneUnit (fun _ => 1) 2 a.stale = 1 ∧ work oneUnit (fun _ => 1) 2 b.stale = 1 := by
  have only (k u : Nat) (h : Rebuilds oneUnit (fun v => v = k) u) : u = k :=
    rebuilds_least (S := fun v => v = k) (fun _ h => h) (fun _ _ hd _ => absurd hd (by simp [oneUnit])) u h
  have a0 : Rebuilds oneUnit (fun v => v = 0) 0 := .self rfl
  have b1 : Rebuilds oneUnit (fun v => v = 1) 1 := .self rfl
  have a1 : ¬ Rebuilds oneUnit (fun v => v = 0) 1 := fun h => nomatch only 0 1 h
  have b0 : ¬ Rebuilds oneUnit (fun v => v = 1) 0 := fun h => nomatch only 1 0 h
  simp [work, cost, a0, b1, a1, b0]

end Cost

end WarmCopy
