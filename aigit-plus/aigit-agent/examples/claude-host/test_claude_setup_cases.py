#!/usr/bin/env python3
"""Positive and negative test cases for read-only `.claude/settings*.json` verification.

Covers the five edge-case groups:
  1. Duplicate host commands in the same event (same group, split groups, alias forms)
  2. Incomplete matcher / hook `if` coverage vs valid catch-all matchers
  3. Pseudo-commands merely containing the same string vs compound/wrapped invocations
  4. Command paths containing spaces (single/double/escaped/unquoted/Windows quoting)
  5. Multiple coexisting configs (user/built-in/other hooks, `settings.local.json`,
     `disableAllHooks`, multi-workdir mixes)
"""

import json
import os
import shlex
import shutil
import sys
import tempfile
import unittest
from pathlib import Path

from test_claude_host import ADAPTER, DIR, make_env, run_cmd, tree_snapshot
from test_claude_setup import NINE_HOOKS, make_settings_with_hooks

if str(DIR) not in sys.path:
    sys.path.insert(0, str(DIR))
from claude_host.hook_command import classify_command  # noqa: E402


def write_json(path: Path, obj: dict) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(obj, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")


def copy_bundle_to(dest: Path) -> Path:
    dest.mkdir(parents=True, exist_ok=True)
    dst = dest / "aigit-agent-claude-code"
    shutil.copy2(ADAPTER, dst)
    dst.chmod(0o755)
    shutil.copytree(
        DIR / "claude_host",
        dest / "claude_host",
        ignore=shutil.ignore_patterns("__pycache__", "*.pyc"),
    )
    return dst


class ClaudeSetupEdgeCasesTests(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="claude-host-setup-cases-"))
        self.home = self.tmp / "home"
        self.home.mkdir()
        self.env = make_env(self.home)

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def _call_setup(self, adapter: Path, req: dict, cwd: Path):
        r = run_cmd([str(adapter), "setup"], cwd, self.env, json.dumps(req))
        return r, json.loads(r.stdout)

    def _req(self, op: str, dirs: list[Path], adapter: Path = ADAPTER) -> dict:
        return {
            "version": 1,
            "id": "claude-code",
            "op": op,
            "scope": "project",
            "dirs": [str(d) for d in dirs],
            "program": str(adapter),
        }

    def _assert_incomplete_residual(self, label: str, workdir: Path, adapter: Path = ADAPTER):
        before = (tree_snapshot(workdir), tree_snapshot(self.home))
        for op in ("plan", "check"):
            r, data = self._call_setup(adapter, self._req(op, [workdir], adapter), workdir)
            self.assertEqual(r.returncode, 0, f"{label}/{op}: {data}")
            self.assertTrue(data["ok"], f"{label}/{op}: {data}")
            self.assertIs(data["items"][0]["installed"], False, f"{label}/{op}: {data}")
            self.assertIs(data["items"][0]["changed"], False, f"{label}/{op}: {data}")

        r_ins, d_ins = self._call_setup(adapter, self._req("install", [workdir], adapter), workdir)
        self.assertNotEqual(r_ins.returncode, 0, f"{label}/install must fail: {d_ins}")
        self.assertFalse(d_ins["ok"], f"{label}/install: {d_ins}")
        self.assertEqual(d_ins["items"], [], f"{label}/install: {d_ins}")

        r_rp, d_rp = self._call_setup(adapter, self._req("remove_plan", [workdir], adapter), workdir)
        self.assertEqual(r_rp.returncode, 0, f"{label}/remove_plan: {d_rp}")
        self.assertIs(d_rp["items"][0]["installed"], True, f"{label}/remove_plan: {d_rp}")

        r_rem, d_rem = self._call_setup(adapter, self._req("remove", [workdir], adapter), workdir)
        self.assertNotEqual(r_rem.returncode, 0, f"{label}/remove must fail: {d_rem}")
        self.assertFalse(d_rem["ok"], f"{label}/remove: {d_rem}")
        self.assertEqual((tree_snapshot(workdir), tree_snapshot(self.home)), before, f"{label} mutated files")

    def _assert_installed_clean(self, label: str, workdir: Path, adapter: Path = ADAPTER):
        before = (tree_snapshot(workdir), tree_snapshot(self.home))
        for op in ("plan", "install", "check"):
            r, data = self._call_setup(adapter, self._req(op, [workdir], adapter), workdir)
            self.assertEqual(r.returncode, 0, f"{label}/{op}: {data}")
            self.assertTrue(data["ok"], f"{label}/{op}: {data}")
            self.assertIs(data["items"][0]["installed"], True, f"{label}/{op}: {data}")
            self.assertIs(data["items"][0]["changed"], False, f"{label}/{op}: {data}")

        r_rp, d_rp = self._call_setup(adapter, self._req("remove_plan", [workdir], adapter), workdir)
        self.assertEqual(r_rp.returncode, 0, f"{label}/remove_plan: {d_rp}")
        self.assertIs(d_rp["items"][0]["installed"], True, f"{label}/remove_plan: {d_rp}")

        r_rem, d_rem = self._call_setup(adapter, self._req("remove", [workdir], adapter), workdir)
        self.assertNotEqual(r_rem.returncode, 0, f"{label}/remove must fail: {d_rem}")
        self.assertFalse(d_rem["ok"], f"{label}/remove: {d_rem}")
        self.assertEqual((tree_snapshot(workdir), tree_snapshot(self.home)), before, f"{label} mutated files")

    # ------------------------------------------------------------------
    # 1. Duplicate host commands
    # ------------------------------------------------------------------
    def test_duplicate_host_command_rejected_while_unrelated_duplicates_allowed(self):
        prog = str(ADAPTER)
        bad_cases = [
            ("dup-same-group", {
                "hooks": {
                    **make_settings_with_hooks(prog)["hooks"],
                    "SessionStart": [{
                        "hooks": [
                            {"type": "command", "command": f"{prog} hook SessionStart"},
                            {"type": "command", "command": f"{prog} hook SessionStart"},
                        ]
                    }],
                }
            }),
            ("dup-two-groups", {
                "hooks": {
                    **make_settings_with_hooks(prog)["hooks"],
                    "PreToolUse": [
                        {"hooks": [{"type": "command", "command": f"{prog} hook PreToolUse"}]},
                        {"hooks": [{"type": "command", "command": f"{prog} hook PreToolUse"}]},
                    ],
                }
            }),
            ("dup-explicit-and-implicit-event", {
                "hooks": {
                    **make_settings_with_hooks(prog)["hooks"],
                    "Stop": [
                        {"hooks": [{"type": "command", "command": f"{prog} hook Stop"}]},
                        {"hooks": [{"type": "command", "command": f"{prog} hook"}]},
                    ],
                }
            }),
            ("dup-catchall-plus-narrow", {
                "hooks": {
                    **make_settings_with_hooks(prog)["hooks"],
                    "PreToolUse": [
                        {"hooks": [{"type": "command", "command": f"{prog} hook PreToolUse"}]},
                        {"matcher": "Bash", "hooks": [{"type": "command", "command": f"{prog} hook PreToolUse"}]},
                    ],
                }
            }),
        ]
        for label, cfg in bad_cases:
            wd = self.tmp / label
            write_json(wd / ".claude" / "settings.json", cfg)
            self._assert_incomplete_residual(label, wd)

        # Positive control: user command appears twice + built-in claude hook, ours appears once.
        wd_ok = self.tmp / "dup-unrelated-ok"
        cfg_ok = make_settings_with_hooks(prog, include_builtin=True)
        cfg_ok["hooks"]["PreToolUse"].extend([
            {"hooks": [{"type": "command", "command": "echo user-hook"}, {"type": "command", "command": "echo user-hook"}]},
            {"matcher": "Bash", "hooks": [{"type": "command", "command": "echo user-hook"}]},
        ])
        write_json(wd_ok / ".claude" / "settings.json", cfg_ok)
        self._assert_installed_clean("dup-unrelated-ok", wd_ok)

    # ------------------------------------------------------------------
    # 2. Matcher & hook `if` coverage
    # ------------------------------------------------------------------
    def test_matcher_and_if_coverage_negative_and_positive_controls(self):
        prog = str(ADAPTER)
        narrow_cases = [
            ("matcher-bash", "PreToolUse", [{"matcher": "Bash", "hooks": [{"type": "command", "command": f"{prog} hook PreToolUse"}]}]),
            ("matcher-alternation", "PostToolUse", [{"matcher": "Edit|Write", "hooks": [{"type": "command", "command": f"{prog} hook PostToolUse"}]}]),
            ("matcher-session-startup", "SessionStart", [{"matcher": "startup", "hooks": [{"type": "command", "command": f"{prog} hook SessionStart"}]}]),
            ("matcher-space", "PreToolUse", [{"matcher": " ", "hooks": [{"type": "command", "command": f"{prog} hook PreToolUse"}]}]),
            ("matcher-two-narrow-still-uncovered", "PreToolUse", [
                {"matcher": "Bash", "hooks": [{"type": "command", "command": f"{prog} hook PreToolUse"}]},
                {"matcher": "Edit|Write", "hooks": [{"type": "command", "command": f"{prog} hook PreToolUse"}]},
            ]),
            ("hook-if-restricted", "PreToolUse", [{"matcher": "*", "hooks": [{"type": "command", "command": f"{prog} hook PreToolUse", "if": "Bash(git *)"}]}]),
        ]
        for label, ev, entries in narrow_cases:
            wd = self.tmp / label
            cfg = make_settings_with_hooks(prog)
            cfg["hooks"][ev] = entries
            write_json(wd / ".claude" / "settings.json", cfg)
            self._assert_incomplete_residual(label, wd)

        # Malformed matcher / if types rejected in all ops.
        for label, entry in (
            ("matcher-int", {"matcher": 123, "hooks": [{"type": "command", "command": f"{prog} hook PreToolUse"}]}),
            ("matcher-list", {"matcher": ["Bash"], "hooks": [{"type": "command", "command": f"{prog} hook PreToolUse"}]}),
            ("if-bool", {"hooks": [{"type": "command", "command": f"{prog} hook PreToolUse", "if": True}]}),
        ):
            wd = self.tmp / label
            cfg = make_settings_with_hooks(prog)
            cfg["hooks"]["PreToolUse"] = [entry]
            write_json(wd / ".claude" / "settings.json", cfg)
            for op in ("plan", "install", "check", "remove_plan", "remove"):
                r, data = self._call_setup(ADAPTER, self._req(op, [wd]), wd)
                self.assertNotEqual(r.returncode, 0, f"{label}/{op}: {data}")
                self.assertFalse(data["ok"])

        # Positive control: omitted, "", "*", ".*", "^.*$" catch-alls + user narrow matcher + timeout/onFailure.
        wd_ok = self.tmp / "matcher-catchall-ok"
        cfg_ok = make_settings_with_hooks(prog)
        cfg_ok["hooks"]["SessionStart"] = [{"matcher": "", "hooks": [{"type": "command", "command": f"{prog} hook SessionStart"}]}]
        cfg_ok["hooks"]["PreToolUse"] = [
            {"matcher": "Bash", "hooks": [{"type": "command", "command": "my-linter", "if": "Bash(git *)"}]},
            {"matcher": "*", "hooks": [{"type": "command", "command": f"{prog} hook PreToolUse", "onFailure": "continue"}]},
        ]
        cfg_ok["hooks"]["PostToolUse"] = [{"matcher": ".*", "hooks": [{"type": "command", "command": f"{prog} hook PostToolUse"}]}]
        cfg_ok["hooks"]["Stop"] = [{"matcher": "^.*$", "hooks": [{"type": "command", "command": f"{prog} hook Stop", "timeout": 630}]}]
        write_json(wd_ok / ".claude" / "settings.json", cfg_ok)
        self._assert_installed_clean("matcher-catchall-ok", wd_ok)

    # ------------------------------------------------------------------
    # 3. Pseudo-commands only carrying the same string
    # ------------------------------------------------------------------
    def test_pseudo_commands_not_counted_as_installed_and_do_not_block_remove_or_valid_install(self):
        prog = str(ADAPTER)
        pseudo_by_event = {
            "SessionStart": f'echo "{prog} hook SessionStart"',
            "SessionEnd": f"printf '%s\\n' '{prog} hook SessionEnd'",
            "UserPromptSubmit": f"# {prog} hook UserPromptSubmit",
            "PreToolUse": f"true # don't run {prog} hook PreToolUse",
            "PostToolUse": f"FOO={prog} true",
            "PostToolUseFailure": f'AIGIT_DESC="{prog} hook PostToolUseFailure" true',
            "Stop": f"""sh -c "echo '{prog} hook Stop'" """,
            "StopFailure": f'true && echo "{prog} hook StopFailure"',
            "SubagentStop": f"{prog}-fake hook SubagentStop",
        }

        # Negative: only pseudo-commands exist -> NOT installed, install fails, remove SUCCEEDS cleanly!
        wd_only = self.tmp / "pseudo-only"
        hooks_only = {ev: [{"hooks": [{"type": "command", "command": cmd}]}] for ev, cmd in pseudo_by_event.items()}
        hooks_only["SessionStart"].append({"hooks": [{"type": "command", "command": f"echo 'unclosed {prog} hook SessionStart"}]})
        write_json(wd_only / ".claude" / "settings.json", {"hooks": hooks_only})
        before = (tree_snapshot(wd_only), tree_snapshot(self.home))

        for op in ("plan", "check"):
            r, data = self._call_setup(ADAPTER, self._req(op, [wd_only]), wd_only)
            self.assertEqual(r.returncode, 0, f"pseudo-only/{op}: {data}")
            self.assertIs(data["items"][0]["installed"], False, f"pseudo-only/{op}: {data}")
        r_ins, d_ins = self._call_setup(ADAPTER, self._req("install", [wd_only]), wd_only)
        self.assertNotEqual(r_ins.returncode, 0, f"pseudo-only/install must fail: {d_ins}")
        for op in ("remove_plan", "remove"):
            r, data = self._call_setup(ADAPTER, self._req(op, [wd_only]), wd_only)
            self.assertEqual(r.returncode, 0, f"pseudo-only/{op} must not blame pseudo commands: {data}")
            self.assertTrue(data["ok"], f"pseudo-only/{op}: {data}")
            self.assertIs(data["items"][0]["installed"], False, f"pseudo-only/{op}: {data}")
        self.assertEqual((tree_snapshot(wd_only), tree_snapshot(self.home)), before)

        # Positive: real 9 hooks coexist with all those pseudo-commands -> installed=True!
        wd_both = self.tmp / "pseudo-plus-real"
        cfg_both = make_settings_with_hooks(prog)
        for ev, cmd in pseudo_by_event.items():
            cfg_both["hooks"][ev].insert(0, {"hooks": [{"type": "command", "command": cmd}]})
        cfg_both["hooks"]["SessionStart"].append({"hooks": [{"type": "command", "command": f"echo 'unclosed {prog}"}]})
        write_json(wd_both / ".claude" / "settings.json", cfg_both)
        self._assert_installed_clean("pseudo-plus-real", wd_both)

        # Compound / wrapped / multiline / redirection / whole-quoted invocations of our actual program
        # MUST fail install AND count as residual on remove.
        wrapped_cases = [
            ("compound-and", f"{prog} hook SessionStart && echo done"),
            ("multiline-newline", f"{prog}\nhook SessionStart"),
            ("redirect-stdout", f"{prog} hook SessionStart > /dev/null"),
            ("leading-env", f"FOO=1 {prog} hook SessionStart"),
            ("chained-after-true", f"true && {prog} hook SessionStart"),
            ("semicolon-attached", f"{prog}; true"),
            ("whole-command-quoted", f'"{prog} hook SessionStart"'),
            ("trailing-comment", f"{prog} hook SessionStart # comment"),
        ]
        for label, bad_cmd in wrapped_cases:
            wd = self.tmp / f"wrapped-{label}"
            cfg = make_settings_with_hooks(prog)
            cfg["hooks"]["SessionStart"] = [{"hooks": [{"type": "command", "command": bad_cmd}]}]
            write_json(wd / ".claude" / "settings.json", cfg)
            self._assert_incomplete_residual(f"wrapped-{label}", wd)

    # ------------------------------------------------------------------
    # 4. Command paths containing spaces
    # ------------------------------------------------------------------
    def test_spaced_command_paths_quoted_escaped_unquoted_and_cross_platform(self):
        spaced_adapter = copy_bundle_to(self.tmp / "dist  bundle")
        prog = str(spaced_adapter)

        # Positive: single-quoted, double-quoted, backslash-escaped (POSIX), and omitted-event form.
        wd_ok = self.tmp / "spaced-valid"
        cfg_ok = make_settings_with_hooks(prog)
        cfg_ok["hooks"]["SessionStart"] = [{"hooks": [{"type": "command", "command": f'"{prog}" hook SessionStart'}]}]
        cfg_ok["hooks"]["Stop"] = [{"hooks": [{"type": "command", "command": f"{shlex.quote(prog)} hook"}]}]
        if os.name == "posix":
            escaped = prog.replace(" ", r"\ ")
            cfg_ok["hooks"]["PreToolUse"] = [{"hooks": [{"type": "command", "command": f"{escaped} hook PreToolUse"}]}]
        write_json(wd_ok / ".claude" / "settings.json", cfg_ok)
        self._assert_installed_clean("spaced-valid", wd_ok, spaced_adapter)

        # Negative: UNQUOTED path with spaces MUST NOT be treated as exact!
        wd_unq = self.tmp / "spaced-unquoted"
        cfg_unq = make_settings_with_hooks(prog)
        cfg_unq["hooks"]["SessionStart"] = [{"hooks": [{"type": "command", "command": f"{prog} hook SessionStart"}]}]
        write_json(wd_unq / ".claude" / "settings.json", cfg_unq)
        self._assert_incomplete_residual("spaced-unquoted", wd_unq, spaced_adapter)

        # Negative: stale/drifted quoted path with spaces.
        wd_stale = self.tmp / "spaced-stale"
        cfg_stale = make_settings_with_hooks(prog)
        cfg_stale["hooks"]["Stop"] = [{"hooks": [{"type": "command", "command": "'/old/dist bundle/aigit-agent-claude-code' hook Stop"}]}]
        write_json(wd_stale / ".claude" / "settings.json", cfg_stale)
        self._assert_incomplete_residual("spaced-stale", wd_stale, spaced_adapter)

        # POSIX `$` and `'` inside spaced path: `shlex.quote` is exact; double-quoted `$` MUST be rejected!
        if os.name == "posix":
            dollar_adapter = copy_bundle_to(self.tmp / "my $dir")
            dprog = str(dollar_adapter)
            wd_dq = self.tmp / "dollar-double-quoted"
            cfg_dq = make_settings_with_hooks(dprog)
            cfg_dq["hooks"]["SessionStart"] = [{"hooks": [{"type": "command", "command": f'"{dprog}" hook SessionStart'}]}]
            write_json(wd_dq / ".claude" / "settings.json", cfg_dq)
            self._assert_incomplete_residual("dollar-double-quoted", wd_dq, dollar_adapter)

            wd_sq = self.tmp / "dollar-single-quoted"
            write_json(wd_sq / ".claude" / "settings.json", make_settings_with_hooks(dprog))
            self._assert_installed_clean("dollar-single-quoted", wd_sq, dollar_adapter)

            apos_adapter = copy_bundle_to(self.tmp / "team's bundle")
            wd_ap = self.tmp / "apos-spaced-quoted"
            write_json(wd_ap / ".claude" / "settings.json", make_settings_with_hooks(str(apos_adapter)))
            self._assert_installed_clean("apos-spaced-quoted", wd_ap, apos_adapter)

        # Direct cross-platform check for Windows-style paths with spaces (`posix=False`).
        win_prog = r"C:\Program Files\aigit\aigit-agent-claude-code.exe"
        self.assertEqual(classify_command(f'"{win_prog}" hook SessionStart', win_prog, "SessionStart", posix=False), "exact")
        self.assertEqual(classify_command(f'"{win_prog}" hook', win_prog, "SessionStart", posix=False), "exact")
        self.assertNotEqual(classify_command(f"{win_prog} hook SessionStart", win_prog, "SessionStart", posix=False), "exact")
        self.assertEqual(classify_command(f'echo "{win_prog}" hook SessionStart', win_prog, "SessionStart", posix=False), "other")
        self.assertEqual(
            classify_command(r'"D:\Old Dir\aigit-agent-claude-code.exe" hook SessionStart', win_prog, "SessionStart", posix=False),
            "stale_program",
        )

    # ------------------------------------------------------------------
    # 5. Multiple configs coexisting
    # ------------------------------------------------------------------
    def test_coexistence_within_settings_and_with_local_settings(self):
        prog = str(ADAPTER)

        # Positive 5a: rich settings.json (user settings, built-in claude, user hooks, prompt hook,
        # unrelated events) + unrelated settings.local.json.
        wd_rich = self.tmp / "coexist-rich"
        cfg_rich = make_settings_with_hooks(prog, include_builtin=True)
        cfg_rich.update({
            "permissions": {"allow": ["Bash(git status)"]},
            "env": {"FOO": "bar"},
            "enabledPlugins": {"aigit-agent@aigit": True},
        })
        cfg_rich["hooks"]["PreToolUse"][-1]["hooks"].insert(0, {"type": "prompt", "prompt": "check safety"})
        cfg_rich["hooks"]["PostToolBatch"] = [{"hooks": [{"type": "command", "command": "aigit-agent hook claude PostToolBatch"}]}]
        cfg_rich["hooks"]["Notification"] = [{"hooks": [{"type": "command", "command": "echo notify"}]}]
        write_json(wd_rich / ".claude" / "settings.json", cfg_rich)
        write_json(wd_rich / ".claude" / "settings.local.json", {
            "permissions": {"allow": ["Bash(pytest)"]},
            "hooks": {"PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": "echo local-only"}]}]},
        })
        self._assert_installed_clean("coexist-rich", wd_rich)

        # Positive 5b: team settings.json without our hooks + settings.local.json with all 9 hooks.
        wd_local = self.tmp / "coexist-local-all"
        write_json(wd_local / ".claude" / "settings.json", {
            "enabledPlugins": {"aigit-agent@aigit": True},
            "hooks": {"SessionStart": [{"hooks": [{"type": "command", "command": "aigit-agent hook claude SessionStart"}]}]},
        })
        write_json(wd_local / ".claude" / "settings.local.json", make_settings_with_hooks(prog))
        self._assert_installed_clean("coexist-local-all", wd_local)

        # Positive 5c: clean non-overlapping split across settings.json (5 hooks) and settings.local.json (4 hooks).
        wd_split = self.tmp / "coexist-split"
        write_json(wd_split / ".claude" / "settings.json", make_settings_with_hooks(prog, hooks=NINE_HOOKS[:5]))
        write_json(wd_split / ".claude" / "settings.local.json", make_settings_with_hooks(prog, hooks=NINE_HOOKS[5:]))
        self._assert_installed_clean("coexist-split", wd_split)

        # Negative 5d: only built-in claude + another external adapter exist (NOT claude-code) -> missing & clean remove.
        wd_other = self.tmp / "coexist-other-hosts-only"
        cfg_other = make_settings_with_hooks("/opt/other/aigit-agent-other", include_builtin=True)
        write_json(wd_other / ".claude" / "settings.json", cfg_other)
        r_chk, d_chk = self._call_setup(ADAPTER, self._req("check", [wd_other]), wd_other)
        self.assertEqual(r_chk.returncode, 0, d_chk)
        self.assertIs(d_chk["items"][0]["installed"], False)
        r_ins, _ = self._call_setup(ADAPTER, self._req("install", [wd_other]), wd_other)
        self.assertNotEqual(r_ins.returncode, 0)
        r_rem, d_rem = self._call_setup(ADAPTER, self._req("remove", [wd_other]), wd_other)
        self.assertEqual(r_rem.returncode, 0, d_rem)
        self.assertTrue(d_rem["ok"] and not d_rem["items"][0]["installed"])

    def test_coexistence_conflicts_disable_all_hooks_and_multi_workdir(self):
        prog = str(ADAPTER)

        # Negative 5e: cross-file duplicate (settings.json has 9 + settings.local.json repeats PreToolUse).
        wd_xdup = self.tmp / "coexist-cross-dup"
        write_json(wd_xdup / ".claude" / "settings.json", make_settings_with_hooks(prog))
        write_json(wd_xdup / ".claude" / "settings.local.json", make_settings_with_hooks(prog, hooks=("PreToolUse",)))
        self._assert_incomplete_residual("coexist-cross-dup", wd_xdup)

        # Negative 5f: settings.json cleaned, residual hooks remain in settings.local.json.
        wd_lres = self.tmp / "coexist-local-residual"
        write_json(wd_lres / ".claude" / "settings.json", {"user": True})
        write_json(wd_lres / ".claude" / "settings.local.json", make_settings_with_hooks(prog, hooks=("Stop",)))
        self._assert_incomplete_residual("coexist-local-residual", wd_lres)

        # Negative 5g: corrupt or symlink settings.local.json alongside valid settings.json rejected in all ops.
        bad_local_dirs: list[tuple[str, Path]] = []
        wd_bad_local = self.tmp / "coexist-corrupt-local"
        write_json(wd_bad_local / ".claude" / "settings.json", make_settings_with_hooks(prog))
        (wd_bad_local / ".claude" / "settings.local.json").write_text("{corrupt", encoding="utf-8")
        bad_local_dirs.append(("corrupt-local", wd_bad_local))
        if os.name == "posix":
            wd_sym_local = self.tmp / "coexist-symlink-local"
            write_json(wd_sym_local / ".claude" / "settings.json", make_settings_with_hooks(prog))
            target = self.tmp / "real-local.json"
            target.write_text("{}\n", encoding="utf-8")
            os.symlink(str(target), str(wd_sym_local / ".claude" / "settings.local.json"))
            bad_local_dirs.append(("symlink-local", wd_sym_local))
        for label, wd in bad_local_dirs:
            for op in ("plan", "install", "check", "remove_plan", "remove"):
                r, data = self._call_setup(ADAPTER, self._req(op, [wd]), wd)
                self.assertNotEqual(r.returncode, 0, f"{label}/{op}: {data}")
                self.assertFalse(data["ok"])

        # Negative & positive 5h: disableAllHooks in settings.json / settings.local.json and local override.
        wd_dis = self.tmp / "coexist-disabled"
        cfg_dis = make_settings_with_hooks(prog)
        cfg_dis["disableAllHooks"] = True
        write_json(wd_dis / ".claude" / "settings.json", cfg_dis)
        self._assert_incomplete_residual("coexist-disabled", wd_dis)

        wd_dis_local = self.tmp / "coexist-disabled-local"
        write_json(wd_dis_local / ".claude" / "settings.json", make_settings_with_hooks(prog))
        write_json(wd_dis_local / ".claude" / "settings.local.json", {"disableAllHooks": True})
        self._assert_incomplete_residual("coexist-disabled-local", wd_dis_local)

        wd_reenabled = self.tmp / "coexist-reenabled-local"
        write_json(wd_reenabled / ".claude" / "settings.json", cfg_dis)
        write_json(wd_reenabled / ".claude" / "settings.local.json", {"disableAllHooks": False})
        self._assert_installed_clean("coexist-reenabled-local", wd_reenabled)

        # Negative 5i: multi-workdir batch where dir1 is valid and dir2 has duplicate.
        wd_ok = self.tmp / "coexist-multi-ok"
        write_json(wd_ok / ".claude" / "settings.json", make_settings_with_hooks(prog))
        r_mchk, d_mchk = self._call_setup(ADAPTER, self._req("check", [wd_ok, wd_xdup]), wd_ok)
        self.assertEqual(r_mchk.returncode, 0, d_mchk)
        self.assertEqual([i["installed"] for i in d_mchk["items"]], [True, False])
        for op in ("install", "remove"):
            r_m, d_m = self._call_setup(ADAPTER, self._req(op, [wd_ok, wd_xdup]), wd_ok)
            self.assertNotEqual(r_m.returncode, 0, f"multi/{op}: {d_m}")
            self.assertFalse(d_m["ok"])


if __name__ == "__main__":
    unittest.main()
