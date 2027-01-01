# 脚本：规则和流程

用 JavaScript 写，引擎随底座带着，机器上不用装 Node。脚本和插件程序能做的事一样多。

## 规则

出现什么情况，就做什么。

```js
// 改过代码，没再跑测试就不让推送
on({ type: "tool.end", kind: "write", path: "src/**" }, e => state(e.session).set("untested", true))
on({ type: "tool.end", command: "cargo test", ok: true }, e => state(e.session).set("untested", false))
on({ type: "tool.ask", command: "git push" }, e => {
  if (state(e.session).get("untested")) return deny("改完代码还没跑过测试，先跑 cargo test。")
})
```

```js
// 同一条测试命令连续失败三次，提醒换个思路
on({ type: "tool.end", command: "cargo test" }, { answer: true }, e => {
  const s = state(e.session), n = e.data.ok ? 0 : (s.get("fail") ?? 0) + 1
  s.set("fail", n)
  if (n === 3) return text("已经连续失败三次。先把原因写清楚，再改代码。")
})
```

要回答就用 `return`，并写上 `{ answer: true }`，agent 会等它。`tool.ask` 和 `message.check` 本来就是要回答的，可以不写。没写的只是听，不耽误 agent；它却返回了回答时，记成这条规则的一次出错，免得白写了不知道。

`on(条件, [选项], 函数)` 只能写在最外层，选项有：

