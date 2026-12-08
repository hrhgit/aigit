/-!
# Parallel verification: what lands was verified as landed, and the head never waits forever

Design 7.10 (nine, "并行"); server `queue/speculative.rs`, `queue/step.rs`.

Changes behind the head are verified at the same time, each on a predicted main (the main
plus the changes ahead of it). The queue still lands one change at a time. When a change
reaches the head it takes a background result only if the result is for the tree it is about
to land: the job's base tree is the current main's tree and its candidate tree is the merge
the head computes now (`SpeculativeJob::matches_head`). Otherwise it verifies itself. If the
matching job is still running, the head waits for it (`SpeculativeJob::wait`).

The scheduler is an adversary: it may start jobs for any queued change on any base (a wrong
prediction included), finish them with any verdict in any order, cancel them, or crash their
threads. Trees are labels; `merge base c` is any function.

* `safe`: every landing so far is `(base, c, merge base c)` with that merge tree verified
  passing, and the landings chain from the first main to the current one. Nothing about the
  scheduler matters; the `base = main` check is what makes it hold.
* `unsafe_without_base_check`: dropping that check lands a tree that is not `main + c`.
* `eventually_leaves`: with the crash guard (a crashed job thread still reports, as cancelled,
  `cfg.guard`), a queued change leaves the queue within finitely many steps whatever the
  scheduler does. A job's verification has a timeout `W`, enforced by the job's own thread.
* `stuck_without_guard`: without the guard, a job thread that dies before reporting leaves the
  head waiting forever, whatever happens afterwards.

Environment timeouts and landing failures are the serial model's concern (`Queue.lean`); here
the head's own verification and the timeout both end in pass or fail.
-/

namespace Parallel

inductive Res where
  | running | ok | bad | err
deriving Repr, DecidableEq

structure Job where
  change   : Nat
  base     : Nat
  tree     : Nat
  res      : Res
  deadline : Nat
  alive    : Bool
deriving Repr, DecidableEq

structure S where
  now    : Nat
  main   : Nat
  q      : List Nat
  /-- background jobs not yet taken by the head (the workers map) -/
  jobs   : List Job
  /-- the job the head took and is waiting for -/
  wait   : Option Job
  /-- trees some verification passed -/
  passed : List Nat
  /-- landings: main before, change, landed tree -/
  landed : List (Nat × Nat × Nat)
deriving Repr

inductive Act where
  | arrive (c : Nat)
  | start (c : Nat) (base : Nat)
  | finish (c : Nat) (ok : Bool)
  | cancel (c : Nat)
  | crash (c : Nat)
  | finishWait (ok : Bool)
  | crashWait
  | idle
deriving Repr

structure Cfg where
  merge     : Nat → Nat → Nat
  W         : Nat
  guard     : Bool
  checkBase : Bool

def resOf (ok : Bool) : Res := if ok then .ok else .bad

def live (j : Job) : Bool := j.res == .running && j.alive

/-- What a crashed thread leaves behind. -/
def crashed (cfg : Cfg) (j : Job) : Job :=
  if cfg.guard then { j with res := .err } else { j with alive := false }

