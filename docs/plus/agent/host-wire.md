# 外部宿主适配器协议（v1）

可选的 `quota` 和 `stop_reason` 能力见[额度和停止原因](quota.md)。

本协议供独立适配程序接入宿主，无需重编 `aigit`、`aigit-agent` 或 `aigit-setup`。协议版本（`1`）独立于内核接口。随包的四家适配程序（Claude Code、Codex、Antigravity（`agy`）与 `dsh`）都使用这个协议，`aigit-agent` 不再内置任何宿主。

`aigit-agent` 定义要接收的事实、可调用的操作和结果含义。适配器可以用任何语言实现，负责解析原生事件、按需补充事实、输出原生回复和报告执行结果。会话归属、发布、落地和待办结算由 `aigit-agent` 统一决定。按接口版本和声明的能力接入，无需对齐软件发行版号。升级后可以要求重开会话。

- 批量装卸完整规范：[host-setup.md](host-setup.md) · `aigit setup` 集成：[../setup-extra-hosts.md](../setup-extra-hosts.md)
- 可执行参考示例与端到端烟测：[demo-host/README.md](../../../aigit-plus/aigit-agent/examples/demo-host/README.md)、[aigit-agent-demo](../../../aigit-plus/aigit-agent/examples/demo-host/aigit-agent-demo)、[smoke.py](../../../aigit-plus/aigit-agent/examples/demo-host/smoke.py)
- 随包适配实现：[Claude Code](../../../aigit-plus/aigit-agent/adapters/claude/README.md)（`claude`）、[Codex](hosts/codex.md)（`codex`）、[Antigravity](../../../aigit-plus/aigit-agent/adapters/agy/README.md)（`agy`）、[`dsh`](hosts/dsh/README.md)（`dsh`）；[Python 对照样例](../../../aigit-plus/aigit-agent/examples/claude-host/README.md)使用 `claude-code`。
- 交付回执、占位与叫醒规则：[delivery.md](delivery.md) · [holds.md](holds.md) · [wake.md](wake.md)

## 1. 从零登记与装卸

在目标仓库本地配置显式登记适配程序（`aigit-agent` 仅读 `--local`，不回退 `PATH`，选择时不启动程序）：

```sh
git -C "$REPO" config --local aigit-agent.host.demo.path /abs/path/to/aigit-agent-demo
```

- **宿主名**匹配 `[a-z][a-z0-9-]{0,47}`，不再保留任何内置宿主名。`aigit-agent` 已移除原生 `aigit-agent hook` 命令（旧调用提示已迁入宿主适配器并以 `2` 退出）；`aigit-agent hosts --json` 列出四家随包宿主名，`aigit-agent hosts --emit-matchers` 从同目录随包适配程序的 `metadata` 子命令读取过滤规则。四家随包宿主（`claude`、`codex`、`agy`、`dsh`）均通过 `aigit-agent.host.<id>.path` 登记。检查单家默认用 `aigit setup --host <id> --check`，只查项目范围时加 `--project`。
- **路径约束**：单宿主只允许一个值，须为 UTF-8、存在的常规可执行文件绝对路径；重复、缺失、目录或不可执行均报错。
- **装卸与接入**：首次建中心并接入用 `aigit -C "$REPO" setup --only agent`，默认使用用户全局范围；仅操作单家（不动中心、插件与其他宿主）用 `aigit -C "$REPO" setup --host <id> [--dry-run|--check|--remove] [--project|--global]`；`aigit connect` 新接目录时自动对该目录批量 `install`。
- **适配器 `setup` 子命令**：`aigit-agent` 以仓库为工作目录直接启动 `<program> setup`（无额外参数），stdin 一行 JSON + EOF，stdout 一行 JSON，限时 **60 秒**（超时杀进程组），帧上限 **4 MiB**。执行 `install`/`remove` 时 `aigit-agent` 先取宿主锁并复核登记路径，经只读 `plan`/`remove_plan` 预演通过后执行目标操作，返回后复核 `scopes`、`wake`（`can_wake` 与 `checks_idle` 均须显式布尔值）与每目录 `installed`。明细见 [host-setup.md](host-setup.md)。
- **归属与彻底撤除**：原生 hook 须按原样写入请求里的 `program` 绝对路径；原生文件保护与 `info/exclude` 归适配器自管。装卸保留登记键；彻底移除须先 `--remove` 成功，再执行 `git -C "$REPO" config --local --unset-all aigit-agent.host.demo.path`。

