"""A replaced action must break the corresponding progress proof in Lean."""
import json
from pathlib import Path
import subprocess
import tempfile

source = Path("AigitFormal/Multi/Exchange.lean").read_text()
replacements = {
    "accept": ("old", "newest"),
    "deliver": ("current", "pending_then_ready"),
    "reuse": ("none", "exact_result"),
    "prepare": ("⟨id, segment, []⟩", "accounted"),
    "push": ("h", "published"),
    "gated": ("h", "exact_check"),
    "follow": ("localLine", "caught_up"),
}

# Removing individual predicates must also break a proof. These mutations
# still make progress, but accept a result for the wrong context.
mutants = {}
for action, (noop, theorem) in replacements.items():
    start = source.index("def " + action + " ")
    body = source.index(":=", start) + 2
    end = source.index("\n\n", body)
    mutants[action] = (source[:body] + " " + noop + source[end:], theorem)
for action, (guard, theorem) in {
    "paused": ("!s.paused && ", "paused_keeps"),
    "manual_close": ("if closedHere then none\n  else ", "locally_closed"),
    "timeout": (" ∧ r.timedOut = false", "exact_result"),
    "unfinished": ("r.verified = true ∧ ", "exact_result"),
    "wrong_scope": ("r.scope = wanted ∧ ", "exact_result"),
}.items():
    mutants[action] = (source.replace(guard, "", 1), theorem)
mutants["wrong_check"] = (
    source.replace("if green = some ⟨h.length, b.id, commit⟩", "if green.isSome", 1),
    "check_again",
)

schedule = Path("AigitFormal/Multi/Schedule.lean").read_text()
for action, (before, after, theorem) in {
    "no_read": ("if i = k then some s.line.length else s.seen i", "s.seen i", "all_sent"),
    "no_send": ("push s.line parent b", "s.line", "all_sent"),
    "stale_read": ("then some s.line.length else", "then some (s.line.length + 1) else", "all_sent"),
    "no_parent_check": ("push s.line parent b", "push s.line s.line.length b", "race_recovery"),
    "no_crash": ("if i = k then none else s.seen i", "s.seen i", "race_recovery"),
}.items():
    assert schedule.count(before) == 1
    mutants[action] = (schedule.replace(before, after, 1), theorem)
start = schedule.index(":=", schedule.index("def step ")) + 2
end = schedule.index("\n\n", start)
mutants["no_step"] = (schedule[:start] + " s" + schedule[end:], "all_sent")

with tempfile.TemporaryDirectory() as tmp:
    for action, (mutant, theorem) in mutants.items():
        proof = mutant.index("theorem " + theorem + " ")
        first = mutant.count("\n", 0, proof) + 1
        last = mutant.count("\n", 0, mutant.index("\n\n", proof)) + 1
        path = Path(tmp) / (action + ".lean")
        path.write_text(mutant)
        result = subprocess.run(
            ["lean", "--json", str(path)], text=True, capture_output=True, check=False
        )
        errors = [json.loads(line) for line in result.stdout.splitlines() if line.startswith("{")]
        if result.returncode == 0 or not any(
            e["severity"] == "error" and first <= e["pos"]["line"] <= last for e in errors
        ):
            raise SystemExit(f"{action} mutation missed {theorem}: {result.stdout} {result.stderr}")
print(f"verify_exchange: {len(mutants)} mutations failed their designated proofs")
