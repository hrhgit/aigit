# `claude-host`：外部宿主协议 v1 的 Claude Code 适配器样例

本目录提供仅依赖 Python 3 标准库的独立样例 `aigit-agent-claude-code`（宿主 id 为 `claude-code`），用于演示分发、只读核对、升级卸载与双向回执。正式接入 Claude Code 使用[随包程序 `aigit-agent-claude`](../../adapters/claude/README.md)（宿主 id 为 `claude`）。

## 目录结构与独立分发

运行时仅需一起复制入口与同级包目录（无需 Rust 依赖，软链调用会自动按 `realpath(__file__)` 定位同级 `claude_host/`，并保留 `abspath(sys.argv[0])` 供 `aigit-agent host hook` 核对登记路径）：

```sh
mkdir -p "$DEST"
cp -R aigit-plus/aigit-agent/examples/claude-host/aigit-agent-claude-code \
      aigit-plus/aigit-agent/examples/claude-host/claude_host "$DEST/"
```

| 路径 | 用途 |
|---|---|
| `aigit-agent-claude-code` | 可执行入口（`chmod +x`），调度 `setup`、`hook`、`wake` |
| `claude_host/strict_json.py` | 严格 JSON（拒重复键与 `NaN`/`Infinity`）、4 MiB 上限读取与普通文件安全读取（供快路径与各模块共用） |
| `claude_host/json_wire.py` | 按需加载的 `aigit-agent` 管道双向查询循环、超时、进程组强杀与回执确认 |
| `claude_host/lineage.py` | 按需读取同会话子任务 `agent-<id>.meta.json`（上限 64 KiB、拒软链与特殊文件、不上传原始元数据） |
| `claude_host/hooks.py` | 9 个 Claude Code hook 译为 v1 请求（有子任务时声明 `lookups:["lineage"]`）、普通 `PreToolUse` 短路与原生回复渲染 |
| `claude_host/setup_check.py` | 合并核对项目与本地设置，只读 `setup` 与 `wake=false` |
| `claude_host/hook_command.py` | 识别直接调用适配器的命令与参数，不执行配置中的命令 |
| `test_claude_*.py` | 不连接真实宿主的离线 Python 单元测试（含 `test_claude_lineage.py` 按需父子查询测试） |
| `smoke.py`、`smoke_support.py` | 复制运行包到临时目录，用预构建二进制核对装卸、回执和升级 |
| `smoke_lineage.py` | 用模拟会话记录直接核对 `session.agents` 的 lineage 登记、显式 `--to` 收件地址隔离与保留、多文件命中一次、缺失证据与断管重送。软链接和断管用例只在 POSIX 运行 |

## 边界与能力声明

- **宿主标识与范围**。固定 `claude-code`，拒绝其他标识及 `scope=global`，声明 `scopes: ["project"]`、`wake: {"can_wake": false, "checks_idle": false}`。`aigit-agent hosts --json` 按发行顺序列出 `claude`、`codex`、`agy`、`dsh` 四家随包程序。
- **只读核对、零写入、不谎报**：`setup` 绝不创建、修改或删除任何真实文件，合并核对每个目录的 `.claude/settings.json` 和 `.claude/settings.local.json`。9 个必需事件各须有一条覆盖整个事件的直接命令，指向登记的**原样绝对路径**。重复、局部匹配、带条件或禁用 hook 均报未完整安装。覆盖整个事件的 matcher 可省略，或写作 `""`、`*`、`.*`、`^.*$`。
  - 缺失或配置不完整（缺事件、旧路径、错 hook 参数或额外未支持事件）时：`plan`/`check` 如实报 `installed: false` 并给手动修复说明；`install` 明确返回 `ok: false`（绝不谎报 `installed: true`）。
  - 9 个事件仍存在或有残留条目时：`remove_plan` 报 `installed: true`，`remove` 返回 `ok: false`（绝不谎报已卸载），须先手动清理后再执行 `--remove`。
  - 符号链接、损坏 JSON、重复键、`NaN` 或畸形 `hooks` 结构时：所有 `setup` 操作均返回 `ok: false` 并给手动修复提示。
