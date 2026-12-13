# 宿主扩展跨版本升级与退回离线演练（`f743b07c4` ↔ 当前版）

`host_upgrade.py` 是仅依赖 Python 3 标准库的独立离线演练脚本，按 `docs/plan-local/extensions.md` 验证真正旧版（本仓库历史 `f743b07c4`）与当前版 `aigit` / `aigit-agent` / `aigit-setup` 在以下三条线上的兼容性：未迁移内置宿主入口、独立宿主未登记、以及显式登记 `demo` 后的混用、升级与退回。

## 隔离边界

- 每次运行仅在 `tempfile.mkdtemp(prefix="aigit-host-upgrade-")` 内创建临时仓库、工作目录、隔离 `HOME`、`XDG_*`、`TMPDIR` 与空 `GIT_CONFIG_GLOBAL`（`GIT_CONFIG_NOSYSTEM=1`），退出自动清理（`--keep-temp` 可保留）。
- POSIX 下使用仅含 `git`、`env`、`sh`、`python3` 软链的 `sysbin` 与可切换软链目录 `active/`，屏蔽外层 `AIGIT_*`（仅透传 `AIGIT_NO_LIB`）及所有真实宿主 CLI、用户配置、真实安装与外网。
- 全部交互均使用 `examples/demo-host/aigit-agent-demo` 与静态原生 JSON 事件，不启动任何真实宿主或访问外部账户。

## 离线构建与运行

在独立临时目录用本仓库 `git archive f743b07c4` 离线构建旧版，并在独立 `CARGO_TARGET_DIR` 构建当前版（切勿在当前仓库切分支或执行 `aigit init`/`setup`）：

```sh
export PATH="$HOME/.cargo/bin:$PATH"
export CARGO_NET_OFFLINE=true CARGO_BUILD_JOBS=4 RUST_TEST_THREADS=4

# 1) 离线构建旧版 f743b07c4（独立临时目录）
OLD_DIR=/tmp/aigit-old-f743b07c4
rm -rf "$OLD_DIR" && mkdir -p "$OLD_DIR/src" "$OLD_DIR/target"
git archive f743b07c4 | tar -x -C "$OLD_DIR/src"
CARGO_TARGET_DIR="$OLD_DIR/target" cargo build --offline --locked \
  --manifest-path "$OLD_DIR/src/Cargo.toml" -p aigit -p aigit-agent -p aigit-setup

# 2) 离线构建当前版（指定独立 CARGO_TARGET_DIR）
export CARGO_TARGET_DIR=/tmp/aigit-new-target
cargo build --offline --locked -p aigit -p aigit-agent -p aigit-setup

# 3) 运行演练（lib 与 AIGIT_NO_LIB=1 均可复跑）
python3 aigit-plus/aigit-agent/bench/host_upgrade.py \
  --old-bin-dir "$OLD_DIR/target/debug" \
  --new-bin-dir "$CARGO_TARGET_DIR/debug" --json
AIGIT_NO_LIB=1 python3 aigit-plus/aigit-agent/bench/host_upgrade.py \
  "$OLD_DIR/target/debug" "$CARGO_TARGET_DIR/debug" --out /tmp/host-upgrade-nolib.json
```

常用参数：`--old-bin-dir DIR` / `--new-bin-dir DIR`（或两位置参数）、`--adapter PATH`、`--cases <逗号分隔>`、`--out PATH`、`--json`、`--keep-temp`。参数或可执行缺失退出 `2`，断言失败退出 `1`，全部通过退出 `0`。

## 演练用例与核心观测

