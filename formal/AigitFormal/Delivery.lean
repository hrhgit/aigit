import AigitFormal.Delivery.Dispatch
import AigitFormal.Delivery.Relay
import AigitFormal.Delivery.Inbox
import Lean.Data.Json

/-! Observable checkpoints for aigit-card and aigit-agent. The real execution IDs
and receipt handles are numbered by order of issuance in the replay drivers. -/
namespace Delivery
open Lean (Json toJson)

private def inboxCommand : Inbox.Action → String × Nat
  | .put => ("put", 0)
  | .withdraw => ("withdraw", 0)
  | .pick => ("pick", 0)
  | .peerStart => ("peer", 0)
  | .endSession => ("end", 0)
  | .reopen => ("reopen", 0)
  | .confirm t => ("confirm", t)
  | .release t => ("release", t)

private def inboxSteps (s : Inbox.Box) : List Inbox.Action → List Json
  | [] => []
  | a :: rest =>
    let (op, t) := inboxCommand a
    let b := Inbox.step s a
    let row := Json.mkObj [
      ("op", toJson op), ("ticket", toJson t), ("issued", toJson b.issued),
      ("waiting", toJson b.waiting), ("sent", toJson b.pending.isSome),
      ("confirmed", toJson (decide (Inbox.matchesTicket s t) && op == "confirm"))]
    row :: inboxSteps b rest

private def inboxCases : List (List Inbox.Action) := [
  [.put, .pick, .peerStart, .confirm 1],
  [.put, .pick, .withdraw, .put, .pick, .confirm 1, .confirm 2],
  [.put, .pick, .release 1, .pick, .confirm 2],
  [.put, .pick, .endSession, .confirm 1, .reopen, .pick, .confirm 2]]

namespace Dispatch

-- The harness can queue a request without syncing, then deliver the exact
-- generation and order it originally observed. Sites 1 and 2 are beta, gamma.
private inductive Command where
  | claim | stop | resume | restart | result (token : Nat)
  | queue | sync | moveBack | replay

private def moveSteps (s : Card) (target : Nat) : List Action :=
  [.move s.site target s.generation s.order, .exited s.site, .receive target (s.generation + 1)]

private def command (s saved : Card) : Command → String × Nat × List Action
  | .claim => ("claim", 0, [.claim s.site])
  | .stop => ("stop", 0, [.stop s.site s.generation s.order])
  | .resume => ("resume", 0, [.resume s.site])
  | .restart => ("restart", s.issued, [.restart s.site s.issued])
  | .result token => ("result", token, [.result s.site token])
  | .queue => ("queue", 0, [])
  | .sync => ("sync", 0, moveSteps saved 2)
  | .moveBack => ("move_back", 0, moveSteps s 1)
  | .replay => ("replay", 0, [.receive s.site s.generation])

private def label : Phase → String
  | .waiting | .incoming => "waiting"
  | .active => "active"
  | .paused | .stopping => "paused"
  | .offered => "offered"
  | .declined => "declined"
  | .cancelled => "cancelled"

private def checkpoints (s saved : Card) : List Command → List Json
  | [] => []
  | cmd :: rest =>
    let (op, token, actions) := command s saved cmd
    let b := run s actions
    let saved' := match cmd with | .queue => s | _ => saved
    let row := Json.mkObj [
      ("op", toJson op), ("token", toJson token), ("from", toJson s.site),
      ("changed", toJson (decide (s ≠ b))), ("site", toJson b.site),
      ("state", toJson (label b.phase)), ("generation", toJson b.generation),
      ("execution", toJson (b.grants.head?.map Prod.snd)), ("result", toJson b.result)]
    row :: checkpoints b saved' rest

private def scenario : List Command := [
  .claim, .queue, .stop, .resume, .claim, .sync,
  .queue, .restart, .result 2, .sync, .claim, .replay, .claim,
  .moveBack, .claim, .claim, .result 1, .result 5, .result 3]

-- One stop was already in transit when the move began. The second was
-- requested after the sender observed the durable pause at the source.
private def stopRace : Json :=
  let active := step {} (.claim 1)
  let stopping := step active (.move 1 2 active.generation active.order)
  let late := step stopping (.stop 1 active.generation active.order)
  let fresh := step late (.stop 1 stopping.generation stopping.order)
  let finished := run fresh [.exited 1, .receive 2 1, .claim 2]
  Json.mkObj [
    ("old_accepted", toJson (decide (late ≠ stopping))),
    ("fresh_accepted", toJson (decide (fresh ≠ late))),
    ("site", toJson finished.site), ("state", toJson (label finished.phase)),
    ("generation", toJson finished.generation),
    ("target_started", toJson (decide (finished.grants ≠ [])))]

end Dispatch

private def relaySteps (s : Relay.State) : List Relay.Action → List Json
  | [] => []
  | a :: rest =>
    let op := match a with
      | .sync => "sync"
      | .send (some _) => "old"
      | .send none => "manual"
      | .deliver => "deliver"
      | .restart => "restart"
    let next := Relay.step .checked s a
    let text := next.result.map fun
      | .current => "current"
      | .stale => "stale"
      | .manual => "manual"
    let row := Json.mkObj [
      ("op", toJson op), ("pending", toJson next.pending.isSome),
      ("execution", toJson next.worker.execution), ("revision", toJson next.worker.revision),
      ("result", toJson text)]
    row :: relaySteps next rest

def golden : Json := Json.mkObj [
  ("stop_race", Dispatch.stopRace),
  ("relay", toJson (relaySteps Relay.initial Relay.scenario)),
  ("inbox", toJson (inboxCases.map (inboxSteps {}))),
  ("dispatch", toJson (Dispatch.checkpoints {} {} Dispatch.scenario))]

end Delivery