## 2. 正向 hook（`aigit-agent host hook`）

宿主原生 hook 启动适配程序；需要协作决策时，适配程序以工作目录为 `cwd` 启动：

```sh
aigit-agent host hook <id> <已登记的绝对路径>
```

`<已登记的绝对路径>` 须与本地登记值一致（路径字符串不同时回退规范路径比对）；随包四家在仓库未显式登记时自动回退到同目录的随包程序，登记结果随 `config-cache.json` 缓存以消除热路径 `git config`。随包四家 Rust 适配程序默认在同一进程内直接调用 `aigit-agent` 库执行完全相同的准入、会话绑定与写出回执（仅 1 个进程，无额外子进程），仅当 `AIGIT_AGENT_BIN` 指向非同目录 `aigit-agent` 时回退到外部 v1 管道；其余外部适配器始终经 `host hook` v1 双向 NDJSON 通信（每帧单行 JSON 对象 + `\n` 并 `flush`，上限 **4 MiB**）。`aigit-agent` 复用单个 I/O 线程读写 stdin/stdout，每次限时 **5 秒**（不限制内核决策与轮末等待）。成功退出 `0`；出错向 stdout 写 `{"version":1,"ok":false,"message":"..."}` 并退出 `1`。若写入失败或超时，输出可能只有半帧，`aigit-agent` 直接退出 `1`，不再向同一管道写第二帧。`aigit-agent` 调用外部适配器时设 `AIGIT_AGENT_HOST_CALL`，同步回调 `host setup`/`host hook` 会报递归错误。

### 请求字段与默认值（适配器 → `aigit-agent`）

顶层字段：

| 字段 | 类型 | 必填 / 默认值 | 说明与校验 |
|---|---|---|---|
| `version` | `u32` | **必填** | 须为 `1` |
| `event` | object | **必填** | 见下表；`event.host` 须等于 `<id>`，`event.raw` 须省略或 `null` |
| `wake` | object | `{can_wake:false,checks_idle:false}` | 本会话反向叫醒能力，写入 `session.binding` |
| `replies` | object | `{context:false,deny:false,continue:false,shell:null}` | 本次 hook 能承接的回复种类（`nothing` 恒允许） |
| `before_model` | `bool` | `false` | 宿主是否在工具批间发 `before_model`（影响占位回收/升格） |
| `foreground_hold` | `bool` | `false` | `before_tool` 是否占前台 `hold`（shell/多文件工具置 `true`） |
| `background_cwd_unknown` | `bool` | `false` | 后台回报无法确认任务使用 `cwd`。`after_tool` 放开这次暂占，`turn_end` 保留已确认的占位。任务仍算在运行。 |
| `command_origin` | 绝对路径 | `null` | 命令的启动目录由 `event.cwd` 给出。会话另有已确认的目录时填在这里，跨工作目录的命令按访客处理。 |
| `session_source` | `string\|null` | `null` | `session_start` 来源（如 `"startup"`/`"resume"`/`"compact"`） |
| `diagnostics` | array | `[]` | 失败命令的完整编译错误集合。每项含 `code`、`target`、`path`、`line`、`column` 和 `source`（位置列表的摘要），按这六项排序。见[诊断约定](../test-fast.md) |
| `failed_cargo_packages` | string[] | `[]` | 完整的 Cargo 失败输出中所有 `error` 级编译消息的 `package_id`，去重排序。缺少失败的 `build-finished` 或任一包身份时省略。仅供原目录对照依赖。 |
| `wake_witness` | object | `{"kind":"keep"}` | `{"kind":"keep"}` 或 `{"kind":"address","address":"..."}`（非空更新 `wake_to`，子 agent/`session_end` 忽略）；声明 `wake_address` 后可用 `{"kind":"deferred"}` |
| `lookups` | array | `[]` | 本次适配器能回答的查询名，可选 `lineage`、`wake_address` 和 `ended_tools` |

`event` 字段（缺省即 `null`/空）：

