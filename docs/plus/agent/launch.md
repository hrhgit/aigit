# 启动与续开宿主会话

在接入 aigit 的工作目录中运行 `aigit agent start`，直接指定宿主 ID。默认新开会话。`--resume` 使用该宿主保存的原会话 ID，保留会话上下文。`--model` 和 `--effort` 为本次启动指定模型和思考强度，省略时由宿主决定。

```text
aigit agent start <宿主ID> [--resume <原会话ID>] [--model <模型>] [--effort <强度>] [--prompt <首条消息>] [--unattended [--speed standard|fast]] [--dry-run [--json]]
```

在当前目录打开 Codex，或为 Claude Code 选择模型和思考强度。

```sh
aigit agent start codex
aigit agent start claude --model sonnet --effort high
```

退出原会话后，在原工作目录用同一会话 ID 续开。将示例中的 `SESSION_ID` 换成实际会话 ID。

```sh
aigit agent start claude --resume SESSION_ID --model sonnet --effort medium
aigit agent start codex --prompt "总结工作区最近的改动"
```

续开时指定的选项用于后续轮次。宿主仍在运行时，可以在会话里用宿主原生的模型选择控件。模型名称和强度值由宿主及模型决定，见[随包宿主的启动选项](hosts/README.md#前台启动与续开)。

命令使用 Windows 原生或 WSL 当前环境里的宿主程序，在当前终端前台运行。可以用 `aigit -C <工作目录> agent start` 选择另一个工作目录。同一目录可登记多个具名主会话，需要隔离文件和落地时用 `aigit connect` 另开目录。

`--unattended` 不开终端界面，做完 `--prompt` 就退出，期间**不询问任何权限**，供[派工](../dispatch.md)这样的后台程序使用。必须同时给 `--prompt`。

Codex 的无人值守启动可用 `--speed standard` 或 `--speed fast` 指定本轮速度，新开和 `--resume` 都适用。省略时沿用 Codex 的当前默认值，续开可沿用原会话的速度。宿主未声明速度切换能力时，明确返回 `speed_unsupported`。

| 宿主 | 无人值守时用的参数 |
|---|---|
| `claude` | `--print --permission-mode=bypassPermissions` |
| `codex` | `exec --dangerously-bypass-approvals-and-sandbox`，派工或指定速度时为 app-server 的 `never` 与 `danger-full-access` |
| `agy` | `--dangerously-skip-permissions --print` |
| `dsh` | `--permission-mode danger-full-access`（本来就是单轮） |

`--dry-run` 预览所选的可执行文件及参数。`--dry-run --json` 输出机器可读的启动计划，两种模式均不启动宿主。

```sh
aigit agent start claude --model sonnet --effort high --dry-run --json
```

## 有哪些模型和强度

```text
aigit agent models [<宿主ID>] [--on <机器> | --all-machines] [--json]
aigit agent models --publish [--json]
```

列出 `--model` 和 `--effort` 可以写什么，不写宿主 ID 就把随包的和本仓库登记的都列出来。只读，不发消息给模型，不花额度。Claude Code 和 agy 要启动自己的程序，约两三秒。

```json
{"ok":true,"agent":"codex","complete":true,"models":[{"model":"gpt-6.2-sol","efforts":["low","high"]}]}
```

`efforts` 为空表示宿主没说。`complete` 为 `false` 表示没列出的模型也可能能用。列全部时放在 `hosts` 里，哪家答不上就在那一家写 `ok:false`、`error` 和 `message`。

| 宿主 | 从哪里来 | `complete` |
|---|---|---|
| `claude` | 启动握手里的模型列表。写完整模型名也行，所以不算列全 | `false` |
| `codex` | Codex 主目录里的模型目录 | `true` |
| `agy` | `agy models`，强度是命令行接受的那几个 | `true` |
| `dsh` | `dsh --profile headless --dump-config` 里配置的提供方，运行时才取模型的提供方不在内 | `false` |

在参与多机同步的仓库，后台每轮调用 agent 时采集本机清单，内容有变化就随多机同步发布。`aigit multi stop` 暂停期间跳过自动采集，保留上一次的清单。`aigit multi start` 后从下一轮恢复采集。随时可以用 `aigit agent models --publish` 手动更新待发布的本机清单，包括暂停期间。

清单保留每个模型各自的强度、是否列全和每家失败的原因。启用派工的情况、正在工作的会话数、系统、agent 插件版本、同步程序版本和本机记版本的情况也一起上报。

`aigit agent models codex --on windows-wsl` 从本机已收到的那台机器的记录读取，支持机器名、完整机器号或至少四位的唯一前缀。`--all-machines --json` 返回 `machines[]`，各机的 `hosts[]` 沿用本机结构。`written` 是该机器最后一次更新现状单的时间，机器当前可能已离线。未上报的机器标为 `not_reported`。注销记录不参加选择。

[派工](../dispatch.md)发卡时用目标机器的清单核对，网页表单按机器列出选项。

## 看会话最近做了什么

```text
aigit agent recent <宿主ID> <会话ID> [--last <条数>] [--json]
aigit agent recent <宿主ID> --batch [--last <条数>] [--json]
```

从宿主自己存的会话记录里读最近的几句话和几次工具调用，默认各 5 条，按先后排。不打扰会话，也不另存一份。

```json
{"ok":true,"agent":"codex","session":"01a2…","recent":[{"at":1798465039,"who":"agent","text":"我先看测试"},{"at":1798465041,"who":"tool","text":"exec ls"}]}
```

`who` 是 `user`、`agent` 或 `tool`。工具只给名字和参数的开头（300 字），别的每条最多 2000 字。工具的输出、思考过程和子 agent 的内容不给。

本机 `aigit agent sessions --json` 返回 `recent_batch: true` 时，调用方可按宿主合并查询。`--batch` 从标准输入读取 `{"sessions":["s1","s2"]}`，每个会话分别取 `--last` 指定的条数。`results` 按请求顺序返回，一个会话读取失败时仍返回其他会话的内容。

```json
{"ok":true,"agent":"demo","results":[{"session":"s1","ok":true,"recent":[]},{"session":"s2","ok":false,"error":"session_not_found","message":"找不到会话 s2 的记录"}]}
```

连续刷新时，第一次请求可带 `"known":{}`。成功行有 `revision` 时，把它和对应的 `recent` 一起保存，下次传 `{"sessions":["s1","s2"],"known":{"s1":"上次的版本"}}`。只有返回 `{"session":"s1","ok":true,"unchanged":true,"revision":"上次的版本"}` 时才复用原内容。返回 `recent` 时用新内容替换，没有版本的行下次仍取内容。内置适配器核对宿主、会话、条数、文件身份、长度和修改时间，读取期间文件有变化时只返回内容。

`aigit agent recent <宿主ID> <会话ID> --find <标记> --json` 在原始记录中查找输入里单独成行的标记。`marker_match: "found"` 表示找到了。`--after <Unix 毫秒>` 要求核对投递之后的回合记录，可同时给 `--route <steer|queue|next_tool|tell>` 和 `--turn <回合号>`。`missing` 表示适配器有足够的记录确认该投递缺失，证据不足时返回 `unknown`。是否适合补发由调用方根据会话当前状态决定。

## 宿主适配协议

`aigit-agent` 沿用[宿主适配器协议 v1](host-wire.md)的登记和随包查找规则选择适配器。支持本操作的适配器在 `metadata` 响应里加 `"session_launch":true`。未声明时 `aigit-agent` 报告该宿主不支持会话启动。

`aigit-agent` 以目标工作目录为 `cwd` 运行 `<program> launch`。请求是 stdin 的一行 JSON，响应是 stdout 的一行 JSON。成功计划和结构化拒绝均在写出响应后以 `0` 退出。复用已有调用的 5 秒时限和 4 MiB 帧上限。适配器在这一步只生成启动计划。

```json
{"version":1,"id":"demo","session":null,"model":"demo-model","effort":"high","prompt":null}
```

支持无人值守的适配器在 `metadata` 里另加 `"unattended_launch":true`，请求里这时多一个 `"unattended":true`。没声明的宿主，`aigit-agent` 报 `unattended_unsupported`，不会改成打开终端界面。

同时支持速度选择的适配器在 `metadata` 里声明 `"launch_speed":true`。指定速度时，启动请求才加 `"speed":"standard"` 或 `"speed":"fast"`。

Codex 派工或显式指定速度时，由适配器启动一个私有的 app-server，在原工作目录执行一轮。会话号先随 `confirmed:false` 上报，看到本轮执行证据后再连同已知模型、强度和速度确认。通知由宿主在工作目录调用 `aigit card launched --json`，用环境中的 `AIGIT_CARD_ID` 和 `AIGIT_CARD_EXECUTION` 标识本轮，stdin 接收一行 JSON。脱离派工的启动可独立使用。

Codex 明确返回速度拒绝码时，上报 `service_tier_not_allowed`。Codex 有时只留下 HTTP 403，若快速请求在出现本轮执行证据前被这样拒绝，上报 `fast_request_forbidden`，保留原因未知。两种情况都不会确认启动，也不会自动再发标准速度请求。

`version` 和 `id` 必填。`session`、`model`、`effort`、`prompt` 四个字段为字符串或 `null`。`session:null` 表示新会话，非空字符串表示续开该会话。`model`、`effort` 或 `prompt` 为 `null` 时省略相应的原生参数。适配器负责把选项映射到本家宿主支持的形式。

```json
{"version":1,"id":"demo","ok":true,"plan":{"program":"/usr/local/bin/demo","args":["--model","demo-model","--effort","high"]}}
```

`plan.program` 是可执行文件的绝对路径。`plan.args` 是按传入顺序排列的参数数组。`aigit-agent` 校验响应版本及宿主 ID，在同一工作目录直接执行计划并继承终端。计划中的每个参数都是直接传给宿主的原始值。适配器负责按宿主的参数语法传递首条消息和会话 ID。启动计划不会作为消息发给模型，生成计划也不修改配置。

遇到不支持的选项或无法找到宿主程序时，适配器返回结构化错误。`aigit-agent` 向用户显示 `message`。

```json
{"version":1,"id":"demo","ok":false,"error":"unsupported","message":"该宿主不支持指定思考强度"}
```

能列出模型的适配器在 `metadata` 里加 `"model_list":true`，并支持 `<program> models`：没有请求，时限 20 秒，响应里 `list` 的字段同上。

```json
{"version":1,"id":"demo","ok":true,"list":{"complete":true,"models":[{"model":"demo-model","efforts":["high"]}]}}
```

能读会话记录的适配器在 `metadata` 里加 `"session_recent":true`，并支持 `<program> recent`。

```json
{"version":1,"id":"demo","session":"s1","last":10}
{"version":1,"id":"demo","ok":true,"said":[{"at":1798465039,"who":"agent","text":"…"}]}
```

同一宿主的批量查询只问一次 `metadata`。适配器同时声明 `session_recent_batch: true` 时，启动一次 `<program> recent-batch`。每个会话的请求沿用上面的格式，标准输入一行一个 JSON 对象，写完后关闭。标准输出按同一顺序逐行返回，每条响应须带对应的 `session`。每行沿用单条请求的 4 MiB 上限，整批共用各次查询原有的等待时间。只声明 `session_recent` 的适配器仍逐个调用 `recent`。

适配器另声明 `session_recent_revision: true` 且调用方传入 `known` 时，批量请求的每一行增加 `if_revision`。空串表示首次获取版本，其他值是该会话上次返回的版本。适配器可以随 `said` 返回非空字符串 `revision`。确认内容可复用时，返回 `unchanged: true` 和相同的非空 `revision`，省略 `said`。

```json
{"version":1,"id":"demo","session":"s1","ok":true,"said":[]}
{"version":1,"id":"demo","session":"s2","ok":false,"error":"session_not_found","message":"找不到会话 s2 的记录"}
```

查标记时请求带 `marker`，响应在 `marker_match` 中给结论。声明 `"session_recent_window":true` 的适配器也接收 `window`，其中 `after` 为必填的 Unix 毫秒，`route` 和 `turn` 为可选的投递方式和回合号。该窗口内有能覆盖原投递的回合记录时才报告 `missing`。旧适配器的 `found` 仍有效，其 `missing` 在带窗口的查询中按 `unknown` 处理。
