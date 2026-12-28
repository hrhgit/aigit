# `aigit-agent` hook 性能基准与外部宿主对照

`aigit-plus/aigit-agent/bench/hookbench.py` 仅依赖 Python 3 标准库，测量每次工具调用的 hook 端到端耗时、P95 延迟与进程启动次数。可测随包独立程序 `agy`、`claude`、`codex`、`dsh`，以及外部样例 `demo` 和 `claude-code`。用 `--compare-legacy-builtin --compare-bin-dir <旧版 bin>` 可对照迁出前的 `aigit-agent` 原生 hook。Python 样例与随包 `claude` 的对照方法、子任务口径与局限详见 [claude_host_perf.md](claude_host_perf.md)。

## 隔离与安全边界

- 每次运行仅在 `tempfile.mkdtemp(prefix="hookbench-")` 内建立临时仓库、工作目录、`HOME`、`XDG_*`、`TMPDIR` 与空 `GIT_CONFIG_GLOBAL`（配 `GIT_CONFIG_NOSYSTEM=1`），退出时自动清理，不修改当前仓库、全局配置或真实宿主环境。
- 子进程采用白名单环境变量：不继承外层 `AIGIT_*`（仅按需透传 `AIGIT_NO_LIB`）、`GIT_*`、`CLAUDE_*`、`CODEX_*`、`DSH_*`、`ANTIGRAVITY_*` 等宿主或仓库变量。POSIX 下构造仅含 `git`、`env`、`sh`、`python3` 软链的 `sysbin` 作为基础 `PATH`，避免触碰真实宿主程序。
- 内置入口与外部适配程序均直接按 `argv` 列表启动；自定义 `--entry` 模板先拆词再逐项替换占位符，路径含空格或特殊字符时不会破坏参数边界。
- 全部子进程均同步等待完成（附 60 秒超时），不使用固定延时（无 `sleep`）。

## 同语义场景与原生字段映射

每个 `(files, words)` 场景在干净临时仓库中初始化 `N` 个文件、接入工作目录 `w` 并经 `aigit agent tell` 预挂 `W` 条附注（目标分布在 `src/m{(i+1)%N}.txt`），然后按统一顺序执行：`session_start` → `warmup` 轮预热 → `reps` 轮计时（每轮依次 `pre_tool`、追加修改 `src/m0.txt`、`post_edit`、`post_read`）→ 独立短路核对与进程统计 → `aigit agent status --json` 终态核验。

随包程序 `agy`、`claude`、`codex`、`dsh` 以及外部程序 `demo`、`claude-code` 仅在各自的临时仓库写入 `git config --local aigit-agent.host.<id>.path <绝对路径>`。默认从对应 `bin_dir` 调用 `aigit-agent-<id> hook <事件>`。四家普通工具短路均在独立程序内完成，进程统计应为 `entry=1`、`aigit_agent=0`。迁出前基线通过 `--compare-legacy-builtin` 调用旧版 `aigit-agent hook <宿主> <事件>`，计数按实际入口区分。

`claude-code` 与 `claude` 共享完全一致的 Claude Code 原生事件载荷与回复格式。启用 `--subagent` 时，在两条路上按完全相同的子任务元数据（`<transcript>/s1/subagents/agent-<id>.meta.json`）追加验证 `sub_pre_tool`、`sub_post_edit_first`（新子任务触发按需 `lineage` 补查）、`sub_post_edit_cached`（已缓存子任务免补查）、`sub_stop` 与指定地址投递核对。

