#!/usr/bin/env python3
"""Read-only `.claude/settings.json` verification and standalone distribution tests
for `aigit-agent-claude-code setup`.

Verifies zero file writes and honest reporting across missing, partial/drifted,
unknown/corrupt, installed (with built-in coexistence), and manually removed states.
"""

import json
import os
import shlex
import shutil
import stat
import tempfile
import unittest
from pathlib import Path

from test_claude_host import ADAPTER, DIR, make_env, run_cmd, tree_snapshot

NINE_HOOKS = (
    "SessionStart", "SessionEnd", "UserPromptSubmit", "PreToolUse",
    "PostToolUse", "PostToolUseFailure", "Stop", "StopFailure", "SubagentStop",
)


def make_settings_with_hooks(program: str, hooks: tuple[str, ...] = NINE_HOOKS, include_builtin: bool = False) -> dict:
    cmd_prog = shlex.quote(program) if " " in program else program
    hook_map: dict[str, list[dict]] = {}
    for ev in hooks:
        entries = [{"hooks": [{"type": "command", "command": f"{cmd_prog} hook {ev}"}]}]
        if include_builtin:
            entries.insert(0, {"hooks": [{"type": "command", "command": f"aigit-agent hook claude {ev}"}]})
        hook_map[ev] = entries
    return {"user": True, "hooks": hook_map}


