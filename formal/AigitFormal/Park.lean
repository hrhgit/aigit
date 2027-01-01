import AigitFormal.Park.Progress
import AigitFormal.Park.Receiver
import AigitFormal.Park.Impact
import AigitFormal.Park.Posterior
import AigitFormal.Park.Frontier
import AigitFormal.Park.History
import Lean.Data.Json

namespace Park
open Lean

/-! Each command here is one observable boundary of the real subprocess test.
    A worker can be stopped just after it sent advance. The original request
    can finish first, or a restarted worker can get there before it. -/
private inductive Command where
  | check | interrupt | resume | late | finish | backfill | publish | republish
  | incompatibleCaller | updateCaller | independentLanding

private def Command.name : Command → String
  | .check => "check"
  | .interrupt => "interrupt"
  | .resume => "resume"
  | .late => "late"
  | .finish => "finish"
  | .backfill => "backfill"
  | .publish => "publish"
  | .republish => "republish"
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
  | .finish => [.deliver 0]
  | .backfill => [.versions [⟨1, 1, true⟩]]
  | .publish => [.versions [⟨1, 2, false⟩]]
  | .republish => [.versions [⟨1, 3, false⟩]]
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
    let repair := (t.line.filterMap id).find? (·.kind == .restore)
    let revised := repair.map fun c => c.inputs.contains ⟨1, 3, false⟩
    let observation := Json.mkObj <| [
      ("op", toJson op.name), ("height", toJson t.line.length),
      ("stops", toJson (parents t .stop)), ("restores", toJson (parents t .restore))] ++
      checked ++ (revised.map fun b => ("revised", toJson b)).toList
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
    scenario "in-flight" [.check, .publish, .interrupt, .republish, .finish, .check],
    scenario "recheck" [.check, .publish, .interrupt, .republish, .check],
    scenario "draft" [.check, .backfill, .check, .publish, .check],
    scenario "stop-race" [.incompatibleCaller],
    scenario "restore-race" [.check, .publish, .incompatibleCaller, .check, .updateCaller, .check],
    scenario "new-parent" [.check, .publish, .independentLanding]]),
  ("receiver", toJson ([Hook.missing, .busy, .busy, .busy, .worker []].map receive))]

end Park