| 场景时刻 | `claude` / `claude-code` / `codex` | `agy` | `dsh` | 外部 `demo`（`--demo-program`） |
|---|---|---|---|---|
| `session_start` | `SessionStart` (`source=startup`) | `SessionStart` (`conversationId=s1`) | `session-start` (`source=startup`) | `session_start` (`source=startup`) |
| `pre_tool`（普通工具短路） | `PreToolUse` (`Edit`, `file_path`) | `PreToolUse` (`edit_file`, `Path`) | `before-tool` (`edit`, `file_path`) | `before_tool` (`edit`, `path`) |
| `post_edit`（写文件后） | `PostToolUse` (`Edit`, `file_path`) | `PostToolUse` (`edit_file`, `Path`) | `after-tool` (`edit`, `file_path`) | `after_tool` (`edit`, `path`, `ok=true`) |
| `post_read`（只读工具后） | `PostToolUse` (`Read`/`read_file`) | `PostToolUse` (`read_file`, `Path`) | `after-tool` (`read`, `file_path`) | `after_tool` (`read`, `path`, `ok=true`) |
| `sub_*`（`--subagent`，仅 `claude`/`claude-code`） | `PreToolUse` / `PostToolUse` / `SubagentStop`（带 `agent_id`、`transcript_path`） | — | — | — |

## 口径、进程数与独立短路核对

- **延迟统计**：使用 `time.perf_counter()` 记录每次 hook 的端到端壁钟毫秒，输出 `samples`、`median_ms`、`p90_ms`、`p95_ms`、`max_ms`；输出校验均在停表之后完成，不计入耗时。
- **进程/启动次数**（`procs`）：在计时轮之外单独执行一次测得，不污染计时：
  - Linux 优先用 `strace -f -qq -e trace=execve,execveat` 追踪整棵进程树，按成功 `execve` 的去重 PID 统计 `aigit_agent`、`extra_base`、`aigit`、`git` 与 `total`；内置入口若未观测到 `aigit-agent` 启动，明确标记 `available: false`（不虚报 `0`）。
  - `strace` 不可用或受限时，POSIX 退回到 `aigit-agent`/`aigit`/`git` 计数垫片（`method: "shims"`，仅能统计经 `PATH`/`AIGIT_EXE` 启动的这三类程序；替换 `git` 垫片会使 `gix` 每次 `aigit` 调用多发 1 次 `git config -lz` 探测，对双侧等量叠加，`git_diff` 不受影响）。
  - 无法追踪或垫片无法观测入口时，明确输出 `available: false`、`reason` 且未测得的计数为 `null`，**绝不虚报 `0`**。
- **普通 `BeforeTool` 短路独立核对**（`pre_tool.short_circuit_check`）：在进程统计之外独立再跑一次 `pre_tool`，将 `PATH`、`AIGIT_AGENT_BIN`、`AIGIT_EXE` 全部指向陷阱脚本（非 POSIX 指向不存在路径且移出 `bin_dir`）；若触发任何 `aigit-agent`/`aigit`/`git` 启动、非零退出或输出非预期空回复，立即判定失败。同时交叉核对 `procs` 中 `extra_base == 0`（外部宿主另要求 `aigit_agent == 0`、内置要求 `aigit_agent == 1`）、`aigit == 0`、`git == 0`，且 `strace` 模式下 `total == 1`（杜绝额外子进程）。
- **失败绝不记为成功**：缺少程序、外部适配器非绝对路径或不可执行、`--entry` 绕过外部适配程序、参数无效时以退出码 `2` 报错退出；运行中出现非零退出码、非空 `stderr`、原生回复格式不匹配、短路违规、写操作/`sub_stop` 未启动 `aigit`、外部适配器非短路未启动 `aigit-agent`、待办被其他地址代收或原地址收到后未结清、终态 `aigit agent status --json` 存在 `unconfirmed`/`rejected`/`alarms` 或 `src/m0.txt` 附注未结算仍在 `held`、或 `aigit ls --all --json` 中全部改动的版本总数与预期发布次数不符 / 存在 `unpublished` 改动 / `who.agent` 宿主前缀不符时，写入 `"ok": false` 报告并以退出码 `1` 退出。

## 用法

