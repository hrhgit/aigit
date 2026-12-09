# 落地前被问：`pre-land`

一个改动要落地时，aigit 先在暂存的地方把它和当前主干合好（这叫候选），再问每个登记的程序放不放行。标准输入是一个 JSON：

```json
{"attempt":1,
 "base":"0f9cb57da70f7b56123afc09e82dda823b030c0d",
 "candidate":"113b64b76efd8b16b8f84c085110b4eada71c68e",
 "change":{"id":"479a3c5554d02e64ac5660cee5803b83","labels":{},"name":"demo","title":"a 的改动"},
 "entry":1,
 "machine":"0123456789abcdef0123456789abcdef",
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
| `machine` | 这个中心的机器号（`land` 和 `cancel` 两个阶段都有） |
| `kind` | 请求种类：`land`、`revert` 或 `rollback` |
| `attempt` | 第几次试（主干被别人抢先动了会重做候选再问） |
| `stage` | 落地前是 `land`，取消前是 `cancel` |
| `tree` | 候选的树 |
| `to`、`landings` | 只在把主干退回到某个提交时有：`to` 是要退到的提交，`landings` 是这次撤回的各次落地。这时请求不属于哪个改动：`change.id`、`version` 是空的，`labels` 是 `{}`，`base` 是请求时的主干，`who` 和 `change.who` 是发起退回的一方 |
| `reverts` | 平常是 `null`。这次是撤回一次落地时，是被撤回的那次落地在主干上的提交；`change`、`version` 是那次落地的改动和版本，`candidate` 是把它拿走之后的主干 |

回答三种之一：

- **放行**：退出码 0。
- **不放行**：退出码非 0，输出的文字作为原因退回作者，前面带上你的程序名。也可以在标准输出写 `{"decision":"deny","reason":"…"}`，原因就是 `reason`。
- **还要等**：在标准输出写 `{"decision":"pending","reason":"…"}`，退出码 0。这个请求停在一边，不挡后面的。默认需人工或外部在办完后运行 `aigit queue retry <号>` 让它重问（`aigit land`/`revert` 退出码 2）。若回答里带上 `"auto": true`，表示插件自己会接着办并收尾（见下面）。

内核转述 `pre-land` 的拒绝或等待原因时会自动冠上插件名（`aigit-<名字>：` 或“已交给 `aigit-<名字>`，会自动收尾：…”），插件交给内核的 `reason` 或非零退出时的文字里不要再写插件自己的名字。

回答的 JSON 里还可以带：

- `paths`：这个回答说的是哪几个文件（文件名的列表）。不放行、还要等时记在请求的 `detail.paths` 和 `rejected`、`waiting` 事件里，接 agent 的插件可以把话只挂在这几个文件上。不是文件名的列表时按不放行。
- `infra: true`（只对不放行 `deny` 有用）：表示插件自己遇到了环境或协议故障（不是内容审查拒绝），内核照环境故障记入 `detail.infra: true`、`detail.kind: "infra"` 与 `hook_infra` 中心级警报（`stage: "cancel"` 时带在 `cancel_refused` 的 `data` 里）。
- `ask_cancel: true`（只对还要等有用）：这个请求拿到别处去了，取消或原位换版本之前要先问你，见下面。
- `auto: true`（只对还要等有用）：我会自己接着办，结果出来会收尾。记进请求的 `detail.auto` 和 `waiting` 事件。带 `auto: true` 时，`aigit land` / `aigit revert` 说“已交给 `<程序>`，会自动收尾”并返回退出码 0（不再提示 `aigit queue retry`）；`aigit queue wait` 遇到带 `auto: true` 的等待会接着等到终结或到时限。`aigit.landHere = false` 产生的等待记成 `by: "aigit.landHere"`（说明“本机设了不落地，要别处来落”），不带 `auto` 也不带 `ask_cancel`。

标准输出是带 `decision` 的 JSON 对象时，按 `decision` 算：只认 `allow`、`deny`、`pending` 三个值，别的值（拼错的、以后才有的、不是字符串的）一律按不放行，原因里写着它答了什么。答 `allow` 或 `pending` 却退出非 0，也按不放行，原因照“不放行”那样取输出的文字。

要知道的：

- 登记了几个程序时按配置里写的顺序一个一个问，前一个放行才问下一个。重问时从第一个重新问起，所以放行过的程序会被再问一次。
- 运行超过 `aigit.hookTimeout` 秒（默认 3600）算不放行。输出最多收 4 MB。
- 落地前（`stage: "land"`）与取消前（`stage: "cancel"`）各持有哪些锁、回调里再调 `aigit`（`land`/`revert`/`queue wait`、`status`/`publish` 等）何时成功或立刻报 `nested`，统一见 `../core/main-branch.md` 的“锁顺序”。
- 运行的目录是数据目录；环境变量里有 `GIT_DIR`，所以 `git` 命令直接能用。
- 登记了名字却找不到程序：一律不放行。拿掉插件时记得把配置也拿掉。
- **区分环境/协议故障和正常拒绝，并报中心级警报。** 上述找不到程序、配置名字不合法、启动失败、超时、输出超限、JSON 回答不符合协议，或插件在 `deny` 回答里显式带 `"infra": true` 导致的退回，队列记录与 `rejected` 事件里的 `reason` 仍为 `"hook"`，但在 `detail` 里额外带上 `"infra": true` 与 `"kind"`（`not_found`、`bad_config`、`spawn`、`timeout`、`flood`、`bad_answer`、`infra` 之一）；取消询问（`cancel_refused`）遇到同类故障也在错误 `data` 里带这两个字段。hook 正常判定不放行（非零退出或不带 `infra` 的 `{"decision":"deny"}`）不带 `infra`。每个仍在配置里的 `pre-land` 程序若最近一次回答是环境故障，会现算为一条中心级警报进入 `overdue::alarms` 和 `aigit status`（写明程序名、故障种类、首次故障时间 `first_seen`）；同一个程序下次正常回答（放行、正常不放行、还要等都算）或移出配置后警报立即撤掉。

## 拿着请求的规则与取消/换版询问

**一条规则、一张表。** 哪个插件对一条请求答过“还要等”并带 `ask_cancel: true`，内核在独立表 `queue_holders` 里记下它拿着这条请求；从那时起直到这条请求终结（`landed`、`rejected`、`canceled`、`noop`），或者这个插件自己后来的回答不再拿着（答放行、答还要等但不带 `ask_cancel`、或对取消询问答放行），它都算拿着这条请求。重问（`queue retry` / `aigit.reaskAfter`）、换版本、另一个插件的回答或 `aigit.landHere = false` 都不会抹掉它的持有记录；每个插件的新回答只更新它自己那一行。请求终结时在同一个写事务里清掉它的持有行。

**取消与关闭。** 谁要取消这条尚未开始落地的请求（`aigit queue cancel`，或关闭改动；无论此时处在 `waiting`、`queued` 还是 `asking`），aigit 先按表问拿着它的每个插件，别的插件不问：照样是 `aigit-<名字> pre-land`，标准输入是 `aigit queue --json` 里这条请求的样子，另加 `"stage":"cancel"` 和 `"machine"`（中心的机器号）。回答和落地前一样：

- 放行：解除该插件的持有，全部放行后取消。
- 不放行：不取消，取消的人得到 `cancel_refused` 和你的原因（比如“服务器上已经在落了”）。
- 还要等：取消已经转出去、还没确认，取消的人得到 `cancel_pending`，请求照旧不动；确认了，你自己再运行一次 `aigit queue cancel <号>`，这次答放行。

**原位换版本。** 同一个改动再次请求落地、命中队列里已有的未开始请求（`queued` / `waiting`）且有人拿着时，内核先按 `stage: "cancel"` 问拿着的插件旧版本能不能撤：

- 放行：解除持有并原位换成新版本。
- 不放行或还要等：不换版本，回答错误 `held`（`data` 里带 `by` 和原因）；`aigit land` 对 `held` 返回退出码 2，说明“上一版已交给 `<程序>`，等它有结果再落这一版”。

这样“已取消”和原位换版都只在拿着请求的那一方确认了之后才生效。只问拿着请求的插件，从不把请求带到别处的插件不用认 `stage: "cancel"`。插件已经从 `aigit.preLand` 撤掉了，就不再拿着什么，直接放行。

**幂等要求。** 同一条请求的 `stage: "cancel"` 可能被调用不止一次（例如 `cancel` / `close` 在插件返回后、内核写库前断流，按同一 `request_id` 重试时内核会再次询问；或者上次回答了 `pending` 后再次取消）。实现 `stage: "cancel"` 的插件必须保持幂等：对已经取消或本请求已单方撤回（`canceled` / `withdrawn`）的同一请求再次被问时应稳定放行（合并在他机排队项的只撤回本请求，留条目给别机继续落地，同样放行），对已在落地或已确认落地（`landing` / `landed`）的应稳定拒绝，不得因重复调用误操作其他版本或报错。
