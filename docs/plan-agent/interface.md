# 底座接口 v1

所有时机共用一条命令、一种登记和一份格式，取代现有的 `turnStart` 和 `onWrite`。

## 登记

```sh
git config --add aigit-agent.on.card  '{"v":1,"at":"turn_start"}'
git config --add aigit-agent.on.card  '{"v":1,"at":"tool_start","kind":["write"]}'
git config --add aigit-agent.on.guard '{"v":1,"at":"tool_ask","command":["git push"]}'
git config --add aigit-agent.on.docs  '{"v":1,"at":"tool_end","path":["docs/**"]}'
```

键是 `aigit-agent.on.<名字>`，一个值登记一条，可以有多条。插件在自己的 `install` 里写入，在 `uninstall` 里撤掉。

| 字段 | 说明 |
|---|---|
| `v` | 接口版本 |
| `at` | 哪个时机 |
| `kind` | 只听这几类工具，不写表示全部 |
| `command` | 只听以这些词开头的命令，例如 `git push` |
| `path` | 只听要写这些路径的调用，写法同 `.gitignore` |
| `ok` | 仅 `tool_end`：只听成功（`true`）或失败（`false`）的 |
| `output` | 要不要带上命令输出，默认不带 |

写了几个条件就要同时满足。条件由底座在自己进程里比对，**对不上就不启动插件**，所以登记得越窄越不耽误 agent。本文用 `tool_start:write` 作简写，表示“`tool_start` 时机，`write` 类工具”。

登记随现有的配置缓存读取。版本不认识、时机写错时，底座跳过这一条，记进日志，并在 `aigit agent status` 里报出来。

### 命令怎么比对

按词比对，不在整行文字里搜。`git push` 对得上 `git push origin main`，对不上 `echo "git push"`。

- 前面的环境变量和 `cd 目录 &&` 不影响比对。用 `&&` 或 `;` 连起来的几条，有一条对上就算。
- `aigit test exec -- cargo test` 这类包装，由提供它的插件登记开头几个词，例如 `aigit-agent.wrap.test = aigit test exec --`，底座去掉后按里面的命令比对。
- 太复杂、拆不开的命令，`tool.commands` 为 `null`，按没对上处理。要连这种也管，就只登记 `kind`，自己看 `tool.command`。
- 只看得见 agent 写出来的命令。它运行一个脚本，脚本里再执行 `git push`，这里看不到。所以它适合提醒和编排，不能当安全防线。

工具类别看事实，不看工具名：

| 类别 | 什么时候算 |
|---|---|
| `read` | 确定不写文件 |
| `write` | 知道要写哪些文件 |
| `overwrite` | 会整份覆盖已有文件，同时也算 `write` |
| `run` | 执行命令，或不知道会写哪些文件 |

## 时机

| 时机 | 什么时候 | 能回 |
|---|---|---|
| `session_start` | 会话开始、恢复或压缩后重新开始 | `text` |
| `turn_start` | 用户发来一次请求 | `text` |
| `tool_ask` | 工具要执行，还没决定放不放行 | `deny`、`rewrite` |
| `tool_start` | 底座已放行，工具马上执行 | `text` |
| `tool_end` | 工具执行完，或后台命令报告结束 | `text`、`changed` |
| `task` | 一个工具转到后台，或后台任务结束 | 无 |
| `turn_end` | 这一轮停下 | 无，要说的话用 `tell` |
| `session_end` | 会话结束 | 无 |

**`tool_ask` 和 `tool_start` 分开**，是为了防止一个具体的错误：甲插件占住目录，乙插件同时拦下这次调用。工具没有执行，也就不会有 `tool_end` 来放开目录。因此 `tool_ask` 里只判断、不留下任何状态，占位等动作放到 `tool_start`。放行后若被宿主或用户拒绝，占位仍靠到期时间释放，和现在一样。

“模型即将再次被调用”暂不开放。它每一步都会触发，现在只用来推断前台命令是否转到后台，底座推断后发 `task` 即可。

## 插件收到什么

底座在工作目录里运行 `aigit-<名字> agent-event --json`，从标准输入给一份 JSON：

```json
{
  "protocol": 1,
  "id": "5f0c…",
  "moment": "tool_start",
  "at": 1798720000,
  "host": "claude",
  "session": "9e8c…",
  "actor": {"id": "a53f…", "parent": null, "sub": true},
  "dir": "/w/a",
  "visitor": false,
  "can": ["text"],
  "tool": {
    "kind": ["run"], "name": "Bash", "id": "toolu_1",
    "command": "aigit test exec -- cargo test", "asked": "cargo test",
    "commands": [["cargo", "test"]],
    "writes": null, "background": false, "ok": null
  },
  "tasks": [{"id": "toolu_0", "actor": "a53f…", "since": 1798719000}],
  "others": [{"host": "codex", "session": "01a2…", "writing": true}]
}
```

