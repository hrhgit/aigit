/-!
Who changed a file, as told to one reader in one directory. Sources are
numbered per change and never reused. `truth` is the last foreign change to a
path that the directory can still identify, `none` once nothing foreign is
left. We assume the hook names every path a tool touched or a status listed,
and `ok` means the host wrote the reply. Whether the model read it is outside
the model, and so are commands whose paths the hook cannot resolve.
-/
namespace Notice.Source

structure State where
  truth : Nat → Option Nat := fun _ => none
  /-- Read in full, and not reset since. -/
  seen : Nat → Bool := fun _ => false
  /-- Changed by someone else after it was read. -/
  stale : Nat → Bool := fun _ => false
  /-- The last change named to the reader for this path. -/
  told : Nat → Option Nat := fun _ => none
  /-- Covered only by "and n more files" in a status note. -/
  counted : Nat → Option Nat := fun _ => none
  /-- Touched while the host could not pass a note on. -/
  due : List Nat := []
  log : List (Nat × Nat) := []

inductive Item where
  | source (path change : Nat)
  | reread (path change : Nat)
  | more (n : Nat)
  deriving DecidableEq, Repr

inductive Action where
  | change (paths : List Nat) (id : Nat)
  | settle (paths : List Nat)
  | touch (path : Nat) (whole ok : Bool)
  | look (listed : List Nat) (cap : Nat) (ok : Bool)
  | flush (ok : Bool)
  | reset

/-- The change still worth naming for this path. -/
def fresh (s : State) (f : Nat) : Option Nat :=
  if s.truth f = s.told f then none else s.truth f

def named (s : State) (f : Nat) : List Item :=
  match fresh s f with
  | some c => [.source f c]
  | none => []

def touched (s : State) (f : Nat) : List Item :=
  if s.seen f && s.stale f then
    match s.truth f with
    | some c => [.reread f c]
    | none => []
  else named s f

/-- What a status listing still has to explain. -/
def pending (s : State) (listed : List Nat) : List Nat :=
  listed.filter fun f => (fresh s f).isSome && s.counted f != s.truth f

def rest (n : Nat) : List Item := if n = 0 then [] else [.more n]

def out (s : State) : Action → List Item
  | .touch f _ _ => touched s f
  | .look listed cap _ =>
      ((pending s listed).take cap).flatMap (named s) ++ rest ((pending s listed).drop cap).length
  | .flush _ => s.due.flatMap (named s)
  | _ => []

/-- Record that the current change of each path was shown. -/
def tell (s : State) (fs : List Nat) : State :=
  { s with
    told := fun f => if f ∈ fs then s.truth f else s.told f
    log := fs.filterMap (fun f => (s.truth f).map (f, ·)) ++ s.log }

def read (s : State) (f : Nat) (whole : Bool) : State :=
  if whole then
    { s with
      seen := fun g => if g = f then true else s.seen g
      stale := fun g => if g = f then false else s.stale g }
  else s

def step (s : State) : Action → State
  | .change ps c =>
      { s with
        truth := fun f => if f ∈ ps then some c else s.truth f
        stale := fun f => if f ∈ ps then s.stale f || s.seen f else s.stale f }
  | .settle ps => { s with truth := fun f => if f ∈ ps then none else s.truth f }
  | .touch f whole ok =>
      read (if ok then tell s [f] else { s with due := f :: s.due }) f whole
  | .look listed cap ok =>
      if ok then
        let t := tell s ((pending s listed).take cap)
        { t with counted := fun f =>
            if f ∈ (pending s listed).drop cap then s.truth f else s.counted f }
      else s
  | .flush ok => if ok then { tell s s.due with due := [] } else s
  | .reset =>
      { s with seen := fun _ => false, stale := fun _ => false, told := fun _ => none,
               counted := fun _ => none, due := [] }

def run (s : State) (xs : List Action) := xs.foldl step s

/-! ## Nothing owed is lost -/

/-- Silence is only ever based on something that was shown. -/
def Honest (s : State) := ∀ f c, s.told f = some c → (f, c) ∈ s.log

/-- Once read in full, a file with a foreign change is explained, or will be
    when touched again, or waits for the next reply. -/
def Guarded (s : State) :=
  ∀ f c, s.seen f = true → s.truth f = some c →
    (f, c) ∈ s.log ∨ s.stale f = true ∨ f ∈ s.due

theorem tell_logs (s : State) (fs : List Nat) (f c : Nat) (mem : f ∈ fs)
    (now : s.truth f = some c) : (f, c) ∈ (tell s fs).log := by
  simp only [tell, List.mem_append, List.mem_filterMap]
  exact .inl ⟨f, mem, by simp [now]⟩

