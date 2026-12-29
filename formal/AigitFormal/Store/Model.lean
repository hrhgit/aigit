/-!
One Native journal, one writer under its file lock, any number of outstanding
syncs and one distinguished reader. A frame contains all the edits and events
of a transaction. Payloads and root values are opaque names. Events are stored
at fresh one-based positions as in store::native::append_event. Clients writing
arbitrary event keys, counter overflow and replacement of the file are out of
scope.

A successful sync covers at least the complete prefix captured by that call.
Recovery may retain more complete frames. It cannot lose or alter that prefix.
The persisted header can lag behind the in-memory event watermark: sync_data
precedes fetch_max. The model assumes coherent, untorn header words, immutable
published data and a valid root on successful reopen. Physical I/O guarantees
and the B+ tree encoding are separate from these protocol proofs.
-/
namespace Store

structure Frame where
  root : Nat
  payloads : List Nat
  deriving DecidableEq, Repr

abbrev History := List Frame

def events (frames : History) : List Nat := frames.flatMap Frame.payloads

structure Snapshot where
  frames : History := []
  water : Nat := 0
  deriving DecidableEq, Repr

/-- What an on_disk reader may hand out, including the actual payloads. -/
def Snapshot.output (v : Snapshot) : List Nat := (events v.frames).take v.water

structure State where
  draft : Option Frame := none
  live : History := []
  stable : History := []       -- lower bound on the intact on-disk prefix
  water : Nat := 0             -- published by completed callbacks
  saved : Nat := 0             -- last persisted copy of that word
  pending : List Nat := []     -- sync_data returned, fetch_max outstanding
  sample : Nat := 0            -- refresh reads DURABLE before reading END
  pinned : Snapshot := {}
  deriving DecidableEq, Repr

def State.view (s : State) (usePin : Bool) : Snapshot :=
  if usePin then s.pinned else ⟨s.live, s.water⟩

inductive Action where
  | stage (tx : Frame)
  | publish
  | discard
  | sampleWater
  | pinRoot
  | unpin
  | flush (usePin : Bool)
  | complete (seq : Nat)
  | saveWater
  | reboot (extra : Nat)
  deriving DecidableEq, Repr

/-- Capturing a root, syncing it and returning from a sync need not happen in
    one critical section. Even a slow reader can finish a sync on its old root. -/
def step (s : State) : Action → State
  | .stage tx => { s with draft := some tx }
  | .publish => { s with live := s.live ++ s.draft.toList, draft := none }
  | .discard => { s with draft := none }
  | .sampleWater => { s with sample := s.water }
  | .pinRoot => { s with pinned := ⟨s.live, s.sample⟩ }
  | .unpin => { s with pinned := {} }
  | .flush usePin =>
    let v := s.view usePin
    let n := (events v.frames).length
    if v.water < n then
      { s with stable := s.live.take (max s.stable.length v.frames.length),
               pending := n :: s.pending }
    else s
  | .complete n =>
    if n ∈ s.pending then
      { s with water := max s.water n, pending := s.pending.erase n }
    else s
  | .saveWater => { s with saved := s.water }
  | .reboot extra =>
    let intact := s.live.take (s.stable.length + extra)
    { live := intact, stable := intact, water := s.saved, saved := s.saved }

def run (s : State) (actions : List Action) : State := actions.foldl step s

/-- The logical END counts complete frames. A physically truncated last
    frame gives fewer available frames. Bytes beyond END are never consulted. -/
def reopen (available : History) (published saved : Nat) : Option Snapshot :=
  let frames := available.take published
  if published > available.length ∨ saved > (events frames).length then none
  else some ⟨frames, saved⟩

end Store
