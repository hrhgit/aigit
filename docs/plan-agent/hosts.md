# 各家宿主怎么接

每家一个适配器，用 Go 写，编在底座里。它只做翻译，不做决定。

## 一次 hook 怎么走

1. 宿主启动 `aigit-agent-hook <宿主>`，它把宿主给的内容原样交给底座，自己不解析。连不上、断了或没有回音时，交给旁边的主程序用同一个编号接着办。
2. 底座里的适配器翻成统一事件。
3. 挑出要问的规则和插件，同时问，合并回答，再加上此刻该送的话。
4. 适配器翻成这家的格式。hook 程序写给宿主，写成功后告诉底座，底座才把话记成 `delivered`。

hook 程序很少需要改。Codex 的 hook 命令一变就得重新信任一次，这样平时升级不会碰到。

目录不在 git 仓库里时，hook 程序查一下就退出，不连底座。在仓库里但没接入 aigit 的，由底座看一眼就答完，不会为它启动底座。

## 适配器要给什么

必须有的两样：把原始内容翻成事件，把回答翻成这家的格式。

其余按能力声明，没有就不写：

| 能力 | 做什么 |
|---|---|
| `wake` | 叫醒闲着的会话 |
| `queue` | 排到下一轮 |
| `interrupt` | 停下当前这一轮并换成新的话 |
| `start`、`resume`、`stop` | 启动、续开、停下，含无人值守 |
| `history` | 读会话记录，也用来核对话送到没有 |
| `models`、`quota`、`stop_reason` | 查模型、额度、停下的原因 |
| `install` | 把 hook 装进这家，查有没有装好、能不能真的触发 |
| `identify` | 从环境变量认出当前命令属于哪个会话 |

别的宿主不用改底座：写一个 `aigit-<名字> agent-host` 程序，登记 [`aigit-agent.host.<名字>.path`](../../aigit-plus/aigit-agent/examples/demo-host/README.md)，按同样的内容一行一个 JSON 来往。自带的四家也通过同一个 Go 接口接，没有特权。

## 四家现在能做到什么

