# 历史演练归档（Claude 仍内置时的跨版本升级与退回）

以下记录仅适用于 Claude 仍内置的历史源码。文中的“旧版”指 `f743b07c4`，“当前版”和“新版”均指演练时的代码，历史快照可查 `df98b9f81`。现行版本不兼容旧数据，不支持新旧程序混用。请勿在现行版本上执行下列演练或退回步骤，现行操作见[安装指南](../../../docs/plus/setup.md)。

- `host_upgrade.py`：总入口，覆盖内置入口、外置 `demo`、以及内置项目级 `agy`/`claude` 退回保护（共 8 个用例）。
- `host_upgrade_project_hosts.py`：可单独运行的内置项目级 `agy`/`claude` 退回保护演练（3 个用例）。
- `host_upgrade_sandbox.py`：按 `release/install.sh` 布局搭建的隔离沙盒（`install/{old,new}/{bin,hosts}` + 原子 `current` 软链）、假 `agy`/`claude` CLI 与只读退回前审计。

## 适用范围、隔离边界与验证条件

- **适用范围**：基于稳定软链（如 `release/install.sh` 的 `current -> <版本>`）同批切换 `aigit` / `aigit-agent` / `aigit-setup` 的升级与退回，覆盖无宿主内置入口、显式登记的外置 `demo`、以及项目级 `agy`（`.agents/plugins/aigit-agent/`）和 `claude`（`.claude/settings.json`）。本演练不重复处理非软链升级实现。
- **隔离边界**：每次运行仅在一次性临时目录（`tempfile.mkdtemp`）创建临时仓库、工作目录、隔离 `HOME`、`XDG_*`、`CLAUDE_CONFIG_DIR`/`CODEX_HOME`/`DSH_HOME`、`TMPDIR` 与空 `GIT_CONFIG_GLOBAL`（`GIT_CONFIG_NOSYSTEM=1`），退出自动清理（`--keep-temp` 可保留）。POSIX `sysbin` 仅含 `git`/`env`/`sh`/`python3` 软链与离线 Python 假宿主垫片，屏蔽外层 `AIGIT_*`（仅透传 `AIGIT_NO_LIB`），不碰当前仓库、真实家目录、真实宿主客户端或外网。
- **验证条件（无法执行旧版时退出 `2` 并报错）**：须在独立临时目录以 `git archive f743b07c4` 离线构建旧版及当前版 `aigit` / `aigit-agent` / `aigit-setup`（通过 `--version` 校验）、提供含 `agy` 与 `claude` 清单的 `hosts/` 目录（默认自动查 `<bin>/../hosts` 或本仓 `aigit-plus/aigit-agent/hosts`，可用 `--old-hosts-dir`/`--new-hosts-dir` 指定），且文件系统支持符号链接原子替换。

## 离线构建与运行

切勿在当前仓库切分支或执行 `aigit init` / `setup`：

