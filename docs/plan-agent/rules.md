# 用脚本挂自己的规则

一条规则就是“出现什么情况，就做什么”。写一个脚本文件就行，不用做插件，也不用编译。

## 长什么样

```js
// .aigit/rules/push.js  改过代码，没再跑测试就不让推送
on("tool_end", { path: "src/**" }, e => state.set("untested", true))
on("tool_end", { command: "cargo test", ok: true }, e => state.set("untested", false))
on("tool_ask", { command: "git push" }, e => {
  if (state.get("untested")) return deny("改完代码还没跑过测试，先跑 cargo test。")
})
```

```js
// .aigit/rules/api.js  改了接口，让另一个会话去更新文档
on("tool_end", { path: "api/**" }, e => state.set("api", true))
on("turn_end", {}, e => {
  if (!state.take("api")) return
  run("aigit", "card", "new", "--goal", "按最新接口更新文档", "--to", "codex")
})
```

```js
// .aigit/rules/flaky.js  同一个测试命令连续失败三次，提醒换个思路
on("tool_end", { command: "cargo test" }, e => {
  const n = e.tool.ok ? 0 : (state.get("fail") ?? 0) + 1
  state.set("fail", n)
  if (n === 3) return text("已经连续失败三次。先把原因写清楚，再改代码。")
})
```

第二个参数就是[登记里的条件](interface.md#登记)。`e` 就是[插件收到的那份 JSON](interface.md#插件收到什么)。

## 脚本能用什么

| 函数 | 做什么 |
|---|---|
| `text`、`deny`、`rewrite` | 当场附话、拦下、改写命令 |
| `tell`、`queue`、`steer` | 给某个会话留话、排到下一轮、插话 |
| `run(程序, 参数…)` | 运行任何命令，包括 `aigit card new`、`aigit land` |
| `state.get`、`set`、`take` | 记住几个值，按会话分开。`state.repo` 是整个仓库共用的 |

前两行就是底座已有的能力，脚本没有额外的权限。

## 为什么是单独的插件

判断标准还是那一句：不经过宿主能做到的，就不放底座。运行脚本用底座接口就能做，所以放在 `aigit-rules` 里。底座只多了“按命令和路径比对”。

- `aigit-rules` 把各脚本的条件登记给底座，没有规则对得上时不启动。
- 它和 `aigit-flow`、任务卡地位相同，合并回答的规则也相同，没有谁优先。
- 脚本不够用时，用任何语言写一个 `aigit-<名字>` 程序，登记同样的条件即可。

脚本用 JS，引擎嵌在 `aigit-rules` 里，和[各家 hook 脚本](move.md#和-hook-脚本的关系)用同一个。2026-12-31 在 2 核 Linux 上试写，启动、读脚本并处理一次事件的中位数是 3.6 毫秒，用户机器上不需要装 Node。

## 放哪，怎么生效

| 位置 | 给谁用 |
|---|---|
| `.aigit/rules/*.js` | 整个仓库，随代码提交 |
| `.git/aigit/rules/*.js` | 只有这台机器 |

共用的规则以主干上的内容为准，落到主干就生效，不看各工作目录里改到一半的版本。

```sh
aigit rules ls                       # 有哪些规则，各在等什么，最近触发和出错的时间
aigit rules try push.js --last 50    # 拿最近 50 次事件试跑，只看会做什么，不真做
aigit rules off push                 # 在这台机器上停用一条
```

`try` 要有可重放的事件，由 `aigit-rules` 只留最近一段事件，不留命令输出。

## 出错和失控

| 情况 | 怎么办 |
|---|---|
| 脚本报错或超时 | 这条规则当没回答，其他规则照常，记进 `aigit logs rules` |
| 语法错误 | 只停用这个文件，`aigit rules ls` 和 `aigit status` 报出是哪一行 |
| 规则触发自己，例如启动的会话又触发同一条 | `aigit-rules` 启动的会话和命令带上来源，同一条规则默认不再对它们触发，要触发时在条件里写 `nested: true` |
| 一条规则拦得太多 | 理由里带上规则名，agent 和人都知道是哪条，可以当场停用 |

同仓库的人和机器默认互信，所以共用规则落到主干后直接生效，不另做审批。

## 不做的

- **不做图形化编排，也不另设配置语法。** 只有脚本这一种写法。
- **不把 `aigit-flow` 改写成脚本。** 落地要处理的先后太多，留在编译好的插件里，用测试保证。
- **不当安全防线。** 原因见[命令怎么比对](interface.md#命令怎么比对)。
