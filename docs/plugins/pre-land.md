# 落地前被问：`pre-land`

一个改动要落地时，aigit 先在暂存的地方把它和当前主干合好（这叫候选），再问每个登记的程序放不放行。标准输入是一个 JSON：

```json
{"attempt":1,
 "base":"0f9cb57da70f7b56123afc09e82dda823b030c0d",
 "candidate":"113b64b76efd8b16b8f84c085110b4eada71c68e",
 "change":{"id":"479a3c5554d02e64ac5660cee5803b83","labels":{},"name":"demo","title":"a 的改动"},
 "entry":1,
 "main":"0f9cb57da70f7b56123afc09e82dda823b030c0d",
 "paths":["f.txt"],
 "stage":"land",
 "tree":"51b5483e430ff3cab50f89f10d48319345fcfbfb",
 "version":"37f919acbc33bea1c8e4b2a6189502e44e26b890"}
```

| 字段 | 意思 |
|---|---|
| `candidate` | 候选提交：放行之后主干就指向它。要跑测试，把它检出来跑 |
| `main` | 当前主干的提交 |
| `version`、`base` | 作者发的那一版，和它的基线 |
| `paths` | 这个改动涉及的文件 |
| `change` | 改动号、作者的名字、三段名字 `who`、标题、标签 |
| `who` | 这次候选的三段名字（`name`、`email`、`machine`、`machine_id`、`agent`，见 `docs/core/names.md`）；落地时同 `change.who`，撤回时是发起撤回的一方 |
| `entry` | 这次落地请求在队列里的号 |
| `attempt` | 第几次试（主干被别人抢先动了会重做候选再问） |
| `stage` | 落地前是 `land`，取消前是 `cancel` |
| `tree` | 候选的树 |
| `to`、`landings` | 只在把主干退回到某个提交时有：`to` 是要退到的提交，`landings` 是这次撤回的各次落地。这时请求不属于哪个改动：`change.id`、`version` 是空的，`labels` 是 `{}`，`base` 是请求时的主干，`who` 和 `change.who` 是发起退回的一方 |
| `reverts` | 平常是 `null`。这次是撤回一次落地时，是被撤回的那次落地在主干上的提交；`change`、`version` 是那次落地的改动和版本，`candidate` 是把它拿走之后的主干 |

回答三种之一：

- **放行**：退出码 0。
- **不放行**：退出码非 0，输出的文字作为原因退回作者，前面带上你的程序名。也可以在标准输出写 `{"decision":"deny","reason":"…"}`，原因就是 `reason`。
- **还要等**：在标准输出写 `{"decision":"pending","reason":"…"}`，退出码 0。这个请求停在一边，不挡后面的。等的那件事办完了，运行 `aigit queue retry <号>` 让它重问。

回答的 JSON 里还可以带：

- `paths`：这个回答说的是哪几个文件（文件名的列表）。不放行、还要等时记在请求的 `detail.paths` 和 `rejected`、`waiting` 事件里，接 agent 的插件可以把话只挂在这几个文件上。不是文件名的列表时按不放行。
- `ask_cancel: true`（只对还要等有用）：这个请求拿到别处去了，取消之前要先问你，见下面。

标准输出是带 `decision` 的 JSON 对象时，按 `decision` 算：只认 `allow`、`deny`、`pending` 三个值，别的值（拼错的、以后才有的、不是字符串的）一律按不放行，原因里写着它答了什么。答 `allow` 或 `pending` 却退出非 0，也按不放行，原因照“不放行”那样取输出的文字。

要知道的：

- 登记了几个程序时按配置里写的顺序一个一个问，前一个放行才问下一个。重问时从第一个重新问起，所以放行过的程序会被再问一次。
- 运行超过 `aigit.hookTimeout` 秒（默认 3600）算不放行。输出最多收 4 MB。
- 被问的时候 aigit 拿着队列的锁在等你。这时运行等结果的 `aigit land` 会被直接拒绝（错误码 `nested`）；`aigit land --no-wait` 可以。
- 运行的目录是数据目录；环境变量里有 `GIT_DIR`，所以 `git` 命令直接能用。
- 登记了名字却找不到程序：一律不放行。拿掉插件时记得把配置也拿掉。
- **区分环境/协议故障和正常拒绝。** 上述找不到程序、配置名字不合法、启动失败、超时、输出超限或 JSON 回答不符合协议导致的退回，队列记录与 `rejected` 事件里的 `reason` 仍为 `"hook"`，但在 `detail` 里额外带上 `"infra": true` 与 `"kind"`（`not_found`、`bad_config`、`spawn`、`timeout`、`flood`、`bad_answer` 之一）；取消询问（`cancel_refused`）遇到同类故障也在错误 `data` 里带这两个字段。hook 正常判定不放行（非零退出或 `{"decision":"deny"}`）不带 `infra`。下游插件（如 `aigit-agent`）可直接按 `detail.infra` 识别这类故障，不必匹配中文报错文案。

## 取消之前问拿着请求的插件

答还要等时带了 `ask_cancel: true` 的插件，这个请求停在一边等的时候，谁要取消它（`aigit queue cancel`，或者关掉它的改动），aigit 先问这个插件，别的插件不问：照样是 `aigit-<名字> pre-land`，标准输入是 `aigit queue --json` 里这条请求的样子，另加 `"stage":"cancel"`。回答和落地前一样：

- 放行：取消。
- 不放行：不取消，取消的人得到 `cancel_refused` 和你的原因（比如“服务器上已经在落了”）。
- 还要等：取消已经转出去、还没确认，取消的人得到 `cancel_pending`，请求照旧等着；确认了，你自己再运行一次 `aigit queue cancel <号>`，这次答放行。

这样“已取消”只在拿着请求的那一方确认了之后才说。只问说了 `ask_cancel` 的那一个，所以从不把请求带到别处的插件不用认这个 `stage`。插件已经从 `aigit.preLand` 撤掉了，就不再拿着什么，直接取消。

**幂等要求。** 同一条请求的 `stage: "cancel"` 可能被调用不止一次（例如 `cancel` / `close` 在插件返回后、内核写库前断流，按同一 `request_id` 重试时内核会再次询问；或者上次回答了 `pending` 后再次取消）。实现 `stage: "cancel"` 的插件必须保持幂等：对已经取消或正在收尾（`canceling` / `canceled`）的同一请求再次被问时应稳定放行，对已确认落地或合并在他机排队项的应稳定拒绝，不得因重复调用误操作其他版本或报错。
