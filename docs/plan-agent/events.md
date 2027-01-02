# 事件

底座把各家的动静翻成同一套事件，按发生先后编号记下来。脚本、插件和命令行看到的都是这一份。

## 有哪些

| 事件 | 什么时候 | agent 在等吗 |
|---|---|---|
| `session.start` | 会话新开、续开，或压缩后重新开始，由 `source` 区分 | 等 |
| `session.idle` | 会话停下来了，现在可以叫醒 | |
| `session.limit` | 因额度、限流或欠费停下，知道时带恢复时间 | |
| `session.end` | 会话结束 | |
| `turn.start` | 用户发来一次请求，或会话被叫醒 | 等 |
| `turn.add` | 话插进了正在做的这一轮，没有另开一轮 | 等 |
| `turn.step` | 模型即将再被调用一次 | 等 |
| `turn.end` | 这一轮要停下 | 等 |
| `tool.ask` | 工具要执行，还没决定放不放行 | 等 |
| `tool.start` | 底座已放行，马上执行 | 等 |
| `tool.end` | 工具执行完 | 等 |
| `task.start`、`task.end` | 一个工具转到后台，后台任务结束 | |
| `actor.start`、`actor.end` | 子 agent 开始、结束 | 结束时等 |
| `user.wait` | 会话停在那里等人批准或回答 | |
| `message.sent`、`message.waiting`、`message.delivered`、`message.unsure`、`message.dropped` | [一句话](messages.md)走到了哪一步。不带正文，`waiting` 是没送成、接着等 | |
| `message.check` | 马上要送，还要不要。[只问说话的那一家](messages.md#会过时的话)，不进事件记录 | |
| `hook.replied` | 带插件直接附话的答复已经写给宿主，带上触发附话的事件编号 | |
| `timer.fired` | 定的时间到了 | |

“等”表示 agent 会停在那里等回答，这时才能附话、拦下或改写。其余的只能听。

还有两类不是底座产生的，走同一条路：

- **`aigit.*`**：内核事件，例如 `aigit.landed`。底座[登记在 `aigit.onEvent` 上](interface.md#内核事件)，原样转过来，不解释内容。`data` 是内核给的，另加改动号 `change`。没有会话，`dir` 是主检出。
- **`<插件名>.*`**：插件自己发的，例如 `card.done`。规则因此能把几个插件串起来，插件之间不用互相认识。

## 一个事件长什么样

```json
{
  "v": 1, "seq": 18231, "id": "5f0c…", "type": "tool.ask", "at": 1798720000123,
  "session": "claude/9e8c…", "actor": null, "turn": "t12",
  "repo": "/w/.git", "dir": "/w/a", "tags": {"card": "7a5b"}, "cause": null,
  "can": ["text", "deny", "rewrite"],
  "data": {
    "tool": "Bash", "call": "toolu_1", "kind": ["run"],
    "command": "aigit run -- cargo test", "asked": "cargo test",
    "commands": [["cargo", "test"]],
    "reads": [], "writes": null, "background": false
  }
}
```

| 字段 | 说明 |
|---|---|
| `seq` | 本仓库递增的编号，中间可能有空号。断线后从上次的编号接着读 |
| `session` | `宿主/会话号`，全机唯一的地址 |
| `actor` | 子 agent 的编号，主 agent 为 `null` |
| `worker` | 宿主能确认子线程身份时给出的 `宿主/会话号`。子线程在自己的工作目录里动手时，用它记版本和通知 |
| `tags` | 贴在会话上的[标签](interface.md#会话)，例如它在做哪张任务卡。第 5 步加 |
| `cause` | 由谁引起：规则文件、插件的名字或 `cli`，不是谁引起的为 `null`。写在 `message.*` 和它送的话引起的 `turn.start`、`turn.add` 上，用来[防止自己触发自己](scripts.md#失控时) |
| `inferred` | 宿主没有报，底座推断补上的 |
| `late` | 迟到的，只作记录 |
| `with` | [登记时要的](interface.md#登记)大块内容，拿不到的写 `null` |
| `can` | 这家宿主此刻接得住的回答 |
| `data.commands` | 拆开并去掉包装后的各条命令，拆不开为 `null` |
| `data.writes` | 要写或写了的文件。`null` 表示不知道，`[]` 表示确定没写 |

`turn.start` 的 `by` 说明这一轮由谁开的：`user` 用户，`task` 后台任务的结果，`say` 底座送的话，`unknown` 不知道。底座送的话不会当成用户原话给插件。

各类事件的 `data` 各有字段，写在 `event/event.go` 一处，JSON Schema 由它生成，用 `aigit agent schema` 看。脚本里的补全提示以后也从这里来。

命令输出、文件内容、用户原话可能很大或不必人人都看，默认不带。要用的在[登记时写明](interface.md#登记)。

## 底座保证什么

- **同一会话的事件按发生先后来。** 迟到的标 `late: true`，只作记录，不再问谁，也不改会话状态。
- **有开始就有结束。** 会话被强行关掉、宿主没报后台命令结束时，底座补一个结束事件，写明 `outcome: "unknown"`。监听的人不用自己猜。`tool.start` 之后宿主还可能问用户，用户不同意时工具没执行，补上的也是 `unknown`。
- **不知道就写 `null`。** 宿主没给的，不从别处推断后当成事实。
- **同一件事只来一次。** hook 重试沿用原来的 `id`，底座据此去重。
- **字段只加不改。** 不认识的字段照样传，不丢。

## 条件

挑事件、触发规则、决定一句话何时送、等某件事发生，写法相同：

```js
{ type: "tool.end", kind: "run", command: "cargo test", ok: false }
{ type: "tool.start", path: ["src/api/**"], tag: { card: "7a5b" } }
{ type: "session.limit", host: ["claude", "codex"] }
{ type: "card.done", data: { result: "blocked" } }
```

写了几项就要同时满足，一项里给几个值则对上一个就行。

| 项 | 说明 |
|---|---|
| `type` | 事件名，可写 `tool.*` |
| `host`、`session`、`dir`、`tag` | 哪家、哪个会话、哪个目录、带什么标签 |
| `actor` | `main` 或 `sub`，不写表示都要 |
| `kind` | `read` 确定不写文件，`write` 知道要写哪些，`overwrite` 整份覆盖已有文件，`run` 执行命令或不知道会写什么 |
| `path` | 读或写到这些路径，写法同 `.gitignore` |
| `command` | 以这些词开头的命令 |
| `ok`、`outcome` | 成功没有，怎样停下的 |
| `data` | 其他字段等于某值，插件自己的事件也能用 |
| `not` | 里面写的全都对上时，排除 |

条件只做这些简单的比对，在底座里几微秒就能算完，对不上就什么都不启动。更复杂的判断写在脚本里。

**命令按词比对。** `git push` 对得上 `cd x && git push origin main`，对不上 `echo "git push"`。前面的环境变量不影响。`aigit run --` 这类包装由提供它的插件登记，底座去掉后再比。它只看得见 agent 写出来的命令，脚本里面又执行了什么看不到。

## 留多久

事件默认留 7 天，每个仓库最多 64 MB，先到先删。每次请求的原话、起止和结果另外长期保存，和现在的 `aigit agent turns` 一样。
