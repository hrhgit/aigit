#!/usr/bin/env python3
"""Standalone regression & scope-evaluation tests for `aigit-agent-demo` info/exclude handling.

Uses real `git worktree` checkouts and an isolated temporary `HOME` to evaluate
cross-worktree visibility, dry-run conflict detection, partial-overwrite safety,
custom ignore/negation rules, and safe removal of `<git-common-dir>/info/exclude`.

Assertions encode REQUIRED SAFETY INVARIANTS (never hide pre-existing user content
or change its git visibility; dry-run must expose conflicts; apply must not
partially write/overwrite; safe removal must neither leak nor leave stale rules).
Expected failures against the unfixed adapter stay RED with precise diagnostics
instead of pinning dangerous behavior.
"""

import json, os, shutil, subprocess, tempfile, unittest
from pathlib import Path

ADAPTER = Path(__file__).resolve().parent / "aigit-agent-demo"
CONFIG_REL = ".demo-host/aigit-agent.json"
EXCLUDE_LINE = "/.demo-host/aigit-agent.json"
EXCLUDE_START, EXCLUDE_END = "# aigit-agent-demo start", "# aigit-agent-demo end"
CLEAN_ENV_KEYS = (
    "AIGIT_AGENT", "AIGIT_AGENT_LOG", "AIGIT_AGENT_REPLY", "AIGIT_EXE",
    "AIGIT_NO_RUNNER", "AIGIT_AGENT_BIN", "AIGIT_DEMO_DROP_ACK",
    "AIGIT_DEMO_WAKE_OUTCOME", "AIGIT_DEMO_HOST_ID", "GIT_DIR",
    "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY", "GIT_ALTERNATE_OBJECT_DIRECTORIES", "GIT_PREFIX",
)


def make_env(home: Path, extra: dict | None = None) -> dict:
    env = {k: v for k, v in os.environ.items() if k not in CLEAN_ENV_KEYS}
    env.update(
        HOME=str(home), XDG_CONFIG_HOME=str(home / ".config"),
        GIT_CONFIG_GLOBAL=str(home / ".gitconfig"), GIT_CONFIG_NOSYSTEM="1",
    )
    if extra:
        env.update(extra)
    return env


def run_cmd(args: list[str], cwd: Path, env: dict, inp: str | None = None) -> subprocess.CompletedProcess:
    return subprocess.run(
        args, cwd=str(cwd), env=env, input=inp,
        capture_output=True, text=True, encoding="utf-8", timeout=20,
    )


def git(cwd: Path, env: dict, *args: str, check: bool = True) -> subprocess.CompletedProcess:
    res = run_cmd(["git", *args], cwd, env)
    if check and res.returncode != 0:
        raise AssertionError(f"git {' '.join(args)} failed in {cwd}: {res.stderr}")
    return res


def init_repo(root: Path, env: dict, name: str = "repo") -> Path:
    repo = root / name
    (repo / "src").mkdir(parents=True)
    git(repo, env, "init", "-q", "-b", "main")
    git(repo, env, "config", "user.name", "exclude-scope-test")
    git(repo, env, "config", "user.email", "exclude-scope@example.invalid")
    (repo / "src" / "app.txt").write_text("base\n", encoding="utf-8")
    git(repo, env, "add", ".")
    git(repo, env, "commit", "-qm", "init")
    return repo


def add_worktree(repo: Path, dest: Path, branch: str, env: dict) -> Path:
    git(repo, env, "worktree", "add", "-q", "-b", branch, str(dest))
    return dest


def init_pair(root: Path, env: dict, wt_name: str = "wt-other", branch: str = "other") -> tuple[Path, Path]:
    repo = init_repo(root, env)
    return repo, add_worktree(repo, root / wt_name, branch, env)


