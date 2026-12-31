# `dsh` 独立宿主适配器

`aigit-agent-dsh` 是 DSH 的 standalone Rust adapter，源码在
`aigit-plus/aigit-agent/adapters/dsh/`。DSH Cordis bundle 位于
`aigit-plus/aigit-agent/hosts/dsh/`，负责监听进程内事件并调用适配器。适配器再通过
host-wire v1 与 `aigit-agent` 交换标准事件和回复；DSH 不需要编进 `aigit-agent` 的 builtin 列表。
四家宿主的会话能力、前端与安装对照见 [../README.md](../README.md)，叫醒流程见 [wake.md](wake.md)。

## 子 agent 源码事实

1. **身份与血缘**：本地子 agent 经过 `tools/pre-execute` 和 `tools/post-execute`，按
   `session.header.origin === 'subagent'` 识别。`header.parentSession` 是直接上级，
   `delegationDepth === 1` 为主 agent 派发，桥接传 `parent_is_root: true` 并省略 `parent`。
   确认直属主会话编号后，桥接另传 `subagent.root_session`。`session_id` 仍记录子任务号；
   适配器把主会话号交给 `aigit-agent` 核对归属。更深层级只传直接上级。缺少深度时可核实一层活动父会话，
   证据不足或冲突则保留未知。子任务的 `session/disposed` 不重新激活它或结束主会话。
2. **结束与续行**：本地子 agent 的 `agent/turn-stopping` 在无活动后台任务时标为结束并登记
   去重，收到 `Continue` 对该子 agent 调 `steer`；异常 `turn/end` 与未去重的父侧
   `subagent/end` 仅作事后通知、不可续行。
3. **上下文与工作目录**：子工具结果追加到该子 agent 的 `additionalContexts`，不调上级
   `inject`；`cwd` 按子 session 查 `workingDirectory`，不冒充主 agent 目录。

## 1. Bundle、adapter 与 host-wire v1

`hosts/dsh/` 是基于 `@deepseek-ai/cordis` 的 Profile Bundle。bundle 将原生事件作为 stdin JSON
交给 `aigit-agent-dsh hook <event>`；adapter 解析 DSH 字段，通过 host-wire v1 调用
`aigit-agent host hook dsh <adapter-path>`，再把标准回复转换成 bundle 使用的 JSON action。
规范化事件的 `version` 为 `1`，原始宿主字段不会越过 adapter 边界。

Bundle 转发的事件如下：

- `agent/created` / 无错 `compaction/end` → `session-start`（`Context` 调 `agent.inject`）
- `session/disposed` → `session-end`（仅观察）
- `agent/pre-step`（`step == 1` → `turn-start`，`step >= 2` → `before-model`；`Context` 追加到 `messages`）
- `tools/pre-execute` → `before-tool`（桥把可改文件的操作事实交给`aigit-agent`，由它按路径决定是否送话；只读操作不转发。收到 `{"action":"deny","reason":"..."}` 时返回
  `{ kind: 'deny', reason }`。`write` 与 `apply_patch` 的 `*** Add File:` 整文件覆写不拦，盖掉了没读过的内容时在 `tools/post-execute` 说）
