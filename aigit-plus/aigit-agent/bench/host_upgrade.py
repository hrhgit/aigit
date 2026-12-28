#!/usr/bin/env python3
"""Historical drill for revisions with built-in Claude only (see host_upgrade.md).

Compares a real old bin-dir (e.g. f743b07c4 via `git archive`) against a later historical
bin-dir in isolated temp repos using static native events, `demo`, and offline
fake `agy`/`claude` shims under a `release/install.sh` symlink layout.
"""
from __future__ import annotations

import argparse, json, os, shutil, subprocess, sys, tempfile, time
from pathlib import Path
from typing import Any, Callable

sys.dont_write_bytecode = True
_BENCH_DIR = str(Path(__file__).resolve().parent)
if _BENCH_DIR not in sys.path:
    sys.path.insert(0, _BENCH_DIR)

from host_upgrade_project_hosts import PROJECT_HOST_CASES
from host_upgrade_sandbox import ProjectUsageError, probe_bin_dir, resolve_hosts_dir, stage_release_tree

BUILTIN_HOSTS = ["claude", "codex", "agy", "dsh"]
DEFAULT_ADAPTER = Path(__file__).resolve().parent.parent / "examples" / "demo-host" / "aigit-agent-demo"
KEEP_ENV = ("LC_ALL", "LANG", "TZ", "TERM", "LD_LIBRARY_PATH", "DYLD_LIBRARY_PATH", "AIGIT_NO_LIB", "SYSTEMROOT", "COMSPEC", "PATHEXT", "WINDIR")

class UsageError(ValueError): pass
class DrillError(RuntimeError): pass

def check(cond: bool, msg: str) -> None:
    if not cond: raise DrillError(msg)

def exe(name: str) -> str:
    return f"{name}.exe" if os.name == "nt" else name

def valid_exe(path: Path, label: str) -> Path:
    p = path.resolve()
    if not (p.is_file() and os.access(p, os.X_OK)): raise UsageError(f"{label} 不存在或不可执行：{p}")
    return p

def build_sysbin(root: Path) -> Path | None:
    if os.name != "posix": return None
    sb = root / "sysbin"; sb.mkdir(exist_ok=True)
    for t in ("git", "env", "sh", "python3"):
        tgt = sys.executable if t == "python3" else shutil.which(t)
        if not tgt and t in ("git", "sh"): raise UsageError(f"缺少系统工具：{t}")
        if tgt and not (sb / t).exists(): os.symlink(tgt, sb / t)
    return sb

