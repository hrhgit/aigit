# 插件怎么接

接进来的方式有四种，收到的[事件](events.md)、能给的回答、能用的操作完全一样。

| 方式 | 适合 | 怎么运行 |
|---|---|---|
| 脚本 | 大多数规则 | 在底座带着的脚本进程里运行，见 [scripts.md](scripts.md) |
| 长开的程序 | 事件多、要连别的服务 | 底座第一次用到时启动 `aigit-<名字> agent-serve`，一直开着，一行一个 JSON。闲 10 分钟后关掉 |
| 每次一启 | 最省事，写个 shell 脚本就行 | 每个事件运行一次 `aigit-<名字> agent-event`，标准输入给事件，标准输出收回答 |
| 自己连上来 | 网页、常驻服务 | `aigit agent listen --json`，或用共用库直接连 |

仓库里有两个能直接装的样板：[`overlap`](../../examples/agent-plugins/overlap/main.go) 是长开的 Go 程序，只用标准库；[`pushguard`](../../examples/agent-plugins/pushguard/aigit-pushguard) 是每次一启的 shell 脚本。仓库里的 Go 插件可以用 [PeerPlugin](../../aigit-plus/aigit-go-kit/peer_plugin.go) 统一处理登记、卸载和事件检查，见 [autoland](../../aigit-plus/aigit-autoland/main.go) 和 [notice](../../aigit-plus/aigit-notice/main.go)。说话那一层是 [`kit.ServePeer`](../../aigit-plus/aigit-go-kit/peer.go)，可以单独用。Rust 的客户端还没写。

底座启动插件时，环境变量 `AIGIT_AGENT_PROGRAM` 是底座主程序的路径。shell 脚本用它做任何操作，例如 `"$AIGIT_AGENT_PROGRAM" say …`。

## 登记

```sh
git config --add aigit-agent.on.guard '{"v":1,"match":{"type":"tool.ask","command":"git push"},"answer":true}'
git config --add aigit-agent.on.docs  '{"v":1,"match":{"type":"tool.end","path":"docs/**"}}'
git config       aigit-agent.run.guard serve
git config       aigit-agent.rules.card '<安装目录>/plugins/card/rules'
```

