# 工作目录跨版本升级与退回验收（旧版 → 当前 → 退回 → 再换回）

`bench/workdir_upgrade.py` 是独立 Python 3 标准库脚本，用于落实 `docs/plan-local/plan.md` 与 `docs/plan-local/content.md` 中工作目录的升级、保全与退回验收。脚本接收两个**绝对路径**二进制（旧基线如 `cbad39adb`，与当前候选版），在完全隔离的临时仓库与隔离 `HOME` 中自动运行正反对照，并同时覆盖内置 Git 库（`lib`）与纯 `git` 进程（`no_lib`，`AIGIT_NO_LIB=1`）两种模式。

## 隔离与前提

- 不改动当前工作区、不跑真实 installer、不接触真实用户 `HOME` / 全局 Git 配置 / 宿主 / 远端；每条用例使用独立 `tempfile.TemporaryDirectory`、独立 `HOME`、`XDG_CONFIG_HOME`、`GIT_CONFIG_NOSYSTEM=1`、空 `GIT_CONFIG_GLOBAL` 与 `AIGIT_NO_RUNNER=1`，不依赖长等待。
- 构造旧版对照二进制时，请使用 `git archive cbad39adb` 解压到独立临时目录并指定独立 `CARGO_TARGET_DIR`，不要在当前副本上 `reset` 或切换分支：

```sh
OLD_DIR=/tmp/aigit-old-cbad39adb
rm -rf "$OLD_DIR" && mkdir -p "$OLD_DIR/src" "$OLD_DIR/target"
git archive cbad39adb | tar -x -C "$OLD_DIR/src"
CARGO_TARGET_DIR="$OLD_DIR/target" CARGO_NET_OFFLINE=true \
  cargo build --offline --locked --manifest-path "$OLD_DIR/src/Cargo.toml" -p aigit
```

- 构建当前版二进制并运行双模式全量演练：

```sh
CARGO_TARGET_DIR=/home/user/aigit-local.HJSif1nK/targets/wdrollback \
  CARGO_NET_OFFLINE=true cargo build --offline --locked -p aigit

python3 bench/workdir_upgrade.py \
  "$OLD_DIR/target/debug/aigit" \
  /home/user/aigit-local.HJSif1nK/targets/wdrollback/debug/aigit \
  --modes lib,no_lib --out /tmp/workdir-upgrade-report.json
```

常用参数：`--modes lib,no_lib`、`--cases <逗号分隔用例名>`、`--out PATH`、`--compact`。

## 演练用例与正反对照

| 用例 | 覆盖路径 | 关键正反断言 |
|---|---|---|
| `old_crash_stages_to_new` | 旧版在 `merge_before_files`、`merge_files`、`merge_index`、`merge_head`（快进与并入提交）、`main_hook_before_ref`（`mainhook.json`）中断后切到新版 | `merge_before_files` 与 `merge_index`+`reset --hard` 证为 `undone` 自动清；`merge_head`（FF/二父并入）证为 `done` 只跑幂等收尾；`merge_files`/`merge_index`/`main_hook_before_ref` 证为 `unsettled`，反例 `publish`/`sync` 拒绝且不动盘与无关暂存项，`sync --recover` 错码拒绝后按真码保全归档，后续 `land` 不反向覆盖同伴修改 |
| `old_branch_continue_and_rewrite` | 旧版 `merge_head` 中断后：原分支继续提交 `g.txt`；`reset --soft`/`--mixed` 加本地编辑与暂存；分支改写加反向覆盖陷阱；删除原分支 | 原分支续提交与 `reset --soft/--mixed` 下新版拒绝回退并保全现场；预演后再改文件令旧确认码报 `changed`；反向覆盖陷阱下 `reverts` 检出并报 `blocked` 阻止确认，按指引 `git restore --source=<base>` 后才放行并保住主干同伴改动；删分支时 `next=restore_branch` 给出精确提交号 |
| `new_staged_and_format2_continue` | 旧版初始化仓库升级新版后的暂存保护与格式 2 证据 | `HEAD=base`、索引 `mine`、工作区 `base` 时同伴落同路径，自动跟随与 `sync` 均阻挡且 `:f.txt` 仍可读出 `mine`；新版 `format=2`（带 `ref_to`）在 `merge_head`+续提交下自动按第一父证为 `done`，直接 `reset --hard` + `--no-ff` 手动合并的反向陷阱被 `sync --recover` 拦截 |
| `new_to_old_rollback_and_return` | 新版同时存在 4 类未结现场（`ref_recorded`、`index_before_install`、`following(failed)`、`mainhook.json(ref_recorded)`）→ 退回前审计阻挡 → 新版结清 → 旧版再接/发布/落地/主检出提交 → 换回新版 | 未结日志期间**绝不调用旧版写命令**；审计列出全部 `main_journal`/`work_journal`/`index_lock_owner`/`stale_index_install`/`following`/`merging` 证据；用新版结清且复审 `rollback_ready=true` 后，旧版可安全 `connect`/`sync`/`publish`/`land` 与主检出提交，换回新版后主干保留各阶段全部文件且无反向覆盖 |
| `stale_index_install_gate` | 新版 `index_before_install` 仅靠 `publish` 恢复后的退回门禁反例 | 验证 `status` 已显示 `unfinished_write=false` 但 `<gitdir>/aigit-index.install` 仍残留时，退回前审计仍拦截（`stale_index_install`）；经新版 `sync` 消耗并清除后再退回旧版与换回新版均正常 |