新底座按实际收到的 hook 和真实会话里生效的回答登记能力。各家样例和时间线在 `aigit-plus/aigit-agent/<宿主>/testdata/<版本>/`。启动和查询见[实测记录](#启动和查询实测)。

| | Claude Code | Codex | `agy` | `dsh` |
|---|---|---|---|---|
| 会话开始时附话 | 能 | 能 | 能 | 能 |
| 用户发话时附话 | 能 | 能 | 首次调模型前 | 首次调模型前 |
| 工具执行前附话 | 能 | 能 | 不能 | 能 |
| 拦下工具 | 能 | 能 | 能 | 能 |
| 改写命令 | 能 | 试改后仍执行原命令 | 未录到 | 参数已固定 |
| 工具执行后直接附话 | 能 | 能 | 只能在调模型前附话 | 能 |
| 停下时让它接着做 | 能 | 能 | 能 | 能 |
| 用户原话 | 有 | 有 | 有 | 有 |
| 等批准 | 有 | 有 | 未录到 | 有 |
| 压缩后重新开始 | 有 | 有 | 未录到 | 有 |
| 会话结束 | 有 | 有 | 没有 | 有 |
| 后台启动、续开和停下 | 能 | 能 | 能 | 能 |
| 读记录、查模型 | 能 | 能 | 能 | 能 |
| 查额度 | 本机订阅 | 直连或 Magpie | 未提供 | 未提供 |
| 查停止原因 | 请求和最终报错 | 最终回合记录 | 日志里的额度报错 | 只保留通知里的原因 |

**Claude Code 2.1.358 录到的**，样例在 `aigit-agent/claude/testdata/`：

- 用户拒绝工具或按 Esc 中断后，一个 hook 都不来。底座在下一轮开始或会话结束时补上，写 `unknown`。
- 后台任务结束没有单独的 hook，而是替用户发一段 `<task-notification>` 开新一轮。`turn.start` 的 `by` 因此分 `user` 和 `task`。
- Claude 自己的小帮手（猜下一句话、写压缩摘要）也报 `SubagentStop`，类型是空的，不算 agent 派的。
- 等批准时 `PermissionRequest` 和 `Notification` 说的是同一件事，只用前一个。
- `StopFailure` 分得出限流、欠费和没登录，分不出是额度用完还是请求太密，也没有恢复时间。

**Codex CLI 0.180.0 录到的**，见[样例](../../aigit-plus/aigit-agent/codex/testdata/0.180.0/)：

- `SessionStart` 区分新开、续开和压缩。续开前就可能有压缩请求，只有 `PreModelRequest.kind=sampling` 算一步。`UserPromptSubmit` 带用户原话。
- 命令和用命令读文件都报 `Bash`。成功和失败的 `tool_response` 都是文字，退出状态记未知。后台命令在轮询看到结束时才收到同一调用号的 `PostToolUse`，没有单独的后台任务号。
- `apply_patch` 从 `tool_input.command` 读补丁。样例同一次修改、新增、移动和删除涉及五条路径，移动的两端都算。`SubagentStart` 和 `SubagentStop` 给子 agent 编号和类型。
- `PermissionRequest` 报等批准。人拒绝后缺工具结束，由底座补未知。中断收到 `Interrupt`，单独记结束原因。`SessionEnd` 才结束整个会话。
- 开场、用户发话、工具前后均能附话。工具前回 `permissionDecision: deny` 可拦下。试回 `updatedInput` 后仍执行原命令，所以不声明改写。主、子停下时都能用 `decision: block` 和 `reason` 让它接着做。

**Antigravity CLI 1.6.7（`agy`）录到的**，见[样例](../../aigit-plus/aigit-agent/agy/testdata/1.6.7/)：

- `PreInvocation` 给出 `lastUserInput`。主会话的 `invocationNum` 从 0 开始，续开下一轮又从 0 开始。子 agent 回话唤起主会话也可能重新计数，单凭上一条用户输入分不清是谁唤起。子会话的 `conversationId` 与 `rootConversationId` 不同，子会话自己的第 0 步属于子 agent。
- `read_file`、`edit_file`、`write_file` 给 `Path`。`run_command` 的退出码只在说明文字里，命令退出 1 时 `error` 仍为空。转后台时没有独立通知，按原调用号等结果。
- 开场和调模型前用 `injectSteps` 附话，工具前明确答 `allow` 或 `deny`。`Stop` 的 `fullyIdle` 表示是否已完全停下，主、子会话都接得住 `continue`。`PostInvocation` 没给额外的结束依据。
- 试申请权限时没有独立的等批准通知。中断后没再收到工具结束或 `Stop`，也没收到会话结束或进程号。样例末尾的 `process_gone` 来自重放时模拟进程消失。实机会话还在时，下一轮可补齐上轮缺的结束。

**DeepSeek Harness 0.4.0-rc.2（`dsh`）录到的**，见[样例](../../aigit-plus/aigit-agent/dsh/testdata/0.4.0-rc.2/)：

- 这家只在进程内通知。用 `dsh headless --patch <临时文件>` 加载[转接模块](../../aigit-plus/aigit-agent/hosts/dsh/lib/index.js)，模块从 `PATH` 调 `aigit-agent-hook dsh`。临时文件与模块放在一起，内容如下。

  ```yaml
  - insert:
      - id: aigit-agent
        name: ./bridge.mjs
  ```

- `agent/created` 区分新开和续开，`agent/pre-step` 第一步的 `messages` 里按 `source.kind=user` 取原话。子 agent 从 `parentSession` 归到主会话。实测调用宿主的压缩功能，成功的 `compaction/end` 对应 `source=compact`。
- `read`、`edit`、`write` 给 `file_path`。`apply_patch` 执行前从 `args.input` 取所有路径，执行后用 `value.affectedPaths`，样例一次写了三个文件。`bash` 退出 1 时 `isError` 仍为假，命令结果看 `value.exitCode`。后台命令给 `jobId`，用它和 `job/settled` 配对。
- `approval/asked` 报等批准，无人能批准时工具失败。工具前拦下也会收到执行后通知，转接模块只报放行过的调用的结束。参数在执行前已固定。开场、调模型前和工具前后均能附话。
- `agent/turn-stopping` 能让主、子 agent 接着做，同一回合再停时记 `again`。中断收到 `turn/end` 的 `aborted`。主会话的 `session/disposed` 才结束会话。

2026-12-31 在 Mac 上分别用临时仓库和独立的 `AIGIT_AGENT_HOME` 验收这三家。每家都在会话中强杀过底座，`crashes` 能查到，会话继续执行。被拦下的命令没有生成文件，停下后追加的命令生成了文件，子 agent 也都在被要求继续后执行了新命令。

## 四家怎样从外面送话

附话和接着做随 hook 的回答走，四家都能，见上表。从外面送各走各的路，用 `aigit agent hosts` 查：

| | Claude Code | Codex | `agy` | `dsh` |
|---|---|---|---|---|
| 叫醒 | 写会话自己的收件套接字 | `codex queue` | 本机 HTTP 接口 | 转接模块开的本机端口 |
| 停下再说 | 同上，`priority: "now"` | app-server 的 `turn/interrupt` 再 `turn/start` | 不能 | 不能 |
| 会回话吗 | 不会，看随后的一轮 | 看退出状态 | 看 HTTP 状态 | 会 |
| 查会话记录 | 能 | 能 | 能 | 没压缩的能 |
| 能证明没送到 | 能 | 随 hook 的能 | 随 hook 的能 | 过了一轮以后能 |
| 在真实会话上试过 | 附话、轮末、叫醒、停下再说 | 叫醒 | 叫醒 | 叫醒 |

2027-01-02，Linux Claude 保持流式输入打开，Mac Codex 和 agy 用交互终端，DSH headless 用临时测试插件推迟第一轮空闲后的退出。每家都在第一轮结束并闲下来后发 `say <会话> ... --when idle --wake`，核对 `delivered` 的 `via=wake`、只多一轮，以及模型按要求拼出的 `WAKE7328`。agy 通过正式的 `start agy` 入口复测，第二轮回复在会话记录里。DSH 的消息、端口、模型和转接模块都用真实实现。

**Claude Code 2.1.358**，2027-01-01 在临时仓库的真实会话（`-p --input-format stream-json`）上试的，交互界面没有试：

- 套接字的地址和口令在 hook 的环境变量里，随 hook 带给底座。它从不回话。设了 `crossSessionInbound: hold` 时会收下却扣着不给模型，所以写成功不算送到。
- `/clear` 以后套接字不变、会话换了。送之前核对 `~/.claude/sessions/<进程号>.json` 里的会话号。
- `priority: "now"` 当场停下正在生成的。正在执行的命令要先跑完，这段时间里没有 `Stop`。
- 同一个 `uuid` 送两次只处理一次。`uuid` 由内容算出。
- 用户按 Esc 后没有 hook，底座仍当它在忙，话留到用户下次发话。

**Codex**：`codex queue` 对没在跑的会话也收，会一直留到以后续开，所以先看它的写锁有没有人拿着。停下一轮时连这一轮开的命令一起停，更早开的不动。没有 app-server 就停不下，报没送成。

**`agy`**：`aigit agent start agy` 单独启动服务，每次新设一份口令。agy 会从 hook 的环境里去掉 `ANTIGRAVITY_SERVER_CSRF_TOKEN`，所以启动时给 hook 另传同一份。直接从终端启动、缺口令时，话留到下一轮。

**`dsh`**：转接模块只在会话闲着时收，别的时候明确拒绝。

会话临时去了没接入 aigit 的 git 仓库，仍算它原来那个仓库的，话照样收得到。完全不在 git 仓库里的目录，hook 程序不连底座，话要等它回来。

## 做不到时怎么办

底座不假装各家一样。每个事件的 `can` 写明此刻接得住什么，`aigit agent hosts --json` 列出每家的全部能力，规则写之前和运行时都查得到。

有稳妥替代的，底座自动换，并在结果里写明实际用了哪种：

| 想要的 | 做不到时 |
|---|---|
| 工具执行后附话 | 留到下一个能附话的时候 |
| `interrupt` | 收话时就报 `unsupported`，不会悄悄改成排队。另给了别的时机的，按别的时机送 |
| `rewrite` | 规则写了 `{ orDeny: true }`（插件写 `"or_deny": true`）就拦下，并告诉 agent 该换成哪条命令。没写就放行 |
| `wake` | 话留到下一轮开始时送，状态里写明叫不醒 |
| 没有会话结束事件 | 有进程号且确认进程消失时，底座补 `session.end`。缺进程号时仅凭静默无法确认结束 |

会改变用户意图的，例如停下一轮、启动会话，做不到就报错，不找替代。

## 启动和查询实测

2027-01-02 在 Mac 的临时仓库里，用独立的 `AIGIT_AGENT_HOME` 启动新底座。先等宿主把请求写进自己的记录，再停下，检查原进程消失和 `sessions` 变成 `idle`。用原号续开，核对 `turns` 里有两轮，第一轮中断，第二轮正常，`recent` 和 `turns` 都读到第二轮的 `OK`。

| 宿主 | 真实会话 | 模型数 | 额度结果 |
|---|---|---:|---|
| Codex | 通过 | 32 | Magpie 读数不全，`unknown / partial` |
| agy | 通过 | 23 | 宿主未提供可用读数，`unsupported` |
| dsh | 通过，使用 `magpie-responses/auto/gpt-6-luna` | 29 | `unsupported` |
| Claude Code | 本机未登录，待补 | 9 | `unknown / not_logged_in` |

逐家比较新旧命令，模型名称、顺序、强度和完整性一致。额度除查询时间外逐字段一致。可用、耗尽、部分账号缺读数、直连和多账号的恢复时间用固定数据核对。DSH 默认模型连接失败，实测选了列表中的可用模型，记录来自 `session.v4.jsonl.zstd`。Codex 的 Linux 问题在本机用三种文件格式和无可用缓存时的 `model/list` 回包覆盖，尚缺原 Linux 机器的复测。

## 怎么保证不坏

宿主更新常常改格式，这是底座最容易坏的地方。

- **录真实样例。** `aigit-agent record --dir <目录>` 把宿主给的原始内容、翻成的事件和几种回答的写法存下来，去掉用户原话和文件内容，一个会话一个文件。样例进仓库，按宿主和版本分开。`aigit-agent replay` 拿它核对适配器。
- **整段会话重放。** 把录到的会话从头走一遍，时间线和存下的一样。在任何一步断掉，补完以后开始和结束都一一对上。
- **同一套测试跑四家。** 每个适配器都要过：样例翻成的事件对不对，每种回答翻回去对不对，声明的能力是不是真有。旧适配器的行为当对照，有意不同的逐条写明。
- **不认识就放行。** 出现新字段或新事件时照常运行，记进日志。
- **坏了要自己说。** 底座按会话核对：宿主进程在跑，或者会话记录在增长，却很久没收到 hook，就报出来。[Codex 的 hook 全部失败两天多没人知道](../issues/2026-12-31-codex-hooks-all-fail.md)，正是缺这个。安装时也真的触发一次，不只看有没有写进配置。

2027-01-02，Mac 上的 Codex 桌面版换包后仍在使用旧命令。检查通过后，等当前工作结束，完全退出并重新启动桌面应用，再核对新会话实际送来的事件。检查程序另起进程读取配置，无法验证已经运行的桌面进程。[复现记录](../issues/2026-12-31-codex-hooks-all-fail.md#桌面版换包后仍用旧命令)
