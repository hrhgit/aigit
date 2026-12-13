#!/usr/bin/env python3
"""Ownership evidence & exclude protection regression tests for `aigit-agent-demo`.

Covers:
  1. Recreating a worktree at the exact same path with a pre-planted byte-identical
     config: plan/install/check MUST reject without writing, remove MUST preserve it.
  2. Legacy/pre-existing byte-identical configs (current or drifted program) without
     git-dir evidence: no ownership guessing, actionable remediation hint, never
     confused with clean uninstalled state, never blocking normal remove/reinstall.
  3. Post-install tampering, symlinks (dir, config file, evidence file), and corrupt,
     copied, moved, or host-mismatched git-dir evidence.
  4. Strict zero-write guarantee for plan, check, and remove_plan.
  5. User info/exclude protection (existing lines, covering rules, unclosed markers,
     other blocks, cross-worktree visible foreign files, remove retention, symlinks).
  6. Never hands files over to aigit-disk (no aigit-generated.json or aigit.generated).
"""

import json
import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

from test_demo_host import ADAPTER, init_temp_repo, make_env, run_cmd

EVIDENCE_NAME = "aigit-agent-demo-owned.json"
CONFIG_REL = ".demo-host/aigit-agent.json"


def git_dir_of(wt: Path, env: dict) -> Path:
    out = run_cmd(["git", "--no-optional-locks", "rev-parse", "--git-dir"], wt, env).stdout.strip()
    p = Path(out)
    return p if p.is_absolute() else (wt / p).resolve()


def common_dir_of(wt: Path, env: dict) -> Path:
    out = run_cmd(["git", "--no-optional-locks", "rev-parse", "--git-common-dir"], wt, env).stdout.strip()
    p = Path(out)
    return p if p.is_absolute() else (wt / p).resolve()


def snapshot_tree(paths: list[Path]) -> dict[str, tuple[str, int, int]]:
    snap: dict[str, tuple[str, int, int]] = {}
    for root in paths:
        if not os.path.lexists(root):
            continue
        for base, dirs, files in os.walk(root, followlinks=False):
            for name in sorted(dirs + files):
                p = os.path.join(base, name)
                st = os.lstat(p)
                kind = "l" if os.path.islink(p) else ("d" if os.path.isdir(p) else "f")
                snap[p] = (kind, st.st_size, st.st_mtime_ns)
    return snap