class Sandbox:
    def __init__(self, root: Path, old_d: Path, new_d: Path, adapter: Path) -> None:
        self.root, self.old_d, self.new_d, self.adapter = root, old_d, new_d, adapter
        self.home, self.active, self.tmp = root / "home", root / "active", root / "tmp"
        for d in (self.home, self.tmp, self.active): d.mkdir()
        (self.home / ".gitconfig").write_text("", encoding="utf-8")
        self.sysbin = build_sysbin(root)
        self.use("old")

    def use(self, aigit_k: str, setup_k: str | None = None, agent_k: str | None = None) -> None:
        pick = lambda k: self.old_d if k == "old" else self.new_d
        for n, d in (("aigit", pick(aigit_k)), ("aigit-setup", pick(setup_k or aigit_k)), ("aigit-agent", pick(agent_k or aigit_k))):
            dst, src = self.active / exe(n), d / exe(n)
            if dst.exists() or dst.is_symlink(): dst.unlink()
            try: os.symlink(src, dst)
            except OSError: shutil.copy2(src, dst)

    def env(self, extra: dict[str, str] | None = None) -> dict[str, str]:
        e = {k: os.environ[k] for k in KEEP_ENV if k in os.environ}
        base = str(self.sysbin) if self.sysbin else os.environ.get("PATH", "")
        e.update(PATH=f"{self.active}{os.pathsep}{base}", HOME=str(self.home), TMPDIR=str(self.tmp),
                 XDG_CONFIG_HOME=str(self.home / ".config"), XDG_DATA_HOME=str(self.home / ".local/share"),
                 XDG_CACHE_HOME=str(self.home / ".cache"), XDG_STATE_HOME=str(self.home / ".local/state"),
                 GIT_CONFIG_GLOBAL=str(self.home / ".gitconfig"), GIT_CONFIG_NOSYSTEM="1",
                 AIGIT_EXE=str(self.active / exe("aigit")), **(extra or {}))
        return e

    def run(self, cmd: list[str], cwd: Path, inp: str | None = None, extra: dict[str, str] | None = None,
            expect_rc: int | None = 0) -> subprocess.CompletedProcess[str]:
        r = subprocess.run(cmd, cwd=str(cwd), env=self.env(extra), input=inp,
                           capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=45)
        if expect_rc is not None:
            check(r.returncode == expect_rc, f"rc={r.returncode}!={expect_rc}: {cmd}\nout={r.stdout[:240]}\nerr={r.stderr[:240]}")
        return r

    def aigit(self, cwd: Path, args: list[str], expect_rc: int | None = 0) -> dict[str, Any]:
        r = self.run([str(self.active / exe("aigit")), "-C", str(cwd), *args, "--json"], cwd, expect_rc=expect_rc)
        try: data = json.loads(r.stdout)
        except json.JSONDecodeError as err: raise DrillError(f"非 JSON（{args}）：{err}\nout={r.stdout[:240]}") from err
        check(isinstance(data, dict), f"JSON 非对象：{args}")
        return data

    def git(self, cwd: Path, args: list[str]) -> str:
        return self.run(["git", *args], cwd).stdout.strip()

    def hook(self, host: str, event: str, wt: Path, payload: dict[str, Any], expect_rc: int | None = 0) -> subprocess.CompletedProcess[str]:
        return self.run([str(self.active / exe("aigit-agent")), "hook", host, event], wt, inp=json.dumps(payload), expect_rc=expect_rc)

    def claude(self, event: str, wt: Path, sid: str = "c1", path: str = "src/a.txt", text: str | None = None) -> subprocess.CompletedProcess[str]:
        if text is not None: (wt / path).write_text(text, encoding="utf-8")
        p: dict[str, Any] = {"session_id": sid, "transcript_path": "/dev/null", "cwd": str(wt), "hook_event_name": event}
        if event == "SessionStart": p["source"] = "startup"
        elif event in ("PreToolUse", "PostToolUse"):
            p.update(tool_name="Edit", tool_input={"file_path": str(wt / path)}, tool_response={"success": True})
        elif event == "Stop": p.update(stop_hook_active=False, background_tasks=[])
        return self.hook("claude", event, wt, p)

    def demo(self, event: str, wt: Path, sid: str = "d1", expect_rc: int | None = 0,
             extra: dict[str, str] | None = None, **kw: Any) -> subprocess.CompletedProcess[str]:
        return self.run([str(self.adapter), "hook", event], wt, inp=json.dumps({"hook": event, "session": sid, "cwd": str(wt), **kw}),
                        extra=extra, expect_rc=expect_rc)

    def demo_edit(self, wt: Path, rel: str, text: str | None = None, sid: str = "d1", expect_rc: int | None = 0) -> subprocess.CompletedProcess[str]:
        if text is not None: (wt / rel).write_text(text, encoding="utf-8")
        return self.demo("after_tool", wt, sid=sid, expect_rc=expect_rc, tool_name="edit", tool_input={"path": rel}, ok=True)

    def demo_turn(self, wt: Path, expect_rc: int | None = 0, **kw: Any) -> subprocess.CompletedProcess[str]:
        return self.demo("turn_end", wt, expect_rc=expect_rc, outcome="normal", background=False, can_continue=True, **kw)

    def versions(self, repo: Path) -> int:
        return sum(1 for e in self.aigit(repo, ["events"]).get("events", []) if isinstance(e, dict) and e.get("kind") == "version")

    def init_repo(self, name: str, mode: str = "old", wts: tuple[str, ...] = ("wt_b", "wt_d")) -> tuple[Path, list[Path]]:
        self.use(mode); repo = self.root / name; (repo / "src").mkdir(parents=True)
        for g in (["init", "-q", "-b", "main"], ["config", "user.name", "drill"], ["config", "user.email", "drill@example.invalid"]): self.git(repo, g)
        for rel, body in (("src/a.txt", "a0\n"), ("src/b.txt", "b0\n")): (repo / rel).write_text(body, encoding="utf-8")
        self.git(repo, ["add", "."]); self.git(repo, ["commit", "-qm", "init"])
        check(self.aigit(repo, ["setup", "--only", "agent"]).get("ok") is True, "init setup 失败")
        dirs = [self.root / f"{name}_{w}" for w in wts]
        for d in dirs: self.run([str(self.active / exe("aigit")), "-C", str(repo), "connect", str(d)], repo)
        return repo, dirs

