import AigitFormal.Multi.Exchange

open Exchange

/-- The winner edits file 0. The other replica lands one change per file in
    order before it connects. Compare exact history, rollback cut and contents. -/
def trace (files : List Nat) : String :=
  let a := prepare 1 [0] 1
  let b := prepare 2 files (files.idxOf 0)
  let shared := flush [] [a, b, b]
  let localLine := follow shared [b]
  let withdrawn := localLine.flatMap (·.withdrawn)
  let kept := localLine.flatMap (·.live)
  "{\"files\":" ++ toString files ++ ",\"live\":" ++ toString kept ++
    ",\"withdrawn\":" ++ toString withdrawn ++ ",\"batches\":" ++
    toString (localLine.map Batch.id) ++ "}"

def main : IO Unit := do
  for files in [[1, 2], [0], [0, 1], [1, 0, 2], [1, 2, 0]] do
    IO.println (trace files)
