# 落地前被问：`pre-land`

一个改动要落地时，内核先把候选做好，命令行后台程序（`aigit queue run`）再依次问每个还没有结论的检查程序，并把它们的回答经 `{"op":"verdict",…}` 写回内核。内核自己不起外部程序；外面的检查程序也可以不经 `pre-land`，直接发 `verdict` 请求对某个版本或候选写结论。

传给 `pre-land` 程序的标准输入是一个 JSON：

```json
{"attempt":1,
 "base":"0f9cb57da70f7b56123afc09e82dda823b030c0d",
 "candidate":"113b64b76efd8b16b8f84c085110b4eada71c68e",
 "change":{"id":"479a3c5554d02e64ac5660cee5803b83","labels":{},"name":"demo","title":"a 的改动"},
 "entry":1,
 "kind":"land",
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
| `main` | 做这个候选时的主干提交 |
| `version`、`base` | 作者发的那一版，和它的基线 |
| `paths` | 这个改动涉及的文件 |
| `change` | 改动号、作者的名字、三段名字 `who`、标题、标签 |
| `who` | 这次候选的三段名字（`name`、`email`、`machine`、`machine_id`、`agent`，见 `docs/core/names.md`）；落地时同 `change.who`，撤回时是发起撤回的一方 |
| `entry` | 这条想落在队列里的号 |
| `machine` | 这个中心的机器号 |
| `kind` | 请求种类：`land`、`revert` 或 `rollback` |
| `attempt` | 这条想落做过几次候选（主干变动重做候选才加一，重问不加） |
| `stage` | 固定为 `"land"` |
| `tree` | 候选的树 |
| `to`、`landings` | 只在把主干退回到某个提交时有：`to` 是要退到的提交，`landings` 是这次撤回的各次落地。这时请求不属于哪个改动：`change.id`、`version` 是空的，`labels` 是 `{}`，`base` 是请求时的主干，`who` 和 `change.who` 是发起退回的一方 |
| `reverts` | 平常是 `null`。这次是撤回一次落地时，是被撤回的那次落地在主干上的提交；`change`、`version` 是那次落地的改动和版本，`candidate` 是把它拿走之后的主干 |

回答三种之一（由后台程序转成 `verdict` 的 `pass`、`fail`、`pending`）：

- **放行**：退出码 0（或 `{"decision":"allow"}`）。
- **不放行**：退出码非 0，输出的文字作为原因退回作者，前面带上你的程序名；也可以在标准输出写 `{"decision":"deny","reason":"…"}`。
- **还要等**：在标准输出写 `{"decision":"pending","reason":"…"}`，退出码 0。这条想落继续留着，不挡后面的。办完后运行 `aigit queue retry <号>` 或直接发 `verdict` 覆盖结论（不带 `auto: true` 时 `aigit land`/`revert` 退出码 2）。

转述 `pre-land` 的拒绝或等待原因时会自动冠上插件名（`aigit-<名字>：` 或“已交给 `aigit-<名字>`，会自动收尾：…”），插件交给 aigit 的 `reason` 或非零退出文字里不要再写自己的名字。

回答的 JSON 里还可以带：

- `about`：`"candidate"`（默认）或 `"version"`。写 `"version"` 时，后台程序把结论记在版本提交（`version`）上而非候选提交上：之后主干前进、候选重做时，这个检查的放行或拒绝仍然算数，不必重问（只看版本本身、不依赖主干合并结果的检查用它）。对 `revert`/`rollback` 忽略 `"version"`、仍记在候选上。
- `paths`：这个回答说的是哪几个文件（文件名的列表）。不放行、还要等时记在请求的 `detail.paths` 和 `rejected`、`waiting` 事件里，接 agent 的插件可以把话只挂在这几个文件上。不是文件名的列表时按不放行。
- `infra: true`（只对不放行 `deny` 有用）：表示插件自己遇到了环境或协议故障（不是内容审查拒绝），记入 `detail.infra: true`、`detail.kind: "infra"` 与 `hook_infra` 中心级警报。
- `auto: true`（只对还要等有用）：我会自己接着办，结果出来会收尾。记进请求的 `detail.auto` 和 `waiting` 事件。带 `auto: true` 时，`aigit land` / `aigit revert` 说“已交给 `<程序>`，会自动收尾”并返回退出码 0（不再提示 `aigit queue retry`）；`aigit queue wait` 遇到带 `auto: true` 的等待会接着等到终结或到时限。

标准输出是带 `decision` 的 JSON 对象时，按 `decision` 算：只认 `allow`、`deny`、`pending` 三个值，别的值一律按不放行，原因里写着它答了什么。答 `allow` 或 `pending` 却退出非 0，也按不放行，原因照“不放行”取输出的文字。

要知道的：

- 登记了几个程序时按配置顺序一个一个问（`hooks/pre-land` 最先），前一个放行才问下一个。重问（`aigit.reaskAfter`）和 `aigit queue retry` 只重问说了 `pending` 的程序；别的程序对同一个候选或版本说过的放行还算数、不重问。
- 运行超过 `aigit.hookTimeout` 秒（默认 3600）算不放行。输出最多收 4 MB。
- 后台程序调 `pre-land` 时不拿内核锁，但经 `AIGIT_LOCKS` 导出自己的 `runner.lock`：在回调里跑会等结果的 `land`/`revert`/`queue wait` 立刻报 `nested`，带 `--no-wait` 的、只读命令与 `verdict` 照常运行（详见 `../core/main-branch.md` 的“锁顺序”）。
- 运行的目录是数据目录；环境变量里有 `GIT_DIR`，所以 `git` 命令直接能用。
- 登记了名字却找不到程序：一律不放行。拿掉插件时记得把配置也拿掉。
- **区分环境/协议故障和正常拒绝，并报中心级警报。** 找不到程序、配置名字不合法、启动失败、超时、输出超限、JSON 回答不合协议，或插件在 `deny` 回答里带 `"infra": true` 导致的退回，队列记录与 `rejected` 事件里的 `reason` 仍为 `"hook"`，但在 `detail` 里额外带上 `"infra": true` 与 `"kind"`（`not_found`、`bad_config`、`spawn`、`timeout`、`flood`、`bad_answer`、`infra` 之一）。每个仍在配置里的 `pre-land` 程序若最近一次回答是环境故障，会现算为一条中心级警报进入 `aigit status`（`alarm: "hook_infra"`，写明程序名、故障种类、首次故障时间 `first_seen`）；下次正常回答或移出配置后警报立即撤掉。