| 字段 | 类型 | 必填 / 默认值 | 说明与校验 |
|---|---|---|---|
| `host` | `string` | **必填** | 须等于命令行的 `<id>` |
| `moment` | `string\|object` | **必填** | `"session_start"` / `"session_end"` / `"turn_start"` / `"before_model"` / `"before_tool"` / `"after_tool"` / `"turn_end"` / `{"task_update":{"state":"running"\|"finished"\|"unknown","task_id":"..."}}`（`task_id` 省略且 `"finished"` 表示无后台任务） |
| `hook_name` | `string` | `""` | 原生 hook 名（可选元信息） |
| `session` | `string\|null` | `null` | 所属会话号。已知根会话时填根号，子任务自己的编号填在 `subagent.id`。非空时不得全空白或含 `\n`/`\r`/`\0` |
| `cwd` | `string\|null` | `null` | 省略取进程 `cwd`；给出时须绝对路径且与进程 `cwd` 同目录 |
| `subagent` | `object\|null` | `null` | `{id,kind,parent,parent_is_root:false,moment:"end"\|null}`（子 agent 结束的 `turn_end` 置 `moment:"end"`） |
| `tool` | `object\|null` | `before_tool`/`after_tool` **必填** | 见下 |
| `turn_end` | `object\|null` | `null` | 见下（`turn_end` 省略时按 `Unverified` 处理） |

- **`event.tool`**：`name`（**必填**）；可选字段及默认：`id: null`、`writes: null`（`null`=未知、整目录 `publish`；`[]`=已知不写、跳过 `publish`；`[路径]`=精确 `publish --path`，相对 `cwd` 或绝对）、`whole_file_writes: []`（`before_tool` 且 `replies.deny:true` 时拦未读 `caught-up` 已有文件）、`reads: []`、`read_ranges: []`（`{path,start,end}` 1-based 闭区间；仅 `ok:true` 清 `caught-up`）、`looks: []`（`ok!=false` 记 `looklog`）、`command: null`、`ok: null`、`background: null`（`before_tool` 上 `false`=同步、`true`=后台占位、`null`=未知且默认视作可异步升格占位）、`task_id: null`。
- **`event.turn_end`**：默认 `{outcome:"unknown",background:null,can_continue:false,continued:false}`。`outcome` 为 `"normal"|"failed"|"unknown"`；是否允许返回 `continue` 由顶层 **`replies.continue`** 决定（`turn_end.can_continue` 仅作可选元信息）；`continued:true` 抑制再次续行。

### 按需查询（可选）

适配器只声明本次能回答的查询。未声明时，`aigit-agent` 不发中间帧，原有适配器仍可直接读最终响应。声明后，在同一管道循环读取，遇到 `lookup` 就答一行并刷新，直到收到 `reply` 或 `ok:false`。整个过程无需再启动一个宿主进程。中间帧不应交给模型，不能用来确认待办。

`aigit-agent` 在首次遇到缺少父子关系的子任务时才查询 `lineage`。按顺序举例，第一行是 `aigit-agent` 发出的查询，第二行是适配器答复。

```jsonl
{"version":1,"ok":true,"lookup":"lineage"}
{"version":1,"lookup":"lineage","result":{"parent_is_root":true}}
```

已知直接上级时也可回 `{"parent":"上级编号"}`。二者只能给一个。确实未知时回 `result:null`，按未知关系登记，后续可用内联事实补齐。缺少 `result` 或答错类别会报错，不记作已查。

主会话使用 `wake_witness.kind=deferred` 时，`aigit-agent` 按需给出上一次地址 `previous`，初次为 `null`。回非空地址更新，回 `result:null` 保留原地址。子任务和 `session_end` 不发起地址查询。

```jsonl
{"version":1,"ok":true,"lookup":"wake_address","previous":null}
{"version":1,"lookup":"wake_address","result":"endpoint/alpha"}
```

`turn_start`、`after_tool` 和 `turn_end` 到来时，若该 agent 名下还有带调用号、可能转入后台的占位没等到结束报告，
`aigit-agent` 用 `ended_tools` 问其中哪些已经结束，再按调用号放掉。`since` 是这些调用中最早的开始时间（Unix 秒），
供适配器限定翻找范围。只回宿主的结构化记录能证明已结束的调用号，其余留空，`null` 等同空数组。本次 hook 自己报告的调用不会被问到。
同一次 hook 每种查询至多问一次。

```jsonl
{"version":1,"ok":true,"lookup":"ended_tools","tool_ids":["c1","c2"],"since":1798385420}
{"version":1,"lookup":"ended_tools","result":["c1"]}
```

每次查询都在目录锁外完成，沿用每帧时限。重新拿锁后核对会话、宿主及代数，地址已变化时保留较新的地址。使用 `deferred` 必须声明 `wake_address` 查询能力。程序不支持请求的协议版本时明确报错，不改用旧协议重试。

