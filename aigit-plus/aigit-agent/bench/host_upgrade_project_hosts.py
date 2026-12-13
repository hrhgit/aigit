#!/usr/bin/env python3
"""Historical drill for revisions with built-in `agy` & `claude` only (see host_upgrade.md).

Runnable standalone or imported by `host_upgrade.py`. Every case runs inside a
one-shot temp dir and isolated HOME using `install/{old,new}/{bin,hosts}` + atomic
`current` symlink and offline fake `agy`/`claude` shims.
"""
from __future__ import annotations

import argparse
import json
import os
import shutil
import sys
import tempfile
from pathlib import Path
from typing import Any, Callable

sys.dont_write_bytecode = True
_BENCH_DIR = str(Path(__file__).resolve().parent)
if _BENCH_DIR not in sys.path:
    sys.path.insert(0, _BENCH_DIR)

from host_upgrade_sandbox import (
    ProjectUsageError,
    ReleaseSandbox,
    assess_rollback_readiness,
    check,
    exe_name,
    probe_bin_dir,
    resolve_hosts_dir,
    stage_release_tree,
)


def seed_user_files(repo: Path) -> dict[str, Path]:
    """Create the exact Path-2 user files before running new `aigit setup`."""
    skill = repo / ".agents/skills/my-skill/SKILL.md"
    skill.parent.mkdir(parents=True, exist_ok=True)
    skill.write_text("# my skill\n", encoding="utf-8")
    settings = repo / ".claude/settings.json"
    settings.parent.mkdir(parents=True, exist_ok=True)
    settings.write_text("{}\n", encoding="utf-8")
    custom = repo / ".agents/plugins/aigit-agent/user-custom.json"
    custom.parent.mkdir(parents=True, exist_ok=True)
    custom.write_text('{"mine":1}\n', encoding="utf-8")
    return {"skill": skill, "settings": settings, "custom": custom}


def _run_claude_landing(sb: ReleaseSandbox, wt: Path, repo: Path, text: str) -> None:
    """Drive old built-in `claude` hooks (`SessionStart`/`PostToolUse`/`Stop`) to land."""
    agent_bin = str(sb.bin_dir() / exe_name("aigit-agent"))
    target = wt / "src/a.txt"
    sb.run(
        [agent_bin, "hook", "claude", "SessionStart"],
        wt,
        inp=json.dumps(
            {"session_id": "s1", "transcript_path": "/dev/null", "cwd": str(wt), "hook_event_name": "SessionStart", "source": "startup"}
        ),
    )
    target.write_text(text, encoding="utf-8")
    sb.run(
        [agent_bin, "hook", "claude", "PostToolUse"],
        wt,
        inp=json.dumps(
            {
                "session_id": "s1",
                "transcript_path": "/dev/null",
                "cwd": str(wt),
                "hook_event_name": "PostToolUse",
                "tool_name": "Edit",
                "tool_input": {"file_path": str(target)},
                "tool_response": {"success": True},
            }
        ),
    )
    sb.run(
        [agent_bin, "hook", "claude", "Stop"],
        wt,
        inp=json.dumps(
            {"session_id": "s1", "transcript_path": "/dev/null", "cwd": str(wt), "hook_event_name": "Stop", "stop_hook_active": False, "background_tasks": []}
        ),
    )
    check(sb.git(repo, ["show", "refs/aigit/main:src/a.txt"]).strip() == text.strip(), "旧版 agent 落地未到主干")


def _check_clean_agy_direct_fail(case_dir: Path, shared_install: Path) -> list[str]:
    sb = ReleaseSandbox(case_dir / "clean_agy", shared_install, ("agy",))
    repo = sb.init_git_repo("repo")
    check(sb.aigit(repo, ["setup", "--only", "agent"]).get("ok") is True, "clean agy new setup 失败")
    chk_new = sb.aigit(repo, ["setup", "--only", "agent", "--check"])
    check(chk_new.get("ok") is True and sb.generated_list(repo) == [], f"clean agy new --check 异常：{chk_new}")
    guard = assess_rollback_readiness(sb, repo)
    check(
        guard["can_direct_switch"] is False
        and guard["can_reinstall_old_setup_after_new_remove"] is True
        and "direct_switch_unsafe_generated_gap" in guard["blockers"],
        f"clean agy 退回前审计未拦截直接切换：{guard}",
    )
    sb.switch("old")
    chk_old = sb.aigit(repo, ["setup", "--only", "agent", "--check"], expect_rc=1)
    probs = chk_old.get("problems", [])
    check(
        chk_old.get("ok") is False
        and any("aigit.generated 缺少：.agents/plugins/aigit-agent/" in p for p in probs),
        f"clean agy 直接退回旧版 --check 未报缺失：{chk_old}",
    )
    return probs


