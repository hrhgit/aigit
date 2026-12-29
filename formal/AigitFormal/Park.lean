import AigitFormal.Park.Progress
import AigitFormal.Park.Receiver
import Lean.Data.Json

namespace Park
open Lean

/-! Each command here is one observable boundary of the real subprocess test.
    A worker can be stopped just after it sent advance. Resuming it sends the
    same commit again. The original child then finishes as the second request
    in the newest-first list. -/
private inductive Command where
  | check | interrupt | resume | late | backfill | publish
  | incompatibleCaller | updateCaller | independentLanding

private def Command.name : Command → String
  | .check => "check"
  | .interrupt => "interrupt"
  | .resume => "resume"
  | .late => "late"
  | .backfill => "backfill"
  | .publish => "publish"
  | .incompatibleCaller => "incompatible_caller"
  | .updateCaller => "update_caller"
  | .independentLanding => "independent_landing"

private def commands (s : State) (op : Command) : List Act :=
  let token := s.judged.length
  let checked := [Act.prepare token, .judge true, .send]
  let raced := checked ++ [.other, .deliver 0]
  match op with
  | .check => if (prepare s token).isSome then attempt token true else [.prepare token]
  | .interrupt => checked ++ [.crash]
  | .resume => [.send, .deliver 0]
  | .late => [.deliver 1]
  | .backfill => [.versions [⟨1, 1, true⟩]]
  | .publish => [.versions [⟨1, 2, false⟩]]
  | .incompatibleCaller => raced ++ [.prepare (token + 1), .judge false]
  | .updateCaller => [.other]
  | .independentLanding => raced ++ attempt (token + 1) true

private def parents (s : State) (kind : Kind) : List Nat :=
  (s.line.filterMap id).filterMap (fun c => if c.kind = kind then some c.parent else none)

private def trace (s : State) : List Command → List Json
  | [] => []
  | op :: rest =>
    let t := run s (commands s op)
    let checked := match op with
      | .check => [("checked", toJson (prepare s s.judged.length).isSome)]
      | _ => []
    let observation := Json.mkObj <| [
      ("op", toJson op.name), ("height", toJson t.line.length),
      ("stops", toJson (parents t .stop)), ("restores", toJson (parents t .restore))] ++ checked
    observation :: trace t rest

private def scenario (name : String) (ops : List Command) : Json :=
  Json.mkObj [("name", toJson name), ("steps", toJson (trace {} ops))]

private def receive (hook : Hook) : Json :=
  let name := match hook with
    | .missing => "missing"
    | .busy => "busy"
    | .worker _ => "installed"
  let reply := beforeAdvance 1 [.stop [1] 0] hook
  Json.mkObj [("hook", toJson name), ("advance", toJson reply.isSome),
              ("held", toJson ((reply.getD []).contains 0))]

def golden : Json := Json.mkObj [
  ("local", toJson [
    scenario "restart" [.interrupt, .resume, .late, .publish, .interrupt, .resume, .late],
    scenario "draft" [.check, .backfill, .check, .publish, .check],
    scenario "stop-race" [.incompatibleCaller],
    scenario "restore-race" [.check, .publish, .incompatibleCaller, .check, .updateCaller, .check],
    scenario "new-parent" [.check, .publish, .independentLanding]]),
  ("receiver", toJson ([Hook.missing, .busy, .busy, .busy, .worker []].map receive))]

end Park