def case_builtin_compat(sb: Sandbox) -> dict[str, Any]:
    h_of = lambda d: json.loads(sb.run([str(d / exe("aigit-agent")), "hosts", "--json"], sb.root).stdout).get("hosts")
    m_of = lambda d: sb.run([str(d / exe("aigit-agent")), "hosts", "--emit-matchers", "--json"], sb.root).stdout
    check(h_of(sb.old_d) == BUILTIN_HOSTS == h_of(sb.new_d) and m_of(sb.old_d) == m_of(sb.new_d), "内置宿主清单或 matchers 漂移")
    repo, [wt] = sb.init_repo("c1", "old", ("wt",))
    sb.claude("SessionStart", wt); check(sb.claude("PreToolUse", wt).stdout == "", "OLD PreToolUse 应短路")
    sb.claude("PostToolUse", wt, path="src/a.txt", text="a1-old\n")
    v1 = sb.versions(repo); check(v1 == 1, f"OLD 应发布 1 版，实得 {v1}")
    sb.aigit(wt, ["agent", "tell", "--key", "k-old", "--path", "src/b.txt", "--text", "old-note"])
    sb.use("new")
    for h, ev, pl, want in (
        ("claude", "PreToolUse", {"session_id": "c1", "transcript_path": "/dev/null", "cwd": str(wt), "hook_event_name": "PreToolUse", "tool_name": "Edit", "tool_input": {"file_path": str(wt / "src/a.txt")}}, ""),
        ("codex", "PreToolUse", {"session_id": "cx", "transcript_path": "/dev/null", "cwd": str(wt), "hook_event_name": "PreToolUse", "tool_name": "Edit", "tool_input": {"file_path": str(wt / "src/a.txt")}}, ""),
        ("agy", "PreToolUse", {"conversationId": "a1", "rootConversationId": "a1", "cwd": str(wt), "hookEventName": "PreToolUse", "toolCall": {"id": "1", "name": "edit_file", "args": {"Path": str(wt / "src/a.txt")}}}, '{"decision":"allow"}\n'),
        ("dsh", "before-tool", {"session_id": "ds", "cwd": str(wt), "hook": "before-tool", "tool_name": "edit", "tool_input": {"file_path": "src/a.txt"}}, ""),
    ):
        r = sb.hook(h, ev, wt, pl); check(r.stdout == want and r.stderr == "", f"NEW 内置 {h} 异常：{r.stdout!r} {r.stderr!r}")
    r_post = sb.claude("PostToolUse", wt, path="src/b.txt", text="b1-new\n")
    check("old-note" in json.loads(r_post.stdout)["hookSpecificOutput"]["additionalContext"], f"NEW 未带出旧附注：{r_post.stdout}")
    v2 = sb.versions(repo); check(v2 == 2, f"NEW 编辑应精确 +1 版，实得 {v2}")
    sb.claude("Stop", wt); check(sb.git(repo, ["show", "refs/aigit/main:src/b.txt"]) == "b1-new", "NEW Stop 未落主干")
    sb.use("old"); sb.claude("PostToolUse", wt, path="src/b.txt", text="b2-old-back\n")
    v3 = sb.versions(repo); check(v3 == 3, f"退回 OLD 后应精确 +1 版，实得 {v3}")
    st = sb.aigit(wt, ["agent", "status"])
    ent = next((d for d in st.get("dirs", []) if os.path.realpath(d.get("dir", "")) == os.path.realpath(wt)), {})
    check(ent.get("session") == "c1" and all(a.get("kind") != "corrupt_state" for a in st.get("alarms", [])), f"退回状态异常：{st}")
    sb.claude("Stop", wt); check(sb.git(repo, ["show", "refs/aigit/main:src/b.txt"]) == "b2-old-back", "退回 OLD 后 Stop 未落主干")
    return {"versions_seq": [v1, v2, v3], "matchers_identical": True, "old_status_clean": True}