- **严格 9 个 Hook**：仅覆盖 `SessionStart`、`SessionEnd`、`UserPromptSubmit`、`PreToolUse`、`PostToolUse`、`PostToolUseFailure`、`Stop`、`StopFailure`、`SubagentStop`；未知 hook（如 `PostToolBatch`、`Notification`、`SubagentStart`）或参数冲突明确报错退出，绝不静默当 `nothing`。普通非占位 `PreToolUse`（`Read`/`Edit`/`Grep`/`Glob` 等）在严格 JSON 与字段校验后零 `aigit-agent` 进程短路退出 `0`。
- **按需子任务父子关系查询（`lookups: ["lineage"]`）**：仅在带 `agent_id` 的 hook 上声明 `lookups: ["lineage"]`，主会话和短路 `PreToolUse` 保持原状、不声明也不读盘。仅当 `aigit-agent` 在同一管道发起 `{"version":1,"ok":true,"lookup":"lineage"}` 时，才校验 `transcript_path` 与当前 `session_id` 一致并只读 `<session_id>/subagents/agent-<agent_id>.meta.json`（上限 64 KiB，拒绝软链、目录、FIFO 等非普通文件）；证据明确时仅回 `{"parent":"..."}` 或 `{"parent_is_root":true}`，其余缺失、跨会话、畸形或不明确情形一律回 `result: null`（不猜测、不上传原始元数据）。遇到未知/未声明查询、重复查询或查询版本不匹配时明确报错且不确认回执。
- **帧安全与先写出后回执**：读写管道均限时且以独立进程组启动，写大帧 `aigit-agent` 不读或子进程后代继承管道超时时直接杀整组进程并快速退出；拒绝重复键、`NaN`/`Infinity`、超 4 MiB、错误类型及缺 `\n` 残缺帧；`ack: true` 时先完整写出 Claude Code 原生 JSON 并 `flush`，再发 `{"version":1,"written":true}\n`，未能写全或异常时绝不确认并返回非零。

## 独立安装、升级与卸载（临时隔离仓库示例）

以下仅在临时仓库与隔离 `HOME` 中操作（勿在源码仓库直接跑 `aigit init`/`setup`）：

```sh
# 1) 登记已复制到 "$DEST" 的外部适配器
git -C "$REPO" config --local aigit-agent.host.claude-code.path "$DEST/aigit-agent-claude-code"

# 2) 未手动配置前：dry-run / check 如实报告缺失，install 拒绝谎报
aigit -C "$REPO" setup --project --host claude-code --dry-run --json
aigit -C "$REPO" setup --project --host claude-code --check --json

# 3) 按下方参考片段手动写入各工作目录的 .claude/settings.json，再核对接入
aigit -C "$REPO" setup --project --host claude-code --json
aigit -C "$REPO" setup --project --host claude-code --check --json

# 4) 升级：同协议原地替换（保留现有会话和未读附注）或切到新目录并同步更新配置与登记

# 5) 卸载：先手动移除两份设置中本插件的条目，再执行 --remove 与撤登记
aigit -C "$REPO" setup --project --host claude-code --remove --json
git -C "$REPO" config --local --unset-all aigit-agent.host.claude-code.path
```

## 原生 `.claude/settings.json` 参考片段（手动配置用）

在隔离环境演示时保留用户配置，路径含空格时按 shell 规则加引号，`Stop` 和 `SubagentStop` 建议保留 `timeout: 630`。同一原生事件只接一个入口，避免随包程序和样例重复处理。