| 用例 | 验证内容 | 实测观测与防双重发布依据 |
|---|---|---|
| `builtin_compat` | 未迁移内置入口（`claude`/`codex`/`agy`/`dsh`、`hosts --json`、`--emit-matchers`）在旧版 → 当前版 → 旧版间切换 | 两版内置名单与 matchers 完全一致；旧版 `claude` 会话与附注在升级后无缝续接并经 `Stop` 落主干，退回旧版后无 `corrupt_state` 且继续落地；核对 `aigit events --json` 的 `version` 事件数为精确 `1 → 2 → 3` |
| `unregistered_demo` | 未写 `aigit-agent.host.demo.path` 时的新旧版行为 | 新版 `setup` 不起底座、无 `extra-hosts` 步骤，`--host demo` 报 `host_not_registered`，`demo` hook 报未登记且 **0 次发布**；旧版 `--host` 报 `usage`（退出 `2`）、`demo` hook 退出 `2` 且 **0 次发布**，同目录内置 `claude` 仍精确发布 `1` 版 |
| `registered_mixed_versions` | 显式登记 `demo` 后的三组旧/混用组合 | ① 全旧版：`setup --check` 通过且不写 `.demo-host`，`demo` 普通 `before_tool` 0 底座短路，`after_tool` 退出 `2` 且 **0 发布**，内置 `claude` 照常发布 `1` 版；② 新 CLI/setup + 旧 `aigit-agent`：`--host demo` 预演与安装均报 `host_setup_unsupported` 且零写盘；③ 旧 CLI/setup + 新 `aigit-agent`：旧 `setup` 保留原入口，`hosts --json` 仍只列内置四家，`demo` 经新底座与旧 CLI 精确 `+1` 版 |
| `upgrade_demo_and_no_double_publish` | 显式登记后完整升级、`dir_connected`、跨宿主防双重发布、`drop_ack` 重试与反向 `wake` | 预演零写盘、安装幂等、`--host demo --check` 报 `external:true`、新接目录自动补装；内置 `claude` 越权写入 `demo` 目录或 `demo` 越权写入 `claude` 目录均被新版以「其他宿主或版本的会话」拒之门外（**+0 发布**）；`drop_ack` 断连保留待办且重试后 **+0 额外发布**；空闲反向 `wake` 写入临时收件箱且不泄露 `token` |
| `rollback_order_and_return` | 过早退回观测 → 有序退回 → 再次升回 | 过早退回下旧底座拒 `demo`（`+0` 发布），旧 `agent tell` 不误唤醒外置/他家，但回写状态会静默丢弃 `session.binding`，升回新版后需重发 `session_start`；按下方顺序退回后旧 `setup --check` 通过、保留用户文件与本地登记、两目录内置 `claude` 精确 `+2` 版；再次升回新版可按原登记重装并精确 `+1` 版 |

## 实测失败边界（仅记录，不改产品/旧版）

1. **新 `aigit-setup` 配旧 `aigit-agent`**：只要本地登记了额外宿主，`aigit setup --host <id>` 与 `--check` 明确返回 `host_setup_unsupported` 并拒绝写盘；不可单升 `aigit-setup` 而漏升 `aigit-agent`。
2. **未卸外置 hook 直接退回旧版**：旧版不认 `host hook`，外置适配器非零退出（零发布）；若旧版 `aigit agent tell` 落盘到该目录，会抹去 `session.binding`（且旧版无 `binding` 跨宿主拦截），导致升回新版时非 `session_start` 被拒。
3. **跨目录直接切二进制而非稳定软链**：`aigit setup` 会把当时的 `aigit.agent.program` / `aigit.setup.program` 写入本地 `.git/config`。直接切换不同路径的 `PATH` 而不使用类似 `current/bin` 的稳定软链时，`aigit` 仍会按旧路径分派，需以目标版 `aigit-setup --only agent` 刷新登记。
4. **旧仓库升级前首次用新版 `--check`**：旧版 `f743b07c4` 写出的旧 `info/exclude` 块与新版收窄规则不一致，新版 `--check` 会提示 `运行 aigit setup 更新`；执行一次新版 `aigit setup --only agent` 即可对齐，且对齐后旧版 `--check` 亦可通过。

## 推荐升级与退回顺序

### 升级（旧版 → 当前版）
1. 优先通过稳定软链目录（如 `current/bin`）**同批切换** `aigit`、`aigit-agent`、`aigit-setup`（若分步，先升 `aigit-agent` 再升 `aigit-setup`，避免 `host_setup_unsupported`）。
2. 未迁移内置宿主继续走原 `aigit-agent hook <家> <事件>` 入口，无需改动；如需启用外置宿主，显式写入 `git config --local aigit-agent.host.<id>.path <绝对路径>`。
3. 先跑 `aigit setup --only agent --dry-run` 确认只读计划，再跑 `aigit setup --only agent` 与 `aigit setup --host <id> --check`。

### 退回（当前版 → 旧版）
1. **仍在当前版时**：结束外置宿主会话（`session_end`）并确认无待回执/未确认唤醒的待办（`aigit agent status --json`）。
2. **仍在当前版时**：先预演 `aigit setup --host <id> --remove --dry-run`，再执行 `aigit setup --host <id> --remove` 撤掉独占原生 hook（保留用户文件、仓库级 `agent` 插件与本地登记；若彻底弃用再手动 `--unset-all aigit-agent.host.<id>.path`）。
3. **切换二进制到旧版**（同批换回 `aigit`、`aigit-agent`、`aigit-setup`；非软链路径需用旧版 `aigit-setup --only agent` 刷新 `*.program`）。
4. **核验旧版**：执行旧版 `aigit setup --only agent --check` 与 `aigit agent status --json`（确认无 `corrupt_state`），对曾由外置宿主占用的工作目录由内置宿主发新 `SessionStart` 接管。
