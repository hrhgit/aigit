import AigitFormal.Landing.Model
import Lean.Data.Json

/-!
Closing a peer's draft after the owner removes it from its active sheet.
The receiver already has the owner's synced tip and all advertised landings.
A later revert must be seen by the owner before closing. Draft versions can
expire independently of their landing commits, including on a merge side.
-/
namespace Multi.Reopen
open Landing
open Lean (Json toJson)

/-- Git lists matching landing and revert trailers in arbitrary traversal order.
    Each revert names a landing from its batch or an earlier one. -/
def gitLive (history : List Batch) : List Entry :=
  let withdrawn := history.flatMap Batch.reverts
  (history.flatMap Batch.landings).filter fun e => !withdrawn.contains e.commit

def validTargets : List Batch → Prop
  | [] => True
  | b :: rest => (∀ e ∈ rest.flatMap Batch.landings, e.commit ∉ b.reverts) ∧ validTargets rest

theorem gitLive_eq (history : List Batch) (valid : validTargets history) :
    gitLive history = (rebuild history).live := by
  induction history with
  | nil => rfl
  | cons b rest ih =>
    obtain ⟨earlier, tail⟩ := valid
    simp only [rebuild, ← ih tail]
    simp only [gitLive, List.flatMap_cons, List.filter_append]
    congr 1
    · apply List.filter_congr
      intro e _
      apply Bool.eq_iff_iff.mpr
      simp [survives, List.contains_eq_mem, List.mem_flatMap]
    · apply List.filter_congr
      intro e mem
      simp [List.contains_eq_mem, earlier e mem]

/-- The published subset (changes.landing_count) can be empty even though
    the actual landing is live. The sheet also loses its copy at expiry. -/
def reason (s : Landing.State) (advertised : List CommitId) (consultGit : Bool) : CloseReason :=
  if !(visible s).isEmpty || !advertised.isEmpty || (consultGit && !(gitLive s.history).isEmpty)
  then .landed else .closed

theorem expiry_preserves_reopening (s : Landing.State) (valid : validTargets s.history)
    (ok : s.index = rebuild s.history) (undo : Batch)
    (loss : ∃ e ∈ s.index.live, e.commit ∈ undo.reverts) :
    (accept {s with closed := some (reason s [] true)} undo).closed = none := by
  have nonempty : (gitLive s.history).isEmpty = false := by
    rw [gitLive_eq _ valid, ← ok]
    obtain ⟨e, mem, _⟩ := loss
    exact List.isEmpty_eq_false_iff.mpr (List.ne_nil_of_mem mem)
  apply (reopens_iff _ undo (by simp [reason, nonempty])).2
  exact loss

/-- Pair each landing with reverts from the part of the history the owner
    hasn't seen. In particular, the landing and revert can be in different
    ranges. A revert of another change does not block closing this one. -/
def waitForRevert (history : List Batch) (sinceSheet : List CommitId) : Bool :=
  (history.flatMap Batch.landings).any fun e => sinceSheet.contains e.commit

theorem waiting_iff (history : List Batch) (sinceSheet : List CommitId) :
    waitForRevert history sinceSheet = true ↔
      ∃ b ∈ history, ∃ e ∈ b.landings, e.commit ∈ sinceSheet := by
  simp [waitForRevert, List.any_eq_true]

inductive Undo where
  | after  -- receive the sheet, then revert locally
  | before -- owner reverted before the sheet was written
  | late   -- local revert is newer than the sheet when it is applied
  deriving Repr, DecidableEq

structure Schedule where
  count : Nat
  knowsFirst : Bool
  expire : Bool
  merge : Bool
  undo : Undo
  deriving Repr, DecidableEq

private def schedules : List Schedule :=
  [1, 2].flatMap fun count =>
  [false, true].flatMap fun knows =>
  [false, true].flatMap fun expire =>
  [false, true].flatMap fun merge =>
  [Undo.after, .before, .late].map fun undo => ⟨count, knows, expire, merge, undo⟩

/-- Symbolic landing numbers start at 1, draft 0 predates all the landed
    versions. Only the first version can be delivered before disconnection. -/
private def run (x : Schedule) (consultGit : Bool) : Option CloseReason × Option CloseReason :=
  let entries : List Entry := (List.range x.count).map fun i => ⟨i+1, i+1⟩
  let incoming := if x.merge then [Batch.mk entries []] else entries.map fun e => ⟨[e], []⟩
  let known := if x.knowsFirst then [1, 0] else [0]
  let start : Landing.State := {known}
  let received := incoming.foldl accept start
  let undo := Batch.mk [] [x.count]
  let current := if x.undo = .after then received else accept received undo
  let retained := if x.expire then [] else entries.map Entry.commit
  let sinceSheet := if x.undo = .late then undo.reverts else []
  let waitForOwner := if consultGit then waitForRevert current.history sinceSheet else
    current.index.seen.any fun e =>
      sinceSheet.contains e.commit && (known.contains e.version || retained.contains e.commit)
  let closed := if waitForOwner then current else
    step current (.close (reason current retained consultGit))
  let later := if x.undo = .after then accept closed undo else closed
  (closed.closed, later.closed)

/-- Independent expectation from counts and delivery order alone. -/
private def expected (x : Schedule) : Option CloseReason × Option CloseReason :=
  match x.undo with
  | .late => (none, none)
  | .after => (some .landed, none)
  | .before =>
    let why := if x.count > 1 || !x.expire then CloseReason.landed else .closed
    (some why, some why)

private def failures (consultGit : Bool) :=
  schedules.filter fun x => decide (run x consultGit ≠ expected x)

theorem expired_draft_witness :
    (failures false).length = 12 ∧
    (failures false).head? = some ⟨1, false, true, false, .after⟩ ∧
    ⟨2, false, true, true, .after⟩ ∈ failures false ∧
    ⟨2, true, true, false, .late⟩ ∈ failures false := by decide

theorem checked_schedules : schedules.length = 48 ∧ failures true = [] := by decide

private def status : Option CloseReason → String
  | none => "open"
  | some .closed => "closed"
  | some .landed => "landed"

private def scenario (x : Schedule) : Json :=
  let (atSync, later) := expected x
  let timing := match x.undo with
    | .after => "after"
    | .before => "before"
    | .late => "late"
  .mkObj [("count", toJson x.count), ("knows_first", toJson x.knowsFirst),
    ("expire", toJson x.expire), ("merge", toJson x.merge), ("undo", toJson timing),
    ("at_sync", toJson (status atSync)), ("after", toJson (status later))]

def golden : Json := toJson <| [
    ⟨2, true, true, false, .late⟩,
    ⟨1, false, true, false, .after⟩,
    ⟨2, false, true, true, .after⟩,
    ⟨1, false, true, true, .before⟩,
    ⟨2, false, false, false, .after⟩].map scenario

end Multi.Reopen