/-- The scheduler's move. -/
def act (cfg : Cfg) (a : Act) (s : S) : S :=
  match a with
  | .arrive c => { s with q := s.q ++ [c] }
  | .start c base =>
    if s.q.head? = some c then s
    else { s with jobs := s.jobs.filter (fun j => j.change != c) ++
      [⟨c, base, cfg.merge base c, .running, s.now + cfg.W, true⟩] }
  | .finish c ok =>
    match s.jobs.find? (fun j => j.change == c && live j) with
    | none => s
    | some j => { s with
        jobs := s.jobs.map (fun k => if k = j then { k with res := resOf ok } else k),
        passed := if ok then j.tree :: s.passed else s.passed }
  | .cancel c => { s with jobs := s.jobs.filter (fun j => j.change != c) }
  | .crash c =>
    match s.jobs.find? (fun j => j.change == c && live j) with
    | none => s
    | some j => { s with jobs := s.jobs.map (fun k => if k = j then crashed cfg k else k) }
  | .finishWait ok =>
    match s.wait with
    | some j =>
      if live j then
        let j' : Job := { j with res := resOf ok }
        { s with wait := some j', passed := if ok then j.tree :: s.passed else s.passed }
      else s
    | none => s
  | .crashWait =>
    match s.wait with
    | some j => if live j then { s with wait := some (crashed cfg j) } else s
    | none => s
  | .idle => s

def landTree (s : S) (h : Nat) (rest : List Nat) (t : Nat) : S :=
  { s with main := t, q := rest, wait := none, landed := s.landed ++ [(s.main, h, t)] }

def reject (s : S) (rest : List Nat) : S := { s with q := rest, wait := none }

/-- The head verifies itself; `v` is the verdict. -/
def own (cfg : Cfg) (v : Bool) (s : S) (h : Nat) (rest : List Nat) : S :=
  if v then landTree { s with passed := cfg.merge s.main h :: s.passed } h rest
    (cfg.merge s.main h) else reject s rest

/-- The head takes the background job `j` (already removed from the map): uses its result if
it is for the tree about to land, waits if it is still running, otherwise verifies itself. -/
def adopt (cfg : Cfg) (v : Bool) (s : S) (h : Nat) (rest : List Nat) (j : Job) : S :=
  if !cfg.checkBase || (j.base == s.main && j.tree == cfg.merge s.main h) then
    match j.res with
    | .ok => landTree s h rest j.tree
    | .bad => reject s rest
    | .err => own cfg v s h rest
    | .running => { s with wait := some j }
  else own cfg v s h rest

/-- The head's move; `v` is the verdict of its own verification if it runs one. -/
def head (cfg : Cfg) (v : Bool) (s : S) : S :=
  match s.q with
  | [] => s
  | h :: rest =>
    match s.wait with
    | some j =>
      match j.res with
      | .ok => landTree s h rest j.tree
      | .bad => reject s rest
      | .err => own cfg v s h rest
      | .running =>
        -- the job's own timeout fires only while its thread is alive
        if j.alive && decide (j.deadline ≤ s.now) then reject s rest else s
    | none =>
      match s.jobs.find? (fun j => j.change == h) with
      | none => own cfg v s h rest
      | some j => adopt cfg v { s with jobs := s.jobs.filter (fun k => k.change != h) } h rest j

structure Env where
  act     : Nat → Act
  verdict : Nat → Bool

def tick (s : S) : S := { s with now := s.now + 1 }

def world (cfg : Cfg) (E : Env) (i : Nat) (s : S) : S :=
  tick (head cfg (E.verdict i) (act cfg (E.act i) s))

def run (cfg : Cfg) (E : Env) : Nat → Nat → S → S
  | _, 0, s => s
  | i, n + 1, s => run cfg E (i + 1) n (world cfg E i s)

theorem run_add (cfg : Cfg) (E : Env) :
    ∀ (m i n : Nat) (s : S), run cfg E i (m + n) s = run cfg E (i + m) n (run cfg E i m s)
  | 0, i, n, s => by simp [run]
  | m + 1, i, n, s => by
    rw [show m + 1 + n = (m + n) + 1 by omega]
    simp only [run]
    rw [run_add cfg E m (i + 1) n]
    rw [show i + 1 + m = i + (m + 1) by omega]

def init (main : Nat) (q : List Nat) : S :=
  ⟨0, main, q, [], none, [], []⟩

/-! ## Safety -/

/-- Landings chain from `m0` to `m`. -/
def Chained : Nat → List (Nat × Nat × Nat) → Nat → Prop
  | m0, [], m => m0 = m
  | m0, (b, _, t) :: rest, m => b = m0 ∧ Chained t rest m

theorem chained_snoc :
    ∀ (m0 : Nat) (l : List (Nat × Nat × Nat)) (m c t : Nat),
      Chained m0 l m → Chained m0 (l ++ [(m, c, t)]) t
  | m0, [], m, c, t, h => by
    simp only [Chained, List.nil_append] at *
    exact ⟨h.symm, trivial⟩
  | m0, (b, c', t') :: rest, m, c, t, h => by
    simp only [Chained, List.cons_append] at *
    exact ⟨h.1, chained_snoc t' rest m c t h.2⟩

structure Inv (cfg : Cfg) (m0 : Nat) (s : S) : Prop where
  jobs   : ∀ j ∈ s.jobs, j.tree = cfg.merge j.base j.change ∧ (j.res = .ok → j.tree ∈ s.passed)
  wait   : ∀ j, s.wait = some j →
    j.tree = cfg.merge s.main j.change ∧ s.q.head? = some j.change ∧
      (j.res = .ok → j.tree ∈ s.passed)
  landed : ∀ x ∈ s.landed, x.2.2 = cfg.merge x.1 x.2.1 ∧ x.2.2 ∈ s.passed
  chain  : Chained m0 s.landed s.main

theorem inv_init (cfg : Cfg) (m0 : Nat) (q : List Nat) : Inv cfg m0 (init m0 q) :=
  ⟨by simp [init], by simp [init], by simp [init], by simp [init, Chained]⟩

theorem mem_of_find {l : List Job} {p : Job → Bool} {j : Job} (h : l.find? p = some j) :
    j ∈ l ∧ p j = true :=
  ⟨List.mem_of_find?_eq_some h, List.find?_some h⟩

theorem inv_act (cfg : Cfg) (m0 : Nat) (a : Act) (s : S) (hI : Inv cfg m0 s) :
    Inv cfg m0 (act cfg a s) := by
  obtain ⟨hJ, hW, hL, hC⟩ := hI
  cases a with
  | arrive c =>
    refine ⟨hJ, ?_, hL, hC⟩
    intro j hj
    obtain ⟨h1, h2, h3⟩ := hW j hj
    refine ⟨h1, ?_, h3⟩
    show (s.q ++ [c]).head? = some j.change
    cases hq : s.q with
    | nil => simp [hq] at h2
    | cons a t => simp [hq] at h2 ⊢; exact h2
  | start c base =>
    simp only [act]
    split
    · exact ⟨hJ, hW, hL, hC⟩
    · refine ⟨?_, hW, hL, hC⟩
      intro j hj
      simp only [List.mem_append, List.mem_filter, List.mem_singleton] at hj
      rcases hj with ⟨hj, _⟩ | rfl
      · exact hJ j hj
      · simp
  | finish c ok =>
    simp only [act]
    split
    · exact ⟨hJ, hW, hL, hC⟩
    · rename_i j hf
      obtain ⟨hjm, _⟩ := mem_of_find hf
      refine ⟨?_, ?_, ?_, hC⟩
      · intro k hk
        simp only [List.mem_map] at hk
        obtain ⟨k0, hk0, rfl⟩ := hk
        by_cases he : k0 = j
        · subst he
          simp only [ite_true]
          refine ⟨(hJ k0 hk0).1, ?_⟩
          intro hres
          cases ok <;> simp_all [resOf]
        · simp only [he, ite_false]
          refine ⟨(hJ k0 hk0).1, fun hr => ?_⟩
          have := (hJ k0 hk0).2 hr
          cases ok <;> simp_all
      · intro w hw
        obtain ⟨h1, h2, h3⟩ := hW w hw
        refine ⟨h1, h2, fun hr => ?_⟩
        have := h3 hr
        cases ok <;> simp_all
      · intro x hx
        obtain ⟨h1, h2⟩ := hL x hx
        refine ⟨h1, ?_⟩
        cases ok <;> simp_all
  | cancel c =>
    refine ⟨?_, hW, hL, hC⟩
    intro j hj
    simp only [act, List.mem_filter] at hj
    exact hJ j hj.1
  | crash c =>
    simp only [act]
    split
    · exact ⟨hJ, hW, hL, hC⟩
    · rename_i j hf
      refine ⟨?_, hW, hL, hC⟩
      intro k hk
      simp only [List.mem_map] at hk
      obtain ⟨k0, hk0, rfl⟩ := hk
      by_cases he : k0 = j
      · subst he
        simp only [ite_true, crashed]
        obtain ⟨a1, a2⟩ := hJ k0 hk0
        split <;> exact ⟨a1, fun hr => by simp_all⟩
      · simp only [he, ite_false]; exact hJ k0 hk0
  | finishWait ok =>
    simp only [act]
    split
    · rename_i j hw
      split
      · refine ⟨?_, ?_, ?_, hC⟩
        · intro k hk
          refine ⟨(hJ k hk).1, fun hr => ?_⟩
          have := (hJ k hk).2 hr
          cases ok <;> simp_all
        · intro w hw'
          simp only [Option.some.injEq] at hw'
          subst hw'
          obtain ⟨h1, h2, _⟩ := hW j hw
          refine ⟨h1, h2, fun hr => ?_⟩
          cases ok <;> simp_all [resOf]
        · intro x hx
          obtain ⟨h1, h2⟩ := hL x hx
          refine ⟨h1, ?_⟩
          cases ok <;> simp_all
      · exact ⟨hJ, hW, hL, hC⟩
    · exact ⟨hJ, hW, hL, hC⟩
  | crashWait =>
    simp only [act]
    split
    · rename_i j hw
      split
      · refine ⟨hJ, ?_, hL, hC⟩
        intro w hw'
        simp only [Option.some.injEq] at hw'
        subst hw'
        obtain ⟨h1, h2, h3⟩ := hW j hw
        unfold crashed
        split <;> exact ⟨h1, h2, fun hr => by simp_all⟩
      · exact ⟨hJ, hW, hL, hC⟩
    · exact ⟨hJ, hW, hL, hC⟩
  | idle => exact ⟨hJ, hW, hL, hC⟩

theorem inv_land (cfg : Cfg) (m0 : Nat) (s : S) (h : Nat) (rest : List Nat) (t : Nat)
    (hJ : ∀ j ∈ s.jobs, j.tree = cfg.merge j.base j.change ∧ (j.res = .ok → j.tree ∈ s.passed))
    (hL : ∀ x ∈ s.landed, x.2.2 = cfg.merge x.1 x.2.1 ∧ x.2.2 ∈ s.passed)
    (hC : Chained m0 s.landed s.main)
    (ht : t = cfg.merge s.main h) (hp : t ∈ s.passed) :
    Inv cfg m0 (landTree s h rest t) := by
  refine ⟨hJ, by simp [landTree], ?_, chained_snoc _ _ _ _ _ hC⟩
  intro x hx
  simp only [landTree, List.mem_append, List.mem_singleton] at hx
  rcases hx with hx | rfl
  · exact hL x hx
  · exact ⟨ht, hp⟩


theorem inv_own (cfg : Cfg) (m0 : Nat) (v : Bool) (s : S) (h : Nat) (rest : List Nat)
    (hJ : ∀ j ∈ s.jobs, j.tree = cfg.merge j.base j.change ∧ (j.res = .ok → j.tree ∈ s.passed))
    (hL : ∀ x ∈ s.landed, x.2.2 = cfg.merge x.1 x.2.1 ∧ x.2.2 ∈ s.passed)
    (hC : Chained m0 s.landed s.main) :
    Inv cfg m0 (own cfg v s h rest) := by
  unfold own
  split
  · exact inv_land cfg m0 { s with passed := cfg.merge s.main h :: s.passed } h rest _
      (fun j hj => ⟨(hJ j hj).1, fun hr => List.mem_cons_of_mem _ ((hJ j hj).2 hr)⟩)
      (fun x hx => ⟨(hL x hx).1, List.mem_cons_of_mem _ (hL x hx).2⟩) hC rfl
      (List.mem_cons_self ..)
  · exact ⟨hJ, by simp [reject], hL, hC⟩

theorem inv_adopt (cfg : Cfg) (hcb : cfg.checkBase = true) (m0 : Nat) (v : Bool) (s : S)
    (h : Nat) (rest : List Nat) (j : Job) (hq : s.q = h :: rest)
    (hj : j.res = .ok → j.tree ∈ s.passed) (hjc : j.change = h)
    (hJ : ∀ j ∈ s.jobs, j.tree = cfg.merge j.base j.change ∧ (j.res = .ok → j.tree ∈ s.passed))
    (hL : ∀ x ∈ s.landed, x.2.2 = cfg.merge x.1 x.2.1 ∧ x.2.2 ∈ s.passed)
    (hC : Chained m0 s.landed s.main) :
    Inv cfg m0 (adopt cfg v s h rest j) := by
  unfold adopt
  simp only [hcb, Bool.not_true, Bool.false_or]
  split
  · rename_i hmatch
    have ht : j.tree = cfg.merge s.main h := by
      simp only [Bool.and_eq_true, beq_iff_eq] at hmatch; exact hmatch.2
    split
    · rename_i hres
      exact inv_land cfg m0 s h rest _ hJ hL hC ht (hj hres)
    · exact ⟨hJ, by simp [reject], hL, hC⟩
    · exact inv_own cfg m0 v s h rest hJ hL hC
    · refine ⟨hJ, ?_, hL, hC⟩
      intro w hw'
      simp only [Option.some.injEq] at hw'
      subst hw'
      exact ⟨by rw [ht, hjc], by simp [hq, hjc], hj⟩
  · exact inv_own cfg m0 v s h rest hJ hL hC

theorem inv_head (cfg : Cfg) (hcb : cfg.checkBase = true) (m0 : Nat) (v : Bool) (s : S)
    (hI : Inv cfg m0 s) : Inv cfg m0 (head cfg v s) := by
  obtain ⟨hJ, hW, hL, hC⟩ := hI
  unfold head
  split
  · exact ⟨hJ, hW, hL, hC⟩
  · rename_i h rest hq
    split
    · rename_i j hw
      obtain ⟨h1, h2, h3⟩ := hW j hw
      split
      · rename_i hres
        apply inv_land cfg m0 s h rest _ hJ hL hC _ (h3 hres)
        simp [hq] at h2; rw [h1, h2]
      · exact ⟨hJ, by simp [reject], hL, hC⟩
      · exact inv_own cfg m0 v s h rest hJ hL hC
      · split
        · exact ⟨hJ, by simp [reject], hL, hC⟩
        · exact ⟨hJ, hW, hL, hC⟩
    · split
      · exact inv_own cfg m0 v s h rest hJ hL hC
      · rename_i j hf
        obtain ⟨hjm, hjc⟩ := mem_of_find hf
        have hjc' : j.change = h := by simpa using hjc
        exact inv_adopt cfg hcb m0 v _ h rest j hq (hJ j hjm).2 hjc'
          (fun k hk => hJ k (List.mem_filter.mp hk).1) hL hC

theorem inv_world (cfg : Cfg) (hcb : cfg.checkBase = true) (m0 : Nat) (E : Env) (i : Nat)
    (s : S) (hI : Inv cfg m0 s) : Inv cfg m0 (world cfg E i s) := by
  obtain ⟨hJ, hW, hL, hC⟩ := inv_head cfg hcb m0 (E.verdict i) _ (inv_act cfg m0 (E.act i) s hI)
  exact ⟨hJ, hW, hL, hC⟩

theorem inv_run (cfg : Cfg) (hcb : cfg.checkBase = true) (m0 : Nat) (E : Env) :
    ∀ (n i : Nat) (s : S), Inv cfg m0 s → Inv cfg m0 (run cfg E i n s)
  | 0, _, _, h => h
  | n + 1, i, s, h => inv_run cfg hcb m0 E n (i + 1) _ (inv_world cfg hcb m0 E i s h)

/-- Safety: whatever the scheduler does, every landing is `main + change` as it was at that
moment, a verification passed on exactly that tree, and the landings chain into the current
main. -/
theorem safe (cfg : Cfg) (hcb : cfg.checkBase = true) (E : Env) (m0 : Nat) (q : List Nat)
    (n : Nat) :
    (∀ x ∈ (run cfg E 0 n (init m0 q)).landed,
        x.2.2 = cfg.merge x.1 x.2.1 ∧ x.2.2 ∈ (run cfg E 0 n (init m0 q)).passed) ∧
      Chained m0 (run cfg E 0 n (init m0 q)).landed (run cfg E 0 n (init m0 q)).main :=
  let h := inv_run cfg hcb m0 E n 0 _ (inv_init cfg m0 q)
  ⟨h.landed, h.chain⟩

def badCfg : Cfg := ⟨fun b c => b * 10 + c, 5, true, false⟩
def badEnv : Env := ⟨fun i => if i = 0 then .start 2 0 else if i = 1 then .finish 2 true
  else .idle, fun _ => true⟩

/-- Without the check (taking a background result by change alone) a result computed on a
stale main lands a tree that is not `main + change`: change 1's content is lost. -/
theorem unsafe_without_base_check :
    ∃ x ∈ (run badCfg badEnv 0 3 (init 0 [1, 2])).landed, x.2.2 ≠ badCfg.merge x.1 x.2.1 :=
  ⟨(1, 2, 2), by decide, by decide⟩

/-! ## Liveness with the crash guard -/

def count (x : Nat) : List Nat → Nat
  | [] => 0
  | h :: t => (if h = x then 1 else 0) + count x t

def pos (x : Nat) : List Nat → Nat
  | [] => 0
  | h :: t => if h = x then 0 else pos x t + 1

theorem count_append (x : Nat) (l : List Nat) (c : Nat) (hc : c ≠ x) :
    count x (l ++ [c]) = count x l := by
  induction l with
  | nil => simp [count, hc]
  | cons h t ih => simp [count, ih]

theorem pos_append (x : Nat) (l : List Nat) (c : Nat) (hx : count x l = 1) :
    pos x (l ++ [c]) = pos x l := by
  induction l with
  | nil => simp [count] at hx
  | cons h t ih =>
    by_cases hh : h = x
    · simp [pos, hh]
    · simp [count, hh] at hx; simp [pos, hh, ih hx]

/-- The head's wait, as a number that goes down while it waits. -/
def wm (W : Nat) (s : S) : Nat :=
  match s.wait with
  | none => W + 2
  | some j => j.deadline - s.now

def meas (W x : Nat) (s : S) : Nat := pos x s.q * (W + 3) + wm W s

structure Good (cfg : Cfg) (s : S) : Prop where
  jobs : ∀ j ∈ s.jobs, j.alive = true ∧ j.deadline ≤ s.now + cfg.W
  wait : ∀ j, s.wait = some j → j.alive = true ∧ j.deadline ≤ s.now + cfg.W ∧
    s.q.head? = some j.change

def EnvOk (x : Nat) (E : Env) : Prop := ∀ i c, E.act i = .arrive c → c ≠ x

theorem good_init (cfg : Cfg) (m0 : Nat) (q : List Nat) : Good cfg (init m0 q) :=
  ⟨by simp [init], by simp [init]⟩

/-- The scheduler's move keeps the invariant and does not touch what the measure reads. -/
theorem act_facts (cfg : Cfg) (hg : cfg.guard = true) (x : Nat) (a : Act)
    (ha : ∀ c, a = .arrive c → c ≠ x) (s : S) (hG : Good cfg s) (hx : count x s.q = 1) :
    Good cfg (act cfg a s) ∧ count x (act cfg a s).q = 1 ∧ (act cfg a s).now = s.now ∧
      pos x (act cfg a s).q = pos x s.q ∧ wm cfg.W (act cfg a s) = wm cfg.W s := by
  obtain ⟨hJ, hW⟩ := hG
  cases a with
  | arrive c =>
    have hc := ha c rfl
    refine ⟨⟨hJ, ?_⟩, by simp [act, count_append x _ c hc, hx], rfl,
      by simp [act, pos_append x _ c hx], by simp [act, wm]⟩
    intro j hj
    obtain ⟨h1, h2, h3⟩ := hW j hj
    refine ⟨h1, h2, ?_⟩
    show (s.q ++ [c]).head? = some j.change
    cases hq : s.q with
    | nil => simp [hq] at h3
    | cons a t => simp [hq] at h3 ⊢; exact h3
  | start c base =>
    simp only [act]
    split
    · exact ⟨⟨hJ, hW⟩, hx, rfl, rfl, rfl⟩
    · refine ⟨⟨?_, hW⟩, hx, rfl, rfl, by simp [wm]⟩
      intro j hj
      simp only [List.mem_append, List.mem_filter, List.mem_singleton] at hj
      rcases hj with ⟨hj, _⟩ | rfl
      · exact hJ j hj
      · exact ⟨rfl, Nat.le_refl _⟩
  | finish c ok =>
    simp only [act]
    split
    · exact ⟨⟨hJ, hW⟩, hx, rfl, rfl, rfl⟩
    · rename_i j hf
      refine ⟨⟨?_, hW⟩, hx, rfl, rfl, by simp [wm]⟩
      intro k hk
      simp only [List.mem_map] at hk
      obtain ⟨k0, hk0, rfl⟩ := hk
      by_cases he : k0 = j
      · subst he; simpa using hJ k0 hk0
      · simp only [he, ite_false]; exact hJ k0 hk0
  | cancel c =>
    refine ⟨⟨?_, hW⟩, hx, rfl, rfl, by simp [act, wm]⟩
    intro j hj
    simp only [act, List.mem_filter] at hj
    exact hJ j hj.1
  | crash c =>
    simp only [act]
    split
    · exact ⟨⟨hJ, hW⟩, hx, rfl, rfl, rfl⟩
    · rename_i j hf
      refine ⟨⟨?_, hW⟩, hx, rfl, rfl, by simp [wm]⟩
      intro k hk
      simp only [List.mem_map] at hk
      obtain ⟨k0, hk0, rfl⟩ := hk
      by_cases he : k0 = j
      · subst he; simpa [crashed, hg] using hJ k0 hk0
      · simp only [he, ite_false]; exact hJ k0 hk0
  | finishWait ok =>
    simp only [act]
    split
    · rename_i j hw
      split
      · refine ⟨⟨hJ, ?_⟩, hx, rfl, rfl, by simp [wm, hw]⟩
        intro w hw'
        simp only [Option.some.injEq] at hw'
        subst hw'
        simpa using hW j hw
      · exact ⟨⟨hJ, hW⟩, hx, rfl, rfl, rfl⟩
    · exact ⟨⟨hJ, hW⟩, hx, rfl, rfl, rfl⟩
  | crashWait =>
    simp only [act]
    split
    · rename_i j hw
      split
      · refine ⟨⟨hJ, ?_⟩, hx, rfl, rfl, by simp [wm, hw, crashed, hg]⟩
        intro w hw'
        simp only [Option.some.injEq] at hw'
        subst hw'
        simpa [crashed, hg] using hW j hw
      · exact ⟨⟨hJ, hW⟩, hx, rfl, rfl, rfl⟩
    · exact ⟨⟨hJ, hW⟩, hx, rfl, rfl, rfl⟩
  | idle => exact ⟨⟨hJ, hW⟩, hx, rfl, rfl, rfl⟩

/-- The head left the queue (landed or rejected). -/
theorem leave_facts (cfg : Cfg) (x : Nat) (s : S) (hG : Good cfg s) (hx : count x s.q = 1)
    (h : Nat) (rest : List Nat) (s' : S) (hq : s.q = h :: rest) (hq' : s'.q = rest)
    (hw' : s'.wait = none) (hn' : s'.now = s.now) (hj' : ∀ j ∈ s'.jobs, j ∈ s.jobs) :
    Good cfg (tick s') ∧ s'.now = s.now ∧
      (count x (tick s').q = 0 ∨
        (count x (tick s').q = 1 ∧ meas cfg.W x (tick s') < meas cfg.W x s)) := by
  obtain ⟨hJ, hW⟩ := hG
  refine ⟨⟨fun j hj => ?_, fun j hj => ?_⟩, hn', ?_⟩
  · have := hJ j (hj' j hj)
    refine ⟨this.1, ?_⟩
    show j.deadline ≤ s'.now + 1 + cfg.W
    omega
  · simp [tick, hw'] at hj
  · show count x s'.q = 0 ∨ (count x s'.q = 1 ∧ meas cfg.W x (tick s') < meas cfg.W x s)
    rw [hq']
    by_cases hh : h = x
    · left; simp [hq, count, hh] at hx; exact hx
    · right
      have hc : count x rest = 1 := by simpa [hq, count, hh] using hx
      refine ⟨hc, ?_⟩
      have hp : pos x s.q = pos x rest + 1 := by simp [hq, pos, hh]
      simp only [meas, wm, tick, hq', hw', hp]
      rw [Nat.add_mul]; omega

theorem own_facts (cfg : Cfg) (v : Bool) (s : S) (h : Nat) (rest : List Nat) :
    (own cfg v s h rest).q = rest ∧ (own cfg v s h rest).wait = none ∧
      (own cfg v s h rest).now = s.now ∧ (own cfg v s h rest).jobs = s.jobs := by
  unfold own; split <;> simp [landTree, reject]

theorem adopt_cases (cfg : Cfg) (v : Bool) (s : S) (h : Nat) (rest : List Nat) (j : Job) :
    ((adopt cfg v s h rest j).q = rest ∧ (adopt cfg v s h rest j).wait = none ∧
      (adopt cfg v s h rest j).now = s.now ∧ (adopt cfg v s h rest j).jobs = s.jobs) ∨
    adopt cfg v s h rest j = { s with wait := some j } := by
  unfold adopt
  split
  · split
    · left; simp [landTree]
    · left; simp [reject]
    · left; exact own_facts cfg v s h rest
    · right; rfl
  · left; exact own_facts cfg v s h rest

theorem head_facts (cfg : Cfg) (x : Nat) (v : Bool) (s : S) (hG : Good cfg s)
    (hx : count x s.q = 1) :
    Good cfg (tick (head cfg v s)) ∧ (head cfg v s).now = s.now ∧
      (count x (tick (head cfg v s)).q = 0 ∨ (count x (tick (head cfg v s)).q = 1 ∧
        meas cfg.W x (tick (head cfg v s)) < meas cfg.W x s)) := by
  have L := leave_facts cfg x s hG hx
  obtain ⟨hJ, hW⟩ := hG
  unfold head
  split
  · rename_i hq; simp [hq, count] at hx
  · rename_i h rest hq
    have L := L h rest
    have O := own_facts cfg v s h rest
    split
    · rename_i j hw
      obtain ⟨hal, hdl, hhd⟩ := hW j hw
      split
      · exact L (landTree s h rest j.tree) hq rfl rfl rfl (fun _ hj => hj)
      · exact L (reject s rest) hq rfl rfl rfl (fun _ hj => hj)
      · exact L (own cfg v s h rest) hq O.1 O.2.1 O.2.2.1 (by rw [O.2.2.2]; exact fun _ hj => hj)
      · split
        · exact L (reject s rest) hq rfl rfl rfl (fun _ hj => hj)
        · rename_i hnot
          have hlt : s.now < j.deadline := by
            simp only [hal, Bool.true_and, decide_eq_true_eq] at hnot; omega
          refine ⟨⟨fun k hk => ?_, fun w hw' => ?_⟩, rfl, Or.inr ⟨by simpa [tick] using hx, ?_⟩⟩
          · have := hJ k hk
            exact ⟨this.1, by show k.deadline ≤ s.now + 1 + cfg.W; omega⟩
          · obtain ⟨a1, a2, a3⟩ := hW w hw'
            exact ⟨a1, by show w.deadline ≤ s.now + 1 + cfg.W; omega, a3⟩
          · simp only [meas, wm, tick, hw]; omega
    · rename_i hw
      split
      · exact L (own cfg v s h rest) hq O.1 O.2.1 O.2.2.1 (by rw [O.2.2.2]; exact fun _ hj => hj)
      · rename_i j hf
        obtain ⟨hjm, hjc⟩ := mem_of_find hf
        have hjc' : j.change = h := by simpa using hjc
        have hsub : ∀ k ∈ s.jobs.filter (fun k => k.change != h), k ∈ s.jobs :=
          fun k hk => (List.mem_filter.mp hk).1
        rcases adopt_cases cfg v { s with jobs := s.jobs.filter (fun k => k.change != h) } h
          rest j with ⟨a1, a2, a3, a4⟩ | a1
        · exact L _ hq a1 a2 a3 (by rw [a4]; exact hsub)
        · rw [a1]
          obtain ⟨jal, jdl⟩ := hJ j hjm
          refine ⟨⟨fun k hk => ?_, fun w hw' => ?_⟩, rfl, Or.inr ⟨by simpa [tick] using hx, ?_⟩⟩
          · have := hJ k (hsub k hk)
            exact ⟨this.1, by show k.deadline ≤ s.now + 1 + cfg.W; omega⟩
          · simp only [tick, Option.some.injEq] at hw'
            subst hw'
            exact ⟨jal, by show j.deadline ≤ s.now + 1 + cfg.W; omega, by simp [tick, hq, hjc']⟩
          · simp only [meas, wm, tick, hw]; omega

theorem world_facts (cfg : Cfg) (hg : cfg.guard = true) (x : Nat) (E : Env) (hE : EnvOk x E)
    (i : Nat) (s : S) (hG : Good cfg s) (hx : count x s.q = 1) :
    Good cfg (world cfg E i s) ∧ (count x (world cfg E i s).q = 0 ∨
      (count x (world cfg E i s).q = 1 ∧ meas cfg.W x (world cfg E i s) < meas cfg.W x s)) := by
  obtain ⟨g1, c1, _, p1, w1⟩ :=
    act_facts cfg hg x (E.act i) (fun c hc => hE i c hc) s hG hx
  obtain ⟨g2, _, r⟩ := head_facts cfg x (E.verdict i) _ g1 c1
  refine ⟨g2, ?_⟩
  rcases r with r | ⟨r1, r2⟩
  · exact Or.inl r
  · right; refine ⟨r1, ?_⟩
    have : meas cfg.W x (act cfg (E.act i) s) = meas cfg.W x s := by
      simp only [meas, p1, w1]
    show meas cfg.W x (tick (head cfg (E.verdict i) (act cfg (E.act i) s))) < meas cfg.W x s
    omega

/-- Liveness: with the crash guard, a queued change leaves the queue in finitely many steps,
whatever the scheduler does with background jobs and whatever the verdicts are. -/
theorem eventually_leaves (cfg : Cfg) (hg : cfg.guard = true) (x : Nat) (E : Env)
    (hE : EnvOk x E) :
    ∀ (m i : Nat) (s : S), meas cfg.W x s = m → Good cfg s → count x s.q = 1 →
      ∃ n, count x (run cfg E i n s).q = 0 := by
  intro m
  induction m using Nat.strongRecOn with
  | ind m ih =>
    intro i s hm hG hx
    obtain ⟨g, r⟩ := world_facts cfg hg x E hE i s hG hx
    rcases r with r | ⟨r1, r2⟩
    · exact ⟨1, by simpa [run] using r⟩
    · obtain ⟨n, hn⟩ := ih _ (hm ▸ r2) (i + 1) _ rfl g r1
      exact ⟨n + 1, by simpa [run] using hn⟩

/-- From the start: every change queued at the start leaves. -/
theorem queued_change_leaves (cfg : Cfg) (hg : cfg.guard = true) (x : Nat) (E : Env)
    (hE : EnvOk x E) (m0 : Nat) (q : List Nat) (hx : count x q = 1) :
    ∃ n, count x (run cfg E 0 n (init m0 q)).q = 0 :=
  eventually_leaves cfg hg x E hE _ 0 _ rfl (good_init cfg m0 q) hx

/-! ## Without the guard the head can wait forever -/

theorem stuck_step (cfg : Cfg) (E : Env) (i : Nat) (s : S) (j : Job) (h : Nat)
    (rest : List Nat) (hq : s.q = h :: rest) (hw : s.wait = some j)
    (hr : j.res = .running) (ha : j.alive = false) :
    (world cfg E i s).wait = some j ∧ ∃ rest', (world cfg E i s).q = h :: rest' := by
  have hl : live j = false := by simp [live, ha]
  -- the scheduler cannot touch the waited job; arrivals only extend the queue
  have hact : (act cfg (E.act i) s).wait = some j ∧
      ∃ rest', (act cfg (E.act i) s).q = h :: rest' := by
    cases E.act i with
    | arrive c => exact ⟨by simp [act, hw], rest ++ [c], by simp [act, hq]⟩
    | start c base =>
      simp only [act]; split
      · exact ⟨hw, rest, hq⟩
      · exact ⟨hw, rest, hq⟩
    | finish c ok =>
      simp only [act]; split
      · exact ⟨hw, rest, hq⟩
      · exact ⟨hw, rest, hq⟩
    | cancel c => exact ⟨hw, rest, hq⟩
    | crash c =>
      simp only [act]; split
      · exact ⟨hw, rest, hq⟩
      · exact ⟨hw, rest, hq⟩
    | finishWait ok => exact ⟨by simp [act, hw, hl], rest, by simp [act, hw, hl, hq]⟩
    | crashWait => exact ⟨by simp [act, hw, hl], rest, by simp [act, hw, hl, hq]⟩
    | idle => exact ⟨hw, rest, hq⟩
  obtain ⟨hw1, rest1, hq1⟩ := hact
  have hhead : head cfg (E.verdict i) (act cfg (E.act i) s) = act cfg (E.act i) s := by
    simp [head, hq1, hw1, hr, ha]
  refine ⟨?_, rest1, ?_⟩
  · show (tick (head cfg (E.verdict i) (act cfg (E.act i) s))).wait = some j
    rw [hhead]; exact hw1
  · show (tick (head cfg (E.verdict i) (act cfg (E.act i) s))).q = h :: rest1
    rw [hhead]; exact hq1

theorem stuck_forever (cfg : Cfg) (E : Env) (j : Job) (h : Nat) (hr : j.res = .running)
    (ha : j.alive = false) :
    ∀ (n i : Nat) (s : S) (rest : List Nat), s.q = h :: rest → s.wait = some j →
      (run cfg E i n s).wait = some j ∧ ∃ rest', (run cfg E i n s).q = h :: rest'
  | 0, _, s, rest, hq, hw => ⟨hw, rest, hq⟩
  | n + 1, i, s, rest, hq, hw => by
    obtain ⟨hw', rest', hq'⟩ := stuck_step cfg E i s j h rest hq hw hr ha
    exact stuck_forever cfg E j h hr ha n (i + 1) _ rest' hq' hw'

def noGuard : Cfg := ⟨fun b c => b * 10 + c, 5, false, true⟩

/-- Step 0: change 2's job starts on the predicted main (0 + change 1 = 1) while change 1
lands. Step 1: change 2 is the head and takes the running job. Step 3: the job's thread dies
before reporting. -/
def stuckStart : Nat → Act := fun i =>
  if i = 0 then .start 2 1 else if i = 3 then .crashWait else .idle

/-- Without the guard: after that start, the head never leaves, whatever the scheduler and the
verdicts do afterwards. -/
theorem stuck_without_guard (E : Env) (hA : ∀ i < 4, E.act i = stuckStart i)
    (hV : ∀ i < 4, E.verdict i = true) (n : Nat) :
    ∃ rest, (run noGuard E 0 (4 + n) (init 0 [1, 2])).q = 2 :: rest := by
  have h4 : run noGuard E 0 4 (init 0 [1, 2]) =
      ⟨4, 1, [2], [], some ⟨2, 1, 12, .running, 5, false⟩, [1], [(0, 1, 1)]⟩ := by
    simp [run, world, tick, act, head, adopt, own, landTree, init, live, crashed,
      noGuard, stuckStart, hA 0 (by omega), hA 1 (by omega), hA 2 (by omega),
      hA 3 (by omega), hV 0 (by omega)]
  rw [run_add, h4]
  obtain ⟨_, rest, hq⟩ := stuck_forever noGuard E ⟨2, 1, 12, .running, 5, false⟩ 2 rfl rfl n 4
    ⟨4, 1, [2], [], some ⟨2, 1, 12, .running, 5, false⟩, [1], [(0, 1, 1)]⟩
    [] rfl rfl
  exact ⟨rest, hq⟩

end Parallel
