#!/usr/bin/env python3
"""Small, read-only probe for scattered decision logic.

It intentionally reports evidence instead of claiming that a refactor is needed.
The output is a ranked list of concepts whose decision-like uses span several
files and several functions.
"""
from __future__ import annotations

import argparse
import json
import re
from collections import defaultdict
from pathlib import Path

TERMS = {
    "session": r"\b(session|session_id|session_gen)\b",
    "recipient": r"\b(recipient|recipient_of|RecipientSpec|agent_of)\b",
    "wake": r"\b(wake|wake_to|can_wake|checks_idle)\b",
    "held": r"\b(held|undelivered|unattached|todo)\b",
    "delivery": r"\b(deliver|delivery|tell|say|queue)\b",
    "idle": r"\b(idle|unconfirmed|checks_idle)\b",
    "ended": r"\b(ended|session_end|is_subagent_end)\b",
    "version": r"\b(version|generation|hook_seq)\b",
}
DECISION = re.compile(r"\b(if|match|matches|Some|None|is_some|is_none|unwrap_or)\b")
FUNCTION = re.compile(r"\b(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?fn\s+([A-Za-z0-9_]+)")


def scan(root: Path, scope: str) -> list[dict]:
    rows = []
    base = root / scope
    for path in sorted(base.rglob("*.rs")):
        if "tests" in path.parts or path.name.endswith("_tests.rs"):
            continue
        try:
            lines = path.read_text(encoding="utf-8").splitlines()
        except UnicodeDecodeError:
            continue
        current = "<module>"
        for number, line in enumerate(lines, 1):
            found = [name for name, pattern in TERMS.items() if re.search(pattern, line)]
            if not found:
                match = FUNCTION.search(line)
                if match:
                    current = match.group(1)
                continue
            match = FUNCTION.search(line)
            if match:
                current = match.group(1)
            if not DECISION.search(line):
                continue
            for concept in found:
                rows.append({
                    "concept": concept,
                    "file": str(path.relative_to(root)),
                    "line": number,
                    "function": current,
                    "text": line.strip()[:180],
                })
    return rows


def rank(rows: list[dict]) -> list[dict]:
    grouped = defaultdict(list)
    for row in rows:
        grouped[row["concept"]].append(row)
    result = []
    for concept, hits in grouped.items():
        files = sorted({h["file"] for h in hits})
        functions = sorted({f'{h["file"]}:{h["function"]}' for h in hits})
        if len(files) < 2:
            continue
        score = min(1.0, 0.45 * min(len(files) / 6, 1) + 0.35 * min(len(functions) / 12, 1) + 0.2 * min(len(hits) / 30, 1))
        result.append({
            "concept": concept,
            "score": round(score, 3),
            "files": len(files),
            "functions": len(functions),
            "decision_lines": len(hits),
            "locations": [{"file": h["file"], "line": h["line"], "function": h["function"], "text": h["text"]} for h in hits[:8]],
        })
    return sorted(result, key=lambda x: (-x["score"], -x["files"], x["concept"]))


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("root", nargs="?", default=".")
    parser.add_argument("--scope", default="aigit-plus/aigit-agent/src")
    parser.add_argument("--json", action="store_true")
    args = parser.parse_args()
    result = rank(scan(Path(args.root).resolve(), args.scope))
    if args.json:
        print(json.dumps(result, ensure_ascii=False, indent=2))
        return
    for item in result:
        print(f'{item["concept"]:10} score={item["score"]:.3f} files={item["files"]} functions={item["functions"]} lines={item["decision_lines"]}')
        for location in item["locations"][:3]:
            print(f'  {location["file"]}:{location["line"]} {location["function"]}: {location["text"]}')


if __name__ == "__main__":
    main()
