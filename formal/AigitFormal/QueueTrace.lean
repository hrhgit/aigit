import AigitFormal.Queue

/-!
# Queue traces for checking the server against the model

`Queue.step` does not name changes. `stepL` is the same step with each entry carrying an id,
plus a record of which ids landed and which were rejected. `stepL_erase` proves that forgetting
the ids gives exactly `Queue.step`, so traces of `stepL` are traces of the proven model.

`QueueGolden.lean` runs `stepL` on generated scripts and writes the observations to
`queue-golden.jsonl`; the server test `queue::tests::conformance` replays each script and must
observe the same thing after every step.
-/

namespace QueueTrace
open Queue

structure LQ where
  q        : List (Nat × Entry)
  landing  : Option Nat
  told     : Bool
  /-- id of the pending landing -/
  lid      : Nat
  landed   : List Nat
  rejected : List Nat

def LQ.erase (s : LQ) : Q := ⟨s.q.map Prod.snd, s.landing, s.told⟩

def stepL (L : Nat) (v : Verdict) (ok : Bool) (s : LQ) : LQ :=
  match s.landing with
  | some k =>
    if ok then { s with landing := none, told := false, landed := s.landed ++ [s.lid] }
    else { s with landing := some (k + 1), told := s.told || decide (L ≤ k + 1) }
  | none =>
    match s.q with
    | [] => s
    | (i, h) :: rest =>
      match v with
      | .pass => { s with q := rest, landing := some 0, lid := i }
      | .fail => { s with q := rest, rejected := s.rejected ++ [i] }
      | .envTimeout =>
        if h.budget = 0 then { s with q := rest, rejected := s.rejected ++ [i] }
        else { s with q := rest ++ [(i, { h with budget := h.budget - 1 })] }

theorem stepL_erase (L : Nat) (v : Verdict) (ok : Bool) (s : LQ) :
    (stepL L v ok s).erase = step L v ok s.erase := by
  rcases s with ⟨q, landing, told, lid, landed, rejected⟩
  cases landing with
  | some k => cases ok <;> simp [stepL, step, LQ.erase]
  | none =>
    cases q with
    | nil => simp [stepL, step, LQ.erase]
    | cons p rest =>
      obtain ⟨i, h⟩ := p
      cases v
      · simp [stepL, step, LQ.erase]
      · simp [stepL, step, LQ.erase]
      · by_cases hb : h.budget = 0 <;> simp [stepL, step, LQ.erase, hb]

/-- Arrivals join the back; erasing ids commutes with that too. -/
def arriveL (s : LQ) (xs : List (Nat × Entry)) : LQ := { s with q := s.q ++ xs }

theorem arriveL_erase (s : LQ) (xs : List (Nat × Entry)) :
    (arriveL s xs).erase = { s.erase with q := s.erase.q ++ xs.map Prod.snd } := by
  simp [arriveL, LQ.erase]

end QueueTrace