```sh
export PATH="$HOME/.cargo/bin:$PATH"
export CARGO_NET_OFFLINE=true CARGO_BUILD_JOBS=4 RUST_TEST_THREADS=4

# 1) 独立临时目录离线构建旧版 f743b07c4
OLD_DIR=$(mktemp -d)
mkdir -p "$OLD_DIR/src" "$OLD_DIR/target"
git archive f743b07c4 | tar -x -C "$OLD_DIR/src"
CARGO_TARGET_DIR="$OLD_DIR/target" cargo build --offline --locked \
  --manifest-path "$OLD_DIR/src/Cargo.toml" -p aigit -p aigit-agent -p aigit-setup

# 2) 独立 CARGO_TARGET_DIR 离线构建当前版
export CARGO_TARGET_DIR="$OLD_DIR/new-target"
cargo build --offline --locked -p aigit -p aigit-agent -p aigit-setup

# 3) 运行全套演练（含内置项目级 agy/claude 退回保护；lib 与 AIGIT_NO_LIB=1 均可复跑）
python3 aigit-plus/aigit-agent/bench/host_upgrade.py \
  --old-bin-dir "$OLD_DIR/target/debug" \
  --old-hosts-dir "$OLD_DIR/src/aigit-plus/aigit-agent/hosts" \
  --new-bin-dir "$CARGO_TARGET_DIR/debug" --json
AIGIT_NO_LIB=1 python3 aigit-plus/aigit-agent/bench/host_upgrade.py \
  "$OLD_DIR/target/debug" "$CARGO_TARGET_DIR/debug" \
  --old-hosts-dir "$OLD_DIR/src/aigit-plus/aigit-agent/hosts" --out "$OLD_DIR/host-upgrade-nolib.json"

# 4) 仅运行内置项目级 agy/claude 退回保护独立脚本
python3 aigit-plus/aigit-agent/bench/host_upgrade_project_hosts.py \
  --old-hosts-dir "$OLD_DIR/src/aigit-plus/aigit-agent/hosts" \
  --old-bin-dir "$OLD_DIR/target/debug" --new-bin-dir "$CARGO_TARGET_DIR/debug"
```

常用参数：`--old-bin-dir` / `--new-bin-dir`（`host_upgrade.py` 亦接受两位置参数）、`--old-hosts-dir` / `--new-hosts-dir`、`--adapter`、`--cases <逗号分隔>`、`--out`、`--json`、`--keep-temp`。验证条件或参数不足退出 `2`，断言失败退出 `1`，全通过退出 `0`。

## 演练用例与核心观测

| 用例 | 验证内容 | 实测观测 |
|---|---|---|
| `builtin_compat` | 无宿主 CLI 时内置入口（`claude`/`codex`/`agy`/`dsh`）旧 → 新 → 旧切换 | 名单与 matchers 一致；旧会话/附注续接并经 `Stop` 落主干，退回无 `corrupt_state`，`version` 精确 `1 → 2 → 3` |
| `unregistered_demo` | 未登记 `aigit-agent.host.demo.path` 时新旧行为 | 新版 `--host demo` 报 `host_not_registered`、旧版报 `usage`（rc=2），均 **0 发布**；内置 `claude` 精确 `+1` |
| `registered_mixed_versions` | 登记 `demo` 后的三组旧/混用组合 | 全旧版 `demo` 普通 `before_tool` 0 `aigit-agent` 短路、`after_tool` 零发布；新 setup + 旧 `aigit-agent` 报 `host_setup_unsupported` 零写盘；旧 CLI 缺少 `--agent-on-change`，轮末报告失败，保留原文件且零发布。切回配套版本后重复观察只补发一次 |
| `upgrade_demo_and_no_double_publish` | 完整升级、`dir_connected`、跨宿主拦截、`drop_ack` 重试与反向 `wake` | 预演零写、安装幂等、新接目录自动补装；跨宿主越权拒之门外（**+0 发布**）；`drop_ack` 重试 **+0 额外发布**；空闲 `wake` 写临时收件箱且不泄 `token` |
| `rollback_order_and_return` | 仅外置 `demo`（无项目级 `agy`/`claude`）过早退回 → 有序退回 → 升回 | 过早退回下旧 `tell` 会丢 `session.binding`；按序撤 `demo` 后旧 `--check` 通过、保留用户文件与登记，升回重装可用 |
| `project_hosts_clean_rollback_guard` | 干净仓库含项目级 `agy` / `agy`+`claude`：直接退回失败 vs 安全退回对照 | 仅 `agy` 新装或旧装升新对齐后直接切旧版，旧 `--check` 必报 `aigit.generated 缺少：...`；干净新装先跑新版 `--remove` 再切旧版重跑旧 `setup`，旧 `--check` 通过，再升回新版仍干净对齐 |
| `project_hosts_user_files_old_risk` | 预置 `SKILL.md`、空壳 `.claude/settings.json`（`{}`）与 `user-custom.json` 后直接切旧版 | 复现旧 `connect` 覆写 `info/exclude` 为 `.claude/`/`.agents/`、隐藏 `SKILL.md` 并重写 `aigit.generated`；旧 `setup` 无备份删除 `user-custom.json`（`backup` 为空）；旧 `--remove` 删用户 `.claude/settings.json`；升回新版后已删文件不复原且 `SKILL.md` 仍被精确行隐藏 |
| `project_hosts_user_files_safe_rollback` | 主仓库 + `wt1` 均含用户技能、原有/混写 `settings.json` 与插件自定义文件的安全退回 | 退回前审计拦住直接切换与重跑旧 `setup`；先在当前版 `--remove` 精准撤自有文件与 `setup` 登记并保住全部 6 份用户文件；切旧版后 `connect` 不改 `exclude`/`aigit.generated`，仅用旧 `aigit agent install` 即可正常发布落地，升回新版仍完好可见 |