theorem tell_keeps (s : State) (fs : List Nat) (x : Nat × Nat) (old : x ∈ s.log) :
    x ∈ (tell s fs).log := by
  simp only [tell, List.mem_append]; exact .inr old

theorem tell_honest (s : State) (fs : List Nat) (h : Honest s) : Honest (tell s fs) := by
  intro f c e
  by_cases m : f ∈ fs
  · exact tell_logs s fs f c m (by simpa [tell, m] using e)
  · exact tell_keeps s fs _ (h f c (by simpa [tell, m] using e))

theorem honest_step (s : State) (a : Action) (h : Honest s) : Honest (step s a) := by
  cases a with
  | change | settle => exact h
  | touch f whole ok =>
    have : Honest (if ok then tell s [f] else { s with due := f :: s.due }) := by
      cases ok
      · exact h
      · exact tell_honest s [f] h
    cases whole <;> exact this
  | look listed cap ok =>
    cases ok
    · exact h
    · exact tell_honest s ((pending s listed).take cap) h
  | flush ok =>
    cases ok
    · exact h
    · exact tell_honest s s.due h
  | reset => intro f c e; simp [step] at e

theorem guarded_step (s : State) (a : Action) (h : Guarded s) : Guarded (step s a) := by
  intro f c
  cases a with
  | change ps d =>
    intro hs ht
    by_cases m : f ∈ ps
    · right; left; simp [step, m] at hs ⊢; simp [hs]
    · simpa [step, m] using h f c hs (by simpa [step, m] using ht)
  | settle ps =>
    intro hs ht
    by_cases m : f ∈ ps
    · simp [step, m] at ht
    · exact h f c hs (by simpa [step, m] using ht)
  | touch g whole ok =>
    by_cases e : f = g
    · subst e
      intro _ ht
      cases ok
      · right; right; cases whole <;> simp [step, read]
      · left
        have t : s.truth f = some c := by cases whole <;> simpa [step, read, tell] using ht
        have := tell_logs s [f] f c (by simp) t
        cases whole <;> simpa [step, read] using this
    · intro hs ht
      have old := h f c
        (by cases whole <;> cases ok <;> simpa [step, read, tell, e] using hs)
        (by cases whole <;> cases ok <;> simpa [step, read, tell] using ht)
      rcases old with l | l | l
      · left
        cases ok
        · cases whole <;> simpa [step, read] using l
        · have := tell_keeps s [g] _ l
          cases whole <;> simpa [step, read] using this
      · right; left; cases whole <;> cases ok <;> simpa [step, read, tell, e] using l
      · right; right; cases whole <;> cases ok <;> simp [step, read, tell, l]
  | look listed cap ok =>
    intro hs ht
    cases ok
    · exact h f c hs ht
    · rcases h f c hs ht with l | l | l
      · exact .inl (tell_keeps s _ _ l)
      · exact .inr (.inl l)
      · exact .inr (.inr l)
  | flush ok =>
    intro hs ht
    cases ok
    · exact h f c hs ht
    · rcases h f c hs ht with l | l | l
      · exact .inl (tell_keeps s _ _ l)
      · exact .inr (.inl l)
      · exact .inl (tell_logs s s.due f c l ht)
  | reset => intro hs; simp [step] at hs

theorem reachable (xs : List Action) : Honest (run {} xs) ∧ Guarded (run {} xs) := by
  suffices ∀ s, Honest s → Guarded s → Honest (run s xs) ∧ Guarded (run s xs) from
    this {} (by intro _ _ e; simp at e) (by intro _ _ e; simp at e)
  induction xs with
  | nil => exact fun _ a b => ⟨a, b⟩
  | cons a xs ih => exact fun s p q => ih _ (honest_step s a p) (guarded_step s a q)

/-- After any history, touching a file leaves its current change shown: in
    this reply, or in an earlier one. No other file can use that up. -/
theorem touch_covers (xs : List Action) (f c : Nat) (whole : Bool) :
    let s := run {} xs
    s.truth f = some c →
    (.source f c ∈ out s (.touch f whole true) ∨ .reread f c ∈ out s (.touch f whole true) ∨
      (f, c) ∈ s.log) ∧
    (f, c) ∈ (step s (.touch f whole true)).log := by
  intro s now
  constructor
  · by_cases again : (s.seen f && s.stale f) = true
    · right; left; simp only [out, touched]; rw [ite_eq_left again, now]; simp
    · by_cases t : s.told f = some c
      · exact .inr (.inr ((reachable xs).1 f c t))
      · left
        have : fresh s f = some c := by
          simp only [fresh]; rw [ite_eq_right (by rw [now]; exact fun e => t e.symm), now]
        simp only [out, touched]; rw [ite_eq_right again]; simp [named, this]
  · have := tell_logs s [f] f c (by simp) now
    cases whole <;> simpa [step, read] using this