class ClaudeSetupReadOnlyTests(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="claude-host-setup-"))
        self.home = self.tmp / "home"
        self.repo = self.tmp / "repo"
        self.wt2 = self.tmp / "wt2"
        self.home.mkdir()
        self.repo.mkdir()
        self.wt2.mkdir()
        self.env = make_env(self.home)

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def _call_setup(self, adapter: Path, req: dict, cwd: Path | None = None):
        r = run_cmd([str(adapter), "setup"], cwd or self.repo, self.env, json.dumps(req))
        return r, json.loads(r.stdout)

    def _base(self, adapter: Path = ADAPTER, dirs: list[str] | None = None) -> dict:
        return {
            "version": 1,
            "id": "claude-code",
            "scope": "project",
            "dirs": dirs if dirs is not None else [str(self.repo), str(self.wt2)],
            "program": str(adapter),
        }

    def test_missing_config_never_lies_installed_and_writes_zero_files(self):
        # repo has user settings + built-in claude hook only; wt2 has no .claude at all.
        (self.repo / ".claude").mkdir()
        (self.repo / ".claude" / "settings.json").write_text(json.dumps({
            "user": True,
            "hooks": {"SessionStart": [{"hooks": [{"type": "command", "command": "aigit-agent hook claude SessionStart"}]}]},
        }) + "\n", encoding="utf-8")
        before = (tree_snapshot(self.repo), tree_snapshot(self.wt2), tree_snapshot(self.home))

        # plan & check: ok=True, installed=False, changed=False, clear manual hint.
        for op in ("plan", "check"):
            r, data = self._call_setup(ADAPTER, {**self._base(), "op": op})
            self.assertEqual(r.returncode, 0, f"{op}: {data}")
            self.assertTrue(data["ok"])
            self.assertEqual(data["scopes"], ["project"])
            self.assertEqual(data["wake"], {"can_wake": False, "checks_idle": False})
            self.assertNotIn("affects", data)
            for item in data["items"]:
                self.assertIs(item["installed"], False, op)
                self.assertIs(item["changed"], False, op)
                self.assertIn(".claude/settings.json", item["message"])

        # install MUST fail rather than falsely reporting installed=True!
        r_ins, d_ins = self._call_setup(ADAPTER, {**self._base(), "op": "install"})
        self.assertNotEqual(r_ins.returncode, 0, f"missing config install must fail: {d_ins}")
        self.assertFalse(d_ins["ok"])
        self.assertEqual(d_ins["items"], [])
        self.assertIn("SessionStart", d_ins["message"])

        # remove_plan & remove succeed cleanly when no claude-code hooks exist.
        for op in ("remove_plan", "remove"):
            r_rem, d_rem = self._call_setup(ADAPTER, {**self._base(), "op": op})
            self.assertEqual(r_rem.returncode, 0, f"{op}: {d_rem}")
            self.assertTrue(d_rem["ok"])
            self.assertTrue(all((not i["installed"]) and (not i["changed"]) for i in d_rem["items"]))

        self.assertEqual((tree_snapshot(self.repo), tree_snapshot(self.wt2), tree_snapshot(self.home)), before)

    def test_installed_config_verifies_nine_hooks_refuses_false_remove_and_coexists(self):
        # Put exact 9 hooks alongside built-in claude & user config in both dirs.
        for d in (self.repo, self.wt2):
            (d / ".claude").mkdir()
            cfg = make_settings_with_hooks(str(ADAPTER), include_builtin=True)
            (d / ".claude" / "settings.json").write_text(json.dumps(cfg, indent=2) + "\n", encoding="utf-8")
        before = (tree_snapshot(self.repo), tree_snapshot(self.wt2), tree_snapshot(self.home))

        for op in ("plan", "install", "check"):
            r, data = self._call_setup(ADAPTER, {**self._base(), "op": op})
            self.assertEqual(r.returncode, 0, f"{op}: {data}")
            self.assertTrue(data["ok"])
            self.assertTrue(all(i["installed"] and (not i["changed"]) for i in data["items"]), f"{op}: {data}")

        # remove_plan reports installed=True; remove MUST fail while hooks still exist!
        r_rp, d_rp = self._call_setup(ADAPTER, {**self._base(), "op": "remove_plan"})
        self.assertEqual(r_rp.returncode, 0, d_rp)
        self.assertTrue(all(i["installed"] and (not i["changed"]) for i in d_rp["items"]))

        r_rem, d_rem = self._call_setup(ADAPTER, {**self._base(), "op": "remove"})
        self.assertNotEqual(r_rem.returncode, 0, f"remove must fail while hooks exist: {d_rem}")
        self.assertFalse(d_rem["ok"])
        self.assertEqual(d_rem["items"], [])
        self.assertIn(".claude/settings.json", d_rem["message"])

        self.assertEqual((tree_snapshot(self.repo), tree_snapshot(self.wt2), tree_snapshot(self.home)), before)

        # Manual uninstall: remove only claude-code hooks, keep user keys & built-in hooks.
        for d in (self.repo, self.wt2):
            cfg = {"user": True, "hooks": {"SessionStart": [{"hooks": [{"type": "command", "command": "aigit-agent hook claude SessionStart"}]}]}}
            (d / ".claude" / "settings.json").write_text(json.dumps(cfg, indent=2) + "\n", encoding="utf-8")
        r_rem2, d_rem2 = self._call_setup(ADAPTER, {**self._base(), "op": "remove"})
        self.assertEqual(r_rem2.returncode, 0, d_rem2)
        self.assertTrue(all((not i["installed"]) and (not i["changed"]) for i in d_rem2["items"]))

    def test_incomplete_drifted_and_extra_hooks_rejected_on_install_and_remove(self):
        cases = [
            ("partial-3-of-9", make_settings_with_hooks(str(ADAPTER), hooks=("SessionStart", "Stop", "SessionEnd"))),
            ("drifted-path", make_settings_with_hooks("/old/bin/aigit-agent-claude-code")),
            ("wrong-hook-arg", {
                "hooks": {
                    **make_settings_with_hooks(str(ADAPTER))["hooks"],
                    "SessionStart": [{"hooks": [{"type": "command", "command": f"{ADAPTER} hook Stop"}]}],
                }
            }),
            ("unsupported-extra-hook", {
                "hooks": {
                    **make_settings_with_hooks(str(ADAPTER))["hooks"],
                    "PostToolBatch": [{"hooks": [{"type": "command", "command": f"{ADAPTER} hook PostToolBatch"}]}],
                }
            }),
        ]
        for label, cfg in cases:
            d = self.tmp / f"case-{label}"
            (d / ".claude").mkdir(parents=True)
            (d / ".claude" / "settings.json").write_text(json.dumps(cfg) + "\n", encoding="utf-8")
            base = self._base(dirs=[str(d)])

            r_chk, d_chk = self._call_setup(ADAPTER, {**base, "op": "check"}, d)
            self.assertEqual(r_chk.returncode, 0, f"{label}: {d_chk}")
            self.assertIs(d_chk["items"][0]["installed"], False, f"{label}: {d_chk}")

            r_ins, d_ins = self._call_setup(ADAPTER, {**base, "op": "install"}, d)
            self.assertNotEqual(r_ins.returncode, 0, f"{label} install must fail: {d_ins}")
            self.assertFalse(d_ins["ok"])

            r_rp, d_rp = self._call_setup(ADAPTER, {**base, "op": "remove_plan"}, d)
            self.assertEqual(r_rp.returncode, 0, f"{label}: {d_rp}")
            self.assertIs(d_rp["items"][0]["installed"], True, f"{label} still has residual hooks: {d_rp}")

            r_rem, d_rem = self._call_setup(ADAPTER, {**base, "op": "remove"}, d)
            self.assertNotEqual(r_rem.returncode, 0, f"{label} remove must fail while hooks remain: {d_rem}")
            self.assertFalse(d_rem["ok"])

    def test_unknown_corrupt_or_symlink_config_rejected_in_all_ops(self):
        bad_dirs: list[tuple[str, Path]] = []
        for label, raw in (
            ("invalid-json", "{bad json"),
            ("dup-key", '{"hooks":{},"hooks":{}}'),
            ("nan-value", '{"x":NaN,"hooks":{}}'),
            ("non-object-hooks", '{"hooks":[]}'),
            ("malformed-event-list", '{"hooks":{"SessionStart":"bad"}}'),
        ):
            d = self.tmp / f"bad-{label}"
            (d / ".claude").mkdir(parents=True)
            (d / ".claude" / "settings.json").write_text(raw, encoding="utf-8")
            bad_dirs.append((label, d))

        if os.name == "posix":
            d_sym = self.tmp / "bad-symlink"
            (d_sym / ".claude").mkdir(parents=True)
            target = self.tmp / "real-settings.json"
            target.write_text("{}\n", encoding="utf-8")
            os.symlink(str(target), str(d_sym / ".claude" / "settings.json"))
            bad_dirs.append(("symlink", d_sym))

        for label, d in bad_dirs:
            for op in ("plan", "install", "check", "remove_plan", "remove"):
                r, data = self._call_setup(ADAPTER, {**self._base(dirs=[str(d)]), "op": op}, d)
                self.assertNotEqual(r.returncode, 0, f"{label}/{op} must fail: {data}")
                self.assertFalse(data["ok"])
                self.assertEqual(data["items"], [])

    def test_rejects_global_builtin_version_and_supports_isolated_bundle_copy_with_spaces(self):
        for bad in (
            {**self._base(), "op": "plan", "scope": "global"},
            {**self._base(), "op": "plan", "id": "claude"},
            {**self._base(), "op": "plan", "id": "demo"},
            {**self._base(), "op": "plan", "version": 2},
            {**self._base(), "op": "plan", "version": True},
            {**self._base(dirs=[str(self.tmp / "missing-dir")]), "op": "install"},
        ):
            rb, db = self._call_setup(ADAPTER, bad)
            self.assertNotEqual(rb.returncode, 0, f"expected reject for {bad}")
            self.assertFalse(db["ok"])
            self.assertEqual(db["scopes"], ["project"])
            self.assertEqual(db["wake"], {"can_wake": False, "checks_idle": False})

        # Standalone distribution into a directory whose path contains a space!
        dist = self.tmp / "dist bundle"
        dist.mkdir()
        shutil.copy2(ADAPTER, dist / "aigit-agent-claude-code")
        (dist / "aigit-agent-claude-code").chmod(0o755)
        pkg_src = DIR / "claude_host"
        if pkg_src.is_dir():
            shutil.copytree(pkg_src, dist / "claude_host")
        copied = dist / "aigit-agent-claude-code"

        d = self.tmp / "spaced-wt"
        (d / ".claude").mkdir(parents=True)
        cfg = make_settings_with_hooks(str(copied))
        (d / ".claude" / "settings.json").write_text(json.dumps(cfg) + "\n", encoding="utf-8")

        r, data = self._call_setup(copied, {**self._base(adapter=copied, dirs=[str(d)]), "op": "check"}, d)
        self.assertEqual(r.returncode, 0, f"{r.stdout} {r.stderr}")
        self.assertTrue(data["ok"] and data["items"][0]["installed"])


if __name__ == "__main__":
    unittest.main()