## 旧版 `f743b07c4` 风险与不能直接退回的现场

### 实测旧版风险（代码根因，不假设新版能修旧版破坏）

1. **项目级 `agy`/`claude` 直接切回旧版即导致旧版 `--check` 失败**：当前版不再向 `aigit.generated` 写入宿主路径（改由每目录 `aigit-generated.json` 记归属并撤回 `aigit-setup.generated` 旧项），而旧版 `check.rs` 仍把已装项目级 `agy`/`claude` 计入必需 `aigit.generated`。原“新版对齐后旧版 `--check` 亦可通过”的结论**仅适用于未装项目级 `agy`/`claude` 的仓库**。
2. **旧版 `dir_connected` 与 `exclude.rs` 静默藏文件并回写 `aigit.generated`**：只要 `setup` 仍登记在 `aigit.onEvent`，切回旧版后执行 `aigit connect` 就会把 `.git/info/exclude` 重写为整棵 `.claude/`、`.agents/`（藏起未跟踪用户技能与配置），并把 `.claude/settings.json` 与 `.agents/plugins/aigit-agent/` 写回 `aigit.generated`（若混用旧版 `aigit-disk prune` 可能按路径误删混写配置）。
3. **旧版 `agy::sync_dir` / `agy::remove_project` 无备份清空插件目录**：目录内容与源包不完全一致时（如含 `user-custom.json`），旧版 `aigit setup` 或 `aigit setup --remove` 直接 `fs::remove_dir_all`，`.git/aigit/setup/backup` 为空。
4. **旧版 `claude::remove` 不认 `aigit-generated.json`**：旧版 `aigit setup --remove` 见到卸载后只剩空壳的未跟踪 `.claude/settings.json` 即直接删除，即使用户安装前原本就有 `{}`。
5. **新版无法自动修复旧版破坏**：旧版无备份删除的 `user-custom.json` 或 `.claude/settings.json` 升回新版后无法恢复；旧版 `.agents/` 藏起的 `SKILL.md` 在升回新版跑 `aigit setup` 时会被新版 `exclude_protect` 固化为精确保护行 `/.agents/skills/my-skill/SKILL.md`，不会自动恢复可见。
6. **当前版的包外文件**。`agy` 目录中的 `user-custom.json` 应保留且不导致当前版 `--check` 报错。退回到旧版之前仍须单独核实文件归属和可见性。
7. **其他既有边界**：新 `aigit-setup` 配旧 `aigit-agent` 遇外置宿主报 `host_setup_unsupported` 零写盘；未卸外置 hook 退回后旧 `agent tell` 会抹去 `session.binding`；未用稳定软链时 `aigit.*.program` 仍指原路径。

### 不能直接退回的现场（满足任一条即禁止直接 `current -> old` 或跑旧版 `setup`）

