#!/usr/bin/env bash
# Rebuild every proof, list the axioms the main results use (no `sorry` allowed), then check
# all model traces are current and mutations break the intended proof.
set -euo pipefail
cd "$(dirname "$0")"
export PATH="$HOME/.elan/bin:$PATH"
lake build
for file in Axioms.lean AxiomsBackground.lean; do
  axioms=$(lake env lean "$file")
  echo "$axioms"
  if grep -q sorryAx <<<"$axioms"; then
    echo "formal: a result depends on sorry" >&2
    exit 1
  fi
done
lake exe queue_v3_golden > .lake/queue-v3-golden.jsonl
diff -u queue-v3-golden.jsonl .lake/queue-v3-golden.jsonl
python3 -B verify_queue_v3_golden.py queue-v3-golden.jsonl
lake env lean --run AigitFormal/Multi/Golden.lean > .lake/multi-golden.jsonl
diff -u multi-golden.jsonl .lake/multi-golden.jsonl
lake env lean --run AigitFormal/Multi/PrintTrials.lean > .lake/multi-trials.json
trials=../docs/plan-native/trials
python3 -B "$trials/multi_report.py" .lake/multi-trials.json \
  "$trials/multi-mac.jsonl" "$trials/multi-linux.jsonl" \
  --link "$trials/multi-link.jsonl" > .lake/multi-summary.txt
lake env lean --run Scenarios.lean
lake env python3 -B verify_exchange.py
echo "formal: proofs build and all golden files match the models"