def case_unregistered_demo(sb: Sandbox) -> dict[str, Any]:
    repo, [wt] = sb.init_repo("c2", "new", ("wt",))
    dry = sb.aigit(repo, ["setup", "--only", "agent", "--dry-run"])
    check(dry.get("ok") is True and all(s.get("id") != "extra-hosts" for s in dry.get("steps", [])), f"未登记出现 extra-hosts：{dry}")
    rej = sb.aigit(repo, ["setup", "--host", "demo", "--dry-run"], expect_rc=1)
    check(rej.get("error") == "host_not_registered" and not (repo / ".demo-host").exists(), f"未登记 --host 未拒：{rej}")
    r_new = sb.demo_edit(wt, "src/a.txt", "a1-unreg\n", expect_rc=1)
    check("未登记" in r_new.stderr and sb.versions(repo) == 0, f"NEW 未登记 demo 应拒绝且零发布：{r_new.stderr}")
    sb.use("old")
    rej_old = sb.aigit(repo, ["setup", "--host", "demo"], expect_rc=2)
    check(rej_old.get("error") == "usage", f"OLD --host 应报 usage：{rej_old}")
    r_old = sb.demo_edit(wt, "src/a.txt", expect_rc=2)
    check(sb.versions(repo) == 0 and bool(r_old.stderr.strip()), f"OLD 不支持外置应拒绝且零发布：{r_old.stderr}")
    sb.claude("SessionStart", wt); sb.claude("PostToolUse", wt, path="src/a.txt")
    v = sb.versions(repo); check(v == 1, f"保留原内置入口后应发布 1 版，实得 {v}")
    return {"new_setup_error": rej["error"], "old_setup_error": rej_old["error"], "rejected_publishes": 0, "builtin_versions": v}

def case_registered_mixed_versions(sb: Sandbox) -> dict[str, Any]:
    repo, [wt_b, wt_d] = sb.init_repo("c3", "old", ("wt_b", "wt_d"))
    sb.git(repo, ["config", "--local", "aigit-agent.host.demo.path", str(sb.adapter)])
    check(sb.aigit(repo, ["setup", "--only", "agent", "--check"]).get("ok") is True and not (repo / ".demo-host").exists(), "OLD setup 不应写 demo")
    check(sb.demo("before_tool", wt_d, extra={"AIGIT_AGENT_BIN": str(sb.root / "must-not-run")}, tool_name="edit", tool_input={"path": "src/a.txt"}).stdout == "", "demo before_tool 应短路")
    sb.demo_edit(wt_d, "src/a.txt", "a1-demo-old\n", expect_rc=2); check(sb.versions(repo) == 0, "OLD aigit-agent 拒绝 demo 时不得发布")
    sb.claude("SessionStart", wt_b); sb.claude("PostToolUse", wt_b, path="src/a.txt", text="a1-cl\n")
    v1 = sb.versions(repo); check(v1 == 1, f"OLD 内置入口应精确发布 1 版，实得 {v1}")
    sb.use("new", "new", "old")
    mix_dry = sb.aigit(repo, ["setup", "--host", "demo", "--dry-run"], expect_rc=1)
    mix_ins = sb.aigit(repo, ["setup", "--host", "demo"], expect_rc=1)
    mix_chk = sb.aigit(repo, ["setup", "--only", "agent", "--check"], expect_rc=1)
    check(mix_dry.get("error") == "host_setup_unsupported" == mix_ins.get("error") and not (repo / ".demo-host").exists() and mix_chk.get("ok") is False, f"新 setup 配旧 aigit-agent 未报 host_setup_unsupported：{mix_dry}")
    sb.use("old", "old", "new")
    check(json.loads(sb.run([str(sb.active / exe("aigit-agent")), "hosts", "--json"], repo).stdout).get("hosts") == BUILTIN_HOSTS, "登记 demo 后 hosts --json 不应混入外置")
    check(sb.aigit(repo, ["setup", "--only", "agent"]).get("ok") is True and not (repo / ".demo-host").exists(), "旧 setup 配新 aigit-agent 应保持原入口")
    sb.demo("session_start", wt_d, source="startup", wake_inbox=str(sb.root / "c3_inbox.jsonl")); sb.demo_edit(wt_d, "src/a.txt")
    failure = json.loads(sb.demo_turn(wt_d).stdout)
    check(failure.get("action") == "continue" and "--agent-on-change" in failure.get("reason", ""),
          f"旧 CLI 缺少自动发布能力，轮末应说明原因：{failure}")
    check(sb.versions(repo) == v1 and (wt_d / "src/a.txt").read_text() == "a1-demo-old\n",
          "混装不能产生版本或丢失工作目录中的修改")
    sb.use("new")
    sb.demo_edit(wt_d, "src/a.txt")
    sb.demo_edit(wt_d, "src/a.txt")
    v2 = sb.versions(repo)
    check(v2 == 2 and sb.git(repo, ["config", "--local", "--get", "aigit-agent.host.demo.path"]) == str(sb.adapter),
          f"切回新版后应恰好补发一次并保留登记：v={v2}")
    return {"new_setup_old_agent_error": mix_dry["error"], "old_cli_blocked": True,
            "versions_after_retry": [v1, v2], "registration_preserved": True}