- 仓库存在项目级 `agy` 或 `claude` 接入（含干净新装或旧装升新），或 `dir_hook_registered` 为 `true`。
- 任意工作树中当前版 `aigit setup --only agent --check --json` 的 `unclaimed[]` 非空（含 `.agents/plugins/aigit-agent/` 下自定义/修改/无清单旧文件，以及原有或混写的 `.claude/settings.json`）。
- 任意工作树在 `.agents/` 或 `.claude/` 下存在未跟踪的用户文件（`git ls-files --others -- .agents .claude` 非空，如 `.agents/skills/.../SKILL.md`、`settings.local.json`）。

## 当时的升级与退回顺序（仅作记录）

### 升级（旧版 → 当前版）

1. 通过稳定软链目录（如 `current`）**同批切换** `aigit`、`aigit-agent`、`aigit-setup`（分步时先升 `aigit-agent` 再升 `aigit-setup`）。
2. 内置宿主沿用原入口；需外置宿主再写 `git config --local aigit-agent.host.<id>.path <绝对路径>`。
3. 先 `aigit setup --only agent --dry-run`，再 `aigit setup --only agent` 与 `--check`（外置宿主另跑 `--host <id> --check`）。

### 退回（当前版 → 旧版 `f743b07c4`）

1. **仍在当前版时（外置宿主收尾）**：结束外置会话（`session_end`），核对 `aigit agent status --json` 无待确认待办；依次执行 `aigit setup --host <id> --remove --dry-run` 与 `--remove`。
2. **仍在当前版时（内置项目级宿主盘点与止损）**：执行 `aigit setup --only agent --check --json` 并对所有工作树检查 `git ls-files --others -- .agents .claude`，确认是否命中上述“不能直接退回的现场”。只要存在项目级 `agy`/`claude` 或 `setup` 事件登记，先在当前版跑 `aigit setup --remove --dry-run`，确认后跑 `aigit setup --remove`（按 `aigit-generated.json` 精准撤掉自有文件与 `setup` 登记，保留中心与全部用户/未认领文件）。
3. **切换 `current` 软链到旧版**（同批切回 `aigit`、`aigit-agent`、`aigit-setup`）。
4. **按现场分流核验**：
   - **干净仓库**（全工作树 `unclaimed` 为空且 `.agents/`/`.claude/` 下无未跟踪用户文件）：在旧版执行 `aigit setup --only agent` 与 `aigit setup --only agent --check`（应 `ok: true`），再核对 `aigit agent status --json`。
   - **含用户文件或无清单旧文件的仓库**：**切勿执行旧版 `aigit setup`、`aigit setup --remove` 或重新登记旧版 `setup on-event`**；此时 `aigit connect` 不会改写 `info/exclude` 或 `aigit.generated`。若只需旧版中心协作，可仅执行旧版 `aigit agent install` 并核对 `aigit agent status --json`（由已保留/手动方式驱动宿主 hook）。确需恢复旧版 `aigit setup` 时，须先手工备份并移走 `.agents/plugins/aigit-agent/` 下全部自定义文件、处理/提交 `.agents/` 与 `.claude/` 下未跟踪文件，并接受旧版整目录忽略与 `aigit.generated` 规则。

## 未覆盖范围

- 真实 `agy` / `claude` / `codex` / `dsh` 客户端二进制及真实版本行为差异（仅离线假 CLI 模拟项目级协议）。
- `--global` 用户全局安装路径（`~/.claude/settings.json`、`~/.gemini/config/plugins/aigit-agent/`、`$CODEX_HOME`、`$DSH_HOME`）的跨版本升级与退回。
- 旧版 `aigit-disk`（`f743b07c4`）在 `aigit.generated` 被旧版回写后实际执行 `aigit disk prune` 删除混写配置的破坏过程（当前仅核验 `aigit.generated` 被回写）。
- Windows、非软链切换路径、软链接形态的 `.agents`/`.claude` 目录，以及超过 200 个未跟踪文件触发 `exclude.held` 的边界。
- 旧版破坏发生后的手工数据恢复流程。
