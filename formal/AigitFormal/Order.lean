/-!
# Conflict order: who adapts to whom never forms a cycle

Design 7.3: all changes form one total order (landed, then queued, then ready, then writing;
priority tiers and stacks adjust it). In a conflict the later change adapts (rule two), and a
change only ever adapts to changes before it (rule three). A stacked child always comes after
its parent.

Server: `ChangeRank` is each change's own key; `EffectiveRank` (`model/stack.rs`) is
`(max ChangeRank over the change and its active ancestors, stack depth, change id)`, compared
lexicographically.

Model: a change's own rank is a natural number. `ChangeRank` is a lexicographic tuple with a
derived total order, and finitely many changes have finitely many ranks, so any one state's
ranks embed into `Nat` without changing any comparison. Ranks may be anything (including
priority lifting): the theorems hold for every rank function. Ancestors follow active parent
links; the server refuses cyclic stacks (`StackCycleError`), which is the hypothesis `hanc`.

Results, for one state of the server:
* `parent_before`: a stacked child's key is after its parent's key;
* `key_injective`: two changes never share a key, so the order is strict;
* `no_cycle`: following "has to adapt to" (a conflict with a change ordered before it, or
  being stacked on it) can never return to where it started;
* `someone_free`: in any non-empty group of changes there is one that has to adapt to nobody
  in the group, so some change can always move.

Ranks change over time (a writer becoming ready, a stale writer resuming; "先后不是锁").
These results are about each moment: at no moment do two changes wait on each other.
-/

namespace Order

/-- Effective key, compared lexicographically. -/
structure Key where
  r : Nat
  d : Nat
  i : Nat
deriving Repr, DecidableEq

def Key.lt (a b : Key) : Prop :=
  a.r < b.r ∨ (a.r = b.r ∧ (a.d < b.d ∨ (a.d = b.d ∧ a.i < b.i)))

theorem Key.lt_irrefl (a : Key) : ¬ a.lt a := by
  unfold Key.lt; omega

theorem Key.lt_trans {a b c : Key} (h1 : a.lt b) (h2 : b.lt c) : a.lt c := by
  unfold Key.lt at *; omega

/-- One state of the server, as the precedence rule sees it. -/
structure World where
  rank   : Nat → Nat
  parent : Nat → Option Nat
  anc    : Nat → List Nat
  /-- active ancestors, nearest first; exists exactly when stacks have no cycle -/
  hanc   : ∀ c, anc c = match parent c with
    | none => []
    | some p => p :: anc p

/-- Latest own rank among a list of changes. -/
def maxr (rank : Nat → Nat) : List Nat → Nat
  | [] => 0
  | x :: xs => max (rank x) (maxr rank xs)

def key (w : World) (c : Nat) : Key :=
  ⟨maxr w.rank (c :: w.anc c), (w.anc c).length, c⟩

theorem parent_before (w : World) {c p : Nat} (h : w.parent c = some p) :
    (key w p).lt (key w c) := by
  have hc : w.anc c = p :: w.anc p := by rw [w.hanc c, h]
  unfold key Key.lt
  simp only [hc, maxr, List.length_cons]
  omega

theorem key_injective (w : World) {a b : Nat} (h : key w a = key w b) : a = b := by
  have := congrArg Key.i h
  simpa [key] using this

/-- `a` has to adapt to `b`: they conflict and `b` is ordered first (rules two and three),
or `a` is stacked on `b`. `conflict` is any relation; it need not be symmetric. -/
def Adapts (w : World) (conflict : Nat → Nat → Prop) (a b : Nat) : Prop :=
  (conflict a b ∧ (key w b).lt (key w a)) ∨ w.parent a = some b

theorem adapts_lt (w : World) (conflict : Nat → Nat → Prop) {a b : Nat}
    (h : Adapts w conflict a b) : (key w b).lt (key w a) := by
  rcases h with ⟨_, hlt⟩ | hp
  · exact hlt
  · exact parent_before w hp

/-- Chains of "has to adapt to". -/
inductive Chain (R : Nat → Nat → Prop) : Nat → Nat → Prop
  | one {a b} : R a b → Chain R a b
  | cons {a b c} : R a b → Chain R b c → Chain R a c

theorem chain_lt (w : World) (conflict : Nat → Nat → Prop) :
    ∀ {a b}, Chain (Adapts w conflict) a b → (key w b).lt (key w a)
  | _, _, .one h => adapts_lt w conflict h
  | _, _, .cons h t => Key.lt_trans (chain_lt w conflict t) (adapts_lt w conflict h)

theorem no_cycle (w : World) (conflict : Nat → Nat → Prop) (a : Nat) :
    ¬ Chain (Adapts w conflict) a a :=
  fun h => Key.lt_irrefl _ (chain_lt w conflict h)

theorem exists_min (w : World) :
    ∀ (S : List Nat), S ≠ [] → ∃ m ∈ S, ∀ b ∈ S, ¬ (key w b).lt (key w m)
  | [], h => absurd rfl h
  | [x], _ => ⟨x, by simp, by intro b hb; simp at hb; subst hb; exact Key.lt_irrefl _⟩
  | x :: y :: ys, _ => by
    obtain ⟨m, hm, hmin⟩ := exists_min w (y :: ys) (by simp)
    by_cases hx : (key w x).lt (key w m)
    · refine ⟨x, by simp, ?_⟩
      intro b hb hbx
      rcases List.mem_cons.mp hb with rfl | hb'
      · exact Key.lt_irrefl _ hbx
      · exact hmin b hb' (Key.lt_trans hbx hx)
    · refine ⟨m, List.mem_cons_of_mem _ hm, ?_⟩
      intro b hb
      rcases List.mem_cons.mp hb with rfl | hb'
      · exact hx
      · exact hmin b hb'

theorem someone_free (w : World) (conflict : Nat → Nat → Prop) (S : List Nat) (hS : S ≠ []) :
    ∃ m ∈ S, ∀ b ∈ S, ¬ Adapts w conflict m b := by
  obtain ⟨m, hm, hmin⟩ := exists_min w S hS
  exact ⟨m, hm, fun b hb hab => hmin b hb (adapts_lt w conflict hab)⟩

end Order
