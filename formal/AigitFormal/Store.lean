import AigitFormal.Store.Safety
import Lean.Data.Json

/-! Executable journal scenarios. Each command expands to the same actions
    quantified over in Safety. The replay uses real transaction callbacks,
    two independent handles and controlled journal images at restart. -/
namespace Store
open Lean

private inductive Command where
  | write (root : Nat) (payloads : List Nat) (commit syncInside : Bool)
  | pin
  | release
  | sync (usePin : Bool)
  | saveWater
  | reboot (extra : Nat)
  | truncate
  | invalidWater

private def syncActions (s : State) (usePin : Bool) : List Action :=
  [.flush usePin, .complete (events (s.view usePin).frames).length]

private def Command.actions (s : State) : Command → List Action
  | .write root payloads commit syncInside =>
    [.stage ⟨root, payloads⟩] ++ (if syncInside then syncActions s false else []) ++
      [if commit then .publish else .discard]
  | .pin => [.sampleWater, .pinRoot]
  | .release => [.unpin]
  | .sync usePin => syncActions s usePin
  | .saveWater => [.saveWater]
  | .reboot extra => [.reboot extra]
  | .truncate | .invalidWater => []

private def Command.fields : Command → List (String × Json)
  | .write root payloads commit syncInside =>
    [("op", "write"), ("root", toJson root), ("payloads", toJson payloads),
      ("commit", toJson commit), ("sync_inside", toJson syncInside)]
  | .pin => [("op", "pin")]
  | .release => [("op", "release")]
  | .sync usePin => [("op", "sync"), ("pinned", toJson usePin)]
  | .saveWater => [("op", "save_water")]
  | .reboot extra => [("op", "reboot"), ("extra", toJson extra)]
  | .truncate => [("op", "truncate")]
  | .invalidWater => [("op", "invalid_water")]

private def snapshotJson (v : Snapshot) : Json := Json.mkObj [
  ("root", toJson (v.frames.getLast?.map Frame.root)), ("events", toJson (events v.frames)),
  ("water", toJson v.water), ("output", toJson v.output)]

private def observed (s : State) : Command → Option Snapshot
  | .truncate => reopen s.live.dropLast s.live.length s.water
  | .invalidWater => reopen s.live s.live.length ((events s.live).length + 1)
  | _ => some (s.view false)

private def trace (s : State) (held : Bool) : List Command → List Json
  | [] => []
  | cmd :: rest =>
    let next := run s (cmd.actions s)
    let pinned := match cmd with
      | .pin => true
      | .release => false
      | _ => held
    let view := (observed next cmd).map snapshotJson
    let reader := if pinned then snapshotJson next.pinned else Json.null
    Json.mkObj (cmd.fields ++ [("view", toJson view), ("reader", reader)]) ::
      trace next pinned rest

private def scenario (name : String) (commands : List Command) : Json :=
  Json.mkObj [("name", toJson name), ("steps", toJson (trace {} false commands))]

private def write (root : Nat) (payloads : List Nat) : Command :=
  .write root payloads true false

def golden : Json := toJson [
  scenario "older_sync_returns_last" [
    write 1 [11, 12], .pin, write 2 [21], .sync false, .sync true, .release,
    .saveWater, write 3 [31, 32], .reboot 0],
  scenario "stale_header_and_reused_unpublished_tail" [
    write 4 [41], .sync false, write 5 [51], .reboot 0, .sync false, .saveWater,
    write 6 [61], write 7 [71, 72], .reboot 1, write 8 [81], .sync false],
  scenario "pinned_sync_covers_older_root" [
    write 9 [91], .pin, write 10 [101, 102], .sync true, .release, .saveWater, .reboot 0],
  scenario "draft_events_are_private" [
    write 11 [111, 112], .write 12 [121] false true, .write 13 [131, 132] true true,
    .saveWater, .reboot 0, write 14 [141], .sync false, .saveWater,
    write 15 [], .sync false, .reboot 0],
  scenario "published_frame_cut_short" [write 16 [161], .sync false, .truncate],
  scenario "water_beyond_events" [write 17 [171], .invalidWater]]

end Store
