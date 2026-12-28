# Claude Code 的 Python 样例（`claude-code`）与随包程序（`claude`）性能对照

`hookbench.py` 按 `docs/plan-local/extensions.md` 的验收口径，在隔离临时仓库中对比 `examples/claude-host/aigit-agent-claude-code hook <事件>` 与 `aigit-agent-claude hook <事件>` 的延迟、进程计数与行为一致性。两者都通过外部宿主协议与 `aigit-agent` 通信。

> **模拟边界声明**：本工具在隔离临时仓库中向被测进程喂入静态、合法的 Claude Code 原生 hook JSON 载荷，测量的是 **适配层 + `aigit-agent` + `aigit` / `git` 子进程** 的本地端到端开销，**不是真实 Claude Code 宿主客户端进程**（不含真实 TUI、模型推理、真实宿主 IPC 或人工等待）。

## 测量方法与单位

- **复用统一入口**：直接运行 `hookbench.py --claude-code-program <ABS_PATH> --subagent --modes lib,no_lib --rounds 5 --order alternate`，两条路径使用同一批预编译 `aigit` / `aigit-agent` 二进制、同一台机器、同一套 JSON 载荷与元数据文件。
- **双 Git 模式与交替轮次**。分别测试内置 git 库模式（`lib`，显式取消 `AIGIT_NO_LIB`）与纯 `git` 进程模式（`no_lib`，显式设置 `AIGIT_NO_LIB=1`）。默认每种模式运行 1 轮。下例指定 5 轮，每轮新建干净临时仓库，奇偶轮交替执行顺序（`current → baseline` / `baseline → current`）以削弱缓存与热机漂移。
- **隔离边界**。所有仓库、工作目录、`HOME`、`XDG_*`、`TMPDIR`、`PYTHONPYCACHEPREFIX`、空 `GIT_CONFIG_GLOBAL`（`GIT_CONFIG_NOSYSTEM=1`）均位于 `tempfile.mkdtemp(prefix="hookbench-")` 内，退出自动清理。两侧各自在临时仓库登记 `aigit-agent.host.<id>.path`，分别指向 Python 样例和 `bin_dir` 下的 `aigit-agent-claude`，不触碰真实仓库、全局配置或真实宿主。
- **耗时单位与口径**：所有延迟字段单位为 **毫秒（`ms`）**，使用 `time.perf_counter()` 记录单次 hook 从子进程启动到退出的端到端壁钟耗时；输出解析、断言、进程计数与状态核对均在停表后或独立探针中进行，不污染计时。汇总报告跨轮合并样本数 `samples`、`failed_samples`、中位数 `median_ms`（P50）、`p90_ms`、`p95_ms`、`max_ms` 及各轮中位数 `round_medians_ms`。
- **进程计数口径**：在计时轮之外单独测一次。Linux 优先使用 `strace -f -qq -e trace=execve,execveat` 按成功 `execve` 的去重 PID 统计 `aigit_agent`、`extra_base`、`aigit`、`git` 与 `total`（无观察者效应；内置入口若未观测到 `aigit-agent` 明确报 `available: false`）；受限时 POSIX 退回计数垫片（`shims`，仅统计经 `PATH`/`AIGIT_EXE` 触发的三类进程，且 `git` 垫片会使 `gix` 每次 `aigit` 调用双侧各多 1 次 `git config -lz` 探测）；均不可用时输出 `available: false` 与 `null`，绝不虚报 `0`。多轮若出现进程数波动，在 `procs.consistent_across_rounds: false` 中保留各轮明细并在 `procs_diff` 标明不一致。

## 三类相同事实对照项

| 类别 | 指标名 | 发送的相同 Claude Code 事实 | 两条路径预期与差异关注点 |
|---|---|---|---|
| 普通短路 | `pre_tool` | 主会话 `PreToolUse`（`Edit`） | 两条路径均须满足 `aigit_agent == 0`、`extra_base == 0`、`aigit == 0`、`git == 0`，并经陷阱二进制独立验证 |
| 普通短路（子任务） | `sub_pre_tool` | 带未登记 `agent_id` 与 `transcript_path` 的 `PreToolUse`（`Edit`） | 即使携带子任务标识也须零 `aigit-agent` 启动、零读盘短路 |
| 常规工具 | `post_edit` | 主会话 `PostToolUse`（`Edit`，追加改动 `src/m0.txt`） | 触发 `aigit publish --path`，`words > 0` 时核验附注送达（双方都走 `ack: true` 双向确认） |
| 常规工具 | `post_read` | 主会话 `PostToolUse`（`Read`，`src/m0.txt`） | 仅记录已读与检查待送附注，不触发多余 `aigit` 发布 |
| 子任务（首次补查） | `sub_post_edit_first` | 每轮新 `agent_id` 的 `PostToolUse`（`Edit`），磁盘有 `agent-<id>.meta.json`（`parentAgentId: "sub-root", spawnDepth: 2`） | `aigit-agent` 经双向管道发出 `lookup: "lineage"`，双方均按需读取并返回父子关系，`aigit-agent` 重查登记与 `file_stamp` |
| 子任务（命中缓存） | `sub_post_edit_cached` | 已登记 `agent_id`（`sub-hot`）的后续 `PostToolUse`（`Edit`） | 两条路径均命中 `session.agents` 缓存，跳过 `lineage` 补查与额外登记核对 |
| 子任务收尾 | `sub_stop` | 对应 `agent_id` 的 `SubagentStop`（`stop_hook_active=false`, `background_tasks=[]`） | 结束该子任务，核对空输出与进程开销 |

