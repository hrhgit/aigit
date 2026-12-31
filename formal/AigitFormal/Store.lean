import AigitFormal.Store.Compaction
import Lean.Data.Json

/-! Executable journal scenarios. Each command expands to the same actions
    quantified over in Safety. The replay uses real transaction callbacks,
    two independent handles and controlled journal images at restart. -/
namespace Store
open Lean

private inductive Command where
  | write (root : Nat) (payloads : List Nat) (commit syncInside : Bool)
  | writeSync (root : Nat)
  | pin
  | release
  | sync (usePin : Bool)
  | saveWater
  | compact
  | reboot (extra : Nat)
  | truncate
  | corrupt (index : Nat)
  | staleEnd
  | invalidWater

private def syncActions (s : State) (usePin : Bool) : List Action :=
  [.flush usePin false, .complete (events (s.view usePin).frames).length]

private def Command.actions (s : State) : Command → List Action
  | .write root payloads commit syncInside =>
    [.stage ⟨root, payloads⟩] ++ (if syncInside then syncActions s false else []) ++
      [if commit then .publish else .discard]
  | .writeSync root =>
    [.stage ⟨root, []⟩, .publish, .flush false true, .complete (events s.live).length]
  | .pin => [.sampleWater, .pinRoot]
  | .release => [.unpin]
  | .sync usePin => syncActions s usePin
  | .saveWater => [.saveWater]
  | .compact => [.compact]
  | .reboot extra => [.reboot extra]
  | .truncate | .invalidWater | .corrupt _ | .staleEnd => []

private def Command.fields : Command → List (String × Json)
  | .write root payloads commit syncInside =>
    [("op", "write"), ("root", toJson root), ("payloads", toJson payloads),
      ("commit", toJson commit), ("sync_inside", toJson syncInside)]
  | .writeSync root =>
    [("op", "write"), ("root", toJson root), ("payloads", Json.arr #[]),
      ("commit", toJson true), ("sync_inside", toJson false), ("durable", toJson true)]
  | .pin => [("op", "pin")]
  | .release => [("op", "release")]
  | .sync usePin => [("op", "sync"), ("pinned", toJson usePin)]
  | .saveWater => [("op", "save_water")]
  | .compact => [("op", "compact")]
  | .reboot extra => [("op", "reboot"), ("extra", toJson extra)]
  | .truncate => [("op", "truncate")]
  | .corrupt i => [("op", "corrupt"), ("index", toJson i)]
  | .staleEnd => [("op", "stale_end")]
  | .invalidWater => [("op", "invalid_water")]

private def snapshotJson (v : Snapshot) : Json := Json.mkObj [
  ("root", toJson (v.frames.getLast?.map Frame.root)), ("events", toJson (events v.frames)),
  ("water", toJson v.water), ("output", toJson v.output)]

private def observed (s : State) (cmd : Command) : Option Snapshot :=
  let disk : Disk := ⟨s.live.map intact, s.live.length, s.stable.length, s.water⟩
  match cmd with
  | .truncate => reopen { disk with slots := disk.slots.dropLast }
  | .invalidWater => reopen { disk with saved := (events s.live).length + 1 }
  | .staleEnd => reopen { disk with published := 0, saved := s.saved }
  | .corrupt i => do
    let original ← s.live[i]?
    let bad := { original with payloads := original.payloads.map (· + 1) }
    reopen { disk with slots := disk.slots.set i ⟨original, some bad⟩ }
  | .reboot extra => reopen { disk with published := s.stable.length + extra, saved := s.saved }
  | _ => some (s.view false)

private def trace (s : State) (held : Bool) : List Command → List Json
  | [] => []
  | cmd :: rest =>
    let next := run s (cmd.actions s)
    let pinned := match cmd with
      | .pin => true
      | .release => false
      | _ => held
    let recovered := match cmd with
      | .reboot _ => observed s cmd
      | _ => observed next cmd
    let view := recovered.map snapshotJson
    let next := match recovered with
      | some v => { next with live := v.frames, water := v.water }
      | none => next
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
  scenario "water_beyond_events" [write 17 [171], .invalidWater],
  scenario "short_unconfirmed_frame" [write 18 [181], .sync false, write 19 [191],
    write 20 [201], .truncate, write 21 [211], .sync false],
  scenario "hole_then_intact_frame" [write 22 [221], .sync false, write 23 [231],
    write 24 [241], write 25 [251], .corrupt 2, write 26 [261], .sync false],
  scenario "confirmed_payload_damaged" [write 27 [271], write 28 [281], .sync false, .corrupt 0],
  scenario "checkpoint_ahead_of_end_and_water" [write 29 [291], .sync false,
    write 30 [301], .staleEnd, write 31 [311], .sync false],
  scenario "sync_without_new_events" [write 32 [321], .sync false, .saveWater,
    .writeSync 33, write 34 [], .reboot 0, write 35 [351], .sync false],
  scenario "compact_with_water_behind_then_reboot" [
    write 36 [361], .sync false, write 37 [371, 372], .compact, write 38 [381],
    .reboot 0, write 39 [391], .sync false, .saveWater, .compact, .staleEnd],
  scenario "compact_then_torn_tail_and_silent_write" [
    write 40 [401], write 41 [411], .compact, write 42 [421], .truncate,
    .writeSync 43, .compact, write 44 [], .reboot 0, write 45 [451], .sync false]]

end Store