def _check_old_aligned_direct_fail(case_dir: Path, shared_install: Path) -> dict[str, Any]:
    sb = ReleaseSandbox(case_dir / "old_aligned", shared_install, ("agy", "claude"))
    repo = sb.init_git_repo("repo")
    sb.switch("old")
    check(sb.aigit(repo, ["setup", "--only", "agent"]).get("ok") is True, "old init setup 失败")
    sb.switch("new")
    pre = sb.aigit(repo, ["setup", "--only", "agent", "--check"], expect_rc=1)
    check(pre.get("ok") is False, f"升级对齐前 new --check 应失败：{pre}")
    check(sb.aigit(repo, ["setup", "--only", "agent"]).get("ok") is True, "new 对齐失败")
    check(sb.aigit(repo, ["setup", "--only", "agent", "--check"]).get("ok") is True, "new 对齐后 --check 失败")
    guard = assess_rollback_readiness(sb, repo)
    check(
        guard["can_direct_switch"] is False and bool(guard["agy_unclaimed"]) and bool(guard["claude_unclaimed"]),
        f"旧装升新后未识别无清单旧文件：{guard}",
    )
    sb.switch("old")
    chk_old = sb.aigit(repo, ["setup", "--only", "agent", "--check"], expect_rc=1)
    joined = " ".join(chk_old.get("problems", []))
    check(
        chk_old.get("ok") is False
        and ".claude/settings.json" in joined
        and ".agents/plugins/aigit-agent/" in joined,
        f"旧装升新对齐后直接退回旧版未报双宿主缺失：{chk_old}",
    )
    return {"old_aligned_direct_old_check_ok": chk_old.get("ok"), "legacy_unclaimed_detected": True}


def _check_clean_new_safe_rollback(case_dir: Path, shared_install: Path) -> dict[str, Any]:
    sb = ReleaseSandbox(case_dir / "clean_new_safe", shared_install, ("agy", "claude"))
    repo = sb.init_git_repo("repo")
    check(sb.aigit(repo, ["setup", "--only", "agent"]).get("ok") is True, "clean new setup 失败")
    wt1 = sb.connect(repo, "wt1")
    check(
        (wt1 / ".agents/plugins/aigit-agent/plugin.json").is_file()
        and (wt1 / ".claude/settings.json").is_file(),
        "wt1 未自动接入项目级宿主",
    )
    guard = assess_rollback_readiness(sb, repo)
    check(
        guard["can_direct_switch"] is False and guard["can_reinstall_old_setup_after_new_remove"] is True,
        f"干净新建多目录审计异常：{guard}",
    )
    rm_dry = sb.aigit(repo, ["setup", "--remove", "--dry-run"])
    check(rm_dry.get("ok") is True and (repo / ".agents/plugins/aigit-agent/plugin.json").is_file(), "new --remove --dry-run 不得删盘")
    rm_ok = sb.aigit(repo, ["setup", "--remove"])
    check(
        rm_ok.get("ok") is True
        and not (repo / ".agents").exists()
        and not (repo / ".claude").exists()
        and not (wt1 / ".agents").exists()
        and not (wt1 / ".claude").exists()
        and (repo / ".git/aigit").is_dir(),
        f"new --remove 未干净清理或误删中心：{rm_ok}",
    )
    sb.switch("old")
    check(sb.aigit(repo, ["setup", "--only", "agent"]).get("ok") is True, "干净安全退回后 old setup 失败")
    old_ok = sb.aigit(repo, ["setup", "--only", "agent", "--check"])
    check(old_ok.get("ok") is True and old_ok.get("problems") == [], f"安全退回后 old --check 应通过：{old_ok}")
    sb.switch("new")
    check(sb.aigit(repo, ["setup", "--only", "agent"]).get("ok") is True, "再升回 new setup 失败")
    ret_ok = sb.aigit(repo, ["setup", "--only", "agent", "--check"])
    check(ret_ok.get("ok") is True and sb.generated_list(repo) == [], f"再升回 new --check 异常：{ret_ok}")
    return {"safe_clean_rollback_old_check_ok": True, "return_new_check_ok": True}