每个 `(files, words)` 场景在计时结束后运行 `subagent_parity_check`。直接读取隔离仓库的 `session.agents` 核对 `sub-count-first`、最后一轮计时子任务、`sub-handoff` 的 `parent` 为 `sub-root` 且直属子任务 `sub-peer` 的 `parent` 为 `""`（均 `lineage_unknown == false`）。同时用 `tell --to <id>` 在各子任务上挂待办，子任务收尾后核对 `held[].to` 仍为原地址（无旧 `owner` 字段），兄弟和上级 `sub-root` 收尾均不会收到子任务待办，最后由原地址各自收到一次并结清。Git 进程数保留作开销指标，两次计数相同也可以通过。

## 运行命令

```sh
# 1) 离线构建待测二进制（勿在源码仓库跑 aigit init/setup）
export PATH="$HOME/.cargo/bin:$PATH"
export CARGO_TARGET_DIR=/abs/path/to/target
export CARGO_NET_OFFLINE=true CARGO_BUILD_JOBS=4 RUST_TEST_THREADS=4
cargo build --offline --locked -p aigit -p aigit-agent -p aigit-host-claude

# 2) 运行失败场景与成功对照回归测试
HOOKBENCH_BIN_DIR="$CARGO_TARGET_DIR/debug" PYTHONDONTWRITEBYTECODE=1 \
  python3 -m unittest aigit-plus/aigit-agent/bench/test_hookbench.py -v

# 3) 实跑 Python 样例与随包 claude 5 轮双模式对照（报告写到 /tmp）
PYTHONDONTWRITEBYTECODE=1 python3 aigit-plus/aigit-agent/bench/hookbench.py \
  "$CARGO_TARGET_DIR/debug" /tmp/claude-code-vs-bundled.json \
  --claude-code-program "$(pwd)/aigit-plus/aigit-agent/examples/claude-host/aigit-agent-claude-code" \
  --subagent --modes lib,no_lib --rounds 5 --order alternate \
  --files 10 --words 0,10 --reps 20 --warmup 2
```

## 异常处理与退出码

- **退出码 `2`（参数或前提无效）**。缺少 `aigit`、`aigit-agent` 或 `aigit-agent-claude`、外部程序路径非绝对路径或不可执行、`--entry`/`--compare-entry` 绕过外部适配程序、`--subagent` 用于不支持的宿主、`--modes` 非法或重复、`--rounds < 1`、`--reps < 1` 等，向 `stderr` 打印原因且不写出虚假成功报告。
- **退出码 `1`（运行或校验失败）**：任意 hook 非零退出、超时（60s）、非空 `stderr`、原生回复格式不符、短路陷阱触发任何启动或 `strace` 观测到 `total != 1`、外置非短路事件未启动 `aigit-agent`、写操作/`sub_stop` 未启动 `aigit`、`aigit agent status --json` 缺少会话/读写记录或存在 `unconfirmed`/`rejected`/`alarms` 或 `src/m0.txt` 附注未结算仍在 `held`、`aigit ls --all --json` 中全部改动的版本总数与预期发布次数不符 / 残留 `unpublished` 改动 / `who.agent` 前缀不是预期宿主、或 `subagent_parity_check` 发现父子记录、接收地址或结算错误 时，立即中止、写出 `{"ok": false, "error": "..."}` 并在 `finally` 清理临时目录，绝不将失败样本或吞错假快混入统计。
- **退出码 `0`**：全部模式、轮次与核验通过，写出完整 JSON 报告。

## 局限与未覆盖范围

1. **模拟载荷而非真实宿主**：仅回放静态 Claude Code JSON 载荷，未覆盖真实 Claude Code 客户端进程启动开销、流式输出、hook 超时管理及真实用户会话并发。
2. **构建配置影响**：`debug` 构建的 Rust 二进制比 `release` 慢，适合观察相对差值与进程数结构；发布验收需改用 `release` 二进制并扩展 `--files 10,2000 --words 0,200`。
3. **未覆盖的宿主能力**：`claude-code` 样例固定声明 `wake: false` 且为只读项目级 `setup` 核对，本基准未测反向 `wake`、跨目录多 worktree 锁竞争（见 `conflict_latency.py`）、`PreToolUse` `Write` 整文件拦截/`Bash` 占位、`PostToolUseFailure` 及 `Stop` 续行路径。
4. **平台范围**：`strace` 精确进程树统计仅在 Linux（含 WSL）可用；其他 POSIX 退回垫片，Windows 下不提供进程数统计（输出 `available: false`）且当前未在 Windows/macOS 实测。
