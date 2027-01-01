import AigitFormal.Mail.Model
import Lean.Data.Json

namespace Mail
open Lean (Json toJson)

private def wordsUpTo {α : Type} (ops : List α) : Nat → List (List α)
  | 0 => [[]]
  | n + 1 => [] :: (wordsUpTo ops n).flatMap fun xs => ops.map (· :: xs)

/-- Check the reply to the caller, independently of the order of writes.
    Start with one old message waiting. Retrying in the middle of a locked
    Accept cannot return a reply. -/
def failedReplacements (together : Bool) : List (List Op) :=
  let inputs := [.save, .finish, .crash, .retry, .event .recall]
  (wordsUpTo inputs 3).filter fun ops =>
    let s := run together ops
    s.replied && (s.old == .waiting || s.fresh.isNone)

theorem shortest_replacement :
    failedReplacements false = [[.save, .crash, .retry]] ∧ failedReplacements true = [] := by
  decide

namespace Lookup

/-- A history read runs outside the book lock. The hook's own refusal and
    the next hook can both arrive before that read returns. -/
inductive Action where
  | inspect | refuse | resend | complete
  deriving DecidableEq, Repr

structure Check where
  state : State := .sending 1 false false
  observed : Option Nat := none
  staleWrite : Bool := false

def step (checkTicket uncertain : Bool) (s : Check) : Action → Check
  | .inspect => match s.state with
    | .sending t _ _ => { s with observed := some t }
    | _ => s
  | .refuse => { s with state := advance s.state (.ack 1 false) }
  | .resend => { s with state := advance s.state (.send 2) }
  | .complete => match s.observed, s.state with
    | some old, .sending current _ _ =>
      let id := if checkTicket then old else current
      let after := advance s.state (if uncertain then .doubt id else .ack id false)
      { state := after, staleWrite := s.staleWrite || (old != current && after != s.state) }
    | _, _ => s

def failures (checkTicket uncertain : Bool) : List (List Action) :=
  let inputs := [.inspect, .refuse, .resend, .complete]
  (wordsUpTo inputs 4).filter fun ops => (ops.foldl (step checkTicket uncertain) {}).staleWrite

theorem shortest_late_write (uncertain : Bool) :
    failures false uncertain = [[.inspect, .refuse, .resend, .complete]] ∧
    failures true uncertain = [] := by cases uncertain <;> decide

end Lookup

private def label : State → String
  | .waiting => "waiting"
  | .dropped => "dropped"
  | .delivered => "delivered"
  | .sending _ false _ => "sending"
  | .sending _ true _ => "unsure"

private def command : Op → String × Nat
  | .save => ("save", 0)
  | .finish => ("finish", 0)
  | .crash => ("crash", 0)
  | .retry => ("retry", 0)
  | .event .recall => ("recall", 0)
  | .event (.send t) => ("send", t)
  | .event (.doubt t) => ("doubt", t)
  | .event (.ack t ok) => (if ok then "ack" else "refuse", t)

private def checkpoints (s : Book) : List Op → List Json
  | [] => []
  | op :: rest =>
    let next := step true s op
    let (name, ticket) := command op
    let row := Json.mkObj [
      ("op", toJson name), ("ticket", toJson ticket), ("old", toJson (label next.old)),
      ("fresh", toJson (next.fresh.map label))]
    row :: checkpoints next rest

/-- Play the discovered failure against the repaired rules and the real store.
    The final two cases distinguish a late negative result from a current one. -/
def golden : Json :=
  let cuts := failedReplacements false |>.map (· ++ [.event (.send 1), .event (.ack 1 true)])
  let cases : List (List Op) := [
    [.event (.send 1), .save, .crash, .retry, .event (.send 2), .event (.ack 1 false), .event (.ack 2 true)],
    [.event (.send 1), .event (.doubt 1), .event .recall, .crash, .event (.send 2), .event (.ack 1 true)],
    [.event (.send 1), .event (.doubt 1), .retry, .event (.ack 1 false), .event (.send 2)],
    [.event (.send 1), .event (.ack 1 false), .event (.send 2), .event (.doubt 1), .event (.ack 1 true), .event (.ack 2 true)],
    [.event (.send 1), .event (.doubt 1), .event (.ack 1 false), .event (.send 2)]]
  toJson ((cuts ++ cases).map (checkpoints {}))

end Mail