### 响应与原生回话（`aigit-agent` → 适配器）

仅在 `before_tool` 能提供当前目录的完整 POSIX shell 原文时，适配器可声明 `replies.shell`。可替换命令填 `"rewrite"`，只能拒绝并提示重跑填 `"retry"` 并声明 `deny:true`。此时 `tool.command` 须保留首尾空白，不能从参数数组拼接。省略时跳过[直接测试和编译](hosts/README.md#直接测试和编译)引导。

最终响应为 `{"version":1,"ok":true,"reply":<Reply>,"ack":<bool>}`，由适配器把 `reply` 译成原生输出。

| `reply` | 含义 | 触发前提 |
|---|---|---|
| `{"kind":"nothing"}` | 无话，输出宿主空回复并退出 `0` | 总是允许 |
| `{"kind":"context","text":"..."}` | 本次 hook 注入上下文 | 请求 `replies.context:true` |
| `{"kind":"deny","reason":"..."}` | `before_tool` 阻止整文件覆写或提示重跑命令 | 请求 `replies.deny:true` |
| `{"kind":"rewrite","command":"..."}` | `before_tool` 只替换命令原文，沿用宿主权限判断 | 请求 `replies.shell:"rewrite"` |
| `{"kind":"continue","reason":"..."}` | `turn_end` 要求继续本轮 | 请求 `replies.continue:true` 且未失败/非续行（主会话和子 agent 有后台任务时都可以） |

## 3. 最小可执行例子

在隔离临时仓库中可逐条验证（`$REPO` 为临时仓库，`$WT` 为接入的工作目录，`$ADAPTER` 为已登记的 `aigit-agent-demo` 绝对路径，`$INBOX` 为临时 JSONL 路径）：

```sh
# 1) 登记、建中心并接入工作目录（connect 触发异步 dir_connected 补装；--host 可同步对齐单家）
git -C "$REPO" config --local aigit-agent.host.demo.path "$ADAPTER"
aigit -C "$REPO" setup --project --only agent --json
aigit -C "$REPO" connect "$WT"
aigit -C "$REPO" setup --project --host demo --json
aigit -C "$REPO" setup --project --host demo --check --json

# 2) 正向 session_start（最小合法帧；仅开场提醒时 ack=false）
printf '{"version":1,"event":{"host":"demo","moment":"session_start","session":"s1"},"replies":{"context":true},"wake":{"can_wake":true,"checks_idle":true},"wake_witness":{"kind":"address","address":"%s"}}\n' "$INBOX" \
  | (cd "$WT" && aigit-agent host hook demo "$ADAPTER")

# 3) 正向 after_tool（改完 src/a.txt 后记录版本）
printf '{"version":1,"event":{"host":"demo","moment":"after_tool","session":"s1","tool":{"name":"edit","writes":["src/a.txt"],"ok":true,"background":false}},"replies":{"context":true}}\n' \
  | (cd "$WT" && aigit-agent host hook demo "$ADAPTER")

# 4) 挂待办并完成带 ack 的双向 turn_end（先写出原生回复，再在同连接发 written:true）
aigit -C "$WT" agent tell --key t1 --todo --text "修好测试"
python3 - "$WT" "$ADAPTER" <<'PY'
import json, subprocess, sys
wt, adapter = sys.argv[1], sys.argv[2]
p = subprocess.Popen(["aigit-agent", "host", "hook", "demo", adapter], cwd=wt,
                     stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
req = {"version": 1, "event": {"host": "demo", "moment": "turn_end", "session": "s1",
       "turn_end": {"outcome": "normal", "background": False}},
       "replies": {"continue": True}, "wake": {"can_wake": True, "checks_idle": True}}
p.stdin.write(json.dumps(req) + "\n"); p.stdin.flush()
r1 = json.loads(p.stdout.readline()); print("r1:", r1)
if r1.get("ack"):
    # 此处先向宿主 stdout 写出原生回复并 flush，再发回执
    p.stdin.write('{"version":1,"written":true}\n'); p.stdin.flush()
    print("r2:", json.loads(p.stdout.readline()))
p.stdin.close(); assert p.wait() == 0
PY
```

## 4. 应答回执与失联重送

- **何时 `ack: true`**：仅当 `reply` 携带需要 agent 动手的**待办**（`todo: true`，含轮末 `continue`、边界/挂文件待办）；普通信息附注（`caught-up`、`peer:*`、非 `--todo` 的 `tell` 附注、一次性主检出警告）与开场提醒在单次目录锁内直接结算（`ack: false`）。
- **先落盘后回话**：版本发布、占位、落地请求和会话更新在写最终响应前已落盘；回执只结算话，绝不重跑 `decide`、不重复发布或入队。
- **两步确认与 `confirmed: false`**：收到 `ack: true` 后须先写出并 `flush` 原生回复，再在原连接发 `{"version":1,"written":true}\n`，读 `{"version":1,"ok":true,"confirmed":<bool>}`。写出失败发 `written:false` 或关闭管道。若 `written:false`、话被替换/撤回重挂或 `session_gen` 已变，`aigit-agent` 返回 `confirmed:false`，对应话留待下次送出。
- **失联重送**：发回执前断管、超时（5 秒）或回执版本错误时，`aigit-agent` 退出 `1` 并立即释放 `Note::pending`；若 `aigit-agent` 异常强杀，在途标记在持锁 `pid` 消失或 **30 秒**（`IN_FLIGHT_SECS`）后自动失效。未确认的话留在 `due`/`due_next_turn`，于下次可带话 hook 重送。

## 5. 同目录会话与协议版本

- 主会话用宿主名和会话号成对登记。同一目录已有具名会话时，新来的主会话先发带号的 `session_start`。同宿主不同号与不同宿主同号都能共存。匿名初次接入仍可用，首次补上会话号时，旧匿名回执失效。
- 每次 hook 选择自己的登记记录。子任务给出所属会话，独立子任务号在所属会话内使用。未登记的宿主或会话不能借用别人的登记、占位或叫醒地址。子任务的销毁通知不会关闭主会话。
- 新主会话首次加入时，若已有其他主会话在用，开场上下文列出同伴并提示共享文件、测试和落地。压缩和恢复时重复发开场事件不会重置同伴，也不会重复提示。
- `session_end` 收回本会话及子任务的占位，撤销这一代未完成的回执和叫醒。迟到的工具、轮末和子任务事件静默跳过。宿主在锁外查完地址、上级或任务后，插件重新选择原会话并核对代际。
- v1 内更换适配器程序可续用原会话。协议版本不受支持时明确报错，请使用匹配的适配器并重新开会话。

## 6. 反向 `wake`

满足 `aigit-agent.wake=true`（默认）、主会话空闲未结束、有可交待办且 `binding.wake.can_wake:true`（未确认空闲另需 `checks_idle:true`）时，`tell` 或 `on-event` 在目录锁外调用适配器：

1. **程序解析**：核对 `binding.version == 1`，按缓存登记（或随包回退）解析可执行路径；缺失、版本不兼容或无效时直接记 `Failed`，不启动程序。
2. **调用与请求**：以工作目录为 `cwd` 启动 `<program> wake`（无参数，限时 **5 秒**，超时杀进程组，4 MiB 上限）。**刻意不传内部 `wake-token` 与 `.git/aigit` 路径**：
   ```json
   {"version":1,"id":"demo","session":"s1","dir":"/abs/wt1","address":"/tmp/inbox.jsonl","text":"..."}
   ```
   （`address` 为上次 `wake_witness.address`，无则为 `null`。）
3. **响应与结果**（4 字段必填，退出 `0`）：`{"version":1,"id":"demo","outcome":"delivered"|"failed"|"uncertain","message":"..."}`
   - `"delivered"`：待办标完成，撤 `wake_failed`，`hook_seq` 未变时翻 `Busy`，`woken.ok = true`。
   - `"failed"` 或适配器未能启动：保留待办与空闲态（后续可重试），`woken = {at, ok: false, why: message}`。
   - `"uncertain"`，或非零退出/超时/格式错/必填字段重复/版本或 `id` 不符/未知 `outcome`：按未确认（`Unconfirmed`）处理——保留本次待办并置 `wake_unconfirmed:true` 与 `due_next_turn:true`（**不再自动重叫该条**，留待下次正常 hook 送出），同时**保留会话空闲态**（不误翻 `Busy`，新到的无关待办仍可正常叫醒），记 `woken.ok = false`。
4. **并发与代际**：在途待办挂 **30 秒** `waking_until` 租约；回写前核对 `session_gen`、`session.id`、`ended` 与待办指纹/租约。`on-event` 多目录唤醒总预算 10 秒，连续 4 轮未收敛挂 `wake_failed` 警报。

### 给已有会话排入消息

适配器在 `sessions` 的响应顶层声明 `"session_queue":true`，表示能够按会话号排入消息，在当前回合结束后交给原会话。`aigit-agent` 把这项能力列在 `aigit agent sessions --json` 的各条记录中。调用方从本机记录中选取会话，经 `aigit agent host queue` 的标准输入传入 `{"version":1,"id":"demo","session":"s1","text":"..."}`。`aigit-agent` 调用本机登记的 `<program> queue`，请求和响应沿用上面的 `wake` 格式，`dir` 为本次调用的目录，`address` 为 `null`。适配器按自己的会话索引定位原会话。

### 给当前回合插话

能停下旧回合并在同一会话启动新回合的适配器在 `metadata` 和 `sessions` 顶层同时声明 `"session_steer":true` 和 `"session_interrupt":true`。`aigit-agent` 把该能力列在各条会话记录中。插件通过 `aigit agent host steer` 标准输入发送 `{"version":1,"id":"demo","session":"s1","text":"先检查日志"}`。可加 `"turn":"t1"` 指定要停下的回合。

`aigit-agent` 核对 `metadata` 后调用 `<program> steer`，补上调用目录 `dir` 和 `address:null`。适配器查当前回合，核对可选的 `turn`，确认指定回合已停下，再把正文作为新回合的输入。响应均带 `version:1` 和 `id`。

- `{"outcome":"delivered","interrupted":"t1","turn":"t2"}` 表示宿主已停下 `t1` 并确认 `t2` 接收消息。`aigit-agent` 返回 `{"ok":true,"steered":true,"interrupted":"t1","turn":"t2"}`。两轮编号必须不同。
- `{"outcome":"failed","error":"no_active_turn","message":"..."}` 表示明确失败。回合不符用 `turn_changed`，适配器未声明能力时 `aigit-agent` 返回 `steer_unsupported`。
- `{"outcome":"uncertain","message":"...","turn":"t2"}` 表示投递后缺少可靠回执。知道新回合号时可带 `turn`，供后续核对会话记录。失败和未确认均返回 `ok:false`、`error` 和 `message`，未确认时也会透传已有的 `turn`。

## 7. 前台启动与续开

适配器可声明启动能力，提供本机宿主的启动参数。见[会话启动协议](launch.md#宿主适配协议)。

## 8. 诊断、边界与性能取舍

- **诊断**：`aigit setup --host <id> --check --json` 看 `hosts[]`（含 `program`、`dirs`、`missing_dirs`，用户另行登记的额外宿主带 `external:true`）及 `host_not_registered`/`host_setup_unsupported`/`host_setup_protocol`/`extra_host_failed`；`aigit agent status --json` 看 `session`、`idle`、`woken`、`alarms` 与 `held[]` 的 `sent`（待回执）、`wake_unconfirmed`（唤醒未确认）。`setup`/`wake` 非零退出且 stdout 无非空 `message` 时，`aigit-agent` 截取最多 **4096 字节** stderr。端到端自检见 `python3 aigit-plus/aigit-agent/examples/demo-host/smoke.py --bin-dir <debug目录> --json`。
- **已知边界**：`written:true` 仅证明交到宿主通道，不证明模型已读；写出原生回复后发回执前崩溃会触发至少一次投递（但绝不重复发布/入队）；无常驻服务，不可唤醒或 `wake_unconfirmed` 的待办留待下次 hook；适配器子进程不得继承管道句柄（否则 5 秒读完等待超时并杀进程组）；仅协议大版本变化时要求新 `session_start`。
- **性能取舍**：普通 `before_tool`（非前台占位、非后台、非整文件覆写）**必须在适配器内先快速短路退出 0**，做到 0 次 `aigit-agent` 进程；随包四家 Rust 适配器默认进程内执行完整判断（0 次额外 `aigit-agent` 进程），进入完整判断时登记查找走 `config-cache.json`、外置管道复用单线程、非待办附注单锁结算（`ack:false`）、`setup` 按宿主并行并整批传 `dirs`，`ack` 与 `wake` 均在目录锁外。`aigit-agent` `IO_TIMEOUT`（5 秒）只限管道读写，不限 `turn_end` 等落地（`turnEndWait` 默认 4 秒、上限 600 秒 + `confirmWait` 默认 10 秒），外部适配器调用 `host hook` 须给足轮末超时。
