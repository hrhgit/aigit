# `aigit-agent` 插件包（DeepSeek Harness / `dsh`）

`dsh` 通过 `dsh.bundle.patch` 加载名为 `aigit-agent` 的 Profile 组合包。组合包监听
Cordis 事件，按会话串行处理，需决策时启动独立适配器 `aigit-agent-dsh hook <原生事件名>`。

## 原生事件与回复

组合包向适配器的标准输入写入一个 JSON 对象后关闭输入，从标准输出读取原生回复。
命令行事件名、`hook` 和 `dsh_event` 三者相同。例如，第 2 步调用
`aigit-agent-dsh hook agent/pre-step`，输入中的 `hook` 和 `dsh_event` 都是
`agent/pre-step`，`step` 为数字 `2`。适配器根据 `step` 判断当前时机。

| 原生事件 | 组合包的处理 |
| --- | --- |
| `agent/created`、成功的 `compaction/end` | 开始或恢复会话。收到 `context` 时调用 `agent.inject`。 |
| `agent/pre-step` | 首步有消息时开启本轮，后续步骤在模型调用前转发。将 `context` 追加到 `messages`。 |
| `tools/pre-execute` | 先等下游决策。按下文规则筛选工具，收到 `deny` 时阻止执行。 |
| `tools/post-execute` | 发送工具结果摘要，将 `context` 追加到 `additionalContexts`。 |
| `agent/turn-stopping` | 报告轮末。只有此处收到 `continue` 时能调用 `agent.steer` 续行。 |
| `turn/end`、`subagent/end` | 补报尚未处理的轮末或子任务结束。父侧代报时，`session_id` 和 `subagent.id` 都是子会话号。 |
| `session/disposed` | 通知会话结束。 |

正常运行时，工具执行前只转发前台占位工具（`bash`、`pwsh`、`terminal_send`、`run_code`、
`apply_patch`）、整文件写入工具 `write` 和带 `run_in_background: true` 的调用。
其余调用直接返回下游决策。规则与独立适配器的 `adapters/dsh/src/tools.rs` 对齐。

原生回复为空表示无需动作。`context` 携带 `text`，`deny` 和 `continue` 携带 `reason`。
普通调用默认超时 10 秒，三种轮末调用默认超时 630 秒，可用 `timeoutMs` 和
`turnEndTimeoutMs` 调整。适配器通过 Rust `host-kit` 与 `aigit-agent` 交换 host-wire v1
双向 NDJSON。`aigit-agent` 要求回执时，`host-kit` 写出并刷新原生回复后才发送 `written: true`。

组合包在 `127.0.0.1` 的随机端口提供带随机口令的叫醒入口，供适配器在常驻会话空闲时开启新一轮。

## 安装与配置

准备 Node.js 24 或更高版本、`dsh` 0.2.0 或更高版本和 `pnpm`。让 `PATH` 能找到
`aigit`、`aigit-agent`、`aigit-agent-dsh` 和 `dsh`。在已接入 `aigit-agent` 的目标仓库运行：

```sh
aigit setup --host dsh
aigit setup --host dsh --check
```

DSH 只支持用户全局安装，也可显式加 `--global`。使用 `--project` 时，安装命令只核对已有全局插件并在已装好时补上仓库登记，卸载命令跳过全局插件。

安装程序在仓库本地的 `aigit-agent.host.dsh.path` 登记适配器绝对路径，
已有登记时复用该路径。组合包优先原样使用 profile 中 `id: aigit-agent` 的 `executable`
配置，请填与登记值一致的绝对路径。省略时从 DSH 进程的 `PATH` 查找 `aigit-agent-dsh`。

默认安装到 `headless` 和 `web`。仓库本地 Git 配置 `aigit-setup.dshProfiles` 可用逗号分隔或
重复设置。profile 位于 `$DSH_HOME/profiles/<profile>`，`DSH_HOME` 默认是 `~/.dsh`。
要安装自建组合包，可将 `AIGIT_AGENT_DSH_PACKAGE` 设为含有 `lib/index.js` 的包目录绝对路径。

## 手动安装

手动接入时，先在目标仓库登记适配器，再为需要的 profile 添加组合包。以下以稳定版默认安装路径为例。

```sh
git config --local aigit-agent.host.dsh.path "$HOME/.local/aigit/current/bin/aigit-agent-dsh"
dsh plugin --profile headless add ~/.local/aigit/current/hosts/dsh
dsh plugin --profile web add ~/.local/aigit/current/hosts/dsh
# 如使用 ACP 或 SDK 模式，按需装入
dsh plugin --profile acp add ~/.local/aigit/current/hosts/dsh
dsh plugin --profile sdk add ~/.local/aigit/current/hosts/dsh
```

`dsh plugin ... add` 会把 `aigit-agent` 装入对应 profile 并写入 `dsh.profile.bundles`。
开发者从源码仓库安装时，把路径换成 `./aigit-plus/aigit-agent/hosts/dsh`。

## 确认已装上

```sh
dsh plugin --profile headless why aigit-agent
dsh --profile headless --dump-config
dsh --profile headless --dump-config-schema
```

## 卸载

在目标仓库运行 `aigit setup --remove --host dsh`。手动卸载时逐个指定 profile。

```sh
dsh plugin --profile headless remove aigit-agent
dsh plugin --profile web remove aigit-agent
```

（装过 `acp`、`sdk` 等 profile 时同理执行 `remove aigit-agent`。）

## 开发、构建与测试

准备好 `tsc` 和 `@types/node` 后，在本目录运行以下命令。`lib/` 下的 JavaScript 和类型声明
由 `src/*.ts` 生成，随源码一起交付。

```sh
npm run build
npm test
```

`test/spawn.test.mjs` 从 `apply()` 触发各原生事件，利用假适配器核对命令行参数和标准输入，
覆盖 `agent/pre-step` 的首步与后续步骤、轮末补报和父侧 `subagent/end`。

## 各前端是否生效

`headless`、`web`、Desktop、ACP 与 SDK profile 的完整支持与安装限制统一见
`docs/plus/agent/hosts/README.md`。
