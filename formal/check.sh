#!/usr/bin/env bash
# Rebuild every proof, list the axioms the main results use (no `sorry` allowed), then check
# that queue-golden.jsonl is exactly what the old queue model produces. Nothing replays that
# file now: the old server it was for is gone (see README.md).
set -euo pipefail
cd "$(dirname "$0")"
export PATH="$HOME/.elan/bin:$PATH"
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
