/-!
One Native journal, one writer under its file lock, any number of outstanding
syncs and one distinguished reader. A frame contains all the edits and events
of a transaction. Payloads and root values are opaque names. Events are stored
at fresh one-based positions as in store::native::append_event. Clients writing
arbitrary event keys and counter overflow are out of scope. History records
logical commits. Compaction packs their final root and all events into one
physical frame, as checked in Store.Compaction.

A successful sync flushes the captured data before advancing SYNCED and
flushing that checkpoint. Only then can DURABLE advance. Header words may
persist independently but are individually untorn. Slot.valid models a
checksum over the entire frame and its predecessor, assuming no collisions
and no abandoned frame at a reused offset. The Rust tests exercise the byte
encoding, persistence barriers and clearing of abandoned data.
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
  stable : History := []       -- frames protected by SYNCED
  water : Nat := 0             -- published by completed callbacks
  saved : Nat := 0             -- last persisted copy of that word
  pending : List Nat := []     -- checkpoint flushed, DURABLE update outstanding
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
  | flush (usePin force : Bool)
  | complete (seq : Nat)
  | saveWater
  | compact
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
  | .flush usePin force =>
    let v := s.view usePin
    let n := (events v.frames).length
    if v.water < n ∨ force then
      { s with stable := s.live.take (max s.stable.length v.frames.length),
               pending := n :: s.pending }
    else s
  | .complete n =>
    if n ∈ s.pending then
      { s with water := max s.water n, pending := s.pending.erase n }
    else s
  | .saveWater => { s with saved := s.water }
  | .compact => { s with stable := s.live, saved := s.water }
  | .reboot extra =>
    let intact := s.live.take (s.stable.length + extra)
    { live := intact, stable := s.stable, water := s.saved, saved := s.saved }

def run (s : State) (actions : List Action) : State := actions.foldl step s

/-- A missing page or short file can prevent decoding. Even when decoding
    succeeds, a same-size substitution must fail verification. -/
structure Slot where
  original : Frame
  readBack : Option Frame
  deriving Repr

def Slot.valid (slot : Slot) : Bool := decide (slot.readBack = some slot.original)
def intact (frame : Frame) : Slot := ⟨frame, some frame⟩

def verified (slots : List Slot) : History :=
  (slots.takeWhile Slot.valid).filterMap Slot.readBack

structure Disk where
  slots : List Slot
  published : Nat    -- END, in frame boundaries
  checkpoint : Nat   -- SYNCED, including transactions with no events
  saved : Nat        -- persisted DURABLE
  deriving Repr

def Disk.kept (d : Disk) := (verified d.slots).take (max d.published d.checkpoint)

def reopen (d : Disk) : Option Snapshot :=
  if d.checkpoint > d.kept.length ∨ d.saved > (events (d.kept.take d.checkpoint)).length then none
  else some ⟨d.kept, d.saved⟩

end Store
