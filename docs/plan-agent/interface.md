# 插件怎么接

接进来的方式有四种，收到的[事件](events.md)、能给的回答、能用的操作完全一样。

| 方式 | 适合 | 怎么运行 |
|---|---|---|
| 脚本 | 大多数规则 | 在底座带着的脚本进程里运行，见 [scripts.md](scripts.md) |
| 长开的程序 | 事件多、要连别的服务 | 底座第一次用到时启动 `aigit-<名字> agent-serve`，一直开着，一行一个 JSON。闲 10 分钟后关掉 |
| 每次一启 | 最省事，写个 shell 脚本就行 | 每个事件运行一次 `aigit-<名字> agent-event`，标准输入给事件，标准输出收回答 |
| 自己连上来 | 网页、常驻服务 | `aigit agent listen --json`，或用共用库直接连 |

Go 和 Rust 的共用库各有一份客户端，连接、重连和格式检查都写好了。

## 登记

```sh
git config --add aigit-agent.on.guard '{"v":1,"match":{"type":"tool.ask","command":"git push"},"answer":true}'
git config --add aigit-agent.on.docs  '{"v":1,"match":{"type":"tool.end","path":"docs/**"}}'
git config       aigit-agent.run.guard serve
git config       aigit-agent.rules.card '<安装目录>/plugins/card/rules'
```

[包装命令](events.md#条件)登记在 `aigit-agent.wrap.<名字>`，值就是那几个词，例如 `aigit run --`。

插件在自己的 `install` 里登记，在 `uninstall` 里撤掉，所以装上就生效，卸掉就没了。已经连着的程序也可以随时加减要听的内容，断开后失效。

| 字段 | 说明 |
|---|---|
| `match` | [条件](events.md#条件)，对不上就不打扰它 |
| `answer` | `true` 表示 agent 要等它的回答。默认 `false`，只是听，不耽误 agent |
| `timeout` | 最多等几秒。默认 5 秒，`turn.end` 最多 600 秒，都不超过宿主自己的上限 |
| `want` | 要带上的大块内容：`output` 命令输出、`input` 工具的全部参数、`prompt` 用户原话、`reply` 最后一段话 |

只听的，断线或底座重启后从上次的编号接着给，不漏。要回答的不补，过了那一刻就没有意义了。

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
| `rewrite` | `tool.ask` | 只改工具参数里写到的那几项，其余不动 |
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

已有 `sessions`、`listen`、`events`、`why`、`status`、`crashes`、`record`、`replay`、`schema`，第 3 步加了 `say`、`messages`、`recall` 和 `hosts`，其余按[先后](move.md#先后)加。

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

### 查

| 操作 | 做什么 |
|---|---|
| `turns` | 每次请求的原话、起止和结果 |
| `recent` | 会话最近说了什么、调了什么工具，读宿主自己的记录 |
| `files` | 哪个会话读过、写过哪些文件，什么时候，从事件算出 |
| `tasks` | 还开着的工具和后台任务 |
| `messages` | 一句话走到哪了 |
| `hosts`、`models`、`quota`、`stop-reason` | 各家的能力、模型、额度、停下的原因 |

### 事件和定时

| 操作 | 做什么 |
|---|---|
| `listen` | 一直听，可以从某个编号开始 |
| `wait` | 等到对上条件的那一个就返回，可设时限 |
| `emit` | 发一个自己的事件，名字必须以插件名开头 |
| `timer` | 到点或每隔一阵发 `timer.fired`，底座重启后仍有效 |

`wait` 可以给 `since`，从某个编号之后找起。先启动会话、再等它结束时，不会因为它结束得太快而漏掉。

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

拦下和附上的话都带规则名，agent 和人当场就知道是哪条规则。