def case_project_hosts_clean_rollback_guard(case_dir: Path, shared_install: Path) -> dict[str, Any]:
    """Clean repo (`agy`-only & `agy`+`claude`): direct-switch failure vs safe rollback."""
    agy_probs = _check_clean_agy_direct_fail(case_dir, shared_install)
    aligned = _check_old_aligned_direct_fail(case_dir, shared_install)
    safe = _check_clean_new_safe_rollback(case_dir, shared_install)
    return {"clean_agy_direct_old_check_problems": agy_probs, **aligned, **safe}


def _check_old_remove_deletes_user_claude(case_dir: Path, shared_install: Path) -> bool:
    sb = ReleaseSandbox(case_dir / "old_remove_claude", shared_install, ("agy", "claude"))
    repo = sb.init_git_repo("repo")
    files = seed_user_files(repo)
    check(sb.aigit(repo, ["setup", "--only", "agent"]).get("ok") is True, "repo2 new setup 失败")
    sb.switch("old")
    r_rm = sb.aigit(repo, ["setup", "--remove"])
    check(
        r_rm.get("ok") is True and not files["settings"].exists() and not files["custom"].exists(),
        f"未复现旧版 --remove 误删原有 .claude/settings.json 与 user-custom.json：{r_rm}",
    )
    return True


def case_project_hosts_user_files_old_risk(case_dir: Path, shared_install: Path) -> dict[str, Any]:
    """Reproduce Path-2 user-file destruction under old `f743b07c4` & non-self-healing."""
    sb = ReleaseSandbox(case_dir / "damage", shared_install, ("agy", "claude"))
    repo = sb.init_git_repo("repo")
    files = seed_user_files(repo)

    check(sb.aigit(repo, ["setup", "--only", "agent"]).get("ok") is True, "new setup 失败")
    check(
        files["skill"].is_file()
        and files["settings"].is_file()
        and files["custom"].is_file()
        and ".agents/skills/my-skill/SKILL.md" in sb.status_uall(repo)
        and sb.generated_list(repo) == [],
        "new setup 应保留全部用户文件、SKILL.md 可见且 aigit.generated 为空",
    )
    guard = assess_rollback_readiness(sb, repo)
    expected = {
        "direct_switch_unsafe_generated_gap",
        "dir_hook_active",
        "agy_unclaimed_files_at_risk",
        "claude_settings_at_risk",
        "untracked_host_tree_files_would_be_hidden",
    }
    check(
        guard["can_direct_switch"] is False
        and guard["can_reinstall_old_setup_after_new_remove"] is False
        and expected.issubset(set(guard["blockers"])),
        f"退回前审计漏报风险：{guard}",
    )
    new_agy_outdated = any("仓库内宿主插件包与当前版本不一致" in p for p in guard["new_check_problems"])
    check(guard["new_check_ok"] is True and not new_agy_outdated, f"包外文件不应引起新版检查失败：{guard['new_check_problems']}")

    sb.switch("old")
    sb.connect(repo, "wt_rb")
    excl, gen, st = sb.exclude_text(repo), sb.generated_list(repo), sb.status_uall(repo)
    check(
        ".claude/" in excl
        and ".agents/" in excl
        and st == ""
        and ".claude/settings.json" in gen
        and ".agents/plugins/aigit-agent/" in gen,
        f"未复现旧版 dir_connected 覆写风险：excl={excl!r} status={st!r} gen={gen}",
    )

    r_old = sb.aigit(repo, ["setup", "--only", "agent"])
    bdir = repo / ".git/aigit/setup/backup"
    backups = [str(p) for p in bdir.rglob("*")] if bdir.exists() else []
    check(
        r_old.get("ok") is True and not files["custom"].exists() and backups == [],
        f"未复现旧版 setup 无备份删除 user-custom.json：exists={files['custom'].exists()} backups={backups}",
    )

    # Returning to new does NOT restore deleted user-custom.json or unhide SKILL.md.
    sb.switch("new")
    check(sb.aigit(repo, ["setup", "--only", "agent"]).get("ok") is True, "升回 new setup 失败")
    new_excl = sb.exclude_text(repo)
    still_hidden = ".agents/skills/my-skill/SKILL.md" not in sb.status_uall(repo)
    check(
        not files["custom"].exists() and still_hidden and "/.agents/skills/my-skill/SKILL.md" in new_excl,
        f"升回新版后观测异常：custom={files['custom'].exists()} excl={new_excl!r}",
    )
    old_rm_deleted = _check_old_remove_deletes_user_claude(case_dir, shared_install)
    return {
        "new_agy_whole_dir_outdated_observed": new_agy_outdated,
        "old_connect_hid_skill": st == "",
        "old_connect_rewrote_generated": gen,
        "old_setup_deleted_user_custom_without_backup": True,
        "old_remove_deleted_user_claude_settings": old_rm_deleted,
        "returning_new_did_not_recover_deleted_or_unhide_skill": still_hidden,
    }