def case_upgrade_demo_and_no_double_publish(sb: Sandbox) -> dict[str, Any]:
    repo, [wt_b, wt_d] = sb.init_repo("c4", "old", ("wt_b", "wt_d"))
    sb.claude("SessionStart", wt_b); sb.git(repo, ["config", "--local", "aigit-agent.host.demo.path", str(sb.adapter)])
    sb.use("new")
    check(sb.aigit(repo, ["setup", "--only", "agent", "--dry-run"]).get("ok") is True and not (repo / ".demo-host").exists(), "升级预演不得写盘")
    check(sb.aigit(repo, ["setup", "--only", "agent"]).get("ok") is True and (wt_d / ".demo-host/aigit-agent.json").is_file(), "升级安装缺少 demo 配置")
    ins2 = sb.aigit(repo, ["setup", "--only", "agent"])
    check(ins2.get("ok") is True and ins2.get("changed") is False and sb.aigit(repo, ["setup", "--host", "demo", "--check"])["hosts"][0].get("external") is True, f"幂等或检查异常：{ins2}")
    wt_new = sb.root / "c4_wt_new"; sb.run([str(sb.active / exe("aigit")), "-C", str(repo), "connect", str(wt_new)], repo)
    deadline = time.monotonic() + 10
    while not (wt_new / ".demo-host/aigit-agent.json").is_file():
        check(time.monotonic() < deadline, "dir_connected 未自动安装 demo"); time.sleep(0.03)
    inbox = sb.root / "c4_inbox.jsonl"
    sb.demo("session_start", wt_d, source="startup", wake_inbox=str(inbox)); sb.demo_edit(wt_d, "src/a.txt", "a1-demo\n")
    v1 = sb.versions(repo); check(v1 == 1, f"demo 编辑应发布 1 版，实得 {v1}")
    r_cl = sb.claude("PostToolUse", wt_d, sid="d1", path="src/a.txt", text="a2-rogue\n")
    r_dm = sb.demo_edit(wt_b, "src/a.txt", "a2-rogue-demo\n", sid="c1", expect_rc=1)
    check("其他宿主或版本的会话" in r_cl.stderr and "其他宿主或版本的会话" in r_dm.stderr and sb.versions(repo) == v1, "跨宿主越权触发了双重发布")
    sb.aigit(wt_d, ["agent", "tell", "--key", "t-ack", "--todo", "--text", "fix-ack"])
    sb.demo_turn(wt_d, expect_rc=1, fault="drop_ack"); v_drop = sb.versions(repo)
    check(json.loads(sb.demo_turn(wt_d).stdout).get("action") == "continue" and sb.versions(repo) == v_drop, "drop_ack 重试不应双重发布")
    sb.demo_turn(wt_d); sb.aigit(wt_d, ["agent", "tell", "--key", "t-wake", "--todo", "--text", "wake-demo"])
    rows = [json.loads(ln) for ln in inbox.read_text(encoding="utf-8").splitlines() if ln.strip()]
    check(any(r.get("id") == "demo" and "wake-demo" in r.get("text", "") and "token" not in r for r in rows) and not (sb.home / ".demo-host").exists(), f"wake 或隔离 HOME 异常：{rows}")
    return {"versions_after_demo": v1, "rogue_cross_host_publishes": 0, "drop_ack_extra_publishes": sb.versions(repo) - v_drop, "wake_delivered": True}