[包装命令](events.md#条件)登记在 `aigit-agent.wrap.<名字>`，值就是那几个词，例如 `aigit run --`。

插件在自己的 `install` 里登记，在 `uninstall` 里撤掉，所以装上就生效，卸掉就没了。长开的程序也可以[随时加减](#长开的程序怎样说话)要听的内容，退出后失效。

| 字段 | 说明 |
|---|---|
| `match` | [条件](events.md#条件)，对不上就不打扰它 |
| `answer` | `true` 表示 agent 要等它的回答。默认 `false`，只是听，不耽误 agent |
| `timeout` | 最多等几秒。默认 5 秒，`turn.end` 最多 600 秒，都不超过宿主自己的上限 |
| `want` | 要带上的大块内容：`output` 命令输出、`input` 工具的全部参数、`prompt` 用户原话、`reply` 最后一段话 |

只听的，断线或底座重启后从上次的编号接着给，不漏。要回答的不补，过了那一刻就没有意义了。

## 长开的程序怎样说话

每个仓库每个插件一个进程，当前目录是主检出。标准输入输出都是一行一个 JSON。

底座写来的：

```json
{"hello":{"v":1,"repo":"/w/a/.git","dir":"/w/a"}}
{"n":7,"event":{"type":"tool.ask","…":"…"},"answer":true}
{"id":"1","ok":true,"data":{"messages":[]}}
```

写回去的：

```json
{"n":7,"reply":{"text":"这个文件刚被别人改过。"}}
{"op":"say","id":"1","cwd":"/w/a","args":{"to":"claude/01a2","text":"看一眼"}}
{"op":"on","id":"2","args":{"id":"x","v":1,"match":{"type":"turn.end"}}}
{"log":"写进 aigit logs agent 的一句"}
```

- **每条事件都要用同一个 `n` 回一行**，没意见就只写 `n`，没处理成写 `error`。可以不按先后回。
- **操作**的 `id` 自己编，结果用它认。`cwd` 决定是哪个仓库，不写是启动它的那个。能用的是[操作](#能做什么)里除了 `listen` 的那些，另有 `on`、`off` 临时加减要听的。
- **标准输入到头就退出。** 底座停下、闲 10 分钟或装了新版本时会关掉它，2 秒不走就强行结束。报错写到标准错误，崩溃记录里会带上末尾。

它中途没了，底座重起它并把这一条再问一次。连着 3 次没有回音当作卡死，结束掉重起。一起来就退出的，连着 3 次以后歇 10 秒再试。

## 能回答什么

```json
{"text": "这个文件刚被主干改过第 40–52 行。"}
{"deny": "改完代码还没跑过测试，先跑 cargo test。"}
{"rewrite": {"command": "aigit run -- cargo test"}}
{"continue": "还有两个文件没改完。"}
```

| 回答 | 用在 | 效果 |
|---|---|---|
| `text` | 等回答的事件，`turn.end` 除外 | 当场附一段话 |
| `deny` | `tool.ask` | 拦下，给出理由 |
| `rewrite` | `tool.ask` | 只改工具参数里写到的那几项，其余不动。同时写 `"or_deny": true`，宿主改写不了时就拦下，并告诉它该换成什么 |
| `continue` | `turn.end`、子 agent 的 `actor.end` | 让它接着做 |
| 什么都不写 | 都行 | 没意见 |

这些只对当前这一刻有效，宿主接不住就没了。要保证送到，用 [`say`](messages.md)。

### 几家一起回答

同时问，按下面的规则合并，结果和谁先答完无关：

| 情况 | 结果 |
|---|---|
| 有人拦 | 拦下，各家理由按名字排好一起给 |
| 几家改写不同的参数 | 都改 |
| 几家把同一个参数改得不一样 | 不改，记下来并在 `aigit agent status` 里报出来 |
| 几家都附话或要求接着做 | 按名字排好，合成一条 |
| 有人超时、出错、格式不对 | 当它没意见，其余照常 |

不提供谁先谁后的设置。真有先后的，第二家改听第一家做完后发出的事件，例如 `card.done`。

### 先问后做

`tool.ask` 里只做判断，不要留下任何动作。甲占住目录、乙同时把这次调用拦下，工具没执行，就没有 `tool.end` 来放开目录。要动手的放到 `tool.start`，那时已经确定会执行。

## 能做什么

已有 `sessions`、`listen`、`events`、`why`、`status`、`crashes`、`record`、`replay`、`schema`，第 3 步加了 `say`、`messages`、`recall` 和 `hosts`，第 4 步加了 `rules`，第 5 步完成下表的会话和查询，其余按[先后](move.md#先后)加。

操作只有一套。命令行写作 `aigit agent <操作>`，脚本里是同名函数，程序里发 `{"op":"start",…}`。

### 会话

| 操作 | 做什么 |
|---|---|
| `sessions` | 列出会话和状态，可用条件筛选 |
| `start` | 启动新会话，或给 `session` 续开原来的。可指定目录、模型、强度、首条消息、标签，要不要人看着 |
| `stop` | 停下当前这一轮，`--end` 结束会话 |
| `say`、`recall` | [送话](messages.md)、撤回 |
| `tag` | 给会话贴标签或撕掉 |
| `whoami` | 这条命令是哪个会话跑的 |

标签是给编排用的。派工时启动会话并贴上 `card=7a5b`，之后别的规则就能只听这张卡的事件、只给它送话，不用靠环境变量传来传去。

第 7 步切换前，临时仓库直接用编译出来的 `aigit-agent`。命令行、规则和长开的插件都用 `宿主/会话号`。例如在命令行启动后，把回答中的 `session` 填进后几条命令。

```sh
aigit-agent start codex --prompt '检查当前改动' --tags '{"job":"review"}'
aigit-agent sessions --match '{"tags":{"job":"review"}}'
aigit-agent tag codex/会话号 --set '{"stage":"reading","job":null}'
aigit-agent stop codex/会话号
aigit-agent start --session codex/会话号 --prompt '接着检查'
aigit-agent stop codex/会话号 --end
```

- 给了 `--prompt` 就由服务启动一轮，宿主报出真实会话号后返回。`--unattended` 让宿主免询问执行，Codex 可另选 `--speed standard|fast`。`--dry-run` 只看计划。命令行省略首条消息时交给前台终端，DSH 单轮模式需要首条消息。
- `stop` 控制本次服务启动的后台进程，停下后保留空闲会话。`--end` 结束会话。外部启动或服务重起后失去控制的进程报 `unsupported`。同一个操作重发可给相同 `--id`。启动中服务中断、无法确认结果时，同号返回 `pending`。
- `whoami` 在调用方读宿主环境，`agent` 是完整地址，`host` 和 `session` 是分开的宿主名和原号。多个身份同时出现时只认当前目录唯一忙碌的候选。脚本处理事件时直接读事件的 `session`。

### 查

| 操作 | 做什么 |
|---|---|
| `turns` | 每次请求的原话、起止和结果 |
| `recent` | 会话最近说了什么、调了什么工具，读宿主自己的记录 |
| `output-window` | 读会话某个送话位置前后的 AI 文字，可以接着上次的位置往后读 |
| `files` | 哪个会话读过、写过哪些文件，什么时候，从事件算出 |
| `tasks` | 还开着的工具和后台任务 |
| `messages` | 一句话走到哪了 |
| `hosts`、`models`、`quota`、`stop-reason` | 各家的能力、模型、额度、停下的原因 |

`turns [宿主/会话号]` 按开始时间排列，可按 `--dir`、`--since`（Unix 秒）、`--last` 筛选。每个会话单独保存请求和结果，事件记录里不带原话。`recent 宿主/会话号 --last 5` 从宿主记录读文字和工具调用。`files` 默认只列还在的会话，指定地址或加 `--all` 可以查已结束会话留在事件里的记录，`--since` 用事件编号。

`output-window 宿主/会话号 --at <Unix 毫秒> --count <条数>` 用会话记录中的时间划分前后。给了 `--mark` 时，从指定时间起找宿主收到的记号，以它在会话记录里的位置为界。先返回 `before`、`after` 和划分点 `anchor_at`；仍有后续内容可读时返回 `cursor`，下次原样传回，只补读 `after`。还在等记号时，`anchor_at` 为空，找到记号的那次才返回 `before`。宿主的 `output_window` 能力说明它实现了这个入口。

`models` 可指定一家，`quota 宿主` 可加 `--model`。`stop-reason 宿主/会话号` 默认查最后一轮，也可用 `--turn` 或 `--start`（Unix 秒）指定一轮。`hosts` 列出能力。没有读数时看 `supported` 和 `reason`，额度和停止原因各自独立。

### 事件和定时

| 操作 | 做什么 |
|---|---|
| `listen` | 一直听，可以从某个编号开始 |
| `wait` | 等到对上条件的那一个就返回，可设时限 |
| `emit` | 发一个自己的事件，名字必须以插件名开头 |
| `timer` | 到点或每隔一阵发 `timer.fired`，底座重启后仍有效 |

`wait --match '{"type":"turn.end","session":"codex/…"}' --since 42 --timeout 30m --want '["reply"]'` 从编号 42 之后查起，命中第一条就返回，回复在 `with.reply`。省略 `since` 从现在开始，省略 `timeout` 一直等。脚本写 `await f.wait(条件, 选项)`，见[流程](scripts.md#流程)。

`emit demo.ready --from demo --data '{"ok":true}' --id init` 发一条自己的事件。脚本和长开的插件由服务填发送者。事件名以发送者名字和点开头。

`timer 提醒 --at 2027-01-05T09:00:00+08:00 --every 1h --missed latest` 从指定时间起每小时发一条。`at` 也接受 Unix 毫秒，省略时从现在过一个间隔开始，只写 `at` 就只发一次。用 `timer 提醒 --cancel` 取消。仓库、发送者和定时编号一起认同一个登记，重复登记不会重置进度，改时间要用新编号。

重启时默认 `latest` 只补最近一次，`skip` 跳过所有错过的时刻。两种写法都沿用原节拍。已经开始发出的那一次，重启先核对事件再接着做。`timer.fired` 的 `data.id` 是定时编号，`data.due` 是原定时间的 Unix 毫秒，`at` 是实际发出的时间。同一文件要听自己设的定时，写 `nested: true`。

### 内核事件

`on-event` 由内核运行，不给人用。它把内核事件转成 `aigit.<种类>` 发给插件，编号是 `aigit/<内核的序号>`，内核重发也只发一次。要哪几种，登记时写明：

```sh
aigit plugin add agent --status --on-event --events landed --events noop --events rejected --events canceled --events reverted
```

没登记就收不到，`aigit-autoland` 也就不知道排队的结果和撤回。`aigit agent install` 同时登记五类事件、状态查询和 `aigit.daemon.agent=v1`。后台从 Git 目录调用 `_tick`，让机器重启后定时和流程能接着运行。用 `aigit agent status --json` 核对，卸载用 `aigit agent uninstall`。

### 回答的样子

成功是 `{"ok":true,…}`。失败是 `{"ok":false,"error":"<固定代码>","message":"给人看的话"}`，程序只看 `error`。宿主做不到的报 `unsupported`，并列出这家能做的，见[做不到时怎么办](hosts.md#做不到时怎么办)。

会改变东西的操作都可以带 `id`，同一个 `id` 重发只做一次，断线后可以放心重试。

## 别的机器上的会话

地址前加机器名，例如 `mac:codex/01a2…`。底座自己不联网，由多机一侧的插件登记为转运方，把操作送到那台机器的底座，再把事件送回来：

```sh
git config aigit-agent.remote.<名字> v1
```

没有转运方时报 `no_remote`。这一项先定下格式，等本机部分稳定后再实现。

## 查出了什么问题

编排多了，最难的是弄清“为什么它被拦了”“为什么没提醒”。

```sh
aigit agent why <事件编号>     # 谁听到了，各自回了什么、花了多久，最后怎样合并
aigit agent why --last 20      # 最近 20 次有人插手的事件
aigit agent status             # 会话、待送的话、出错的规则、登记写错的地方
```

`why` 写明规则在哪个文件第几行、没答成的原因、没采纳谁的哪一项、这次还顺带送了谁的话。没人听、迟到没问的也照实写。事件是由规则或插件引起的，写出是谁。

拦下和附上的话都带规则名，agent 和人当场就知道是哪条规则。
