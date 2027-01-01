import AigitFormal

/-! The Rust and Go tests replay these files. The default invocation checks their
    exact contents. Regenerate explicitly after reviewing a model change. -/
private def scenarios : List (String × Lean.Json) := [
  ("landing", Landing.golden),
  ("multi-landing", Multi.Reopen.golden),
  ("workdir", Workdir.golden),
  ("park", Park.golden),
  ("store", Store.golden),
  ("delivery", Delivery.golden),
  ("mail", Mail.golden)]

def main (args : List String) : IO Unit := do
  let write ← match args with
    | [] => pure false
    | ["--write"] => pure true
    | _ => throw (IO.userError "usage: lake env lean --run Scenarios.lean [--write]")
  for (name, json) in scenarios do
    let file := name ++ "-golden.json"
    let expected := json.pretty ++ "\n"
    if write then
      IO.FS.writeFile file expected
    else if (← IO.FS.readFile file) != expected then
      throw (IO.userError s!"{file} differs from the model. Review the change and run lake env lean --run Scenarios.lean --write")
