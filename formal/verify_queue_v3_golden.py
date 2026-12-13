#!/usr/bin/env python3
"""Independent content-model simulator and consistency verifier for queue-v3-golden.jsonl.

Recomputes every trace from scratch using a per-file 3-way merge content model
(independent of the Lean executable) and verifies:
  1. Closed changes refuse new `land` enqueues (`step_note == "closed"`) and never
     gain new landings after closing (while `revert`/`rollback` ignore `closed`).
  2. Every `land`, `revert`, and `rollback` outcome (`ok`/`conflict`/`noop`) matches
     3-way git merge on the concrete file map (`rollback` is `noop` iff merged tree
     equals main tree AND no live landings exist in `(to, upto]`).
  3. Withdrawing a verdict (`decision: null`) clears `(by, commit)` and restores
     `queued` state when no other check is `pending`.
  4. `expect.main` with nonexistent (`bogus:*`) or mismatched commits reports
     `changed_expect` without mutating state.
  5. Every crash annotation actually leaves `ref_main != main`, and every post-step
     observation and mainline commit order match the independent simulation exactly.
  6. Changes to info/attributes are independent of checks. Recompute candidates and
     historical outcomes, including candidate contents, attempts and verdict use.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any

from queue_v3_content import Files, Tree


def kind_of_enqueue(st: dict[str, Any]) -> dict[str, Any]:
    if "change" in st:
        return {"kind": "land", "change": st["change"], "version": st["version"]}
    if "revert" in st:
        return {"kind": "revert", "reverts": st["revert"]}
    return {"kind": "rollback", "to": st["to"], "upto": st["expect"]["main"]}


def entry_version_label(kind: dict[str, Any]) -> str | None:
    return f"v:{kind['change']}:{kind['version']}" if kind["kind"] == "land" else None


def mk_cand_label(depth: int, eid: int, kind: dict[str, Any], depths: dict[str, int]) -> str:
    d_new = depth + 1
    if kind["kind"] == "land":
        return f"cand:{eid}:land:{kind['change']}:{kind['version']}:d{d_new}"
    if kind["kind"] == "revert":
        return f"cand:{eid}:revert:d{depths[kind['reverts']]}:d{d_new}"
    return f"cand:{eid}:rollback:d{depths[kind['to']]}-d{depths[kind['upto']]}:d{d_new}"


def crash_idx(crash: str | None, prefix: str) -> int | None:
    return int(crash.split(":")[1]) if crash is not None and crash.startswith(prefix) else None


class ContentSim:
    """Independent QueueV3 simulator driven by the concrete file-content 3-way merge model."""

    def __init__(self, required: list[str], files: Files) -> None:
        self.files = files
        self.trees: dict[str, Tree] = {"init": dict(self.files.initial)}
        self.attempts: list[int] = []
        self.built: list[dict[str, Any]] = []
        self.parents: dict[str, str | None] = {"init": None}
        self.depths: dict[str, int] = {"init": 0}
        self.trailers: dict[str, dict[str, Any] | None] = {"init": None}
        self.ext_ids: set[int] = set()
        self.ref_chain, self.db_chain = ["init"], ["init"]
        self.wanted: list[dict[str, Any]] = []
        self.verdicts: dict[tuple[str, str], str] = {}
        self.required = list(required)
        self.ended: list[dict[str, Any]] = []
        self.landings: list[dict[str, Any]] = []
        self.reverted: list[str] = []
        self.closed: list[int] = []
        self.next_id = 1
        self.opened_changes: set[int] = set()
        self.published_versions: dict[int, set[int]] = {}

    @property
    def db_main(self) -> str:
        return self.db_chain[0]

    @property
    def ref_main(self) -> str:
        return self.ref_chain[0]

    def _record_ended(
        self, e: dict[str, Any], state: str, main_at: str,
        cand: str | None = None, landed: str | None = None,
        reason: str | None = None, detail: str | None = None,
    ) -> None:
        self.ended.append({
            "entry": e["entry"], "kind": e["kind"], "enqueued": e["enqueued"],
            "state": state, "candidate": cand, "main": main_at,
            "landed_commit": landed, "reason": reason, "detail": detail,
        })

    def _push_entry(self, kind: dict[str, Any], at_: int) -> str:
        self.wanted.append(
            {"entry": self.next_id, "kind": kind, "enqueued": at_, "candidate": None, "main": None}
        )
        self.next_id += 1
        self.attempts.append(0)
        return "enqueued"

    def effective_base(self, ch: int, ver: int, v_base: Tree) -> Tree:
        rev = set(self.reverted)
        live_prev = [
            l for l in self.landings if l["change"] == ch and l["version"] <= ver and l["commit"] not in rev
        ]
        if not live_prev:
            return v_base
        prev = live_prev[-1]
        lb, lo = self.files.version(prev["change"], prev["version"])
        if lb == v_base:
            return lo
        moved = self.files.merge(lb, lo, v_base)
        return moved if moved is not None else v_base

    def commits_between(self, to_c: str, upto_c: str) -> list[str]:
        out: list[str] = []
        for c in self.db_chain[self.db_chain.index(upto_c) :]:
            if c == to_c:
                break
            out.append(c)
        return out

    def merge_kind(self, main_c: str, kind: dict[str, Any]) -> tuple[str, Tree | None]:
        t_main = self.trees[main_c]
        if kind["kind"] == "land":
            vb, vo = self.files.version(kind["change"], kind["version"])
            merged = self.files.merge(self.effective_base(kind["change"], kind["version"], vb), vo, t_main)
            if merged is None:
                return "conflict", None
            return ("noop" if merged == t_main else "ok"), merged
        if kind["kind"] == "revert":
            lc = kind["reverts"]
            if lc in self.reverted:
                return "noop", t_main
            par = self.parents[lc]
            t_before = self.trees[par] if par is not None else dict(self.files.initial)
            merged = self.files.merge(self.trees[lc], t_before, t_main)
            return ("conflict", None) if merged is None else ("ok", merged)
        to_c, up_c = kind["to"], kind["upto"]
        merged = self.files.merge(self.trees[up_c], self.trees[to_c], t_main)
        if merged is None:
            return "conflict", None
        seg, rev = set(self.commits_between(to_c, up_c)), set(self.reverted)
        has_live = any(l["commit"] in seg and l["commit"] not in rev for l in self.landings)
        return ("noop" if merged == t_main and not has_live else "ok"), merged

    def del_commit_verdicts(self, commit: str | None) -> None:
        if commit is not None:
            self.verdicts = {(b, c): d for (b, c), d in self.verdicts.items() if c != commit}

    def eff_verdict_about(self, by: str, cand: str | None, ver: str | None) -> tuple[str, str] | None:
        dc = self.verdicts.get((by, cand)) if cand is not None else None
        dv = self.verdicts.get((by, ver)) if ver is not None else None
        for d in ("fail", "pass", "pending"):
            if dc == d:
                return (d, "candidate")
            if dv == d:
                return (d, "version")
        return None

    def eff_verdict(self, by: str, e: dict[str, Any]) -> str | None:
        res = self.eff_verdict_about(by, e["candidate"], entry_version_label(e["kind"]))
        return res[0] if res is not None else None

    def first_fail(self, e: dict[str, Any]) -> str | None:
        return next((b for b in self.required if self.eff_verdict(b, e) == "fail"), None)

    def all_pass(self, e: dict[str, Any]) -> bool:
        return all(self.eff_verdict(b, e) == "pass" for b in self.required)

    def has_version_fail(self, kind: dict[str, Any]) -> bool:
        vc = entry_version_label(kind)
        return vc is not None and any(self.verdicts.get((b, vc)) == "fail" for b in self.required)

    def live_landings(self) -> list[dict[str, Any]]:
        rev = set(self.reverted)
        return [l for l in self.landings if l["commit"] not in rev]

    def has_newer_active_or_live(self, ch: int, ver: int) -> bool:
        return any(
            e["kind"]["kind"] == "land" and e["kind"]["change"] == ch and ver < e["kind"]["version"]
            for e in self.wanted
        ) or any(l["change"] == ch and ver < l["version"] for l in self.live_landings())

    def has_matching_ended(self, kind: dict[str, Any]) -> bool:
        for o in self.ended:
            if o["kind"] == kind and o["main"] == self.db_main:
                outcome, _ = self.merge_kind(self.db_main, kind)
                if o["state"] == "noop" and outcome == "noop":
                    return True
                if o["reason"] == "conflict" and outcome == "conflict":
                    return True
                if o["state"] == "rejected" and o["reason"] == "hook" and self.has_version_fail(kind):
                    return True
        return False

    def is_verdict_target(self, commit: str) -> bool:
        return commit.startswith("v:") or commit in self.db_chain or any(
            e["candidate"] == commit for e in self.wanted
        )

    def is_active_verdict_target(self, commit: str) -> bool:
        return any(
            e["candidate"] == commit or entry_version_label(e["kind"]) == commit for e in self.wanted
        )

    def apply_commit_to_db(self, commit: str) -> None:
        base = self.db_main
        self.db_chain.insert(0, commit)
        k = self.trailers[commit]
        if k is None:
            if commit.startswith("ext:"):
                self.ext_ids.add(int(commit.split(":")[1]))
            return
        if k["kind"] == "land":
            self.landings.append({"commit": commit, "change": k["change"], "version": k["version"]})
        elif k["kind"] == "revert":
            if k["reverts"] not in self.reverted:
                self.reverted.append(k["reverts"])
        elif k["kind"] == "rollback":
            seg = set(self.commits_between(k["to"], k["upto"]))
            for l in self.landings:
                if l["commit"] in seg and l["commit"] not in self.reverted:
                    self.reverted.append(l["commit"])
        for i, e in enumerate(self.wanted):
            if e["kind"] == k:
                self.wanted.pop(i)
                if e["candidate"] is not None and e["candidate"] != commit:
                    self.del_commit_verdicts(e["candidate"])
                self._record_ended(e, "landed", base, cand=commit, landed=commit)
                break

    def reconcile(self) -> None:
        pending_n = len(self.ref_chain) - len(self.db_chain)
        if pending_n == 0:
            return
        for c in reversed(self.ref_chain[:pending_n]):
            self.apply_commit_to_db(c)
        self.run_pass()

    def _ensure_cand(self, e: dict[str, Any], cur_main: str) -> dict[str, Any] | None:
        outcome, merged_tree = self.merge_kind(cur_main, e["kind"])
        if (e["candidate"] is not None and e["main"] == cur_main and outcome == "ok"
                and self.trees[e["candidate"]] == merged_tree):
            return e
        self.del_commit_verdicts(e["candidate"])
        if outcome == "conflict":
            self._record_ended(e, "rejected", cur_main, reason="conflict")
            return None
        if outcome == "noop":
            self._record_ended(e, "noop", cur_main)
            return None
        assert merged_tree is not None
        cand = mk_cand_label(self.depths[cur_main], e["entry"], e["kind"], self.depths)
        assert cand not in self.trees, f"symbolic candidate reused for another build: {cand}"
        self.attempts[e["entry"] - 1] += 1
        if self.files.shared:
            self.built.append({"commit": cand, "f": list(merged_tree["f"])})
        self.trees[cand] = merged_tree
        self.parents[cand] = cur_main
        self.depths[cand] = self.depths[cur_main] + 1
        self.trailers[cand] = dict(e["kind"])
        return {**e, "candidate": cand, "main": cur_main}

    def pass_scan(self) -> str | None:
        kept: list[dict[str, Any]] = []
        for i, e in enumerate(self.wanted):
            cur_main = self.db_main
            e1 = self._ensure_cand(e, cur_main)
            if e1 is None:
                continue
            ff = self.first_fail(e1)
            if ff is not None:
                self.del_commit_verdicts(e1["candidate"])
                self._record_ended(e1, "rejected", cur_main, cand=e1["candidate"], reason="hook", detail=ff)
                continue
            if self.all_pass(e1):
                self.wanted = kept + [e1] + self.wanted[i + 1 :]
                self.ref_chain.insert(0, e1["candidate"])
                return e1["candidate"]
            kept.append(e1)
        self.wanted = kept
        return None

    def run_pass(self, crash_at: int | None = None) -> None:
        rem = crash_at
        while (landed := self.pass_scan()) is not None:
            if rem is not None:
                if rem == 0:
                    return
                rem -= 1
            self.apply_commit_to_db(landed)

    def mutate_enqueue(self, kind: dict[str, Any], at_: int) -> str:
        if kind["kind"] == "land":
            ch, ver = kind["change"], kind["version"]
            if ch in self.closed:
                return "closed"
            self.opened_changes.add(ch)
            self.published_versions.setdefault(ch, set()).add(ver)
            if any(e["kind"] == kind for e in self.wanted):
                return "already_queued"
            if any(l["change"] == ch and l["version"] == ver for l in self.live_landings()):
                return "already_landed"
            if self.has_newer_active_or_live(ch, ver):
                return "rejected_older"
            for i, e in enumerate(self.wanted):
                if e["kind"]["kind"] == "land" and e["kind"]["change"] == ch:
                    self.del_commit_verdicts(e["candidate"])
                    self.wanted[i] = {**e, "kind": kind, "candidate": None, "main": None}
                    return "replaced"
            return "already_ended" if self.has_matching_ended(kind) else self._push_entry(kind, at_)
        if kind["kind"] == "revert":
            lc = kind["reverts"]
            if not any(l["commit"] == lc for l in self.landings) or lc in self.reverted:
                return "invalid_target"
            if any(e["kind"] == kind for e in self.wanted):
                return "already_queued"
            return "already_ended" if self.has_matching_ended(kind) else self._push_entry(kind, at_)
        to_c, exp_main = kind["to"], kind["upto"]
        if self.db_main != exp_main:
            return "changed_expect"
        if to_c == self.db_main or to_c not in self.db_chain:
            return "invalid_target"
        if any(e["kind"] == kind for e in self.wanted):
            return "already_queued"
        return "already_ended" if self.has_matching_ended(kind) else self._push_entry(kind, at_)

    def _make_ext_commit(self, eid: int, base: str) -> str:
        ext_c = f"ext:{eid}"
        self.trees[ext_c] = self.files.external(self.trees[base], eid)
        self.parents[ext_c] = base
        self.depths[ext_c] = self.depths[base] + 1
        self.trailers[ext_c] = None
        return ext_c

    def _step_enqueue(self, st: dict[str, Any], warnings: list[str]) -> str:
        kind, crash = kind_of_enqueue(st), st.get("crash")
        if kind["kind"] == "land" and kind["change"] in self.closed:
            if kind["version"] not in self.published_versions.get(kind["change"], set()):
                warnings.append(
                    f"enqueue closed change {kind['change']} uses unpublished version {kind['version']}"
                )
        self.reconcile()
        if (cb := crash_idx(crash, "pass_before_at:")) is not None:
            self.run_pass(cb)
            return "crashed:" + ("closed" if kind["kind"] == "land" and kind["change"] in self.closed else "enqueued")
        if not self.files.shared:
            self.run_pass()
        note = self.mutate_enqueue(kind, st["at"])
        if self.files.shared and note not in ("enqueued", "already_queued", "replaced"):
            return note
        if (ca := crash_idx(crash, "pass_at:")) is not None:
            self.run_pass(ca)
            return "crashed:" + note
        self.run_pass()
        return note

    def _step_cancel(self, st: dict[str, Any]) -> str:
        self.reconcile()
        eid, exp_ver = st["entry"], st.get("expect", {}).get("version")
        for i, e in enumerate(self.wanted):
            if e["entry"] != eid:
                continue
            if exp_ver is not None and not (e["kind"]["kind"] == "land" and e["kind"]["version"] == exp_ver):
                return "changed_expect"
            self.wanted.pop(i)
            self.del_commit_verdicts(e["candidate"])
            self._record_ended(e, "canceled", self.db_main, cand=e["candidate"])
            return "canceled"
        return "not_found"

    def _step_close(self, st: dict[str, Any], warnings: list[str]) -> str:
        ch = st["change"]
        if ch not in self.opened_changes:
            warnings.append(f"close change {ch} before it was ever opened")
        self.reconcile()
        was_closed = ch in self.closed
        if not was_closed:
            self.closed.append(ch)
        for i, e in enumerate(self.wanted):
            if e["kind"]["kind"] == "land" and e["kind"]["change"] == ch:
                self.wanted.pop(i)
                self.del_commit_verdicts(e["candidate"])
                self._record_ended(e, "canceled", self.db_main, cand=e["candidate"])
                return "canceled"
        return "already_closed" if was_closed else "closed"

    def _step_verdict(self, st: dict[str, Any]) -> tuple[str, bool]:
        by, commit, dec, crash = st["by"], st["commit"], st["decision"], st.get("crash")
        self.reconcile()
        if (cb := crash_idx(crash, "pass_before_at:")) is not None:
            self.run_pass(cb)
            return "crashed:verdict", self.is_active_verdict_target(commit)
        if self.files.shared:
            kept: list[dict[str, Any]] = []
            for e in self.wanted:
                if e["candidate"] == commit or entry_version_label(e["kind"]) == commit:
                    refreshed = self._ensure_cand(e, self.db_main)
                    if refreshed is not None:
                        kept.append(refreshed)
                else:
                    kept.append(e)
            self.wanted = kept
        else:
            self.run_pass()
        used = self.is_active_verdict_target(commit)
        if self.is_verdict_target(commit):
            if dec is None:
                self.verdicts.pop((by, commit), None)
            else:
                self.verdicts[(by, commit)] = dec
        if (ca := crash_idx(crash, "pass_at:")) is not None:
            self.run_pass(ca)
            return "crashed:verdict", used
        self.run_pass()
        return "ok", used

    def _step_advance(self, st: dict[str, Any]) -> str:
        eid, exp_main, crash = st["ext_id"], st.get("expect", {}).get("main"), st.get("crash")
        self.reconcile()
        if exp_main is not None and exp_main not in self.db_chain:
            return "changed_expect"
        if eid in self.ext_ids:
            self.run_pass(crash_idx(crash, "pass_at:"))
            return "already_advanced"
        ext_c = self._make_ext_commit(eid, self.db_main)
        self.ref_chain.insert(0, ext_c)
        if crash == "advance_ref":
            return "crashed:advance"
        self.db_chain.insert(0, ext_c)
        self.ext_ids.add(eid)
        self.run_pass(crash_idx(crash, "pass_at:"))
        return "crashed:advance" if crash is not None else "advanced"

    def step(self, st: dict[str, Any]) -> tuple[dict[str, Any], list[str]]:
        """Execute one step, returning (expected_obs, replayability_warnings)."""
        warnings: list[str] = []
        self.built = []
        before_cands = {e["entry"]: (e["candidate"], e["main"]) for e in self.wanted}
        op, crash, used = st["op"], st.get("crash"), None
        if op == "enqueue":
            note = self._step_enqueue(st, warnings)
        elif op == "cancel":
            note = self._step_cancel(st)
        elif op == "close":
            note = self._step_close(st, warnings)
        elif op == "verdict":
            note, used = self._step_verdict(st)
        elif op == "advance":
            note = self._step_advance(st)
        elif op == "set_checks":
            self.required, note = list(st["required"]), "ok"
        elif op == "set_union" and self.files.shared:
            self.files.union, note = st["on"], "ok"
        elif op == "queue":
            self.reconcile()
            self.run_pass()
            note = "ok"
        elif op in ("reconcile", "main"):
            if self.ref_chain == self.db_chain:
                note = "noop"
            else:
                self.reconcile()
                note = "reconciled"
        else:
            raise ValueError(f"unknown op: {op}")
        if crash is not None and self.ref_main == self.db_main:
            warnings.append(f"step has crash={crash!r} but ref_main == main (crash point not hit)")
        return self.observe(before_cands, note, used), warnings

    def observe(
        self, before_cands: dict[int, tuple[str | None, str | None]], note: str, used: bool | None
    ) -> dict[str, Any]:
        q_obs = []
        for e in self.wanted:
            checks, waiting = [], False
            for b in self.required:
                eff = self.eff_verdict_about(b, e["candidate"], entry_version_label(e["kind"]))
                if eff is None:
                    checks.append({"by": b, "decision": None, "about": None})
                else:
                    waiting = waiting or eff[0] == "pending"
                    checks.append({"by": b, "decision": eff[0], "about": eff[1]})
            prev = before_cands.get(e["entry"])
            rebuilt = bool(prev and prev[0] and e["candidate"] and prev != (e["candidate"], e["main"]))
            q_obs.append({
                "entry": e["entry"], **e["kind"], "enqueued": e["enqueued"],
                "state": "waiting" if waiting else "queued",
                "candidate": e["candidate"], "main": e["main"], "rebuilt": rebuilt, "checks": checks,
            })
        ended_obs = [{**{k: v for k, v in o.items() if k != "kind"}, **o["kind"]} for o in self.ended]
        rev = set(self.reverted)
        obs = {
            "main": self.db_main, "ref_main": self.ref_main,
            "required": list(self.required), "closed": list(self.closed),
            "queue": q_obs, "ended": ended_obs,
            "landings": [{**l, "reverted": l["commit"] in rev} for l in self.landings],
            "reverted": list(self.reverted), "step_note": note, "used": used,
        }
        if self.files.shared:
            obs.update(union=self.files.union, attempts=list(self.attempts), built=self.built)
        return obs


def check_invariants(sim: ContentSim, ctx: str, errors: list[str]) -> None:
    if sim.ref_chain != sim.db_chain:
        if len(sim.ref_chain) != len(sim.db_chain) + 1 or sim.ref_chain[1:] != sim.db_chain:
            errors.append(f"{ctx}: ref_chain diverged from db_chain")
    pos = {c: i for i, c in enumerate(reversed(sim.db_chain))}
    last_idx, seen_live, rev = -1, set(), set(sim.reverted)
    for l in sim.landings:
        c = l["commit"]
        if c not in pos:
            errors.append(f"{ctx}: landing {c} missing from db_chain")
            continue
        if pos[c] <= last_idx:
            errors.append(f"{ctx}: landing {c} out of mainline order")
        last_idx = pos[c]
        if c not in rev:
            key = (l["change"], l["version"])
            if key in seen_live:
                errors.append(f"{ctx}: duplicate live landing for {key}")
            seen_live.add(key)
    for e in sim.wanted:
        if e["kind"]["kind"] == "land" and e["kind"]["change"] in sim.closed:
            errors.append(f"{ctx}: closed change {e['kind']['change']} has active land entry")


def verify_file(path: Path) -> tuple[int, int, list[str]]:
    errors: list[str] = []
    traces, total_steps = 0, 0
    with path.open("r", encoding="utf-8") as f:
        for lineno, raw in enumerate(f, start=1):
            raw = raw.strip()
            if not raw:
                continue
            traces += 1
            sc = json.loads(raw)
            name, steps, obs_list = sc["name"], sc["steps"], sc["obs"]
            if len(steps) != len(obs_list):
                errors.append(f"{name} (line {lineno}): steps/obs length mismatch")
                continue
            files = Files(sc["merge_rules"], sc.get("file"), sc.get("empty_change"))
            sim = ContentSim(sc["required"], files)
            closed_lands: dict[int, set[str]] = {}
            for idx, (st, recorded) in enumerate(zip(steps, obs_list)):
                total_steps += 1
                ctx = f"{name}[{idx}] ({st['op']})"
                expected, warnings = sim.step(st)
                errors.extend(f"{ctx}: {w}" for w in warnings)
                check_invariants(sim, ctx, errors)
                for ch in sim.closed:
                    cur = {l["commit"] for l in sim.landings if l["change"] == ch}
                    if ch not in closed_lands:
                        closed_lands[ch] = cur
                    elif not cur.issubset(closed_lands[ch]):
                        errors.append(f"{ctx}: closed change {ch} gained new landings {cur - closed_lands[ch]}")
                for key, exp_val in expected.items():
                    if key not in recorded:
                        errors.append(f"{ctx}: missing field '{key}' in recorded obs")
                        break
                    if recorded[key] != exp_val:
                        errors.append(
                            f"{ctx}: field '{key}' mismatch:\n"
                            f"    expected: {json.dumps(exp_val, ensure_ascii=False)}\n"
                            f"    recorded: {json.dumps(recorded[key], ensure_ascii=False)}"
                        )
                        break
                else:
                    continue
                break
    return traces, total_steps, errors


def main() -> int:
    path = Path(sys.argv[1]) if len(sys.argv) > 1 else Path(__file__).parent / "queue-v3-golden.jsonl"
    traces, total_steps, errors = verify_file(path)
    if errors:
        print(f"verify_queue_v3_golden: FAILED ({len(errors)} error(s)) in {path}:", file=sys.stderr)
        for err in errors:
            print(f"  - {err}", file=sys.stderr)
        return 1
    print(f"verify_queue_v3_golden: OK ({traces} traces, {total_steps} steps verified against content model)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
