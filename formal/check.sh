#!/usr/bin/env bash
# Rebuild every proof, list the axioms the main results use (no `sorry` allowed), then check
# that queue-v2-golden.jsonl is exactly what the QueueV2 model produces.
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
lake exe queue_v2_golden > .lake/queue-v2-golden.jsonl
diff -u queue-v2-golden.jsonl .lake/queue-v2-golden.jsonl
lake exe queue_v3_golden > .lake/queue-v3-golden.jsonl
diff -u queue-v3-golden.jsonl .lake/queue-v3-golden.jsonl
python3 -B verify_queue_v3_golden.py queue-v3-golden.jsonl
echo "formal: proofs build and queue-v2/v3 golden files match the models"
