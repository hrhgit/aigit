import AigitFormal.Multi.Exchange
import AigitFormal.Multi.Wake
import AigitFormal.Delivery.Dispatch
import AigitFormal.Delivery.Inbox

/-!
A specification for deciding which intermediate snapshots may be skipped.
A single ordered stream is projected from a durable journal. An accepted
prefix is complete and immutable. The cursor and the effects move together
(or the external receiver durably deduplicates effects by that same ID).
The argument does not assume commutativity or idempotence of the effects.
-/
namespace Multi.Coalesce

/-- A summary works exactly when no two histories with different required
    outcomes look identical. The decoder may reject impossible summaries. -/
theorem recoverable_iff {H S O : Type} (summary : H → S) (observe : H → O) :
    (∃ decode : S → Option O, ∀ h, decode (summary h) = some (observe h)) ↔
      ∀ a b, summary a = summary b → observe a = observe b := by
  classical
  constructor
  · rintro ⟨decode, correct⟩ a b same
    exact Option.some.inj ((correct a).symm.trans ((congrArg decode same).trans (correct b)))
  · intro sufficient
    let possible := fun s => ∃ h, summary h = s
    refine ⟨fun s => if p : possible s then some (observe (Classical.choose p)) else none, ?_⟩
    intro h
    have witness : possible (summary h) := ⟨h, rfl⟩
    simp only [dite_eq_left witness]
    exact congrArg some (sufficient _ _ (Classical.choose_spec witness))

structure Frame where
  owner : Nat
  base : Nat
  through : Nat
  verified : Bool := true
  deriving DecidableEq, Repr

structure Receiver (S : Type) where
  cursor : Nat
  result : S

variable {E S : Type} (apply : S → E → S) (initial : S) (journal : List E)

def Expected (s : Receiver S) : Prop :=
  s.cursor ≤ journal.length ∧ s.result = (journal.take s.cursor).foldl apply initial

def advance (s : Receiver S) (n : Nat) : Receiver S :=
  ⟨n, ((journal.take n).drop s.cursor).foldl apply s.result⟩

/-- A complete snapshot is addressed by its verified end position. No
    attempt to recover a missing item from its sequence number alone. -/
def receive (owner : Nat) (s : Receiver S) (f : Frame) : Receiver S :=
  if f.verified ∧ f.owner = owner ∧ f.base = s.cursor ∧
      s.cursor < f.through ∧ f.through ≤ journal.length then
    advance apply journal s f.through
  else s

theorem rejected (owner : Nat) (s : Receiver S) (f : Frame)
    (bad : f.verified = false ∨ f.owner ≠ owner ∨ f.base ≠ s.cursor ∨
      f.through ≤ s.cursor ∨ journal.length < f.through) :
    receive apply journal owner s f = s := by
  unfold receive
  split <;> grind

theorem prefix_effects (s : Receiver S) (ok : Expected apply initial journal s)
    (n : Nat) (le : s.cursor ≤ n) :
    advance apply journal s n = ⟨n, (journal.take n).foldl apply initial⟩ := by
  have parts : journal.take s.cursor ++ (journal.take n).drop s.cursor = journal.take n := by
    simpa only [List.take_take, Nat.min_eq_left le] using
      List.take_append_drop s.cursor (journal.take n)
  simp only [advance, ok.2, ← List.foldl_append, parts]

theorem preserves (owner : Nat) (s : Receiver S) (f : Frame)
    (ok : Expected apply initial journal s) :
    Expected apply initial journal (receive apply journal owner s f) ∧
    s.cursor ≤ (receive apply journal owner s f).cursor := by
  unfold receive
  split
  · rename_i h
    have le := Nat.le_of_lt h.2.2.2.1
    rw [prefix_effects apply initial journal s ok _ le]
    exact ⟨⟨h.2.2.2.2, rfl⟩, le⟩
  · exact ⟨ok, Nat.le_refl _⟩

def replay (owner : Nat) (frames : List Frame) : Receiver S :=
  frames.foldl (receive apply journal owner) ⟨0, initial⟩

theorem agrees (owner : Nat) (frames : List Frame) :
    Expected apply initial journal (replay apply initial journal owner frames) := by
  suffices ∀ s, Expected apply initial journal s →
      Expected apply initial journal (frames.foldl (receive apply journal owner) s) from
    this _ ⟨Nat.zero_le _, rfl⟩
  induction frames with
  | nil => exact fun _ ok => ok
  | cons f _ ih => exact fun s ok => ih _ (preserves apply initial journal owner s f ok).1

