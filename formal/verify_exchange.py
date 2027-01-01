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

# Drop one obligation or deliberately choose a worse schedule. A failed
# build elsewhere (e.g. at an import) does not count as detecting the fault.
for action, module, before, after, theorem in (
    ("skip_registration_read", "Wake", "subscribed := true, dirty := true",
     "subscribed := true, dirty := false", "reconnect"),
    ("lose_inflight_signal", "Wake", "pending := s.subscribed", "pending := false", "preserves"),
    ("clear_new_work", "Wake", "then { s with applied := s.observed }",
     "then { s with applied := s.observed, dirty := false }", "finish_keeps_wake"),
    ("late_signal", "Latency", "j < i + transit ∧", "j < i + transit + 1 ∧", "deadline"),
    ("late_apply", "ReadyTight", "t+1 = max n b + 2*n then .serve",
     "t+1 = max n b + 2*n + 1 then .serve", "timetable"),
    ("late_poll", "Poll", "d i : Nat) := i * d", "d i : Nat) := i * (d+1)", "periodic_optimal"),
    ("skip_recheck", "Recheck", "latest l + d ≤ n", "latest l + d < n", "current"),
    ("ignore_wake", "Recheck", "hint n || decide", "false || decide", "early"),
    ("accept_stale_slot", "Joint", "⟨t+1, t+d, by omega⟩", "⟨t, t+d, by omega⟩", "cover_iff"),
    ("jump_queue", "Ready", "waiting ++ Transfer.missing waiting fresh",
     "Transfer.missing waiting fresh ++ waiting", "fifo"),
    ("repeat_key", "Ready", "waiting ++ Transfer.missing waiting fresh",
     "waiting ++ fresh", "unique"),
    ("two_in_flight", "Pipe", "s.sent = s.acknowledged then", "s.sent ≤ s.acknowledged+1 then", "preserves"),
    ("receipt_is_use", "Pipe", "acknowledged := s.acknowledged+1",
     "acknowledged := s.acknowledged+1, consumed := s.verified", "backlog"),
    ("skip_pending_base", "Pending", "f.verified ∧ f.base = s.target ∧",
     "f.verified ∧", "reader"),
    ("lose_grant", "Pending", "(min s.target (s.saved.cursor + width))",
     "(min s.target s.saved.cursor)", "debt"),
    ("restart_from_zero", "Pending", "{s with target := s.saved.cursor}",
     "{s with target := 0}", "recover"),
    ("work_while_idle", "Pending", "| .idle => s", "| .idle => grant apply journal width s", "debt"),
    ("one_slot_early", "PendingTight", "(t+1) % n = 0 then .work",
     "t % n = 0 then .work", "execute"),
    ("wrong_stream_base", "Echo", "if old = s.tip", "if old = visible s", "mismatch"),
    ("clear_new_pushes", "Echo", "if x = new then xs", "if x = new then []", "retire"),
    ("latest_deadline", "Windows", "if w.due ≤ earlier.due", "if earlier.due ≤ w.due", "earliest"),
    ("ignore_busy", "Windows", "max busyUntil ready + service", "ready + service", "blocking"),
    ("wrong_sheet_owner", "Snapshots", "o.verified ∧ o.source = owner", "o.verified", "ignored"),
    ("release_others", "Snapshots", "p.1 ∉ done", "p.1 ∈ done", "last_pin"),
    ("wrong_frame_base", "Coalesce", " ∧ f.base = s.cursor", "", "rejected"),
    ("unverified_frame", "Coalesce", "f.verified ∧ ", "", "rejected"),
    ("reapply_prefix", "Coalesce", ".drop s.cursor).foldl", ").foldl", "prefix_effects"),
    ("execute_twice", "Evidence", " ∧ k ∉ s.effects", "", "preserves"),
    ("unsupported_receipt", "Evidence", " ∧ k ∈ s.effects", "", "preserves"),
    ("send_duplicates", "Transfer", " ∨ x ∈ rest", "", "once"),
    ("omit_missing", "Transfer", "then rest else x :: rest", "then rest else rest", "required"),
    ("withdraw_shared", "Yield", "!e.shared && ", "", "admitted"),
    ("wrong_author", "Yield", "Notice.mk e.author", "Notice.mk ctx.site", "accurate"),
):
    model = Path(f"AigitFormal/Multi/{module}.lean").read_text()
    assert model.count(before) == 1 and action not in mutants, action
    mutants[action] = (model.replace(before, after, 1), theorem)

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