## 实测发现的不安全切换边界（仅报告，不改产品/旧版）

以下四种切换经两版真实二进制实跑证实存在风险，退回与切换流程必须显式规避：

1. **新版未结日志期间调用旧版命令（含未设 `AIGIT_NO_RUNNER=1` 的 `old status` 及 `old dirs`/`ls`/`queue ls`）**：
   - 旧版（`cbad39adb`）反序列化 `WriteStep` 时静默忽略 `format` 与 `ref_to`。
   - 若新版在 `merge_head` 中断后原分支续提交 `g.txt`，且 `spread_seen != main`，即使运行不带 `AIGIT_NO_RUNNER=1` 的 `old status`，其收尾拉起的后台 `old queue run`（`spread`）也会把 `aigit-apply.json` 判为未完成并回退工作区与索引的 `f.txt` 到写前内容，后续发布即反向覆盖主干。
   - 若存在新版 `mainhook.json`（`format=2`），运行 `old dirs`（走非只读 `prepare()`）会直接触发旧版 `mainhook::journal::recover` 改写主检出。
   - **规避**：退回旧版前必须只用**新版**对全部 `git worktree list --porcelain` 工作树运行 `AIGIT_NO_RUNNER=1 <new> status --no-plugins --json` 并核对盘上日志/锁文件，全部结清后才切换二进制。
2. **新版未结 `aigit.followCommand`（`following`）时直接退回旧版**：
   - 新版半写失败后保留 `following`（带 `failed=true`）并拒绝 `publish`（`stale_follow`）。若未先用新版 `sync` 结清就切回旧版，旧版 `publish` 忽略 `failed` 字段、清掉 `following` 并直接把已半写入的同伴文件当作本目录改动发布出去。
   - **规避**：退回前审计必须要求所有工作树 `status` 中 `following` 与 `merging` 均为 `null`。
3. **新版 `index_before_install` 仅经 `publish` 恢复后残留 `aigit-index.install`**：
   - `WriteStep::clear` 只删 `aigit-apply.json`，不删 `<gitdir>/aigit-index.install`。此时新版 `status` 报 `unfinished_write=false`，若此时退回旧版并由旧版执行同 HEAD `abandon` 且在 `abandon_after_ref` 中断，再升回新版时 `index_entries_settled` 会因旧残留的 `aigit-index.install` 误判 `not_started`，回退工作区把已放弃编辑重新写回并使改动保持打开。
   - **规避**：退回前审计必须检查每个工作树 `<gitdir>/aigit-index.install` 与 `aigit-index.owner` 不存在；若存在，用新版执行一次落盘索引的 `sync`（或在确认无任何未结日志后清理该残留文件）再退回。
4. **旧版格式-0 记录遇 `reset --hard <from>` 后直接 `git merge --no-ff refs/aigit/main` 且改回 `f.txt`**：
   - 因旧版 `aigit-apply.json` 无 `ref_to`，新版 `compat::legacy_verdict` 对 `parents == [step.from, step.to]` 放行 `Done`（未核对 `Aigit-Catch-Up` trailer 或 `from` 是否本应快进），会把手工 `--no-ff` 合并误判为已完成并允许后续发布反向覆盖 `f.txt`。格式-2 记录无此问题（`ref_verdict` 严格验 `ref_to` 的第一父链）。
5. **跨路径切换时的 `.git/hooks/post-commit` 硬编码路径**：
   - `aigit init` 生成的 `.git/hooks/post-commit` 在未设 `AIGIT_EXE` 时回退到初始化时的绝对二进制路径。若升级或退回将二进制装到不同路径而非原地替换，主检出 `git commit` 仍会调到旧路径程序；跨路径切换须同步更新钩子或设置 `AIGIT_EXE`。