| 字段 | 说明 |
|---|---|
| `id` | 这次事件的编号。底座不重发，插件可用它对日志 |
| `actor` | 谁在做。`sub` 表示子 agent，`parent` 不确定时为 `null` |
| `visitor` | 会话属于别的目录，只是这次动到了 `dir` |
| `can` | 这家宿主此刻接得住的回答。里面没有的回了也不生效 |
| `tool.command` | 真正要执行的命令。被改写过时，`asked` 是原来那条 |
| `tool.commands` | 拆开并去掉包装后的各条命令，拆不开时为 `null` |
| `tool.writes` | 要写的路径，相对 `dir`。`null` 表示不知道，`[]` 表示确定不写 |
| `tasks` | 本目录还开着的工具和后台任务，不含刚结束的这个 |
| `others` | 同目录的其他主会话，`writing` 表示这一轮写过文件且还没结束 |
| `seen` | 仅写文件时给出：本次各路径上次被这个 agent 读到时的提交 |
| `prompt` | 仅 `turn_start`：用户的原话，宿主不给时为 `null` |
| `turn` | 仅 `turn_end`：`outcome`（`normal`、`failed`、`unknown`）、`background`、`reply` |

命令输出可能有几百 KB，默认不给。登记里写了 `"output":true`，才在 `tool.output` 里带上。Cargo 报错分析随协作规则插件搬走后靠它取得原文。

不知道的事实写 `null`，不猜。字段只加不改。

## 插件回什么

```json
{"ok": true, "protocol": 1, "text": "这个文件刚被主干改过第 40–52 行。"}
{"ok": true, "protocol": 1, "deny": "主干改了第 40–52 行，请先重读再写。"}
{"ok": true, "protocol": 1, "rewrite": "aigit test exec -- cargo test"}
{"ok": true, "protocol": 1, "changed": ["src/a.rs", "src/b.rs"]}
```

没有要说的就只回 `{"ok":true,"protocol":1}`。一份回答里 `deny` 和 `rewrite` 只能有一个。

`changed` 是事实，不是要求：这次调用实际改了哪些文件。执行命令时底座自己不知道，要比对整个目录才查得出，而协作规则插件记版本时正好查过。底座用它送出挂在这些文件上的话。执行命令改到的文件，还要清掉原来记的写入者，免得 `tell --to-writers` 找错人，规则和现在相同。没有插件回它时按不知道处理。

## 几个插件一起回答

同一时机的插件并行运行，结果与谁先答完无关：

| 情况 | 结果 |
|---|---|
| 有人拦 | 拦下，把各家理由按插件名排好一起给 agent |
| 没人拦，一家改写 | 按改写后的命令执行 |
| 没人拦，两家改写得不一样 | 执行原命令，记进日志和 `aigit agent status` |
| 几家都附话 | 按插件名排好合在一起，每家最多 1000 字 |
| 几家都报 `changed` | 取并集 |

需要先后的事写进同一个插件，接口不提供插件之间的先后。

## 一次调用怎么走

1. 底座取目录锁，过滤迟到的事件，更新会话和任务记录，然后**放开锁**。
2. 并行运行听这个时机的插件，等它们答完。
3. 底座重新取锁，核对会话没有换代。已经换代的，丢掉这批当场回答。
4. 从待送的话里挑出此刻该说的，和回答合并，写给宿主。写成功才算送到。

第 2 步不能拿着锁。插件会在里面调 `aigit agent tell`，它要取同一把锁，拿着锁等就会互相等死。协作规则插件在 `turn_end` 里等落地结果，再用 `tell` 留话，第 4 步正好在同一次回复里交出去。

插件可以调任何 aigit 命令，只有一种例外：不能对正在处理的这个会话执行 `steer` 或续开，那会等自己。底座识别后直接报错。

## 当场的话和要送到的话

`text` 只对这一次有效。宿主接不住、会话换代或写出失败，它就没了，底座不补送。要保证送到，用 `aigit agent tell`，它有接收人、去重、撤回和送达核对，规则不变。

## 插件出错

| 情况 | 底座怎么做 |
|---|---|
| 找不到程序、退出码不为 0、回答格式不对 | 当它没有回答，会话照常进行 |
| 超时 | 停掉这个插件的进程组，当它没有回答 |
| `tool_ask` 出错 | 放行 |

每种情况都记进 `aigit logs agent`，并在 `aigit agent status` 里按插件列出最近一次错误。协作规则插件某次没跑成，漏记的版本由下一次整目录记录或命令行的核对补上。

时限先定为：`turn_end` 620 秒（宿主自己的上限是 630 秒），`tool_end` 60 秒，其余 5 秒。`turn_end` 实际等多久由协作规则插件自己的设置决定，默认仍为 4 秒。

## 底座另外要补的查询

| 命令 | 给谁用 |
|---|---|
| `aigit agent seen [--agent <会话>] --json` | 协作规则插件判断主干改动影响了谁读过的文件 |
| `aigit agent tasks --json` | 收到内核事件时，没有会话事件可看，查本目录还有什么在跑 |

## 速度

每个听了这个时机的插件要多起一个进程。2026-12-31 在 2 核 Linux 上只量启动，中位数为 Rust 2.7 毫秒、Go 5.1 毫秒。

| 操作 | 现在的进程 | 换接口后 |
|---|---|---|
| 读文件 | 适配器 | 不变 |
| 改一个文件 | 适配器、`aigit`，另加任务卡 | 多一个协作规则插件 |
| 执行命令，前后合计 | 适配器两次、`aigit` | 多协作规则插件两次、测试插件一次 |

没有插件听、也没有话要送时，底座走现有的快速返回。协作规则插件用 Rust 写，因为每次写文件都要经过它。

目标是写文件最多慢 10 毫秒，执行命令前后合计最多慢 15 毫秒，用 [hookbench.py](../../aigit-plus/aigit-agent/bench/hookbench.py) 在同一台机器上对照中位数。以上是目标，还没有实测。