- `bash` 命中[直接测试和编译](../README.md#直接测试和编译)时，桥用已有的 `deny` 和 `reason` 给出同目录重跑命令。桥只传决定和消息，`pwsh` 的语法和 `terminal_send` 所处的终端状态无法按 Bash 确认，放行。
- `tools/post-execute` → `after-tool`（不绑 `exec.signal`；`Context` 追加到 `additionalContexts`）
- `agent/turn-stopping` / 未经前者上报的 `turn/end` / 未去重的 `subagent/end` → `turn-end`
  （turn-end 超时 **630 秒**；仅 `agent/turn-stopping` 可 `Continue` 并调 `agent.steer`）

普通事件超时 10 秒；超时后 Unix 用进程组、Windows 用 `taskkill /T /F` 结束整棵子进程树。
同会话的 `before-tool`、`after-tool`、`pre-step`、`turn-end` 与 `session-end` 串行执行。
空回复表示 `Nothing`；其余 bundle action 为 `context`、`deny` 和 `continue`，各自带 `text` 或
`reason` 字段。

## 2. 字段解析规则

- **`TurnEnd` 与 `TurnDisposition`**：
  - `stop_reason` 为 `completed`、活动 job 与 subagent 数均为 0 且无 `error` → `Complete`；
  - `has_background_work == true` 或任一活动计数 > 0 → `WaitingBackground`；
  - `aborted`、`error`、`blocked`、`max-tokens`、`interrupted`、`forked`、`aborted == true`
    或非空 `error` → `Failed`；
  - 原因不认识或计数缺失且无未完成证据 → `Unverified`（未加载 jobs 服务时传 0，查询抛异常时传 `null`）。
    `continued` 由 bundle 按会话跟踪，`turn/end` 时清零。
- **`writes`**：`write`/`edit` 取 `file_path`（兼容 `path`）；`str_replace_editor` 除 `view` 外取
  `path`；`apply_patch` 用共用解析器提取 `Add`/`Update`/`Delete`/`Move to`（空补丁为
  `Some(vec![])`）。已知只读工具为 `Some(vec![])`；shell、`run_code`、`subagent*`、`workflow`、
  `ralph` 和未知工具为 `None`。
- **`reads` 与 `looks`**：`read` 和 `str_replace_editor(view)` 无范围参数时记入 `reads`，带范围参数
  只记入 `looks`；`glob`/`grep` 带 `path` 时记入 `looks`。
- **`command`、`background` 与 `ok`**：`BeforeTool` 中仅 `run_in_background == true` 标记后台，
  `subagent*` 不在工具前预标后台。`AfterTool` 依据 `is_error`、shell 的 `value.kind` / `meta`、
  `exitCode`、持久 shell 的 `status_tail`、`apply_patch` 的操作状态和 subagent activation 结果判定。

## 3. Setup

从仓库根目录使用 `aigit setup --host dsh`，或加上 `--dry-run`、`--check`、`--remove`。默认接入用户全局范围，`--global` 仍可显式写出。
DSH 只支持全局接入；adapter 收到一条 host-wire v1 setup 请求后，逐 profile 调用 DSH CLI：

- 安装：`dsh plugin --profile <profile> add <bundle-path>`
- 卸载：`dsh plugin --profile <profile> remove aigit-agent`

默认 profiles 是 `headless` 与 `web`。在当前仓库的 Git 配置中设置 `aigit-setup.dshProfiles`
可替换默认值；可以重复配置多个 profile，也可以用逗号分隔，例如：

```sh
git config --local --add aigit-setup.dshProfiles headless
git config --local --add aigit-setup.dshProfiles web
git config --local --add aigit-setup.dshProfiles acp
```

Profile 名仅允许最多 64 个 ASCII 字母、数字、`-` 和 `_`。`DSH_HOME` 若已设置必须是绝对路径；
否则使用 `~/.dsh`。adapter 检查 profile 的 `package.json`，并在 DSH_HOME 下锁住装卸操作；它不直接
改写 DSH 配置。setup 回执列出受影响的 profile manifest。桌面应用管理的 `desktop` profile 不应通过
外部 `dsh plugin` CLI 操作。

DSH 适配器优先读取 `AIGIT_AGENT_DSH_PACKAGE` 指定的绝对目录。安装版默认读取安装根目录的 `hosts/dsh/`。
开发版按正在运行的 `target/<profile>` 或 `target/<triple>/<profile>` 回到工作区，读取 `aigit-plus/aigit-agent/hosts/dsh/`。构建目录在工作区外时，请显式指定资源目录。

## 4. 叫醒与开发验证

桥接会在 DSH 进程内启动仅监听 loopback 的 TCP 入口；adapter 的 `wake` 命令校验 DSH 回执，并将结果
作为 host-wire v1 的 `delivered`、`failed` 或 `uncertain` 回执交还 `aigit-agent`。完整地址与重试行为见
[wake.md](wake.md)。

Rust adapter 可定向验证：

```sh
cargo test -p aigit-host-dsh
```

测试用临时 profile、假 `dsh` CLI 和 loopback TCP 服务，不需要真实 DSH CLI 凭据。TypeScript bundle 的
生成文件与测试说明见 [hosts/dsh README](../../../../../aigit-plus/aigit-agent/hosts/dsh/README.md)。

## 5. 已知局限

- 持久 shell 与交互 PTY 无法稳定判定退出码时 `tool.ok` 保持 `None`。
- PTC `run_code` 内直接调 Node `fs` 及 `apply_patch` 中途失败由后续工作区快照兜底。
- `session/disposed` 可能伴随回滚或移除，仅作观察；GUI 与独立 IDE 尚未做 DSH 真机实测。