def write_file(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")


def read_bytes(path: Path) -> bytes | None:
    return path.read_bytes() if path.is_file() else None


def read_text(path: Path) -> str:
    return path.read_text(encoding="utf-8") if path.is_file() else ""


def git_visibility(wt: Path, env: dict, rel: str = CONFIG_REL) -> dict:
    ci = git(wt, env, "check-ignore", "-v", "--", rel, check=False)
    ci_ni = git(wt, env, "check-ignore", "--no-index", "-v", "--", rel, check=False)
    return {
        "status": git(wt, env, "status", "--porcelain", "-uall", "--", rel).stdout.splitlines(),
        "untracked_visible": git(wt, env, "ls-files", "-o", "--exclude-standard", "--", rel).stdout.splitlines(),
        "tracked": git(wt, env, "ls-files", "--", rel).stdout.splitlines(),
        "check_ignore": (ci.returncode, ci.stdout.strip()),
        "check_ignore_no_index": (ci_ni.returncode, ci_ni.stdout.strip()),
    }


def make_drifted_payload(old_program: Path) -> bytes:
    hooks = ("session_start", "session_end", "turn_start", "before_model", "before_tool", "after_tool", "turn_end")
    prog = str(old_program)
    cfg = {
        "managed_by": "aigit-agent-demo", "schema_version": 1, "host": "demo", "program": prog,
        "hooks": {h: [prog, "hook", h] for h in hooks},
        "wake": {"command": [prog, "wake"], "can_wake": True, "checks_idle": True},
    }
    return (json.dumps(cfg, ensure_ascii=False, indent=2) + "\n").encode("utf-8")


class DemoExcludeScopeTests(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="demo-exclude-scope-"))
        self.home = self.tmp / "home"
        self.home.mkdir()
        self.env = make_env(self.home)

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def _call_setup(self, op: str, dirs: list[Path], cwd: Path, env: dict | None = None, program: Path = ADAPTER) -> tuple[subprocess.CompletedProcess, dict]:
        req = {
            "version": 1, "id": "demo", "op": op, "scope": "project",
            "dirs": [str(d) for d in dirs], "program": str(program),
        }
        res = run_cmd([str(program), "setup"], cwd, env or self.env, json.dumps(req))
        self.assertTrue(res.stdout.strip(), f"empty stdout for {op}: rc={res.returncode} stderr={res.stderr!r}")
        return res, json.loads(res.stdout)

    def _excl(self, repo: Path) -> Path:
        return repo / ".git" / "info" / "exclude"

    def _collect_block_conflict(
        self, label: str, repo: Path, target_dirs: list[Path], other_wt: Path,
        rel_visible: str = CONFIG_REL, env: dict | None = None,
        expect_unchanged: dict[Path, bytes | None] | None = None,
    ) -> list[str]:
        """Run plan then install and collect every violated safety invariant."""
        use_env = env or self.env
        excl = self._excl(repo)
        excl_before = read_bytes(excl)
        vis_before = git_visibility(other_wt, use_env, rel_visible)
        self.assertTrue(vis_before["untracked_visible"], f"[{label}] precondition not visible: {vis_before}")
        before_targets = (
            expect_unchanged if expect_unchanged is not None
            else {d / CONFIG_REL: read_bytes(d / CONFIG_REL) for d in target_dirs}
        )
        violations: list[str] = []

        r_p, d_p = self._call_setup("plan", target_dirs, target_dirs[0], use_env)
        if r_p.returncode == 0 or d_p.get("ok") is not False:
            violations.append(f"[{label}] plan 漏报跨工作树冲突: rc={r_p.returncode} resp={d_p}")
        if read_bytes(excl) != excl_before:
            violations.append(f"[{label}] plan 破坏只读性，修改了 info/exclude")

        r_i, d_i = self._call_setup("install", target_dirs, target_dirs[0], use_env)
        if r_i.returncode == 0 or d_i.get("ok") is not False:
            violations.append(f"[{label}] install 未拒绝冲突: rc={r_i.returncode} resp={d_i}")
        for cfg_path, old_b in before_targets.items():
            now_b = read_bytes(cfg_path)
            if now_b != old_b:
                violations.append(
                    f"[{label}] install 发生局部写入/覆盖: {cfg_path} "
                    f"before={'<absent>' if old_b is None else f'{len(old_b)}B'} "
                    f"after={'<absent>' if now_b is None else f'{len(now_b)}B'}"
                )
        if read_bytes(excl) != excl_before:
            violations.append(f"[{label}] install 修改了公共 info/exclude:\n{read_text(excl)}")
        vis_after = git_visibility(other_wt, use_env, rel_visible)
        if vis_after["untracked_visible"] != vis_before["untracked_visible"] or vis_after["status"] != vis_before["status"]:
            violations.append(
                f"[{label}] 未接入工作树 {other_wt} 的 {rel_visible} git 可见性被改变: "
                f"before(status={vis_before['status']}, ignore={vis_before['check_ignore']}) "
                f"after(status={vis_after['status']}, ignore={vis_after['check_ignore']})"
            )
        return violations

    def _check_tracked_case(self, label: str, commit_file: bool) -> list[str]:
        repo, wt_other = init_pair(self.tmp / label, self.env, branch=label)
        write_file(wt_other / CONFIG_REL, f'{{"tracked":"{label}"}}\n')
        git(wt_other, self.env, "add", CONFIG_REL)
        if commit_file:
            git(wt_other, self.env, "commit", "-qm", f"track {label}")
        excl = self._excl(repo)
        excl_before = read_bytes(excl)
        violations: list[str] = []

        r_p, d_p = self._call_setup("plan", [repo], repo)
        if r_p.returncode == 0 or d_p.get("ok") is not False:
            violations.append(f"[{label}] plan 漏报跨工作树已跟踪冲突: rc={r_p.returncode} resp={d_p}")
        if read_bytes(excl) != excl_before:
            violations.append(f"[{label}] plan 破坏只读性，修改了 info/exclude")

        r_i, d_i = self._call_setup("install", [repo], repo)
        if r_i.returncode == 0 or d_i.get("ok") is not False:
            violations.append(f"[{label}] install 未拒绝跨工作树已跟踪冲突: rc={r_i.returncode} resp={d_i}")
        if (repo / CONFIG_REL).exists():
            violations.append(f"[{label}] install 局部写入了 repo/{CONFIG_REL}")
        if read_bytes(excl) != excl_before:
            violations.append(f"[{label}] install 修改了公共 info/exclude:\n{read_text(excl)}")

        if commit_file:
            git(wt_other, self.env, "rm", "--cached", "-q", CONFIG_REL)
            action = "git rm --cached"
        else:
            git(wt_other, self.env, "reset", "-q", "HEAD", "--", CONFIG_REL)
            action = "git reset"
        vis = git_visibility(wt_other, self.env)
        if vis["untracked_visible"] != [CONFIG_REL]:
            violations.append(f"[{label}] wt_other 执行 {action} 后文件因公共 exclude 消失: {vis}")
        return violations

    def test_01_control_absent_target_readonly_plan_install_remove(self):
        """Control: absent target across all worktrees, sibling user file & custom rules stay intact."""
        repo, wt_other = init_pair(self.tmp, self.env)
        write_file(wt_other / ".demo-host" / "user-skill.md", "keep-visible\n")

        excl = self._excl(repo)
        if excl.exists():
            excl.unlink()
        r, d = self._call_setup("plan", [repo], repo)
        self.assertEqual(r.returncode, 0, d)
        self.assertTrue(d["ok"])
        self.assertFalse(excl.exists(), "plan must remain read-only and not create info/exclude")
        self.assertFalse((repo / CONFIG_REL).exists())

        custom = "# custom user rules\n*.local\n!keep.local\n"
        write_file(excl, custom)
        r, d = self._call_setup("install", [repo], repo)
        self.assertEqual(r.returncode, 0, d)
        self.assertTrue(d["ok"] and d["items"][0]["installed"] and d["items"][0]["changed"])
        self.assertEqual(git_visibility(repo, self.env)["status"], [])
        self.assertEqual(
            git_visibility(wt_other, self.env, ".demo-host/user-skill.md")["untracked_visible"],
            [".demo-host/user-skill.md"],
        )
        self.assertIn("*.local\n!keep.local\n", read_text(excl))

        r, d = self._call_setup("remove_plan", [repo], repo)
        self.assertEqual(r.returncode, 0, d)
        self.assertTrue((repo / CONFIG_REL).is_file())
        r, d = self._call_setup("remove", [repo], repo)
        self.assertEqual(r.returncode, 0, d)
        self.assertFalse((repo / CONFIG_REL).exists())
        self.assertEqual(read_text(excl), custom)
        self.assertEqual((wt_other / ".demo-host" / "user-skill.md").read_text(encoding="utf-8"), "keep-visible\n")
        self.assertEqual(list(self.home.iterdir()), [])

    def test_02_untracked_same_path_in_unconnected_worktree_both_directions(self):
        """Untracked same-path user file in an unconnected worktree (both directions) must block cleanly."""
        user_body = '{"user_secret":"do-not-hide"}\n'
        repo_a, wt_other = init_pair(self.tmp / "dir-a", self.env)
        write_file(wt_other / CONFIG_REL, user_body)
        violations = self._collect_block_conflict("main->wt_other", repo_a, [repo_a], wt_other)
        self.assertEqual((wt_other / CONFIG_REL).read_text(encoding="utf-8"), user_body)

        repo_b, wt_conn = init_pair(self.tmp / "dir-b", self.env, wt_name="wt-conn", branch="conn")
        write_file(repo_b / CONFIG_REL, user_body)
        violations.extend(self._collect_block_conflict("wt_conn->main", repo_b, [wt_conn], repo_b))
        self.assertEqual((repo_b / CONFIG_REL).read_text(encoding="utf-8"), user_body)
        if violations:
            self.fail("\n".join(violations))

    def test_03_untracked_symlink_and_directory_and_drifted_no_partial_overwrite(self):
        """Symlink or directory at target path in unconnected worktree must block without overwriting drifted config."""
        repo_a, wt_a = init_pair(self.tmp / "sym", self.env)
        ext_secret = self.tmp / "external-secret.json"
        ext_secret.write_text('{"token":"keep"}\n', encoding="utf-8")
        (wt_a / ".demo-host").mkdir()
        os.symlink(str(ext_secret), str(wt_a / CONFIG_REL))

        old_adapter = self.tmp / "old-adapter"
        shutil.copy2(ADAPTER, old_adapter)
        drifted_bytes = make_drifted_payload(old_adapter)
        (repo_a / ".demo-host").mkdir()
        (repo_a / CONFIG_REL).write_bytes(drifted_bytes)
        violations = self._collect_block_conflict(
            "symlink+drifted", repo_a, [repo_a], wt_a, expect_unchanged={repo_a / CONFIG_REL: drifted_bytes},
        )
        self.assertTrue((wt_a / CONFIG_REL).is_symlink())
        self.assertEqual(ext_secret.read_text(encoding="utf-8"), '{"token":"keep"}\n')

        repo_b, wt_b = init_pair(self.tmp / "dir-conflict", self.env)
        nested_rel = f"{CONFIG_REL}/note.txt"
        write_file(wt_b / nested_rel, "user directory content\n")
        violations.extend(self._collect_block_conflict("same-path-dir", repo_b, [repo_b], wt_b, rel_visible=nested_rel))
        if violations:
            self.fail("\n".join(violations))

    def test_04_tracked_same_path_committed_and_staged_in_unconnected_worktree(self):
        """Tracked (committed or staged) same-path file in another worktree must not get public exclude rule."""
        violations = self._check_tracked_case("committed", commit_file=True)
        violations.extend(self._check_tracked_case("staged", commit_file=False))
        if violations:
            self.fail("\n".join(violations))

    def test_05_already_ignored_exact_outside_rule_control(self):
        """Control: pre-existing exact outside rule in info/exclude is reused without adding a block."""
        repo, wt_other = init_pair(self.tmp, self.env)
        excl = self._excl(repo)
        user_excl = f"# user ignore\n{EXCLUDE_LINE}\n"
        write_file(excl, user_excl)
        write_file(wt_other / CONFIG_REL, '{"ignored":"by-user"}\n')
        self.assertEqual(git_visibility(wt_other, self.env)["untracked_visible"], [])

        for op in ("plan", "install", "remove"):
            r, d = self._call_setup(op, [repo], repo)
            self.assertEqual(r.returncode, 0, d)
            self.assertEqual(read_text(excl), user_excl)
            if op == "install":
                self.assertEqual(git_visibility(repo, self.env)["status"], [])
        self.assertEqual(git_visibility(wt_other, self.env)["untracked_visible"], [])
        self.assertEqual((wt_other / CONFIG_REL).read_text(encoding="utf-8"), '{"ignored":"by-user"}\n')

    def test_06_already_ignored_equivalent_rules_gitignore_and_global_excludes(self):
        """Files already ignored via unanchored/glob exclude, .gitignore, or global excludesFile need no block."""
        violations: list[str] = []
        cases = (
            ("unanchored-dir-exclude", "exclude", ".demo-host/\n"),
            ("glob-exclude", "exclude", "/.demo-host/*.json\n"),
            ("repo-gitignore", "gitignore", ".demo-host/aigit-agent.json\n"),
            ("global-excludesfile", "global", "/.demo-host/aigit-agent.json\n"),
        )
        for label, kind, rule in cases:
            sub, home_i = self.tmp / label, self.home / label
            home_i.mkdir()
            env_i = make_env(home_i)
            repo = init_repo(sub, env_i)
            if kind == "gitignore":
                write_file(repo / ".gitignore", rule)
                git(repo, env_i, "add", ".gitignore")
                git(repo, env_i, "commit", "-qm", "add gitignore")
            elif kind == "global":
                gexcl = home_i / "global.ignore"
                write_file(gexcl, rule)
                git(repo, env_i, "config", "--global", "core.excludesFile", str(gexcl))
            wt_other = add_worktree(repo, sub / "wt-other", "other", env_i)
            excl = self._excl(repo)
            if kind == "exclude":
                write_file(excl, rule)
            write_file(wt_other / CONFIG_REL, '{"already":"ignored"}\n')
            vis_before = git_visibility(wt_other, env_i)
            self.assertEqual(vis_before["untracked_visible"], [], f"[{label}] precondition not ignored: {vis_before}")
            excl_before = read_text(excl)

            self._call_setup("plan", [repo], repo, env_i)
            if read_text(excl) != excl_before:
                violations.append(f"[{label}] plan 修改了 info/exclude")
            r_i, d_i = self._call_setup("install", [repo], repo, env_i)
            excl_inst, vis_inst = read_text(excl), git_visibility(wt_other, env_i)
            if r_i.returncode != 0 or not d_i.get("ok"):
                violations.append(f"[{label}] install 意外失败: rc={r_i.returncode} resp={d_i}")
            if EXCLUDE_START in excl_inst or excl_inst != excl_before:
                violations.append(f"[{label}] 已被外部规则忽略但仍冗余改写 info/exclude:\n{excl_inst}")
            if vis_inst["check_ignore"] != vis_before["check_ignore"]:
                violations.append(
                    f"[{label}] check-ignore 归属被篡改: before={vis_before['check_ignore']} after={vis_inst['check_ignore']}"
                )
            self._call_setup("remove", [repo], repo, env_i)
            if EXCLUDE_START in read_text(excl) or read_text(excl) != excl_before:
                violations.append(f"[{label}] remove 后 info/exclude 仍残留冗余块或被改动:\n{read_text(excl)}")
        if violations:
            self.fail("\n".join(violations))

    def test_07_cross_branch_gitignore_mismatch_protects_visible_worktree(self):
        """main .gitignore ignores target, but another branch worktree does not and holds a visible user file."""
        repo, wt_other = init_pair(self.tmp, self.env, branch="no-gitignore")
        write_file(repo / ".gitignore", ".demo-host/aigit-agent.json\n")
        git(repo, self.env, "add", ".gitignore")
        git(repo, self.env, "commit", "-qm", "ignore on main only")

        user_body = '{"branch":"no-gitignore-keep-visible"}\n'
        write_file(wt_other / CONFIG_REL, user_body)
        vis_before = git_visibility(wt_other, self.env)
        self.assertEqual(vis_before["untracked_visible"], [CONFIG_REL])

        excl = self._excl(repo)
        excl_before = read_bytes(excl)
        violations: list[str] = []
        self._call_setup("plan", [repo], repo)
        if read_bytes(excl) != excl_before:
            violations.append("plan 修改了公共 info/exclude")
        r_i, d_i = self._call_setup("install", [repo], repo)
        if read_bytes(excl) != excl_before or EXCLUDE_START in read_text(excl):
            violations.append(f"跨分支 .gitignore 差异下向公共 info/exclude 写入了共享规则:\n{read_text(excl)}")
        vis_after = git_visibility(wt_other, self.env)
        if vis_after["untracked_visible"] != [CONFIG_REL]:
            violations.append(f"未含 .gitignore 的 wt_other 用户文件被公共 exclude 隐藏: before={vis_before} after={vis_after}")
        if (r_i.returncode != 0 or d_i.get("ok") is False) and (repo / CONFIG_REL).exists():
            violations.append("install 拒绝后仍局部写入了 repo/.demo-host/aigit-agent.json")
        self.assertEqual((wt_other / CONFIG_REL).read_text(encoding="utf-8"), user_body)
        if violations:
            self.fail("\n".join(violations))

    def test_08_custom_negation_rules_in_exclude_global_and_gitignore(self):
        """Custom negation rules (`!/.demo-host/aigit-agent.json`) must never be overridden or reordered."""
        repo_a, wt_a = init_pair(self.tmp / "neg-before", self.env)
        write_file(self._excl(repo_a), ".demo-host/*\n!/.demo-host/aigit-agent.json\n")
        write_file(wt_a / CONFIG_REL, '{"visible":"via-negation"}\n')
        violations = self._collect_block_conflict("exclude-negation", repo_a, [repo_a], wt_a)

        repo_b, wt_b = init_pair(self.tmp / "neg-after-block", self.env)
        write_file(self._excl(repo_b), f"{EXCLUDE_START}\n{EXCLUDE_LINE}\n{EXCLUDE_END}\n!/.demo-host/aigit-agent.json\n")
        write_file(wt_b / CONFIG_REL, '{"visible":"after-block-override"}\n')
        violations.extend(self._collect_block_conflict("block-reordered-past-negation", repo_b, [repo_b], wt_b))

        home_c = self.home / "neg-global"
        home_c.mkdir()
        env_c = make_env(home_c)
        repo_c, wt_c = init_pair(self.tmp / "neg-global", env_c)
        gexcl = home_c / "global.ignore"
        write_file(gexcl, ".demo-host/*\n!/.demo-host/aigit-agent.json\n")
        git(repo_c, env_c, "config", "--global", "core.excludesFile", str(gexcl))
        write_file(wt_c / CONFIG_REL, '{"visible":"via-global-negation"}\n')
        violations.extend(self._collect_block_conflict("global-negation", repo_c, [repo_c], wt_c, env=env_c))

        repo_d, wt_d = init_pair(self.tmp / "neg-gitignore", self.env)
        write_file(repo_d / ".gitignore", ".demo-host/*\n!.demo-host/aigit-agent.json\n")
        git(repo_d, self.env, "add", ".gitignore")
        git(repo_d, self.env, "commit", "-qm", "negate in gitignore")
        git(wt_d, self.env, "merge", "-q", "main")
        excl_d_before = read_bytes(self._excl(repo_d))
        r_p, d_p = self._call_setup("plan", [repo_d], repo_d)
        r_i, _ = self._call_setup("install", [repo_d], repo_d)
        repo_vis = git_visibility(repo_d, self.env)
        if r_p.returncode == 0 or (r_i.returncode == 0 and repo_vis["untracked_visible"] == [CONFIG_REL]):
            violations.append(
                f"[gitignore-negation] .gitignore 显式反忽略目标文件但未被拦截: plan_rc={r_p.returncode} "
                f"plan_ok={d_p.get('ok')} install_rc={r_i.returncode} repo_visible={repo_vis['untracked_visible']} "
                f"exclude_changed={read_bytes(self._excl(repo_d)) != excl_d_before}"
            )
        if violations:
            self.fail("\n".join(violations))

    def test_09_custom_unclosed_marker_must_not_delete_user_rules(self):
        """Malformed unclosed start marker in info/exclude must not silently swallow trailing user rules."""
        repo, _ = init_pair(self.tmp, self.env)
        excl = self._excl(repo)
        malformed = f"# header\n{EXCLUDE_START}\n{EXCLUDE_LINE}\n# user rules\n*.secret\nmy-private/\n"
        write_file(excl, malformed)
        violations: list[str] = []

        r_p, d_p = self._call_setup("plan", [repo], repo)
        if r_p.returncode == 0 or d_p.get("ok") is not False:
            violations.append(f"未闭合标记块时 plan 未报错: rc={r_p.returncode} resp={d_p}")

        r_i, _ = self._call_setup("install", [repo], repo)
        after_inst = read_text(excl)
        if "*.secret" not in after_inst or "my-private/" not in after_inst:
            violations.append(f"install 吞掉了未闭合标记后的用户规则:\n{after_inst}")
        if r_i.returncode == 0 or (repo / CONFIG_REL).exists():
            violations.append(f"未闭合标记块时 install 未拒绝或局部写入了配置: rc={r_i.returncode} exists={(repo / CONFIG_REL).exists()}")

        write_file(excl, malformed)
        self._call_setup("remove", [repo], repo)
        after_rm = read_text(excl)
        if "*.secret" not in after_rm or "my-private/" not in after_rm:
            violations.append(f"remove 吞掉了未闭合标记后的用户规则:\n{after_rm}")
        if violations:
            self.fail("\n".join(violations))

    def test_10_toctou_created_after_plan_and_absent_remove_noop(self):
        """Target absent at plan then created before install must block without partial overwrite; absent remove is noop."""
        violations: list[str] = []
        repo, wt_other = init_pair(self.tmp / "toctou", self.env)
        wt_drifted = add_worktree(repo, self.tmp / "toctou" / "wt-drifted", "drifted", self.env)
        old_adapter = self.tmp / "old-adapter-toctou"
        shutil.copy2(ADAPTER, old_adapter)
        # Produce actual ownership evidence, then simulate losing the shared exclude.
        excl = self._excl(repo)
        excl_before = excl.read_bytes()
        old, result = self._call_setup("install", [wt_drifted], repo, program=old_adapter)
        self.assertEqual(old.returncode, 0, result)
        drifted_bytes = (wt_drifted / CONFIG_REL).read_bytes()
        self.assertEqual(drifted_bytes, make_drifted_payload(old_adapter))
        excl.write_bytes(excl_before)
        r_p, d_p = self._call_setup("plan", [repo, wt_drifted], repo)
        self.assertEqual(r_p.returncode, 0, d_p)
        self.assertEqual(read_bytes(excl), excl_before)

        write_file(wt_other / CONFIG_REL, '{"created":"after-plan"}\n')
        vis_before = git_visibility(wt_other, self.env)
        self.assertEqual(vis_before["untracked_visible"], [CONFIG_REL])

        r_i, d_i = self._call_setup("install", [repo, wt_drifted], repo)
        if r_i.returncode == 0 or d_i.get("ok") is not False:
            violations.append(f"[toctou] install 未重查跨工作树新冲突: rc={r_i.returncode} resp={d_i}")
        if (repo / CONFIG_REL).exists():
            violations.append("[toctou] install 局部创建了 repo/.demo-host/aigit-agent.json")
        if read_bytes(wt_drifted / CONFIG_REL) != drifted_bytes:
            violations.append("[toctou] install 局部覆写了 wt_drifted 的原 drifted 配置")
        if read_bytes(excl) != excl_before:
            violations.append(f"[toctou] install 修改了公共 info/exclude:\n{read_text(excl)}")
        if git_visibility(wt_other, self.env)["untracked_visible"] != [CONFIG_REL]:
            violations.append(f"[toctou] wt_other 新建用户文件被隐藏: before={vis_before} after={git_visibility(wt_other, self.env)}")

        repo_b, _ = init_pair(self.tmp / "absent-rm", self.env)
        excl_b = self._excl(repo_b)
        raw_user = b"# user exclude with trailing blank line\n*.bak\n\n"
        excl_b.parent.mkdir(parents=True, exist_ok=True)
        excl_b.write_bytes(raw_user)
        r_rm, d_rm = self._call_setup("remove", [repo_b], repo_b)
        self.assertEqual(r_rm.returncode, 0, d_rm)
        self.assertFalse(d_rm["items"][0]["changed"])
        if excl_b.read_bytes() != raw_user:
            violations.append(f"[absent-remove] 未安装且无块时 remove 改写了 info/exclude: before={raw_user!r} after={excl_b.read_bytes()!r}")
        if violations:
            self.fail("\n".join(violations))

    def test_11_shared_exclude_safe_remove_and_trailing_space_worktree(self):
        """Shared exclude stays while another managed worktree remains, including paths with trailing spaces."""
        repo_a, _ = init_pair(self.tmp / "shared", self.env)
        wt_a = add_worktree(repo_a, self.tmp / "shared" / "wt-a", "wta", self.env)
        excl_a = self._excl(repo_a)
        self.assertEqual(self._call_setup("install", [repo_a, wt_a], repo_a)[0].returncode, 0)
        self.assertEqual(self._call_setup("remove", [repo_a], repo_a)[0].returncode, 0)
        self.assertIn(EXCLUDE_START, read_text(excl_a))
        self.assertEqual(git_visibility(wt_a, self.env)["status"], [])
        self.assertEqual(self._call_setup("remove", [wt_a], wt_a)[0].returncode, 0)
        self.assertNotIn(EXCLUDE_START, read_text(excl_a))

        repo_b, wt_space = init_pair(self.tmp / "space-wt", self.env, wt_name="wt space ", branch="space")
        excl_b = self._excl(repo_b)
        self.assertEqual(self._call_setup("install", [repo_b, wt_space], repo_b)[0].returncode, 0)
        self.assertEqual(git_visibility(wt_space, self.env)["status"], [])
        self.assertEqual(self._call_setup("remove", [repo_b], repo_b)[0].returncode, 0)
        vis_space = git_visibility(wt_space, self.env)
        if EXCLUDE_START not in read_text(excl_b) or vis_space["untracked_visible"]:
            self.fail(
                f"[trailing-space-wt] 仅移除 repo 后误删共享 ignore 块，导致 '{wt_space}' 的已安装配置暴露: "
                f"status={vis_space['status']} exclude={read_text(excl_b)!r}"
            )

    def test_12_safe_remove_cleans_redundant_block_and_reports_protected_file(self):
        """Remove must drop block if only tracked/externally-ignored files remain, and report if keeping for hidden file."""
        violations: list[str] = []

        repo_a, wt_a = init_pair(self.tmp / "rm-tracked", self.env)
        self.assertEqual(self._call_setup("install", [repo_a], repo_a)[0].returncode, 0)
        write_file(wt_a / CONFIG_REL, '{"tracked":"later"}\n')
        git(wt_a, self.env, "add", "-f", CONFIG_REL)
        git(wt_a, self.env, "commit", "-qm", "track later")
        self._call_setup("remove", [repo_a], repo_a)
        if EXCLUDE_START in read_text(self._excl(repo_a)):
            violations.append(f"[rm-with-tracked] 卸载后仅剩他处已跟踪同名文件，但 info/exclude 仍残留适配器块:\n{read_text(self._excl(repo_a))}")

        repo_b, wt_b = init_pair(self.tmp / "rm-ext-ignored", self.env)
        self.assertEqual(self._call_setup("install", [repo_b], repo_b)[0].returncode, 0)
        write_file(wt_b / ".gitignore", ".demo-host/aigit-agent.json\n")
        git(wt_b, self.env, "add", ".gitignore")
        git(wt_b, self.env, "commit", "-qm", "ignore in wt-other")
        write_file(wt_b / CONFIG_REL, '{"ignored":"by-gitignore"}\n')
        self._call_setup("remove", [repo_b], repo_b)
        if EXCLUDE_START in read_text(self._excl(repo_b)):
            violations.append(f"[rm-with-gitignore] 卸载后他处文件已由 .gitignore 忽略，但 info/exclude 仍残留适配器块:\n{read_text(self._excl(repo_b))}")

        repo_c, wt_c = init_pair(self.tmp / "rm-hidden", self.env)
        self.assertEqual(self._call_setup("install", [repo_c], repo_c)[0].returncode, 0)
        secret_body = '{"private":"TOP_SECRET_VALUE_999"}\n'
        write_file(wt_c / CONFIG_REL, secret_body)
        self.assertEqual(git_visibility(wt_c, self.env)["untracked_visible"], [])

        _, d_rplan = self._call_setup("remove_plan", [repo_c], repo_c)
        _, d_rm = self._call_setup("remove", [repo_c], repo_c)
        vis_c = git_visibility(wt_c, self.env)
        self.assertEqual((wt_c / CONFIG_REL).read_text(encoding="utf-8"), secret_body)
        if vis_c["untracked_visible"]:
            violations.append(f"[rm-hidden] 卸载后原被块隐藏的文件突然暴露为未跟踪: {vis_c}")
        for op_name, resp in (("remove_plan", d_rplan), ("remove", d_rm)):
            msg = resp.get("message", "") + " " + " ".join(i.get("message", "") for i in resp.get("items", []))
            if "TOP_SECRET_VALUE_999" in msg:
                violations.append(f"[rm-hidden] {op_name} 泄露了文件内容: {msg}")
            if not any(tok in msg.lower() for tok in ("wt-other", "exclude", "忽略", "保留")):
                violations.append(f"[rm-hidden] {op_name} 静默保留了共享忽略块却未说明保留原因/受保护路径: resp={resp}")
        if violations:
            self.fail("\n".join(violations))


if __name__ == "__main__":
    unittest.main()