```sh
cargo build --locked -p aigit -p aigit-agent -p aigit-host-agy -p aigit-host-claude -p aigit-host-codex -p aigit-host-dsh

# 1. 随包独立程序（默认 claude）
python3 aigit-plus/aigit-agent/bench/hookbench.py \
  /abs/path/to/target/debug /tmp/hookbench-claude.json \
  --host claude --files 10,2000 --words 0,200 --reps 30 --warmup 2

# 同一构建目录下的 Codex 与 Claude 对照
python3 aigit-plus/aigit-agent/bench/hookbench.py \
  /abs/path/to/target/debug /tmp/hookbench-codex-vs-claude.json \
  --host codex --compare-host claude --modes lib,no_lib

# 2. dsh 迁出前后的入口对照（旧版目录含 aigit-agent，当前目录含 aigit-agent-dsh）
python3 aigit-plus/aigit-agent/bench/hookbench.py \
  /abs/path/to/new/bin /tmp/hookbench-dsh-migration.json \
  --host dsh --compare-bin-dir /abs/path/to/old/bin --compare-legacy-builtin

# 3. 外部示例宿主与随包宿主对照（默认 claude，可用 --host dsh 指定内置基线）
python3 aigit-plus/aigit-agent/bench/hookbench.py \
  /abs/path/to/merged/bin /tmp/hookbench-demo-vs-claude.json \
  --demo-program /abs/path/to/aigit-agent-demo \
  --files 10,2000 --words 0,200 --reps 30 --warmup 2

# 4. 仅运行外部示例宿主（适合搭配 mock aigit-agent 独立验证参数与计时）
python3 aigit-plus/aigit-agent/bench/hookbench.py \
  /abs/path/to/bin /tmp/hookbench-demo.json \
  --host demo --demo-program /abs/path/to/aigit-agent-demo

# 5. 显式跨宿主对照（例如 demo 对照 dsh，或反向对照）
python3 aigit-plus/aigit-agent/bench/hookbench.py \
  /abs/path/to/merged/bin /tmp/hookbench-demo-vs-dsh.json \
  --host demo --demo-program /abs/path/to/aigit-agent-demo --compare-host dsh

# 6. Python 样例与随包 claude 性能对照（含子任务、双 Git 模式、5 轮交替）
PYTHONDONTWRITEBYTECODE=1 python3 aigit-plus/aigit-agent/bench/hookbench.py \
  /abs/path/to/target/debug /tmp/hookbench-claude-code-vs-claude.json \
  --claude-code-program /abs/path/to/aigit-agent-claude-code \
  --subagent --modes lib,no_lib --rounds 5 --order alternate \
  --files 10 --words 0,10 --reps 20 --warmup 2
```

## 输出 JSON 结构

- 顶层：`ok`、`unit`（`"ms"`）、`timing_scope`、`simulation_note`、`environment`（平台、CPU、负载、Python/Git/aigit 版本、HEAD 提交号）、`bin_dir`、`host`、`entry`、`reps`、`warmup`、`rounds`、`order`、`subagent`、`proc_method`（`"strace"` / `"shims"` / `null`）、可选 `program`、`proc_note`；未指定 `--modes` 时顶层含 `git_mode`、`rows`、可选 `compare`；指定 `--modes` 时顶层含 `modes.{lib,no_lib}`，每项包含 `rounds`、`round_orders`、`rows`、`per_round` 与可选 `compare`。失败时为 `ok: false` 与 `error`。
- `rows[*]`：每个 `(files, words)` 包含 `pre_tool`、`post_edit`、`post_read`（启用 `--subagent` 时另含 `sub_pre_tool`、`sub_post_edit_first`、`sub_post_edit_cached`、`sub_stop` 与 `subagent_parity_check`），每项含 `samples`、`failed_samples`、`median_ms`、`p90_ms`、`p95_ms`、`max_ms`、多轮时含 `round_medians_ms`，以及 `procs`（`available`、`method`、`reason`、`entry`、`entry_is_agent`、`aigit_agent`、`extra_base`、`aigit`、`git`、`total`）；短路项另含 `short_circuit_check`（`ok`、`method`、`trapped`）。
- `compare`：包含基线侧 `bin_dir`、`host`、`entry`、可选 `program`、`rows` 以及 `delta`（各项的 `median_ms_diff`、`median_pct`、`p95_ms_diff`、`p95_pct` 与 `procs_diff`）。
