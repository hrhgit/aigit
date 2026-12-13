#!/usr/bin/env python3
"""Cross-version workdir upgrade & rollback acceptance drill for aigit.

Runs real old (`cbad39adb`) and current (`HEAD`) aigit binaries against isolated
temporary repositories and isolated HOME directories in both Git modes (`lib` and
`no_lib`). Never modifies the workspace repository, user HOME, or global config.
"""
from __future__ import annotations

import argparse, json, os, platform, subprocess, sys, tempfile
from dataclasses import dataclass
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Callable

ALL_MODES = ("lib", "no_lib")
INIT_LINES = "1\n2\n3\n4\n5\n6\n7\n8\n9\n"


def check(cond: bool, msg: str) -> None:
    if not cond:
        raise AssertionError(msg)


def run_cmd(cmd: list[str], cwd: Path, env: dict[str, str]) -> tuple[int, str, str]:
    p = subprocess.run(cmd, cwd=str(cwd), env=env, text=True, encoding="utf-8",
                       errors="replace", stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    return p.returncode, p.stdout, p.stderr


@dataclass(frozen=True)
class Ctx:
    root: Path
    old_bin: Path
    new_bin: Path
    mode: str
    env: dict[str, str]

    def git(self, cwd: Path, args: list[str], extra: dict[str, str] | None = None) -> str:
        rc, out, err = run_cmd(["git", *args], cwd, dict(self.env, **(extra or {})))
        check(rc == 0, f"git {args} failed (rc={rc}): {err.strip()} {out.strip()}")
        return out.strip()

    def aigit(self, bin_path: Path, cwd: Path, args: list[str], extra: dict[str, str] | None = None,
              expect_rc: int | None = 0, as_json: bool = True) -> Any:
        cmd = [str(bin_path), *args, *(["--json"] if as_json else [])]
        rc, out, err = run_cmd(cmd, cwd, dict(self.env, AIGIT_EXE=str(bin_path), **(extra or {})))
        if expect_rc is not None:
            check(rc == expect_rc, f"{bin_path.name} {args} rc={rc} != {expect_rc}\nout={out}\nerr={err}")
        return json.loads(out) if as_json and out.strip() else out

    def old(self, cwd: Path, args: list[str], extra: dict[str, str] | None = None,
            expect_rc: int | None = 0) -> Any:
        return self.aigit(self.old_bin, cwd, args, extra, expect_rc)

    def new(self, cwd: Path, args: list[str], extra: dict[str, str] | None = None,
            expect_rc: int | None = 0, as_json: bool = True) -> Any:
        return self.aigit(self.new_bin, cwd, args, extra, expect_rc, as_json)

    def gitdir(self, cwd: Path) -> Path: return Path(self.git(cwd, ["rev-parse", "--absolute-git-dir"]))
    def head(self, cwd: Path) -> str: return self.git(cwd, ["rev-parse", "HEAD"])
    def show_line(self, cwd: Path, spec: str, line_no: int = 1) -> str:
        return self.git(cwd, ["show", spec]).splitlines()[line_no - 1]

    def commit_file(self, wd: Path, rel: str, text: str, msg: str,
                    extra: dict[str, str] | None = None) -> None:
        (wd / rel).write_text(text, encoding="utf-8")
        self.git(wd, ["add", rel], extra)
        self.git(wd, ["commit", "-qm", msg], extra)

    def write_and_land(self, bin_path: Path, wd: Path, rel: str, text: str, publish: bool = False) -> None:
        (wd / rel).write_text(text, encoding="utf-8")
        if publish:
            self.aigit(bin_path, wd, ["publish"])
        self.aigit(bin_path, wd, ["land"])

    def assert_verdict(self, wd: Path, want: str) -> dict[str, Any]:
        st = self.new(wd, ["status", "--no-plugins"])
        detail = st.get("unfinished_write_detail") or {}
        check(detail.get("verdict") == want, f"expected verdict={want!r}: {st}")
        return detail

    def assert_main(self, repo: Path, expected: dict[str, str]) -> None:
        for fname, want in expected.items():
            got = self.show_line(repo, f"refs/aigit/main:{fname}")
            check(got == want, f"refs/aigit/main:{fname} expected {want!r}, got {got!r}")


def parse_args(argv: list[str]) -> argparse.Namespace:
    ap = argparse.ArgumentParser(description="Workdir upgrade & rollback drill for aigit.")
    ap.add_argument("old_bin", help="Absolute path to old baseline aigit binary.")
    ap.add_argument("new_bin", help="Absolute path to current candidate aigit binary.")
    ap.add_argument("--modes", default="lib,no_lib")
    ap.add_argument("--cases", default="")
    ap.add_argument("--out", default=None)
    ap.add_argument("--compact", action="store_true")
    return ap.parse_args(argv)


def validate_binary(path_str: str, label: str) -> Path:
    p = Path(path_str)
    if not os.path.isabs(path_str) or not p.is_file() or not os.access(p, os.X_OK):
        raise ValueError(f"{label} binary must be an executable absolute path: {path_str!r}")
    return p


def parse_modes(raw: str) -> list[str]:
    modes = list(dict.fromkeys(m.strip() for m in raw.split(",") if m.strip()))
    if not modes or any(m not in ALL_MODES for m in modes):
        raise ValueError(f"--modes must be non-empty subset of {ALL_MODES}, got {raw!r}")
    return modes


def make_base_env(root: Path, mode: str) -> dict[str, str]:
    home, tmp, cfg = root / "home", root / "tmp", root / "gitconfig"
    home.mkdir(parents=True, exist_ok=True)
    tmp.mkdir(parents=True, exist_ok=True)
    cfg.write_text("", encoding="utf-8")
    env = {
        "PATH": os.environ.get("PATH", ""), "HOME": str(home),
        "XDG_CONFIG_HOME": str(home / ".config"), "TMPDIR": str(tmp),
        "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": str(cfg),
        "LC_ALL": "C", "AIGIT_NO_RUNNER": "1",
        **({"AIGIT_NO_LIB": "1"} if mode == "no_lib" else {}),
        **{k: os.environ[k] for k in ("SYSTEMROOT", "COMSPEC", "PATHEXT") if k in os.environ},
    }
    return env


def set_line(path: Path, line_no: int, text: str) -> None:
    lines = path.read_text(encoding="utf-8").splitlines()
    lines[line_no - 1] = text
    path.write_text("\n".join(lines) + "\n", encoding="utf-8")


def init_repo(ctx: Ctx, name: str, init_bin: Path, follow: bool = False) -> tuple[Path, Path, Path]:
    repo = ctx.root / name
    repo.mkdir(parents=True)
    extra = {"AIGIT_EXE": str(init_bin)}
    ctx.git(repo, ["init", "-q", "--object-format=sha1", "-b", "main"], extra)
    ctx.git(repo, ["config", "user.name", "drill"], extra)
    ctx.git(repo, ["config", "user.email", "drill@example.invalid"], extra)
    ctx.commit_file(repo, "f.txt", INIT_LINES, "init", extra)
    ctx.aigit(init_bin, repo, ["init"])
    ctx.git(repo, ["config", "aigit.follow", "true" if follow else "false"])
    a, b = ctx.root / f"{name}_a", ctx.root / f"{name}_b"
    for w in (a, b):
        ctx.aigit(init_bin, repo, ["connect", str(w)])
    return repo, a, b


def peer_land_f(ctx: Ctx, bin_path: Path, peer: Path, val: str) -> str:
    set_line(peer / "f.txt", 1, val)
    data = ctx.aigit(bin_path, peer, ["land"])
    check((data or {}).get("entry", {}).get("state") == "landed", f"peer land failed: {data}")
    return ctx.git(peer, ["rev-parse", "refs/aigit/main"])


def setup_old_crash(ctx: Ctx, name: str, fp: str, before_crash: Callable[[Path], None] | None = None
                    ) -> tuple[Path, Path, Path, str, str]:
    repo, a, b = init_repo(ctx, name, ctx.old_bin)
    peer_main = peer_land_f(ctx, ctx.old_bin, b, "peer")
    old_head = ctx.head(a)
    if before_crash:
        before_crash(a)
    ctx.old(a, ["sync"], {"AIGIT_FAILPOINT": fp}, 86)
    return repo, a, b, old_head, peer_main


def assert_unsettled_kept(ctx: Ctx, wd: Path, expect_next: str, expect_paths: list[str]) -> dict[str, Any]:
    snap = lambda: (ctx.head(wd), ctx.git(wd, ["show", ":f.txt"]), (wd / "f.txt").read_text(encoding="utf-8"))
    before = snap()
    for cmd in (["publish"], ["sync"]):
        err_j = ctx.new(wd, cmd, expect_rc=1)
        data = err_j.get("data") or {}
        check(err_j.get("error") == "unfinished_write" and data.get("reason") == "unsettled"
              and data.get("next") == expect_next and data.get("paths") == expect_paths,
              f"unexpected refusal on {cmd}: {err_j}")
        check("删掉记录" not in err_j.get("message", "") and snap() == before,
              f"scene mutated or bad hint on {cmd}: {err_j}")
    st = ctx.new(wd, ["status", "--no-plugins"])
    detail = st.get("unfinished_write_detail") or {}
    check(st.get("unfinished_write") is True and detail.get("verdict") == "unsettled"
          and detail.get("next") == expect_next and detail.get("paths") == expect_paths,
          f"unexpected unsettled status detail: {st}")
    check("判断不了做完没有" in ctx.new(wd, ["status", "--no-plugins"], as_json=False), "missing human hint")
    return detail


def recover_with_confirm(ctx: Ctx, wd: Path, expect_paths: list[str], expect_journal: Path) -> dict[str, Any]:
    snap = lambda: (ctx.head(wd), ctx.git(wd, ["show", ":f.txt"]), (wd / "f.txt").read_text(encoding="utf-8"))
    before = snap()
    prev = ctx.new(wd, ["sync", "--recover"])
    rec = prev["recover"]
    check(prev.get("executed") is False and rec.get("paths") == expect_paths and not rec.get("reverts"),
          f"unexpected recover preview: {prev}")
    code = rec["code"]
    bad = ctx.new(wd, ["sync", "--recover", "0000"], expect_rc=1)
    check(bad.get("error") == "changed" and expect_journal.is_file(), f"bad code not rejected: {bad}")
    done = ctx.new(wd, ["sync", "--recover", code])
    check(done.get("executed") is True and not expect_journal.exists(), f"recover did not archive: {done}")
    backup = Path(done["recover"]["backup"])
    check((backup / "step.json").is_file() and (backup / "manifest.json").is_file() and snap() == before,
          f"bad backup or mutated scene: {backup}")
    check(ctx.new(wd, ["sync", "--recover", code]).get("already") is True, "repeat recover not idempotent")
    return done


def audit_pre_rollback(ctx: Ctx, repo: Path) -> dict[str, Any]:
    """Read-only NEW-binary audit before downgrading to OLD. Never calls OLD."""
    blockers: list[dict[str, Any]] = []
    common = Path(ctx.git(repo, ["rev-parse", "--git-common-dir"]))
    common = common if common.is_absolute() else (repo / common).resolve()
    main_j, main_seen = (common / "aigit" / "mainhook.json").resolve(), False
    worktrees = [Path(line.split(" ", 1)[1]) for line in ctx.git(
        repo, ["worktree", "list", "--porcelain"]).splitlines() if line.startswith("worktree ")]
    read_j = lambda p: json.loads(p.read_text(encoding="utf-8")) if p.is_file() else {}
    for wt in worktrees:
        gd, st = ctx.gitdir(wt), ctx.new(wt, ["status", "--no-plugins"])
        detail, apply_j = st.get("unfinished_write_detail") or {}, (gd / "aigit-apply.json").resolve()
        j_path = Path(detail["journal"]).resolve() if isinstance(detail.get("journal"), str) and detail["journal"] else None
        if j_path == main_j and main_j.is_file():
            raw, main_seen = read_j(main_j), True
            blockers.append({"kind": "main_journal", "workdir": str(wt), "path": str(main_j),
                             "format": raw.get("format", 0), "ref_to": raw.get("ref_to"), "detail": detail})
        elif apply_j.is_file() or st.get("unfinished_write"):
            raw = read_j(apply_j)
            blockers.append({"kind": "work_journal", "workdir": str(wt), "path": str(apply_j),
                             "format": raw.get("format", 0), "ref_to": raw.get("ref_to"), "detail": detail})
        for fname, kind in (("aigit-index.owner", "index_lock_owner"), ("aigit-index.install", "stale_index_install")):
            if (gd / fname).exists():
                blockers.append({"kind": kind, "workdir": str(wt), "path": str(gd / fname)})
        for key in ("following", "merging"):
            if st.get(key) is not None:
                blockers.append({"kind": key, "workdir": str(wt), "target": st[key]})
    if main_j.is_file() and not main_seen:
        raw = read_j(main_j)
        blockers.append({"kind": "main_journal", "path": str(main_j),
                         "format": raw.get("format", 0), "ref_to": raw.get("ref_to")})
    return {"rollback_ready": len(blockers) == 0, "blockers": blockers}


def drill_old_early_stages(ctx: Ctx) -> list[str]:
    steps: list[str] = []
    # 1) merge_before_files -> NEW proves `undone` and auto-recovers.
    repo, a, _, _, _ = setup_old_crash(ctx, "s1_mbf", "merge_before_files")
    ctx.assert_verdict(a, "undone")
    for _ in range(2):
        ctx.new(a, ["sync"])
    check((a / "f.txt").read_text(encoding="utf-8").splitlines()[0] == "peer"
          and not (ctx.gitdir(a) / "aigit-apply.json").exists(),
          "merge_before_files did not settle cleanly")
    steps.append("merge_before_files:undone->auto_sync")

    # 2) merge_files -> NEW preserves unsettled + unrelated staged file -> recover -> land.
    def stage_s(wd: Path) -> None:
        (wd / "s.txt").write_text("staged-s\n", encoding="utf-8")
        ctx.git(wd, ["add", "s.txt"])

    repo, a, _, _, _ = setup_old_crash(ctx, "s1_mf", "merge_files", stage_s)
    assert_unsettled_kept(ctx, a, "recover", ["f.txt"])
    recover_with_confirm(ctx, a, ["f.txt"], ctx.gitdir(a) / "aigit-apply.json")
    ctx.new(a, ["sync"])
    check(ctx.git(a, ["show", ":s.txt"]) == "staged-s", "unrelated staged file lost")
    ctx.write_and_land(ctx.new_bin, a, "own_mf.txt", "own-mf\n")
    ctx.assert_main(repo, {"f.txt": "peer", "own_mf.txt": "own-mf"})
    steps.append("merge_files:unsettled->recover->land_keeps_peer")

    # 3) merge_index -> (a) reset --hard proves undone; (b) recover keeps peer.
    for variant in ("reset_hard", "recover"):
        repo, a, _, old_head, _ = setup_old_crash(ctx, f"s1_mi_{variant}", "merge_index")
        assert_unsettled_kept(ctx, a, "recover", ["f.txt"])
        if variant == "reset_hard":
            ctx.git(a, ["reset", "-q", "--hard", old_head])
            ctx.assert_verdict(a, "undone")
            ctx.new(a, ["sync"])
        else:
            recover_with_confirm(ctx, a, ["f.txt"], ctx.gitdir(a) / "aigit-apply.json")
            ctx.new(a, ["sync"])
            ctx.write_and_land(ctx.new_bin, a, "own_mi.txt", "own-mi\n")
        ctx.assert_main(repo, {"f.txt": "peer"})
    steps.append("merge_index:reset_hard_undone+recover_keeps_peer")
    return steps


def case_old_crash_stages_to_new(ctx: Ctx) -> dict[str, Any]:
    steps = drill_old_early_stages(ctx)
    # 4) merge_head (FF & catch-up merge commit) -> NEW proves `done` and runs tail.
    for own_commit in (False, True):
        pre = (lambda wd: ctx.commit_file(wd, "h.txt", "own-h\n", "own h")) if own_commit else None
        repo, a, _, _, _ = setup_old_crash(ctx, f"s1_mh_{int(own_commit)}", "merge_head", pre)
        ctx.assert_verdict(a, "done")
        for _ in range(2):
            ctx.new(a, ["sync"])
        check((a / "f.txt").read_text(encoding="utf-8").splitlines()[0] == "peer", "merge_head tail lost peer")
        if own_commit:
            ctx.new(a, ["land"])
            ctx.assert_main(repo, {"f.txt": "peer", "h.txt": "own-h"})
    steps.append("merge_head:ff+catch_up_merge->done_tail")

    # 5) main_hook_before_ref (old mainhook.json) -> NEW unsettled -> recover -> sync.
    repo, _, b = init_repo(ctx, "s1_mhbr", ctx.old_bin)
    peer_land_f(ctx, ctx.old_bin, b, "peer")
    ctx.commit_file(repo, "own_main.txt", "own-main\n", "own main",
                    {"AIGIT_EXE": str(ctx.old_bin), "AIGIT_FAILPOINT": "main_hook_before_ref"})
    mh_path = repo / ".git" / "aigit" / "mainhook.json"
    check(mh_path.is_file(), "old main_hook_before_ref did not leave mainhook.json")
    assert_unsettled_kept(ctx, repo, "recover", ["f.txt"])
    recover_with_confirm(ctx, repo, ["f.txt"], mh_path)
    ctx.new(repo, ["sync"])
    ctx.assert_main(repo, {"f.txt": "peer", "own_main.txt": "own-main"})
    steps.append("main_hook_before_ref:unsettled->recover->sync")
    return {"steps": steps}


def drill_old_commit_and_reset(ctx: Ctx) -> list[str]:
    steps: list[str] = []
    # 1) Old merge_head + original branch commit `g.txt` + stale-code guard -> recover -> land.
    repo, a, _, _, _ = setup_old_crash(ctx, "s2_commit", "merge_head")
    ctx.commit_file(a, "g.txt", "mine-g\n", "g")
    assert_unsettled_kept(ctx, a, "recover", ["f.txt"])
    prev1 = ctx.new(a, ["sync", "--recover"])
    (a / "extra.txt").write_text("after-preview\n", encoding="utf-8")
    stale = ctx.new(a, ["sync", "--recover", prev1["recover"]["code"]], expect_rc=1)
    check(stale.get("error") == "changed", f"stale recover code not rejected: {stale}")
    recover_with_confirm(ctx, a, ["f.txt"], ctx.gitdir(a) / "aigit-apply.json")
    ctx.new(a, ["publish"])
    ctx.new(a, ["land"])
    ctx.assert_main(repo, {"f.txt": "peer", "g.txt": "mine-g", "extra.txt": "after-preview"})
    steps.append("merge_head+commit_g:stale_code_rejected+recover+no_reverse")

    # 2) Old merge_head + `reset --soft` & `--mixed` + local edit + staged file -> recover -> land.
    for rmode in ("--soft", "--mixed"):
        repo, a, _, old_head, _ = setup_old_crash(ctx, f"s2_{rmode.lstrip('-')}", "merge_head")
        ctx.git(a, ["reset", "-q", rmode, old_head])
        set_line(a / "f.txt", 5, "mine-5")
        (a / "staged.txt").write_text("staged-only\n", encoding="utf-8")
        ctx.git(a, ["add", "staged.txt"])
        assert_unsettled_kept(ctx, a, "recover", ["f.txt"])
        recover_with_confirm(ctx, a, ["f.txt"], ctx.gitdir(a) / "aigit-apply.json")
        ctx.new(a, ["sync"])
        ctx.new(a, ["land"])
        check(ctx.show_line(repo, "refs/aigit/main:f.txt", 1) == "peer"
              and ctx.show_line(repo, "refs/aigit/main:f.txt", 5) == "mine-5",
              f"reset {rmode} recovery lost peer or line 5")
        ctx.assert_main(repo, {"staged.txt": "staged-only"})
    steps.append("merge_head+reset_soft_mixed:kept+recover+land")
    return steps


def case_old_branch_continue_and_rewrite(ctx: Ctx) -> dict[str, Any]:
    steps = drill_old_commit_and_reset(ctx)
    # 3) Branch rewrite + reverse-overwrite trap -> `--recover` refuses `blocked` until restored.
    repo, a, _, old_head, _ = setup_old_crash(ctx, "s2_rev", "merge_head")
    ctx.git(a, ["reset", "-q", "--hard", old_head])
    ctx.commit_file(a, "rewritten.txt", "rewritten\n", "rewritten branch")
    ctx.git(a, ["merge", "-q", "--no-ff", "-m", "manual merge", "refs/aigit/main"])
    (a / "f.txt").write_text(INIT_LINES, encoding="utf-8")
    prev = ctx.new(a, ["sync", "--recover"])
    check(prev["recover"].get("reverts") == ["f.txt"], f"reverse trap not detected: {prev}")
    blocked = ctx.new(a, ["sync", "--recover", prev["recover"]["code"]], expect_rc=1)
    check(blocked.get("error") == "blocked", f"reverse confirmation not blocked: {blocked}")
    ctx.git(a, ["restore", f"--source={prev['recover']['base']}", "--worktree", "--", "f.txt"])
    recover_with_confirm(ctx, a, ["f.txt"], ctx.gitdir(a) / "aigit-apply.json")
    (a / "after_fix.txt").write_text("fixed\n", encoding="utf-8")
    ctx.new(a, ["sync"])
    ctx.new(a, ["land"])
    ctx.assert_main(repo, {"f.txt": "peer", "after_fix.txt": "fixed"})
    steps.append("branch_rewrite_reverse_trap:blocked->restore->recover->land")

    # 4) Branch deleted after old merge_head -> `restore_branch` hint -> restore -> sync.
    repo, a, _, _, peer_main = setup_old_crash(ctx, "s2_del", "merge_head")
    orig_branch = ctx.git(a, ["symbolic-ref", "--short", "HEAD"])
    ctx.git(a, ["switch", "-q", "-c", "moved"])
    ctx.git(a, ["branch", "-D", orig_branch])
    detail = assert_unsettled_kept(ctx, a, "restore_branch", ["f.txt"])
    check(peer_main[:12] in detail.get("hint", ""), f"restore_branch hint missing target: {detail}")
    ctx.git(a, ["branch", orig_branch, peer_main])
    ctx.new(a, ["sync"])
    check(not (ctx.gitdir(a) / "aigit-apply.json").exists()
          and (a / "f.txt").read_text(encoding="utf-8").splitlines()[0] == "peer",
          "restore_branch did not settle cleanly")
    steps.append("branch_deleted:restore_branch_hint->sync")
    return {"steps": steps}


def case_new_staged_and_format2_continue(ctx: Ctx) -> dict[str, Any]:
    steps: list[str] = []
    repo, a, b = init_repo(ctx, "s3_staged", ctx.old_bin)
    set_line(a / "f.txt", 1, "mine")
    ctx.git(a, ["add", "f.txt"])
    (a / "f.txt").write_text(INIT_LINES, encoding="utf-8")
    peer_land_f(ctx, ctx.new_bin, b, "peer")
    ctx.git(repo, ["config", "aigit.follow", "true"])
    ctx.new(repo, ["queue", "run"])
    st = ctx.new(a, ["status", "--no-plugins"])
    check(st.get("catch_up_blocked") == ["f.txt"] and st.get("catch_up_blocked_uncommitted") is True, f"no staged block: {st}")
    sy = ctx.new(a, ["sync"], expect_rc=1)
    check(sy.get("error") == "blocked" and ctx.show_line(a, ":f.txt") == "mine", f"staged mine lost: {sy}")
    steps.append("staged_only_mine:protected_by_spread_and_sync")

    ctx.git(repo, ["config", "aigit.follow", "false"])
    c, d = ctx.root / "s3_c", ctx.root / "s3_d"
    for w in (c, d):
        ctx.new(repo, ["connect", str(w)])
    d_from = ctx.head(d)
    peer_land_f(ctx, ctx.new_bin, b, "peer2")
    ctx.new(c, ["sync"], {"AIGIT_FAILPOINT": "merge_head"}, 86)
    ctx.commit_file(c, "g.txt", "mine-g2\n", "g2")
    ctx.assert_verdict(c, "done")
    ctx.new(c, ["publish"])
    ctx.new(c, ["land"])
    ctx.assert_main(repo, {"f.txt": "peer2", "g.txt": "mine-g2"})
    steps.append("format2_merge_head+commit_g:auto_done+land")

    ctx.new(d, ["sync"], {"AIGIT_FAILPOINT": "merge_head"}, 86)
    ctx.git(d, ["reset", "-q", "--hard", d_from])
    ctx.git(d, ["merge", "-q", "--no-ff", "-m", "manual merge", "refs/aigit/main"])
    set_line(d / "f.txt", 1, "peer")
    prev_d = ctx.new(d, ["sync", "--recover"])
    check("f.txt" in prev_d["recover"].get("reverts", []), f"format-2 reverse trap missed: {prev_d}")
    check(ctx.new(d, ["sync", "--recover", prev_d["recover"]["code"]], expect_rc=1).get("error") == "blocked",
          "format-2 reverse confirm not blocked")
    steps.append("format2_noff_merge_reverse_trap:blocked")
    return {"steps": steps}


def setup_unsettled_new_repo(ctx: Ctx) -> tuple[Path, Path, Path, Path]:
    repo, w_ref, peer = init_repo(ctx, "s4_rb", ctx.new_bin)
    ctx.commit_file(repo, "g.txt", "g0\n", "add g0", {"AIGIT_EXE": str(ctx.new_bin)})
    ctx.new(repo, ["status", "--no-plugins"])
    w_idx, w_fol = ctx.root / "s4_idx", ctx.root / "s4_fol"
    for w in (w_idx, w_fol):
        ctx.new(repo, ["connect", str(w)])
    for w in (w_ref, peer):
        ctx.new(w, ["sync"])

    helper = ctx.root / "half_follow.py"
    helper.write_text(
        "#!/usr/bin/env python3\nimport json, subprocess, sys\n"
        "d = json.loads(sys.stdin.read())\n"
        "open(d['dir']+'/f.txt','wb').write(subprocess.check_output(['git','-C',d['dir'],'show',d['tree']+':f.txt']))\n"
        "sys.exit(1)\n", encoding="utf-8",
    )
    helper.chmod(0o755)
    ctx.git(repo, ["config", "extensions.worktreeConfig", "true"])
    ctx.git(w_fol, ["config", "--worktree", "aigit.followCommand", f"python3 {helper}"])
    set_line(peer / "f.txt", 1, "peer")
    (peer / "g.txt").write_text("peer-g\n", encoding="utf-8")
    ctx.new(peer, ["land"])

    # Trigger all 4 unsettled NEW states simultaneously (never calling OLD!):
    ctx.new(w_ref, ["sync"], {"AIGIT_FAILPOINT": "ref_recorded"}, 86)
    ctx.new(w_idx, ["sync"], {"AIGIT_FAILPOINT": "index_before_install"}, 86)
    ctx.new(repo, ["hold", "mh", "--for", "60"])
    ctx.git(repo, ["config", "aigit.follow", "true"])
    ctx.new(w_fol, ["hold", "tmp", "--for", "60"])
    ctx.new(w_fol, ["publish", "--release-hold", "tmp", "--catch-up"])
    check(ctx.new(w_fol, ["publish"], expect_rc=1).get("error") == "stale_follow", "expected stale_follow")
    ctx.new(repo, ["hold", "mh", "--release"])
    ctx.new(repo, ["queue", "run"], {"AIGIT_FAILPOINT": "ref_recorded"}, 86)
    return repo, w_ref, w_idx, w_fol


def case_new_to_old_rollback_and_return(ctx: Ctx) -> dict[str, Any]:
    steps: list[str] = []
    repo, w_ref, w_idx, w_fol = setup_unsettled_new_repo(ctx)
    before_audit = audit_pre_rollback(ctx, repo)
    kinds = {b["kind"] for b in before_audit["blockers"]}
    want = {"main_journal", "work_journal", "index_lock_owner", "stale_index_install", "following"}
    check(not before_audit["rollback_ready"] and want.issubset(kinds),
          f"pre-rollback audit missed blockers: {before_audit}")
    steps.append(f"pre_rollback_blocked:{sorted(kinds)}")

    # Settle every directory with NEW before invoking ANY OLD command.
    recover_with_confirm(ctx, repo, ["f.txt", "g.txt"], repo / ".git" / "aigit" / "mainhook.json")
    recover_with_confirm(ctx, w_ref, ["f.txt", "g.txt"], ctx.gitdir(w_ref) / "aigit-apply.json")
    for target in (w_ref, w_idx, w_fol):
        ctx.new(target, ["sync"])
    ctx.new(repo, ["queue", "run"])
    after_audit = audit_pre_rollback(ctx, repo)
    check(after_audit["rollback_ready"], f"expected clean audit after settling: {after_audit}")
    steps.append("settled_with_new:rollback_ready")

    # Safe downgrade to OLD: reconnect, sync recovered workdir, publish, land, main-hook commit.
    w_old = ctx.root / "s4_old"
    ctx.old(repo, ["connect", str(w_old)])
    ctx.write_and_land(ctx.old_bin, w_old, "old_new.txt", "from-old-new\n", publish=True)
    ctx.old(w_ref, ["sync"])
    ctx.write_and_land(ctx.old_bin, w_ref, "old_rec.txt", "from-old-rec\n")
    ctx.old(repo, ["queue", "run"])
    ctx.commit_file(repo, "old_main.txt", "from-old-main\n", "old main", {"AIGIT_EXE": str(ctx.old_bin)})
    steps.append("downgraded_to_old:connect+sync+publish+land+main_hook")

    # Switch back to NEW and verify full continuity & zero reverse overwrites.
    w_back = ctx.root / "s4_back"
    ctx.new(repo, ["connect", str(w_back)])
    ctx.write_and_land(ctx.new_bin, w_back, "new_back.txt", "from-new-back\n", publish=True)
    ctx.new(repo, ["queue", "run"])
    check(ctx.git(repo, ["rev-parse", "refs/aigit/main"]) == ctx.head(repo),
          "refs/heads/main did not align with refs/aigit/main after return")
    ctx.assert_main(repo, {
        "f.txt": "peer", "g.txt": "peer-g", "old_new.txt": "from-old-new",
        "old_rec.txt": "from-old-rec", "old_main.txt": "from-old-main", "new_back.txt": "from-new-back",
    })
    check(audit_pre_rollback(ctx, repo)["rollback_ready"], "unexpected leftover state after roundtrip")
    steps.append("returned_to_new:connect+publish+land+verified")
    return {"steps": steps, "evidence": {
        "old_invoked_while_unsettled": False, "before_audit": before_audit, "after_audit": after_audit,
    }}


def case_stale_index_install_gate(ctx: Ctx) -> dict[str, Any]:
    """Negative control: `index_before_install` + `publish` leaves `aigit-index.install`."""
    repo, a, b = init_repo(ctx, "s5_inst", ctx.new_bin)
    peer_land_f(ctx, ctx.new_bin, b, "peer")
    ctx.new(a, ["sync"], {"AIGIT_FAILPOINT": "index_before_install"}, 86)
    ctx.new(a, ["publish"])
    st = ctx.new(a, ["status", "--no-plugins"])
    install_file = ctx.gitdir(a) / "aigit-index.install"
    check(st.get("unfinished_write") is False and install_file.is_file(),
          f"expected clean status with stale aigit-index.install: {st}")
    audit1 = audit_pre_rollback(ctx, repo)
    check(not audit1["rollback_ready"] and [x["kind"] for x in audit1["blockers"]] == ["stale_index_install"],
          f"audit did not catch stale_index_install: {audit1}")
    ctx.new(a, ["sync"])
    audit2 = audit_pre_rollback(ctx, repo)
    check(audit2["rollback_ready"] and not install_file.exists(), f"NEW sync did not clear install: {audit2}")
    ctx.write_and_land(ctx.old_bin, a, "old_after_inst.txt", "ok-old\n")
    ctx.new(a, ["sync"])
    ctx.assert_main(repo, {"f.txt": "peer", "old_after_inst.txt": "ok-old"})
    return {"steps": ["index_before_install+publish:caught_stale_index_install",
                      "new_sync:cleared->old_land->new_sync"],
            "evidence": {"blocked_audit": audit1, "cleared_audit": audit2}}


ALL_CASES: list[tuple[str, Callable[[Ctx], dict[str, Any]]]] = [
    ("old_crash_stages_to_new", case_old_crash_stages_to_new),
    ("old_branch_continue_and_rewrite", case_old_branch_continue_and_rewrite),
    ("new_staged_and_format2_continue", case_new_staged_and_format2_continue),
    ("new_to_old_rollback_and_return", case_new_to_old_rollback_and_return),
    ("stale_index_install_gate", case_stale_index_install_gate),
]


def select_cases(raw: str) -> list[tuple[str, Callable[[Ctx], dict[str, Any]]]]:
    if not raw.strip():
        return list(ALL_CASES)
    wanted, by_name = list(dict.fromkeys(c.strip() for c in raw.split(",") if c.strip())), dict(ALL_CASES)
    unknown = [c for c in wanted if c not in by_name]
    if unknown:
        raise ValueError(f"unknown cases {unknown}; allowed: {list(by_name)}")
    return [(c, by_name[c]) for c in wanted]


def binary_version(path: Path) -> str:
    rc, out, err = run_cmd([str(path), "--version"], Path("/"), {"PATH": os.environ.get("PATH", "")})
    return (out or err).strip() if rc == 0 else f"error(rc={rc})"


def main(argv: list[str]) -> int:
    args = parse_args(argv)
    old_bin, new_bin = validate_binary(args.old_bin, "old"), validate_binary(args.new_bin, "new")
    modes, selected = parse_modes(args.modes), select_cases(args.cases)
    results, failures = [], []
    for mode in modes:
        for name, fn in selected:
            with tempfile.TemporaryDirectory(prefix=f"aigit-wd-upgrade-{mode}-{name}-") as td:
                ctx = Ctx(Path(td), old_bin, new_bin, mode, make_base_env(Path(td), mode))
                try:
                    results.append({"mode": mode, "case": name, "ok": True, **fn(ctx)})
                except Exception as exc:
                    item = {"mode": mode, "case": name, "ok": False, "error": str(exc)}
                    results.append(item)
                    failures.append(item)
    report = {
        "ok": not failures, "schema_version": 1,
        "timestamp_utc": datetime.now(timezone.utc).isoformat(),
        "environment": {
            "platform": platform.platform(), "python": platform.python_version(),
            "git": run_cmd(["git", "--version"], Path("/"), {"PATH": os.environ.get("PATH", "")})[1].strip(),
        },
        "binaries": {
            "old": {"path": str(old_bin), "version": binary_version(old_bin)},
            "new": {"path": str(new_bin), "version": binary_version(new_bin)},
        },
        "modes": modes, "cases": results, "failures": failures,
    }
    text = json.dumps(report, ensure_ascii=False, indent=None if args.compact else 2)
    if args.out:
        Path(args.out).write_text(text + "\n", encoding="utf-8")
    print(text)
    return 0 if report["ok"] else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