def case_project_hosts_user_files_safe_rollback(case_dir: Path, shared_install: Path) -> dict[str, Any]:
    """Safe rollback contrast preserving user files across main repo + connected worktree."""
    sb = ReleaseSandbox(case_dir / "safe_user", shared_install, ("agy", "claude"))
    repo = sb.init_git_repo("repo")
    files = seed_user_files(repo)

    check(sb.aigit(repo, ["setup", "--only", "agent"]).get("ok") is True, "new setup 失败")
    wt1 = sb.connect(repo, "wt1")
    wt_skill = wt1 / ".agents/skills/wt-skill/SKILL.md"
    wt_skill.parent.mkdir(parents=True, exist_ok=True)
    wt_skill.write_text("# wt skill\n", encoding="utf-8")
    wt_custom = wt1 / ".agents/plugins/aigit-agent/wt-custom.json"
    wt_custom.write_text('{"wt":1}\n', encoding="utf-8")
    wt_settings = wt1 / ".claude/settings.json"
    wt_settings.write_text('{"theme":"dark","enabledPlugins":{"aigit-agent@aigit":true}}\n', encoding="utf-8")
    all_user = (files["skill"], files["settings"], files["custom"], wt_skill, wt_custom, wt_settings)

    guard = assess_rollback_readiness(sb, repo)
    check(
        guard["can_direct_switch"] is False
        and guard["can_reinstall_old_setup_after_new_remove"] is False
        and len(guard["agy_unclaimed"]) == 2
        and len(guard["claude_unclaimed"]) == 2
        and len(guard["untracked_host_tree"]) == 2,
        f"多工作目录退回前审计未覆盖全部用户文件：{guard}",
    )

    rm_dry = sb.aigit(repo, ["setup", "--remove", "--dry-run"])
    check(rm_dry.get("ok") is True and (repo / ".agents/plugins/aigit-agent/plugin.json").is_file(), "new --remove --dry-run 不得删盘")
    rm_real = sb.aigit(repo, ["setup", "--remove"])
    check(rm_real.get("ok") is True and (repo / ".git/aigit").is_dir(), f"new --remove 失败：{rm_real}")
    for p in all_user:
        check(p.is_file(), f"new --remove 误删用户文件：{p}")
    check(
        not (repo / ".agents/plugins/aigit-agent/plugin.json").exists()
        and not (wt1 / ".agents/plugins/aigit-agent/plugin.json").exists()
        and json.loads(wt_settings.read_text(encoding="utf-8")).get("theme") == "dark"
        and all(p.get("name") != "setup" for p in sb.aigit(repo, ["plugin", "ls"]).get("plugins", [])),
        "new --remove 未精准卸除自有文件、破坏混写配置或残留 setup 登记",
    )

    sb.switch("old")
    wt_after = sb.connect(repo, "wt_after")
    check(
        ".agents/" not in sb.exclude_text(repo)
        and ".claude/" not in sb.exclude_text(repo)
        and sb.generated_list(repo) == []
        and ".agents/skills/my-skill/SKILL.md" in sb.status_uall(repo)
        and ".agents/skills/wt-skill/SKILL.md" in sb.status_uall(wt1),
        "安全退回后旧版 connect 不应覆写 exclude/generated 或隐藏技能文件",
    )
    ag_ins = sb.aigit(repo, ["agent", "install"])
    check(ag_ins.get("ok") is True and ag_ins.get("installed") is True, f"旧版 aigit agent install 失败：{ag_ins}")
    _run_claude_landing(sb, wt_after, repo, "a1-safe-old\n")
    check(
        (sb.home / ".claude/plugins/known_marketplaces.json").is_file() and not (sb.home / ".gemini").exists(),
        "隔离 HOME 边界校验异常",
    )

    sb.switch("new")
    check(sb.aigit(repo, ["setup", "--only", "agent"]).get("ok") is True, "升回 new setup 失败")
    for p in all_user:
        check(p.is_file(), f"升回 new 后用户文件丢失：{p}")
    check(
        ".agents/skills/my-skill/SKILL.md" in sb.status_uall(repo) and sb.generated_list(repo) == [],
        "升回 new 后 SKILL.md 应仍可见且 aigit.generated 为空",
    )
    return {
        "guard_blocked_direct_and_old_setup": True,
        "user_files_preserved_count": len(all_user),
        "old_connect_and_agent_landed_safely": True,
        "return_new_preserved_all": True,
    }