def case_rollback_order_and_return(sb: Sandbox) -> dict[str, Any]:
    repo, [wt_b, wt_d] = sb.init_repo("c5", "new", ("wt_b", "wt_d"))
    sb.git(repo, ["config", "--local", "aigit-agent.host.demo.path", str(sb.adapter)])
    check(sb.aigit(repo, ["setup", "--host", "demo"]).get("ok") is True, "安装 demo 失败")
    inbox = sb.root / "c5_inbox.jsonl"; sb.claude("SessionStart", wt_b)
    sb.demo("session_start", wt_d, source="startup", wake_inbox=str(inbox))
    sb.demo_edit(wt_d, "src/a.txt", "a1-demo\n"); sb.demo_turn(wt_d); v0 = sb.versions(repo)
    # 1. Premature rollback: OLD rejects demo (0 publishes) & strips binding on tell (no wake misroute); NEW demands session_start.
    sb.use("old"); sb.demo_edit(wt_d, "src/b.txt", "b1-while-old\n", expect_rc=2)
    check(sb.versions(repo) == v0, "过早退回 demo 被拒后不得发布")
    sb.aigit(wt_d, ["agent", "tell", "--key", "t-old", "--todo", "--text", "wait-rebind"]); check(not inbox.exists(), "旧 aigit-agent 不得误唤醒外置宿主")
    sb.use("new"); r_re = sb.demo_edit(wt_d, "src/b.txt", expect_rc=1)
    check("其他宿主或版本的会话" in r_re.stderr and sb.versions(repo) == v0, f"抹去 binding 后新版应拒非 session_start：{r_re.stderr}")
    sb.demo("session_start", wt_d, source="resume", wake_inbox=str(inbox))
    # 2. Safe rollback order: NEW session_end -> NEW --host demo --remove -> OLD built-ins -> return NEW.
    keep = wt_d / ".demo-host/user.txt"; keep.write_text("keep\n", encoding="utf-8"); sb.demo("session_end", wt_d)
    check(sb.aigit(repo, ["setup", "--host", "demo", "--remove", "--dry-run"]).get("ok") is True and (wt_d / ".demo-host/aigit-agent.json").is_file(), "移除预演不得删盘")
    check(sb.aigit(repo, ["setup", "--host", "demo", "--remove"]).get("ok") is True and not (wt_d / ".demo-host/aigit-agent.json").exists() and keep.read_text(encoding="utf-8") == "keep\n", "有序移除 demo 失败")
    sb.use("old"); check(sb.aigit(repo, ["setup", "--only", "agent", "--check"]).get("ok") is True, "有序退回后 OLD --check 应通过")
    sb.claude("PostToolUse", wt_b, path="src/a.txt", text="a2-old-cl\n")
    sb.claude("SessionStart", wt_d, sid="c2"); sb.claude("PostToolUse", wt_d, sid="c2", path="src/b.txt", text="b2-old-takeover\n")
    v1 = sb.versions(repo); check(v1 == v0 + 2, f"退回 OLD 后内置两目录应精确 +2 版，实得 {v1 - v0}")
    sb.use("new"); check(sb.aigit(repo, ["setup", "--host", "demo"]).get("ok") is True and (wt_d / ".demo-host/aigit-agent.json").is_file(), "再升回 NEW 重装 demo 失败")
    sb.demo("session_start", wt_d, source="startup", wake_inbox=str(inbox)); sb.demo_edit(wt_d, "src/b.txt", "b3-new-again\n")
    v2 = sb.versions(repo); check(v2 == v1 + 1, f"再升回 NEW 后 demo 应精确 +1 版，实得 {v2 - v1}")
    return {"premature_old_tell_stripped_binding": True, "user_file_kept": True, "versions_seq": [v0, v1, v2]}

ALL_CASES: list[tuple[str, Callable[[Sandbox], dict[str, Any]]]] = [
    ("builtin_compat", case_builtin_compat),
    ("unregistered_demo", case_unregistered_demo),
    ("registered_mixed_versions", case_registered_mixed_versions),
    ("upgrade_demo_and_no_double_publish", case_upgrade_demo_and_no_double_publish),
    ("rollback_order_and_return", case_rollback_order_and_return),
]
PROJECT_CASES_BY_NAME = dict(PROJECT_HOST_CASES)
ALL_CASE_NAMES = [name for name, _ in ALL_CASES] + [name for name, _ in PROJECT_HOST_CASES]