class DemoOwnershipTests(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="demo-own-test-")).resolve()
        self.home = self.tmp / "home"
        self.home.mkdir()
        self.env = make_env(self.home)

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def _setup(self, op: str, dirs: list[Path], cwd: Path, program: Path = ADAPTER, host_id: str = "demo", extra_env: dict | None = None):
        env = dict(self.env, **(extra_env or {}))
        req = {"version": 1, "id": host_id, "op": op, "scope": "project", "dirs": [str(d) for d in dirs], "program": str(program)}
        res = run_cmd([str(ADAPTER), "setup"], cwd, env, json.dumps(req))
        return res, json.loads(res.stdout)

    def test_recreated_same_path_worktree_preplanted_identical_config_is_protected(self):
        repo, wt2 = init_temp_repo(self.tmp, self.env)
        r, data = self._setup("install", [repo, wt2], repo)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertTrue(data["ok"])

        # Evidence lives in each worktree's own git dir, never in aigit-generated.json or aigit.generated.
        repo_gd, wt2_gd = git_dir_of(repo, self.env), git_dir_of(wt2, self.env)
        self.assertTrue((repo_gd / EVIDENCE_NAME).is_file())
        self.assertTrue((wt2_gd / EVIDENCE_NAME).is_file())
        self.assertFalse((repo_gd / "aigit-generated.json").exists())
        self.assertFalse((wt2_gd / "aigit-generated.json").exists())
        gen_cfg = run_cmd(["git", "config", "--local", "--get-all", "aigit.generated"], repo, self.env).stdout.strip()
        self.assertEqual(gen_cfg, "")

        # Capture byte-identical installed config, remove wt2, recreate new worktree at exact same path.
        identical_bytes = (wt2 / CONFIG_REL).read_bytes()
        subprocess.run(["git", "worktree", "remove", "--force", str(wt2)], cwd=str(repo), env=self.env, check=True)
        subprocess.run(["git", "worktree", "add", "-q", "-b", "wt2-reborn", str(wt2)], cwd=str(repo), env=self.env, check=True)
        new_wt2_gd = git_dir_of(wt2, self.env)
        self.assertFalse((new_wt2_gd / EVIDENCE_NAME).exists())

        # User pre-plants a byte-identical config in the newly created same-path worktree.
        (wt2 / ".demo-host").mkdir()
        (wt2 / CONFIG_REL).write_bytes(identical_bytes)

        # plan, check, and install MUST all reject with zero writes (and check is NOT confused with uninstalled).
        for op in ("plan", "check", "install"):
            before = snapshot_tree([wt2, new_wt2_gd, common_dir_of(repo, self.env) / "info"])
            r, data = self._setup(op, [wt2], repo)
            self.assertNotEqual(r.returncode, 0, f"{op} must reject pre-planted identical config: {data}")
            self.assertFalse(data["ok"], f"{op} ok must be false: {data}")
            self.assertEqual(data["items"], [])
            self.assertIn(CONFIG_REL, data["message"])
            self.assertIn("aigit setup --host demo", data["message"])
            self.assertEqual((wt2 / CONFIG_REL).read_bytes(), identical_bytes)
            self.assertFalse((new_wt2_gd / EVIDENCE_NAME).exists())
            self.assertEqual(snapshot_tree([wt2, new_wt2_gd, common_dir_of(repo, self.env) / "info"]), before)

        # remove_plan and remove: remove ONLY repo's owned file, preserve wt2's pre-planted file, never block uninstall.
        before_rm_plan = snapshot_tree([repo, wt2, repo_gd, new_wt2_gd, common_dir_of(repo, self.env) / "info"])
        r, data = self._setup("remove_plan", [repo, wt2], repo)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertTrue(data["ok"])
        self.assertTrue(data["items"][0]["installed"] and data["items"][0]["changed"])
        self.assertFalse(data["items"][1]["installed"] or data["items"][1]["changed"])
        self.assertEqual(snapshot_tree([repo, wt2, repo_gd, new_wt2_gd, common_dir_of(repo, self.env) / "info"]), before_rm_plan)

        r, data = self._setup("remove", [repo, wt2], repo)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertTrue(data["ok"])
        self.assertTrue((not data["items"][0]["installed"]) and data["items"][0]["changed"])
        self.assertTrue((not data["items"][1]["installed"]) and (not data["items"][1]["changed"]))
        self.assertFalse((repo / CONFIG_REL).exists())
        self.assertFalse((repo_gd / EVIDENCE_NAME).exists())
        self.assertEqual((wt2 / CONFIG_REL).read_bytes(), identical_bytes)

        # Following the remediation hint (removing the unowned file) allows clean reinstall.
        (wt2 / CONFIG_REL).unlink()
        r, data = self._setup("install", [repo, wt2], repo)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertTrue(all(i["installed"] and i["changed"] for i in data["items"]))
        self.assertTrue((repo_gd / EVIDENCE_NAME).is_file())
        self.assertTrue((new_wt2_gd / EVIDENCE_NAME).is_file())

        # Second install is strictly idempotent: config, evidence, and info/exclude mtimes stay untouched.
        before_idem = snapshot_tree([repo / ".demo-host", wt2 / ".demo-host", repo_gd, new_wt2_gd, common_dir_of(repo, self.env) / "info"])
        r, data = self._setup("install", [repo, wt2], repo)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertTrue(all(i["installed"] and (not i["changed"]) for i in data["items"]))
        self.assertEqual(snapshot_tree([repo / ".demo-host", wt2 / ".demo-host", repo_gd, new_wt2_gd, common_dir_of(repo, self.env) / "info"]), before_idem)

    def test_legacy_unowned_distinguished_from_uninstalled_and_allows_reinstall(self):
        repo, wt2 = init_temp_repo(self.tmp, self.env)
        # Control: clean uninstalled dir returns ok=True, installed=False on check (truly uninstalled).
        r, data = self._setup("check", [repo], repo)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertTrue(data["ok"])
        self.assertFalse(data["items"][0]["installed"])

        # Simulate legacy pre-evidence installation pointing to an older adapter path in wt2.
        old_adapter = self.tmp / "legacy-aigit-agent-demo"
        shutil.copy2(ADAPTER, old_adapter)
        r, _ = self._setup("install", [repo], repo, program=old_adapter)
        self.assertEqual(r.returncode, 0)
        legacy_bytes = (repo / CONFIG_REL).read_bytes()
        (wt2 / ".demo-host").mkdir()
        (wt2 / CONFIG_REL).write_bytes(legacy_bytes)

        # No guessing on wt2: plan/install/check reject with actionable remediation, NOT confused with uninstalled.
        for op in ("plan", "check", "install"):
            r, data = self._setup(op, [wt2], wt2)
            self.assertNotEqual(r.returncode, 0, f"{op} must reject legacy unowned config")
            self.assertFalse(data["ok"])
            self.assertIn("aigit setup --host demo", data["message"])
            self.assertIn(str(wt2 / CONFIG_REL), data["message"])

        # Meanwhile remove succeeds without deleting wt2's legacy file and includes remediation hint.
        r, data = self._setup("remove", [wt2], wt2)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertFalse(data["items"][0]["changed"])
        self.assertEqual((wt2 / CONFIG_REL).read_bytes(), legacy_bytes)
        self.assertIn(str(wt2 / CONFIG_REL), data["items"][0]["message"])

        # Control: repo (which DOES have valid evidence for old_adapter) still reports drifted on check
        # and updates cleanly on install.
        r, data = self._setup("check", [repo], repo)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertTrue(data["ok"])
        self.assertFalse(data["items"][0]["installed"])
        r, data = self._setup("install", [repo], repo)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertTrue(data["items"][0]["installed"] and data["items"][0]["changed"])

        # Manual deletion of owned config (leaving stale valid evidence) must NOT block check/reinstall/remove.
        (repo / CONFIG_REL).unlink()
        r, data = self._setup("check", [repo], repo)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertTrue(data["ok"] and not data["items"][0]["installed"])
        r, data = self._setup("install", [repo], repo)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertTrue(data["items"][0]["installed"] and data["items"][0]["changed"])

        (repo / CONFIG_REL).unlink()
        r, data = self._setup("remove", [repo], repo)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertFalse((git_dir_of(repo, self.env) / EVIDENCE_NAME).exists())

    def test_tampered_config_and_symlinks_rejected_and_preserved_on_remove(self):
        repo, wt2 = init_temp_repo(self.tmp, self.env)
        r, _ = self._setup("install", [repo, wt2], repo)
        self.assertEqual(r.returncode, 0)
        repo_gd, wt2_gd = git_dir_of(repo, self.env), git_dir_of(wt2, self.env)

        # 1. Tamper installed config in repo (append whitespace / custom field).
        orig = (repo / CONFIG_REL).read_text(encoding="utf-8")
        tampered = orig + "\n"
        (repo / CONFIG_REL).write_text(tampered, encoding="utf-8")
        for op in ("plan", "check", "install"):
            before = snapshot_tree([repo, repo_gd])
            r, data = self._setup(op, [repo], repo)
            self.assertNotEqual(r.returncode, 0, f"{op} must reject tampered config")
            self.assertFalse(data["ok"])
            self.assertEqual(snapshot_tree([repo, repo_gd]), before)

        r, data = self._setup("remove_plan", [repo], repo)
        self.assertEqual(r.returncode, 0)
        self.assertFalse(data["items"][0]["installed"] or data["items"][0]["changed"])
        self.assertTrue((repo_gd / EVIDENCE_NAME).is_file())

        r, data = self._setup("remove", [repo], repo)
        self.assertEqual(r.returncode, 0)
        self.assertFalse(data["items"][0]["changed"])
        self.assertEqual((repo / CONFIG_REL).read_text(encoding="utf-8"), tampered)
        self.assertFalse((repo_gd / EVIDENCE_NAME).exists())

        # Restoring exact bytes after remove does NOT resurrect ownership.
        (repo / CONFIG_REL).write_text(orig, encoding="utf-8")
        r, data = self._setup("check", [repo], repo)
        self.assertNotEqual(r.returncode, 0)
        self.assertFalse(data["ok"])

        # 2. Replace .demo-host directory with a symlink to a real dir containing identical config.
        ext_dir = self.tmp / "external-demo-dir"
        ext_dir.mkdir()
        (ext_dir / "aigit-agent.json").write_text(orig, encoding="utf-8")
        shutil.rmtree(wt2 / ".demo-host")
        os.symlink(str(ext_dir), str(wt2 / ".demo-host"))
        for op in ("plan", "check", "install"):
            r, data = self._setup(op, [wt2], wt2)
            self.assertNotEqual(r.returncode, 0, f"{op} must reject symlink dir")
            self.assertFalse(data["ok"])
        r, data = self._setup("remove", [wt2], wt2)
        self.assertEqual(r.returncode, 0)
        self.assertFalse(data["items"][0]["changed"])
        self.assertTrue((wt2 / ".demo-host").is_symlink())
        self.assertEqual((ext_dir / "aigit-agent.json").read_text(encoding="utf-8"), orig)
        self.assertFalse((wt2_gd / EVIDENCE_NAME).exists())

    def test_corrupt_symlinked_duplicate_key_and_forged_evidence(self):
        repo, wt2 = init_temp_repo(self.tmp, self.env)
        r, _ = self._setup("install", [repo], repo)
        self.assertEqual(r.returncode, 0)
        repo_gd, wt2_gd = git_dir_of(repo, self.env), git_dir_of(wt2, self.env)
        valid_ev = (repo_gd / EVIDENCE_NAME).read_bytes()
        valid_cfg = (repo / CONFIG_REL).read_bytes()
        (wt2 / ".demo-host").mkdir()

        # A. Corrupt JSON, unknown format, and duplicate-key JSON (with and without config file).
        dup_json = valid_ev.decode("utf-8").replace('"host": "demo",', '"host": "other", "host": "demo",')
        future_fmt = valid_ev.decode("utf-8").replace('"format": 1,', '"format": 2,')
        for label, body, cfg_present in (
            ("bad-json-with-cfg", "{corrupt", True),
            ("bad-json-no-cfg", "{corrupt", False),
            ("future-format", future_fmt, True),
            ("dup-key", dup_json, True),
        ):
            if cfg_present:
                (wt2 / CONFIG_REL).write_bytes(valid_cfg)
            elif (wt2 / CONFIG_REL).exists():
                (wt2 / CONFIG_REL).unlink()
            (wt2_gd / EVIDENCE_NAME).write_text(body, encoding="utf-8")
            for op in ("plan", "check", "install"):
                before = snapshot_tree([wt2, wt2_gd])
                r, data = self._setup(op, [wt2], repo)
                self.assertNotEqual(r.returncode, 0, f"{label}/{op} must reject")
                self.assertFalse(data["ok"])
                self.assertEqual(snapshot_tree([wt2, wt2_gd]), before)
            r, data = self._setup("remove", [wt2], repo)
            self.assertEqual(r.returncode, 0)
            self.assertFalse(data["items"][0]["changed"])
            self.assertEqual((wt2_gd / EVIDENCE_NAME).read_text(encoding="utf-8"), body)

        # B. Symlinked evidence file pointing at a valid evidence JSON outside git dir.
        (wt2_gd / EVIDENCE_NAME).unlink()
        target_ev = self.tmp / "outside-ev.json"
        target_ev.write_bytes(valid_ev)
        os.symlink(str(target_ev), str(wt2_gd / EVIDENCE_NAME))
        (wt2 / CONFIG_REL).write_bytes(valid_cfg)
        for op in ("plan", "check", "install"):
            r, data = self._setup(op, [wt2], repo)
            self.assertNotEqual(r.returncode, 0, f"symlink-ev/{op} must reject")
            self.assertFalse(data["ok"])
        r, data = self._setup("remove", [wt2], repo)
        self.assertEqual(r.returncode, 0)
        self.assertTrue((wt2_gd / EVIDENCE_NAME).is_symlink())
        self.assertTrue((wt2 / CONFIG_REL).is_file())
        self.assertEqual(target_ev.read_bytes(), valid_ev)

        # C. Forged evidence whose digest matches tampered bytes instead of native_config().
        (wt2_gd / EVIDENCE_NAME).unlink()
        tampered = b'{"managed_by":"aigit-agent-demo","evil":true}\n'
        (wt2 / CONFIG_REL).write_bytes(tampered)
        import hashlib
        forged = {
            "format": 1, "managed_by": "aigit-agent-demo", "host": "demo",
            "worktree": os.path.realpath(wt2), "git_dir": os.path.realpath(wt2_gd),
            "path": CONFIG_REL, "kind": "file", "program": str(ADAPTER),
            "digest": "sha256:" + hashlib.sha256(tampered).hexdigest(),
        }
        (wt2_gd / EVIDENCE_NAME).write_text(json.dumps(forged) + "\n", encoding="utf-8")
        for op in ("plan", "check", "install"):
            r, data = self._setup(op, [wt2], repo)
            self.assertNotEqual(r.returncode, 0, f"forged/{op} must reject")
            self.assertFalse(data["ok"])
        r, data = self._setup("remove", [wt2], repo)
        self.assertEqual(r.returncode, 0)
        self.assertEqual((wt2 / CONFIG_REL).read_bytes(), tampered)

    def test_copied_moved_host_mismatched_evidence_and_non_git_dirs(self):
        repo, wt2 = init_temp_repo(self.tmp, self.env)
        r, _ = self._setup("install", [repo], repo)
        self.assertEqual(r.returncode, 0)
        repo_gd, wt2_gd = git_dir_of(repo, self.env), git_dir_of(wt2, self.env)
        valid_ev = (repo_gd / EVIDENCE_NAME).read_bytes()
        valid_cfg = (repo / CONFIG_REL).read_bytes()

        # A. Copied evidence from repo into wt2 (worktree + git_dir mismatch) with identical config.
        (wt2 / ".demo-host").mkdir()
        (wt2 / CONFIG_REL).write_bytes(valid_cfg)
        (wt2_gd / EVIDENCE_NAME).write_bytes(valid_ev)
        for op in ("plan", "check", "install"):
            before = snapshot_tree([wt2, wt2_gd])
            r, data = self._setup(op, [wt2], repo)
            self.assertNotEqual(r.returncode, 0, f"copied/{op} must reject")
            self.assertFalse(data["ok"])
            self.assertEqual(snapshot_tree([wt2, wt2_gd]), before)
        r, data = self._setup("remove", [wt2], repo)
        self.assertEqual(r.returncode, 0)
        self.assertFalse(data["items"][0]["changed"])
        self.assertEqual((wt2 / CONFIG_REL).read_bytes(), valid_cfg)
        self.assertEqual((wt2_gd / EVIDENCE_NAME).read_bytes(), valid_ev)

        # B. Worktree moved via `git worktree move`: evidence bound to old path must be rejected.
        (wt2 / CONFIG_REL).unlink()
        (wt2_gd / EVIDENCE_NAME).unlink()
        r, _ = self._setup("install", [wt2], repo)
        self.assertEqual(r.returncode, 0)
        wt2_moved = self.tmp / "wt2-moved"
        subprocess.run(["git", "worktree", "move", str(wt2), str(wt2_moved)], cwd=str(repo), env=self.env, check=True)
        for op in ("plan", "check", "install"):
            r, data = self._setup(op, [wt2_moved], repo)
            self.assertNotEqual(r.returncode, 0, f"moved/{op} must reject")
            self.assertFalse(data["ok"])
        r, data = self._setup("remove", [wt2_moved], repo)
        self.assertEqual(r.returncode, 0)
        self.assertFalse(data["items"][0]["changed"])
        self.assertTrue((wt2_moved / CONFIG_REL).is_file())

        # C. Host-id mismatch on repo (installed as `demo`, checked as `demo2`).
        r, data = self._setup("check", [repo], repo, host_id="demo2", extra_env={"AIGIT_DEMO_HOST_ID": "demo2"})
        self.assertNotEqual(r.returncode, 0)
        self.assertFalse(data["ok"])

        # D. Non-git directory and subdirectory of a repo are rejected on plan/install/check and safe on remove.
        non_git = self.tmp / "plain-dir"
        (non_git / ".demo-host").mkdir(parents=True)
        (non_git / CONFIG_REL).write_bytes(valid_cfg)
        sub_dir = repo / "src"
        for target in (non_git, sub_dir):
            for op in ("plan", "check", "install"):
                r, data = self._setup(op, [target], repo)
                self.assertNotEqual(r.returncode, 0, f"{target.name}/{op} must reject")
                self.assertFalse(data["ok"])
            r, data = self._setup("remove", [target], repo)
            self.assertEqual(r.returncode, 0)
            self.assertFalse(data["items"][0]["changed"])
        self.assertEqual((non_git / CONFIG_REL).read_bytes(), valid_cfg)

    def test_info_exclude_protects_user_rules_and_cross_worktree_files(self):
        repo, wt2 = init_temp_repo(self.tmp, self.env)
        ex_path = common_dir_of(repo, self.env) / "info" / "exclude"

        # 1. Existing user rules before/after, plus another plugin's block, survive install & remove verbatim.
        user_content = (
            "# user header\n*.log\n\n"
            "# aigit-setup start\n/.claude/settings.json\n# aigit-setup end\n"
        )
        ex_path.write_text(user_content, encoding="utf-8")
        r, _ = self._setup("install", [repo], repo)
        self.assertEqual(r.returncode, 0)
        after_ins = ex_path.read_text(encoding="utf-8")
        self.assertIn(user_content, after_ins)
        self.assertIn("# aigit-agent-demo start\n/.demo-host/aigit-agent.json\n# aigit-agent-demo end\n", after_ins)
        r, _ = self._setup("remove", [repo], repo)
        self.assertEqual(r.returncode, 0)
        self.assertEqual(ex_path.read_text(encoding="utf-8"), user_content)

        # 2. User already covers `.demo-host/` -> adapter does NOT add its block or alter exclude on remove.
        covering = "# user rule\n.demo-host/\n*.bak\n"
        ex_path.write_text(covering, encoding="utf-8")
        r, _ = self._setup("install", [repo], repo)
        self.assertEqual(r.returncode, 0)
        self.assertEqual(ex_path.read_text(encoding="utf-8"), covering)
        r, _ = self._setup("remove", [repo], repo)
        self.assertEqual(r.returncode, 0)
        self.assertEqual(ex_path.read_text(encoding="utf-8"), covering)

        # 3. Unclosed `# aigit-agent-demo start` in user exclude must NEVER swallow lines below it.
        unclosed = "# aigit-agent-demo start\n*.keep-me\n.env.local\n"
        ex_path.write_text(unclosed, encoding="utf-8")
        r, data = self._setup("install", [repo], repo)
        self.assertNotEqual(r.returncode, 0)
        self.assertFalse(data["ok"])
        self.assertFalse((repo / CONFIG_REL).exists())
        self.assertFalse((git_dir_of(repo, self.env) / EVIDENCE_NAME).exists())
        self.assertEqual(ex_path.read_text(encoding="utf-8"), unclosed)
        r, _ = self._setup("remove", [repo], repo)
        self.assertEqual(r.returncode, 0)
        self.assertEqual(ex_path.read_text(encoding="utf-8"), unclosed)

        # 4. Cross-worktree visible foreign file: wt2 has visible unowned config; installing only repo
        # must NOT silently hide wt2's visible file via shared info/exclude.
        ex_path.write_text("# clean\n", encoding="utf-8")
        (wt2 / ".demo-host").mkdir()
        (wt2 / CONFIG_REL).write_text('{"user":1}\n', encoding="utf-8")
        before_st = run_cmd(["git", "status", "--porcelain", "-uall"], wt2, self.env).stdout
        self.assertIn(CONFIG_REL, before_st)
        r, data = self._setup("install", [repo], repo)
        self.assertNotEqual(r.returncode, 0)
        self.assertFalse(data["ok"])
        self.assertFalse((repo / CONFIG_REL).exists())
        self.assertFalse((git_dir_of(repo, self.env) / EVIDENCE_NAME).exists())
        self.assertEqual(ex_path.read_text(encoding="utf-8"), "# clean\n")
        after_st = run_cmd(["git", "status", "--porcelain", "-uall"], wt2, self.env).stdout
        self.assertIn(CONFIG_REL, after_st)

        # 5. Removing an owned config while wt2 has an unowned config covered by existing demo block keeps block
        # so wt2's file isn't suddenly exposed; once wt2's file is gone, remove cleans up the block.
        ex_path.write_text("# clean\n\n# aigit-agent-demo start\n/.demo-host/aigit-agent.json\n# aigit-agent-demo end\n", encoding="utf-8")
        r, data = self._setup("install", [repo], repo)
        self.assertEqual(r.returncode, 0, data)
        self.assertTrue((repo / CONFIG_REL).exists())
        r, _ = self._setup("remove", [repo, wt2], repo)
        self.assertEqual(r.returncode, 0)
        self.assertFalse((repo / CONFIG_REL).exists())
        self.assertIn("/.demo-host/aigit-agent.json", ex_path.read_text(encoding="utf-8"))
        self.assertTrue((wt2 / CONFIG_REL).is_file())
        (wt2 / CONFIG_REL).unlink()
        r, _ = self._setup("remove", [repo, wt2], repo)
        self.assertEqual(r.returncode, 0)
        self.assertEqual(ex_path.read_text(encoding="utf-8"), "# clean\n")

        # 6. Symlinked info/exclude must never be overwritten.
        ext_ex = self.tmp / "external-exclude"
        ext_ex.write_text("# external\n", encoding="utf-8")
        ex_path.unlink()
        os.symlink(str(ext_ex), str(ex_path))
        r, data = self._setup("install", [repo], repo)
        self.assertNotEqual(r.returncode, 0)
        self.assertFalse(data["ok"])
        self.assertFalse((repo / CONFIG_REL).exists())
        self.assertFalse((git_dir_of(repo, self.env) / EVIDENCE_NAME).exists())
        self.assertTrue(ex_path.is_symlink())
        self.assertEqual(ext_ex.read_text(encoding="utf-8"), "# external\n")


if __name__ == "__main__":
    unittest.main()
