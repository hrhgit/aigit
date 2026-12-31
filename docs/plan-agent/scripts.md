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

要回答就用 `return`，并写上 `{ answer: true }`，agent 会等它。`tool.ask` 本来就是要回答的，可以不写。没写的只是听，不耽误 agent。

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

流程可能要等几十分钟，这期间底座很可能换版或重启。所以每做完一步，底座就存下结果。重启后**从头再跑一遍脚本，做过的步骤直接拿存下的结果**，走到没做的那一步才真的做。2026-12-31 用 Go 的脚本引擎试过，可行。

由此有三条规矩：

- 对外的动作都经 `f.` 调用，这样才有记录。
- 时间和随机数在流程里由底座提供并记下，重跑时不变。
- 脚本改了，正在跑的流程仍用开始时的那一版做完。

某一步发出去了、还没来得及记下就断电，底座先去查它到底做没做。查不清就停在这一步，标成 `unsure` 并报出来，不擅自重做。

同一条流程对同一个会话默认只跑一份，新的触发会忽略，可以改成排队或换掉旧的。

```sh
aigit agent flows                # 哪些在跑，各走到第几步、在等什么
aigit agent flows show <编号>    # 每一步的输入和结果
aigit agent flows cancel <编号>
```

## 能用什么

| 函数 | 做什么 |
|---|---|
| `text`、`deny`、`rewrite`、`cont` | [当场回答](interface.md#能回答什么)，`cont` 就是 `continue` |
| `say`、`start`、`stop`、`tag`、`wait`、`emit`、`timer`、`turns`、`files` 等 | [底座的全部操作](interface.md#能做什么) |
| `run(程序, 参数…)` | 运行任何命令，返回输出和退出码 |
| `state(会话)`、`state.repo` | 记几个值，分别跟着会话和仓库走 |
| `config(键)` | 读本插件自己的设置 |
| `log(…)` | 写进 `aigit logs agent` |

脚本可以用 `require` 引同目录的文件，不能引 npm 包，也不支持 `import` 写法。需要包的，写成插件程序。

## 放哪

| 谁的规则 | 放哪 | 什么时候生效 |
|---|---|---|
| 插件的 | 插件安装包里的 `rules/` | 插件在这个仓库装上时 |
| 仓库共用的 | `.aigit/rules/*.js` | 落到主干后，以主干上的内容为准 |
| 只有自己用的 | `.git/aigit/rules/*.js` | 存盘后 |

三种写法相同，也没有谁优先。改了自动重新载入，写错了就继续用上一版，并报出错在哪一行。

## 试和查

```sh
aigit agent rules                      # 有哪些规则，各在听什么，最近触发和出错的时间
aigit agent rules try push.js          # 拿最近的真实事件跑一遍，只说会做什么，不真做
aigit agent rules try push.js --from sample.jsonl
aigit agent rules off <名字>           # 在这台机器上停用一条
```

录下来的事件可以当测试样例：给一串事件，核对规则回了什么、做了什么。插件的规则因此不用装任何宿主就能测。

## 失控时

| 情况 | 怎么办 |
|---|---|
| 死循环 | 单次运行超过 1 秒就打断，等待的时间不算。2026-12-31 试过，设 50 毫秒时 51 毫秒停下 |
| 报错 | 这次当没意见，其他规则照常 |
| 连续出错 10 次 | 停用这条规则，在 `aigit agent status` 里报出来，改过文件后自动恢复 |
| 自己触发自己 | 由规则引起的事件带着 `cause`，同一条规则默认不再听，要听就写 `nested: true` |
| 不停地启动会话 | 每个仓库同时由规则启动的会话有上限，默认 4 个，超出的排队 |

每个来源各用一个独立的引擎，互相看不到变量，也不能改对方。所有脚本在底座之外的[单独进程](service.md#出问题时agent-照常干活)里运行，吃光内存或崩溃时只重起它，底座不受影响。