| 选项 | 说明 |
|---|---|
| `answer`、`timeout`、`want` | 同[登记](interface.md#登记) |
| `name` | 规则的名字，一个文件有几条时好认 |
| `nested` | 自己引起的事件也听，默认不听 |

**先听完再回答。** 同一个文件里的规则按事件先后运行。要它回答之前，底座先等它听完前面的事件，最多等 1 秒，所以上面第一个例子里刚改完代码就推送也拦得住。听一件事就要听很久的，不等它。

**要等的用 `await`。** `say`、`run` 和其余操作要等结果，写成 `await say(…)`，函数前加 `async`。出错时抛出，`error.code` 是固定代码。`state`、`config`、`log` 直接用，不用等。

规则的名字是 `<来源>/<文件>`，例如 `me/push`、`repo/push`、`card/push`。一个文件有几条时加上 `#名字` 或 `#第几条`。附上的话、`why` 和 `rules` 里都写这个名字。

## 流程

要等、要分几步、要几个会话接力的，写成流程。

```js
// 改了接口就找另一家审一遍，有意见交回原会话，最多三个来回
flow("review-api", { type: "turn.end", outcome: "normal", tag: { role: "author" } }, async (f, e) => {
  const changed = await f.files({ session: e.session, turn: e.turn, path: "api/**", wrote: true })
  if (!changed.length) return

  let reviewer = null
  for (let i = 0; i < 3; i++) {
    const ask = `审查这些文件的接口改动，没问题只回“通过”：${changed.join("、")}`
    reviewer = reviewer
      ? await f.say(reviewer.session, ask, { when: "idle", revive: true })
      : await f.start({ host: "codex", dir: e.dir, prompt: ask, unattended: true, tag: { role: "reviewer" } })
    const end = await f.wait({ type: "turn.end", session: reviewer.session }, { since: reviewer.seq, timeout: "30m", want: ["reply"] })
    if (!end || end.data.reply?.trim() === "通过") return
    const back = await f.say(e.session, "审查意见：\n" + end.data.reply, { need: "act" })
    await f.wait({ type: "turn.end", session: e.session }, { since: back.seq, timeout: "2h" })
  }
})
```

同时等几件事用 `Promise.all`，谁先到用谁用 `Promise.race`。普通的循环、判断和函数照写，没有另一套语法。

### 中途重启怎么办

流程可能要等几十分钟，这期间底座很可能换版或重启。所以每做完一步，底座就存下结果。重启后**从头再跑一遍脚本，做过的步骤直接拿存下的结果**，走到没做的那一步才真的做。2027-01-02 已用[真实审查会话](move.md#第-6-步实测)核对。

由此有三条规矩：

- 对外的动作都经 `f.` 调用，这样才有记录。
- 时间和随机数在流程里由底座提供并记下，重跑时不变。
- 脚本改了，正在跑的流程仍用开始时的那一版做完。

某一步发出去了、还没来得及记下就断电，底座先去查它到底做没做。查不清就停在这一步，标成 `unsure` 并报出来，不擅自重做。

`flow(名字, 条件, [选项], 函数)` 的条件里可以用 `tag` 表示 `tags`。同仓库、同一条流程对同一个会话默认只跑一份。`mode` 默认 `"ignore"`，忽略新的触发。`"queue"` 按事件编号排队，`"replace"` 取消旧的再开始新的。取消会结束等待，已经送出的操作仍然有效。`nested` 和 `want` 同规则。

流程只通过 `f` 调用操作，包括 `f.run`、`f.timer` 和 `f.emit`。普通规则的 `state`、`config`、`log` 在流程中也不可用。`f.files` 返回路径列表，`turn` 限定回合，`wrote: true` 只取写过的文件。`f.start` 接受 `tag` 作为 `tags` 的简写。启动和给单个会话送话都返回 `session` 和操作前的事件编号 `seq`，传给 `f.wait` 的 `since` 可以接住提前到达的回复。`want` 指定的内容在 `end.data` 里，超时得到 `null`。等待从第一次发出算起，服务停着的时间也算。

```sh
aigit agent flows                # 哪些在跑，各走到第几步、在等什么
aigit agent flows --all          # 也列出已结束和忽略的触发
aigit agent flows show <编号>    # 每一步的输入和结果
aigit agent flows cancel <编号>
```

## 能用什么

| 函数 | 做什么 |
|---|---|
| `text`、`deny`、`rewrite`、`cont` | [当场回答](interface.md#能回答什么)，`cont` 就是 `continue` |
| `keep`、`drop` | 送话之前[被问到时](messages.md)，照送或不送了 |
| `say(会话, 话, 选项)`、`recall`、`sessions`、`events`、`start`、`wait` 等 | [底座的操作](interface.md#能做什么)，名字和参数一样。现在有哪些见那一节 |
| `run(程序, 参数…, 选项)` | 运行任何命令，返回 `{ok, code, out, err}`。选项有 `dir`、`input`、`timeout`，默认在事件的工作目录里跑，最多 1 分钟 |
| `state(会话)`、`state.repo` | 记几个值，分别跟着会话和仓库走。用 `get(键)`、`set(键, 值)`，值能写成 JSON 就行，一个最多 64 KB |
| `config(键)` | 读自己的设置，没设是 `undefined`。插件的规则读 `aigit.<插件>.<键>`，自己的和共用的读 `aigit-agent.rule.<文件>.<键>` |
| `log(…)` | 写进 `aigit logs agent`，`console.log` 一样 |

脚本可以用 `require("./lib/x")` 引规则目录里的 `.js` 和 `.json`，不能引 npm 包，也不支持 `import` 写法。需要包的，写成插件程序。只有最外一层的 `.js` 算规则文件，给别人引的放进下一层目录。

`state` 各文件分开，别的文件看不到。它由底座保管，随回答一起存下，换版、重启和脚本进程崩溃都不丢。会话 30 天没动静就清掉。刚存下、回答还没记下时底座断了，这条规则会对同一事件再算一次，计数可能多一。

## 放哪

| 谁的规则 | 放哪 | 什么时候生效 |
|---|---|---|
| 插件的 | 插件安装包里的 `rules/` | 插件在这个仓库装上时 |
| 仓库共用的 | `.aigit/rules/*.js` | 落到主干后，以主干上的内容为准 |
| 只有自己用的 | `.git/aigit/rules/*.js` | 存盘后 |

三种写法相同，也没有谁优先。插件带来的目录登记在 `aigit-agent.rules.<插件>`。

改了自动重新载入，只重装用到的文件变了的那几个。写错了就继续用上一版，底座重启后也是，`status` 和 `rules` 里报出错在哪一行。不监听文件，每次 hook 来时看一眼文件属性和主干的位置，没变就不读。

## 试和查

```sh
aigit agent rules                      # 有哪些规则，各在听什么，最近触发和出错的时间
aigit agent rules try push.js          # 拿最近的真实事件跑一遍，只说会做什么，不真做
aigit agent rules try push.js --from sample.jsonl
aigit agent rules off <名字>           # 在这台机器上停用一条，写文件名就停用整个文件
aigit agent rules on <名字>            # 恢复
```

试的时候另起一个脚本进程，用最近 1000 条事件，记着的值从空的开始。会改变什么的操作和 `run` 只记下不做，`run` 一律当成功、没有输出。还没放进规则目录的文件，写路径也能试。大块内容不进事件记录，所以试的时候 `with` 里是 `null`。

`--from` 的样例一行一条事件，也认 [`record`](hosts.md) 录下的行。加 `--json` 就能核对规则回了什么、想做什么，插件的规则因此不用装任何宿主就能测。

停用的名字记在本仓库 git 配置的 `aigit-agent.off` 里。

## 失控时

| 情况 | 怎么办 |
|---|---|
| 死循环 | 一口气算超过 1 秒就打断，等待的时间不算 |
| 打断不了的，例如正则回溯太多 | 再过 1 秒脚本进程自己退出重起。害它退出的这次当没意见，别的规则重问一次 |
| 内存 | 全部规则一共占着超过 384 MB 时，同样退出重起。算在当时正在跑的那条头上，它不一定是占得最多的 |
| 报错、没有尽头的递归 | 这次当没意见，其他规则照常 |
| 连续出错 10 次 | 停用这条规则，在 `aigit agent status` 里报出来，改过文件后自动恢复，也可以 `rules on` |
| 底座 10 分钟内崩了 3 次 | 停用这 10 分钟里刚装上的规则再起，同样报出来 |
| 自己触发自己 | 由规则引起的事件带着 `cause`，同一条规则默认不再听，要听就写 `nested: true` |
| 不停地启动会话 | 每个仓库同时由规则启动的会话有上限，默认 4 个，超出的排队 |

每个规则文件各用一个独立的引擎，互相看不到变量，也不能改对方。所有脚本在底座之外的[单独进程](service.md#出问题时agent-照常干活)里运行，吃光内存或崩溃时只重起它，底座不受影响。一台机器只有一个脚本进程，所以它重起时各个仓库的规则都要等它，约零点几秒。

`cause` 写的是规则文件，所以同一个文件里的几条都不听彼此引起的事件。一次送进去几句话时，`cause` 只写第一句的来源。