/-- A lost response, a duplicate, a stale base or a partial transfer may
    precede reconnection. Reconcile from the durable receiver cursor. -/
theorem reconnect (owner : Nat) (frames : List Frame) :
    let s := replay apply initial journal owner frames
    receive apply journal owner s ⟨owner, s.cursor, journal.length, true⟩ =
      ⟨journal.length, journal.foldl apply initial⟩ := by
  intro s
  have ok : Expected apply initial journal s := agrees apply initial journal owner frames
  rcases Nat.lt_or_eq_of_le ok.1 with lag | current
  · simpa [receive, lag] using prefix_effects apply initial journal s ok _ ok.1
  · have done := ok.2
    rw [current, List.take_length] at done
    have same : s = ⟨journal.length, journal.foldl apply initial⟩ := by
      rw [← current, ← done]
    rw [same]
    simp [receive]

/-- At any observed prefix, all effects through each previously published
    position eventually agree with ordered, individual delivery. -/
theorem discovered_prefix (init : Wake.State) (plan : Nat → Wake.Action)
    (ok : Wake.Valid init) (start : Nat) (fair : Wake.FairFrom init plan start)
    (publishedAt : Nat) (existsInLog : (Wake.trace init plan publishedAt).revision ≤ journal.length) :
    ∃ n ≥ publishedAt, ∀ k ≥ n,
      let v := (Wake.trace init plan publishedAt).revision
      let got := journal.take (Wake.trace init plan k).applied
      got.take v = journal.take v ∧ (got.take v).length = v := by
  obtain ⟨n, hn, caught⟩ := Wake.catches_every_revision init plan ok start fair publishedAt
  refine ⟨n, hn, fun k hk => ?_⟩
  simp only [List.take_take, Nat.min_eq_left (caught k hk), List.length_take_of_le existsInLog,
    and_self]

/-- A late receipt after any sequence of skipped snapshots and a new put
    cannot consume the replacement. -/
theorem old_receipt (owner t : Nat) (frames : List Frame)
    (box : Delivery.Inbox.Box) (past : t ≤ box.issued) (events : List Delivery.Inbox.Action) :
    let s := (replay Delivery.Inbox.step (Delivery.Inbox.step box .put) events owner frames).result
    Delivery.Inbox.step s (.confirm t) = s ∧ Delivery.Inbox.step s (.release t) = s := by
  have h := agrees Delivery.Inbox.step (Delivery.Inbox.step box .put) events owner frames
  dsimp only
  rw [h.2]
  exact Delivery.Inbox.stale_receipt box _ t past

theorem one_executor (owner : Nat) (frames : List Frame) (events : List Delivery.Dispatch.Action) :
    (replay Delivery.Dispatch.step {} events owner frames).result.grants.length ≤ 1 := by
  rw [(agrees Delivery.Dispatch.step {} events owner frames).2]
  exact Delivery.Dispatch.one_executor _

theorem history (owner : Nat) (frames : List Frame) (initialLine : Exchange.History)
    (batches : List Exchange.Batch) :
    let s := replay Exchange.append initialLine batches owner frames
    s.result = Exchange.flush initialLine (batches.take s.cursor) := by
  have eq : (fun h b => Exchange.push h (List.length h) b) = Exchange.append := by
    funext h b
    simp [Exchange.push]
  unfold Exchange.flush
  rw [eq]
  exact (agrees Exchange.append initialLine batches owner frames).2

/-- Final paused status and no outstanding grant do not reveal whether work
    was started. A stop and a start are not interchangeable snapshots. -/
theorem same_status_different_start :
    let a := Delivery.Dispatch.run {} [.claim 1, .stop 1 0 0]
    let b := Delivery.Dispatch.run {} [.stop 1 0 0]
    a.phase = b.phase ∧ a.grants = b.grants ∧ a.issued = 1 ∧ b.issued = 0 := by decide

/-- A latest-only packet with no record of previous items cannot support
    three distinct obligations. -/
theorem last_message_insufficient :
    ¬ ∃ decode : Option Nat → Option (List Nat), ∀ xs : List Nat, decode xs.getLast? = some xs := by
  intro decode
  have complete := (recoverable_iff (fun xs : List Nat => xs.getLast?) id).mp decode
  have bad := complete [1, 2, 3] [3] rfl
  contradiction

end Multi.Coalesce