def parse_args(argv: list[str]) -> tuple[Path, Path, dict[str, dict[str, str]], Path, Path | None, Path | None, list[str], argparse.Namespace]:
    ap = argparse.ArgumentParser(description="Offline old/new host compatibility & rollback drill.")
    ap.add_argument("--old-bin-dir"); ap.add_argument("--new-bin-dir")
    ap.add_argument("--old-hosts-dir", default=None); ap.add_argument("--new-hosts-dir", default=None)
    ap.add_argument("--adapter", default=str(DEFAULT_ADAPTER)); ap.add_argument("--cases", default="")
    ap.add_argument("--out", default=None); ap.add_argument("--json", dest="as_json", action="store_true")
    ap.add_argument("--keep-temp", action="store_true"); ap.add_argument("pos", nargs="*")
    args = ap.parse_args(argv)
    if args.pos and (args.old_bin_dir or args.new_bin_dir): raise UsageError("请只用 --old-bin-dir/--new-bin-dir 或位置参数其一")
    old_raw = args.old_bin_dir or (args.pos[0] if len(args.pos) == 2 else None)
    new_raw = args.new_bin_dir or (args.pos[1] if len(args.pos) == 2 else None)
    if not (old_raw and new_raw) or (args.pos and len(args.pos) != 2): raise UsageError("需提供旧/新两组 bin-dir")
    try:
        old_d, old_ver = probe_bin_dir(old_raw, "old-bin-dir")
        new_d, new_ver = probe_bin_dir(new_raw, "new-bin-dir")
    except ProjectUsageError as err:
        raise UsageError(str(err)) from err
    adapter = valid_exe(Path(args.adapter), "adapter")
    wanted = list(dict.fromkeys(c.strip() for c in args.cases.split(",") if c.strip())) if args.cases.strip() else list(ALL_CASE_NAMES)
    if bad := [c for c in wanted if c not in ALL_CASE_NAMES]: raise UsageError(f"未知用例 {bad}，可选：{ALL_CASE_NAMES}")
    old_h = new_h = None
    if any(c in PROJECT_CASES_BY_NAME for c in wanted):
        try:
            old_h = resolve_hosts_dir(args.old_hosts_dir, old_d, "old-hosts-dir")
            new_h = resolve_hosts_dir(args.new_hosts_dir, new_d, "new-hosts-dir")
        except ProjectUsageError as err:
            raise UsageError(str(err)) from err
    return old_d, new_d, {"old": old_ver, "new": new_ver}, adapter, old_h, new_h, wanted, args


def main(argv: list[str]) -> int:
    try: old_d, new_d, versions, adapter, old_h, new_h, wanted, args = parse_args(argv)
    except UsageError as err: sys.stderr.write(f"host_upgrade: {err}\n"); return 2
    base_by_name = dict(ALL_CASES)
    root = Path(tempfile.mkdtemp(prefix="aigit-host-upgrade-")).resolve()
    results, failures = [], []
    try:
        shared_inst = stage_release_tree(root, old_d, new_d, old_h, new_h) if (old_h and new_h) else None
        for name in wanted:
            case_dir = root / name; case_dir.mkdir()
            try:
                if name in PROJECT_CASES_BY_NAME:
                    assert shared_inst is not None
                    obs = PROJECT_CASES_BY_NAME[name](case_dir, shared_inst)
                else:
                    obs = base_by_name[name](Sandbox(case_dir, old_d, new_d, adapter))
                results.append({"case": name, "ok": True, "observations": obs})
            except Exception as err:
                item = {"case": name, "ok": False, "error": str(err)}; results.append(item); failures.append(item)
    finally:
        if args.keep_temp: sys.stderr.write(f"host_upgrade kept temp dir: {root}\n")
        else: shutil.rmtree(root, ignore_errors=True)
    report: dict[str, Any] = {
        "ok": not failures, "schema_version": 1, "old_bin_dir": str(old_d), "new_bin_dir": str(new_d),
        "adapter": str(adapter), "no_lib": os.environ.get("AIGIT_NO_LIB") == "1",
        "versions": versions, "cases": results, "failures": failures,
    }
    if old_h and new_h:
        report["old_hosts_dir"], report["new_hosts_dir"] = str(old_h), str(new_h)
    text = json.dumps(report, ensure_ascii=False, indent=2)
    if args.out: Path(args.out).write_text(text + "\n", encoding="utf-8")
    if args.as_json: print(text)
    else:
        for r in results: print(f"[{'OK  ' if r['ok'] else 'FAIL'}] {r['case']}: {json.dumps(r.get('observations' if r['ok'] else 'error'), ensure_ascii=False)}")
    return 0 if report["ok"] else 1

if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