/-- A note the host could not pass on comes with the next reply that can. -/
theorem flush_covers (s : State) (f c : Nat) (waiting : f ∈ s.due) (now : s.truth f = some c) :
    (f, c) ∈ (step s (.flush true)).log := tell_logs s s.due f c waiting now

/-- Changes to a file already read keep asking for a second read, whatever a
    status listing said about it meanwhile. -/
theorem look_keeps_reread (s : State) (listed : List Nat) (cap : Nat) (ok : Bool) :
    (step s (.look listed cap ok)).stale = s.stale ∧
    (step s (.look listed cap ok)).seen = s.seen := by
  cases ok <;> exact ⟨rfl, rfl⟩

theorem read_then_changed (s : State) (ps : List Nat) (f c : Nat) (whole ok : Bool)
    (was : s.seen f = true) (mem : f ∈ ps) :
    out (step s (.change ps c)) (.touch f whole ok) = [.reread f c] := by
  simp [out, touched, step, was, mem]

theorem look_covers (s : State) (listed : List Nat) (cap f c : Nat) (h : Honest s)
    (mem : f ∈ listed) (now : s.truth f = some c) :
    let t := step s (.look listed cap true)
    (f, c) ∈ t.log ∨ t.counted f = some c := by
  intro t
  by_cases p : f ∈ pending s listed
  · rw [← List.take_append_drop cap (pending s listed), List.mem_append] at p
    rcases p with p | p
    · exact .inl (tell_logs s _ f c p now)
    · right; simp [t, step, p, now]
  · simp only [pending, List.mem_filter, mem, true_and, Bool.and_eq_true, not_and] at p
    by_cases told : s.truth f = s.told f
    · exact .inl (tell_keeps s _ _ (h f c (told ▸ now)))
    · have cnt : s.counted f = some c := by
        have := p (by simp only [fresh]; rw [ite_eq_right told, now]; rfl)
        simpa [now] using this
      right
      by_cases d : f ∈ (pending s listed).drop cap <;> simp [t, step, d, now, cnt]

/-- "And n more files" is not an explanation. Touching one still gives it. -/
theorem counted_still_named (s : State) (f c : Nat) (whole ok : Bool)
    (now : s.truth f = some c) (untold : s.told f ≠ some c) (unread : s.seen f = false) :
    out s (.touch f whole ok) = [.source f c] := by
  have : fresh s f = some c := by
    simp only [fresh]; rw [ite_eq_right (by rw [now]; exact fun e => untold e.symm), now]
  simp [out, touched, unread, named, this]

/-! ## Nothing unrelated is said -/

theorem named_path (s : State) (f g c : Nat) (h : Item.source g c ∈ named s f) :
    g = f ∧ s.truth f = some c ∧ s.told f ≠ some c := by
  unfold named at h
  split at h
  · rename_i d e
    simp only [List.mem_singleton, Item.source.injEq] at h
    obtain ⟨rfl, rfl⟩ := h
    by_cases q : s.truth g = s.told g
    · simp [fresh, q] at e
    · simp only [fresh, ite_eq_right q] at e
      exact ⟨rfl, e, fun t => q (by rw [e, t])⟩
  · simp at h

theorem look_precise (s : State) (listed : List Nat) (cap f c : Nat) (ok : Bool)
    (h : Item.source f c ∈ out s (.look listed cap ok)) :
    f ∈ listed ∧ s.truth f = some c ∧ s.told f ≠ some c := by
  simp only [out, List.mem_append, List.mem_flatMap] at h
  rcases h with ⟨g, mem, h⟩ | h
  · obtain ⟨rfl, now, untold⟩ := named_path s g f c h
    exact ⟨(List.mem_filter.mp (List.mem_of_mem_take mem)).1, now, untold⟩
  · unfold rest at h; split at h <;> simp at h

/-- A clean directory says nothing, whatever the trunk did before. -/
theorem clean_silent (s : State) (cap : Nat) (ok : Bool) : out s (.look [] cap ok) = [] := by
  simp [out, pending, rest]

theorem touch_precise (s : State) (f g c : Nat) (whole ok : Bool)
    (h : Item.source g c ∈ out s (.touch f whole ok) ∨ .reread g c ∈ out s (.touch f whole ok)) :
    g = f := by
  simp only [out, touched] at h
  split at h
  · split at h <;> simp at h; exact h.1
  · rcases h with h | h
    · exact (named_path s f g c h).1
    · unfold named at h; split at h <;> simp at h

