import AigitFormal.Multi.Wake
import AigitFormal.Multi.Windows
import AigitFormal.Multi.Transfer
import Lean.Data.Json

/-!
Traces for the subscription experiment. Start with commit 10. The client
knows the base before it sends a subscription request. Each subsequent Git
commit adds a different blob and tree as well as the commit itself.
-/
namespace Multi.Trials
open Lean (ToJson toJson Json)
open Wake

structure Request where
  publish : Nat
  connect : Bool := false
  save : Bool := true

structure Batch where
  base : Nat
  head : Nat
  connect : Bool
  save : Bool
  objects : Nat
  deriving DecidableEq, Repr, ToJson

def initial : State := { idleAt 10 with subscribed := false }

def objects (n : Nat) := List.range ((n - 10) * 3)

def turn (s : State) (r : Request) : Batch × State :=
  let start := if r.connect then step s .disconnect else s
  let updated := run start (List.replicate r.publish .publish)
  let read := run updated [if r.connect then .serve else .deliver, .serve]
  let count := (Transfer.missing (objects s.applied) (objects read.observed)).length
  (⟨s.applied, read.observed, r.connect, r.save, count⟩,
    if r.save then serve read else read)

def batches (s : State) : List Request → List Batch
  | [] => []
  | r :: rest =>
    let (batch, next) := turn s r
    batch :: batches next rest

def first : Request := {publish := 1, connect := true}
def single : Request := {publish := 1}
def quiet := batches initial [{publish := 0, connect := true}]
def separate := batches initial [first, single, single, single]
def together := batches initial [first, {publish := 3}]
def reconnect (saved : Bool) := batches initial [
  { first with save := saved }, {publish := 3, connect := true}]

/-- Both timelines require immediate discovery of 11. In the second, 12
    and 13 can wait for 14. Deadlines concern logical release ticks only. -/
def windows (join : Bool) : List Windows.Window :=
  [⟨11, 11, by decide⟩, ⟨12, if join then 14 else 12, by split <;> decide⟩,
   ⟨13, if join then 14 else 13, by split <;> decide⟩, ⟨14, 14, by decide⟩]

theorem idle : quiet = [⟨10, 10, true, true, 0⟩] := by decide

theorem agreed :
    separate.map Batch.head = [11, 12, 13, 14] ∧
    together.map Batch.head = [11, 14] ∧
    (separate.map Batch.objects).sum = 12 ∧ (together.map Batch.objects).sum = 12 := by decide

theorem gap :
    reconnect true = [⟨10, 11, true, true, 3⟩, ⟨11, 14, true, true, 9⟩] ∧
    reconnect false = [⟨10, 11, true, false, 3⟩, ⟨10, 14, true, true, 12⟩] := by decide

theorem optimal (join : Bool) :
    let hs := (if join then together else separate).map Batch.head
    Windows.Covers (windows join) hs ∧
      ∀ times, Windows.Covers (windows join) times → hs.length ≤ times.length := by
  intro hs
  have eq : hs = Windows.plan (windows join) := by
    cases join <;> simp [hs, Windows.plan, Windows.witnesses, Windows.first, Windows.later,
      windows, show together = [⟨10, 11, true, true, 3⟩, ⟨11, 14, false, true, 9⟩] by decide,
      agreed.1]
  rw [eq]
  exact ⟨Windows.feasible _, Windows.optimal _⟩

def scenarios : Json := Json.mkObj [
  ("idle", toJson quiet), ("separate", toJson separate), ("together", toJson together),
  ("lost_ack", toJson (reconnect true)), ("before_save", toJson (reconnect false))]

end Multi.Trials
