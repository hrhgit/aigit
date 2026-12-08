#!/usr/bin/env bash
# Rebuild every proof, list the axioms the main results use (no `sorry` allowed), then check
# that queue-golden.jsonl is exactly what the queue model produces. The server test
# queue::tests::conformance replays that file against the real queue.
set -euo pipefail
cd "$(dirname "$0")"
lake build
axioms=$(lake env lean Axioms.lean)
echo "$axioms"
if grep -q sorryAx <<<"$axioms"; then
  echo "formal: a result depends on sorry" >&2
  exit 1
fi
lake exe queue_golden > .lake/queue-golden.jsonl
diff -u queue-golden.jsonl .lake/queue-golden.jsonl
echo "formal: proofs build and queue-golden.jsonl matches the model"