/-- Asking again about the same listing adds nothing. -/
theorem look_twice (s : State) (listed : List Nat) (cap : Nat) (ok : Bool) :
    out (step s (.look listed cap true)) (.look listed cap ok) = [] := by
  have none_left : pending (step s (.look listed cap true)) listed = [] := by
    simp only [pending, List.filter_eq_nil_iff, Bool.and_eq_true, not_and]
    intro f mem isFresh
    have same : (step s (.look listed cap true)).truth f = s.truth f := rfl
    by_cases d : f ∈ (pending s listed).drop cap
    · simp [step, d, tell]
    · by_cases t : f ∈ (pending s listed).take cap
      · simp only [step, ite_true, fresh, tell, ite_eq_left t] at isFresh; simp at isFresh
      · have out : f ∉ pending s listed := by
          rw [← List.take_append_drop cap (pending s listed), List.mem_append]
          exact fun h => h.elim t d
        have f1 : (fresh s f).isSome = true := by
          simpa [step, fresh, tell, t] using isFresh
        have f2 : s.counted f = s.truth f := by
          simpa [pending, mem, f1] using out
        simp [step, d, tell, f2]
  simp [out, none_left, rest]

/-! ## How good the listing has to be -/

/-- With a guess at what the command printed, the missed and the extra files
    are exactly where the guess is wrong. -/
theorem guess_exact (s : State) (real guess : List Nat) (f : Nat) :
    (f ∈ pending s real ∧ f ∉ pending s guess ↔ f ∈ pending s real ∧ f ∉ guess) ∧
    (f ∈ pending s guess ∧ f ∉ pending s real ↔ f ∈ pending s guess ∧ f ∉ real) := by
  simp only [pending, List.mem_filter]
  constructor <;> constructor <;> rintro ⟨⟨a, b⟩, c⟩ <;>
    exact ⟨⟨a, b⟩, fun h => c (by first | exact h.1 | exact ⟨h, b⟩)⟩

/-! ## Wrong rules, and what they lose -/

/-- The old status rule goes by the range a command covers. -/
def oldLook (s : State) (known : List Nat) : List Item := known.flatMap (named s)

def landed : State := step {} (.change [1, 2] 7)

theorem old_noise : oldLook landed [1, 2] = [.source 1 7, .source 2 7] ∧
    out landed (.look [] 12 true) = [] := by decide

/-- Sources recorded only when the session starts or the trunk is followed
    leave later work of a peer, and half merged files, unexplained. -/
def oldRecorded (s recorded : State) (listed : List Nat) : List Item :=
  listed.flatMap (named { s with truth := recorded.truth })

theorem late_change_missed :
    let start : State := {}
    let now := step start (.change [3] 8)
    oldRecorded now start [3] = [] ∧ out now (.look [3] 12 true) = [.source 3 8] := by decide

/-- Saying one file but remembering the whole commit loses its other files. -/
def tellGroup (s : State) (f : Nat) : State :=
  { s with told := fun g => if s.truth g = s.truth f then s.truth g else s.told g
           log := (s.truth f).toList.map (f, ·) ++ s.log }

theorem group_record_misses :
    out (tellGroup landed 1) (.touch 2 true true) = [] ∧ (2, 7) ∉ (tellGroup landed 1).log ∧
    out (step landed (.touch 1 true true)) (.touch 2 true true) = [.source 2 7] := by decide

/-- The running program: list the first `cap` files of the commit, then
    remember all of them. File `cap + 1` is never explained. -/
def tellCapped (s : State) (files : List Nat) (cap : Nat) : State :=
  let t := tell s files
  { t with log := (tell s (files.take cap)).log }

theorem capped_record_misses :
    let s := step {} (.change (List.range 14) 7)
    let old := tellCapped s (List.range 14) 12
    out old (.touch 13 true true) = [] ∧ (13, 7) ∉ old.log ∧
    out (step s (.touch 0 true true)) (.touch 13 true true) = [.source 13 7] := by decide

/-- Reading in full without keeping the unsent note ends in silence. -/
theorem unsent_must_wait :
    let forgot := read landed 1 true
    forgot.seen 1 = true ∧ forgot.stale 1 = false ∧ (1, 7) ∉ forgot.log ∧ 1 ∉ forgot.due ∧
    (1, 7) ∈ (run landed [.touch 1 true false, .flush true]).log := by decide

/-! ## What no rule can do -/

/-- A file written by a command leaves the same record whoever wrote it. -/
structure Scene where
  mine : Bool
  recorded : Option Nat

/-- Any rule that only sees the record either blames a reader for a peer's
    file, or keeps quiet about it, or doubts the reader's own file. -/
theorem unrecorded_author (foreign : Option Nat → Bool) :
    ¬ ∀ mine : Bool, foreign (Scene.mk mine none).recorded = !mine := by
  intro h
  have a := h true
  have b := h false
  simp_all

end Notice.Source
