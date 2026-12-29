import AigitFormal.Landing.Counter
import Lean.Data.Json

/-! Commit numbers below are symbolic. The replay maps each one to an actual
    Git commit, and checks both the raw trunk facts and the public change view. -/

namespace Landing
open Lean (Json toJson)

private inductive Request where
  | publish (version : Nat)
  | land (commit version : Nat)
  | side (commit version : Nat) -- side branch landed and reverted before its merge
  | revert (targets : List Nat)
  | close (why : Multi.CloseReason)
  | rebuild

private def Request.decode : Request → Action × Json
  | .publish v => (.publish v, .mkObj [("op", "publish"), ("version", toJson v)])
  | .land c v =>
    (.accept ⟨[⟨c, v⟩], []⟩, .mkObj [("op", "land"), ("commit", toJson c), ("version", toJson v)])
  | .side c v =>
    (.accept ⟨[⟨c, v⟩], [c]⟩, .mkObj [("op", "side"), ("commit", toJson c), ("version", toJson v)])
  | .revert targets =>
    (.accept ⟨[], targets⟩, .mkObj [("op", "revert"), ("targets", toJson targets)])
  | .close why =>
    let reason := if why == .landed then "landed" else "manual"
    (.close why, .mkObj [("op", "close"), ("reason", toJson reason)])
  | .rebuild => (.rebuild, .mkObj [("op", "rebuild")])

private def trace (s : State) : List Request → List Json
  | [] => []
  | request :: rest =>
    let (action, input) := request.decode
    let next := step s action
    let status := if next.known.isEmpty then "absent" else if next.closed.isSome then "closed" else "open"
    let obs := Json.mkObj [
      ("action", input), ("state", toJson status),
      ("seen", toJson (next.index.seen.map Entry.commit)),
      ("live", toJson (next.index.live.map Entry.commit)),
      ("visible", toJson ((visible next).map Entry.commit))]
    obs :: trace next rest

private def scenario (name : String) (requests : List Request) : Json :=
  .mkObj [("name", toJson name), ("steps", toJson (trace {} requests))]

def golden : Json := toJson [
  scenario "partial-revert" [
    .publish 1, .land 2 1, .publish 3, .land 4 3, .close .landed, .revert [2], .rebuild],
  scenario "pending-reverted-before-publish" [
    .publish 1, .land 2 1, .land 4 3, .close .landed, .revert [4], .publish 3, .rebuild],
  scenario "manual-close" [
    .publish 1, .land 2 1, .close .closed, .revert [2], .rebuild],
  scenario "side-copy-withdrawn" [
    .publish 1, .land 2 1, .close .landed, .side 3 1, .rebuild, .revert [2]],
  scenario "late-publication" [
    .land 2 1, .land 4 3, .rebuild, .publish 3, .publish 1, .publish 1, .revert [2, 4], .rebuild],
  scenario "version-first" [
    .publish 3, .publish 1, .land 2 1, .land 4 3, .revert [2, 4], .rebuild],
  scenario "same-version-new-commit" [
    .publish 1, .land 2 1, .revert [2], .land 3 1, .close .landed, .revert [2], .rebuild]]

end Landing