PROJECT_HOST_CASES: list[tuple[str, Callable[[Path, Path], dict[str, Any]]]] = [
    ("project_hosts_clean_rollback_guard", case_project_hosts_clean_rollback_guard),
    ("project_hosts_user_files_old_risk", case_project_hosts_user_files_old_risk),
    ("project_hosts_user_files_safe_rollback", case_project_hosts_user_files_safe_rollback),
]


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(description="Offline rollback-protection drill for built-in project-level agy & claude.")
    ap.add_argument("--old-bin-dir", required=True)
    ap.add_argument("--new-bin-dir", required=True)
    ap.add_argument("--old-hosts-dir", default=None)
    ap.add_argument("--new-hosts-dir", default=None)
    ap.add_argument("--cases", default="")
    ap.add_argument("--out", default=None)
    ap.add_argument("--json", dest="as_json", action="store_true")
    ap.add_argument("--keep-temp", action="store_true")
    args = ap.parse_args(argv)
    try:
        old_d, old_ver = probe_bin_dir(args.old_bin_dir, "old-bin-dir")
        new_d, new_ver = probe_bin_dir(args.new_bin_dir, "new-bin-dir")
        old_h = resolve_hosts_dir(args.old_hosts_dir, old_d, "old-hosts-dir")
        new_h = resolve_hosts_dir(args.new_hosts_dir, new_d, "new-hosts-dir")
        by_name = dict(PROJECT_HOST_CASES)
        wanted = (
            list(dict.fromkeys(c.strip() for c in args.cases.split(",") if c.strip()))
            if args.cases.strip()
            else list(by_name)
        )
        if bad := [c for c in wanted if c not in by_name]:
            raise ProjectUsageError(f"未知用例 {bad}，可选：{list(by_name)}")
    except ProjectUsageError as err:
        sys.stderr.write(f"host_upgrade_project_hosts: {err}\n")
        return 2

    root = Path(tempfile.mkdtemp(prefix="aigit-host-rollback-")).resolve()
    results, failures = [], []
    try:
        shared_inst = stage_release_tree(root, old_d, new_d, old_h, new_h)
        for name in wanted:
            cdir = root / name
            cdir.mkdir()
            try:
                results.append({"case": name, "ok": True, "observations": by_name[name](cdir, shared_inst)})
            except Exception as err:
                item = {"case": name, "ok": False, "error": str(err)}
                results.append(item)
                failures.append(item)
    finally:
        if args.keep_temp:
            sys.stderr.write(f"host_upgrade_project_hosts kept temp dir: {root}\n")
        else:
            shutil.rmtree(root, ignore_errors=True)

    report = {
        "ok": not failures,
        "schema_version": 1,
        "old_bin_dir": str(old_d),
        "new_bin_dir": str(new_d),
        "old_hosts_dir": str(old_h),
        "new_hosts_dir": str(new_h),
        "no_lib": os.environ.get("AIGIT_NO_LIB") == "1",
        "versions": {"old": old_ver, "new": new_ver},
        "cases": results,
        "failures": failures,
    }
    text = json.dumps(report, ensure_ascii=False, indent=2)
    if args.out:
        Path(args.out).write_text(text + "\n", encoding="utf-8")
    if args.as_json:
        print(text)
    else:
        for r in results:
            body = r.get("observations" if r["ok"] else "error")
            print(f"[{'OK  ' if r['ok'] else 'FAIL'}] {r['case']}: {json.dumps(body, ensure_ascii=False)}")
    return 0 if report["ok"] else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