```json
{
  "hooks": {
    "SessionStart": [{"hooks": [{"type": "command", "command": "/abs/dest/aigit-agent-claude-code hook SessionStart"}]}],
    "UserPromptSubmit": [{"hooks": [{"type": "command", "command": "/abs/dest/aigit-agent-claude-code hook UserPromptSubmit"}]}],
    "PreToolUse": [{"hooks": [{"type": "command", "command": "/abs/dest/aigit-agent-claude-code hook PreToolUse"}]}],
    "PostToolUse": [{"hooks": [{"type": "command", "command": "/abs/dest/aigit-agent-claude-code hook PostToolUse"}]}],
    "PostToolUseFailure": [{"hooks": [{"type": "command", "command": "/abs/dest/aigit-agent-claude-code hook PostToolUseFailure"}]}],
    "Stop": [{"hooks": [{"type": "command", "command": "/abs/dest/aigit-agent-claude-code hook Stop", "timeout": 630}]}],
    "StopFailure": [{"hooks": [{"type": "command", "command": "/abs/dest/aigit-agent-claude-code hook StopFailure"}]}],
    "SubagentStop": [{"hooks": [{"type": "command", "command": "/abs/dest/aigit-agent-claude-code hook SubagentStop", "timeout": 630}]}],
    "SessionEnd": [{"hooks": [{"type": "command", "command": "/abs/dest/aigit-agent-claude-code hook SessionEnd"}]}]
  }
}
```

## 原生回复映射

| v1 `reply.kind` | 允许的 hook | Claude Code 原生 stdout |
|---|---|---|
| `nothing` | 全部 9 个 | 空输出，退出 `0` |
| `context` | `SessionStart`、`UserPromptSubmit`、`PreToolUse`、`PostToolUse`、`PostToolUseFailure` | `{"hookSpecificOutput":{"hookEventName":"<Hook>","additionalContext":"..."}}` |
| `deny` | `PreToolUse` | `{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"..."}}` |
| `continue` | `Stop`、`SubagentStop` | `{"decision":"block","reason":"..."}` |

调试/测试环境变量：`AIGIT_AGENT_BIN` 指定 `aigit-agent` 路径；`AIGIT_CLAUDE_HOST_TIMEOUT` 覆盖 `aigit-agent` 管道单帧超时秒数（正有限浮点数）。

## 运行测试与双模式端到端烟测

`smoke_parity.py` 在两份临时仓库中分别登记随包 `claude` 和样例 `claude-code`，回放相同事件，逐步核对原生回复、占位、待办、主干内容和作者。它检查无关编辑是否安静、相关编辑和轮末是否只交付一次、换会话时是否保留未完成待办。回放不启动真实客户端。默认复制并运行本目录的 Python 样例包。传入 `--adapter PATH` 时直接核实并调用该独立可执行文件（`<adapter> hook <EVENT>`，仍登记为 `claude-code`，经 `AIGIT_AGENT_BIN` 指定 `--bin-dir` 下绝对路径的 `aigit-agent`，不复制二进制也不依赖 `claude_host/`）。

```sh
cargo build --locked -p aigit -p aigit-agent -p aigit-host-claude -p aigit-setup

PYTHONDONTWRITEBYTECODE=1 python3 -m unittest discover \
  -s aigit-plus/aigit-agent/examples/claude-host -p "test_*.py" -v

PYTHONDONTWRITEBYTECODE=1 python3 aigit-plus/aigit-agent/examples/claude-host/smoke.py \
  --bin-dir /path/to/target/debug --json
PYTHONDONTWRITEBYTECODE=1 AIGIT_NO_LIB=1 python3 aigit-plus/aigit-agent/examples/claude-host/smoke.py \
  --bin-dir /path/to/target/debug --json

PYTHONDONTWRITEBYTECODE=1 python3 aigit-plus/aigit-agent/examples/claude-host/smoke_parity.py \
  --bin-dir /path/to/target/debug --git-mode both --json
PYTHONDONTWRITEBYTECODE=1 python3 aigit-plus/aigit-agent/examples/claude-host/smoke_parity.py \
  --bin-dir /path/to/target/debug \
  --adapter /abs/path/to/adapter \
  --git-mode both --json
```
