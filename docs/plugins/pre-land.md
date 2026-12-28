# 落地前被问：`pre-land`

一个改动要落地时，内核先把候选做好，排队的后台程序（`aigit queue run`）再依次问每个还没有结论的检查程序（`hooks/pre-land` 和 `aigit.preLand` 登记的插件），并把它们的回答经 `{"protocol":2,"op":"verdict",…}` 写成结论交给内核。内核自己不起外部程序；外面的检查程序也可以不经 `pre-land`，直接发 `verdict` 请求对某个版本或候选写结论。

传给检查程序的标准输入是一个 JSON：

```json
{"attempt":1,
 "base":"0f9cb57da70f7b56123afc09e82dda823b030c0d",
 "candidate":"113b64b76efd8b16b8f84c085110b4eada71c68e",
 "change":{"id":"479a3c5554d02e64ac5660cee5803b83","labels":{},"name":"demo","title":"a 的改动","who":{"agent":null,"email":"a@example.com","machine":"dev","machine_id":"0123456789abcdef0123456789abcdef","name":"demo"}},
 "entry":1,
 "kind":"land",
 "machine":"0123456789abcdef0123456789abcdef",
 "main":"0f9cb57da70f7b56123afc09e82dda823b030c0d",
 "paths":["f.txt"],
 "reverts":null,
 "stage":"land",
 "tree":"51b5483e430ff3cab50f89f10d48319345fcfbfb",
 "version":"37f919acbc33bea1c8e4b2a6189502e44e26b890",
 "who":{"agent":null,"email":"a@example.com","machine":"dev","machine_id":"0123456789abcdef0123456789abcdef","name":"demo"}}
```

| 字段 | 意思 |
|---|---|
| `candidate` | 候选提交：放行之后主干就指向它。要跑测试，把它检出来跑 |
| `main` | 做这个候选时的主干提交 |
| `version`、`base` | 作者发的那一版，和它的基线 |
| `paths` | 这个改动涉及的文件 |
| `change` | 改动号、作者的名字、三段名字 `who`、标题、标签 |
| `who` | 这次候选的三段名字（`name`、`email`、`machine`、`machine_id`、`agent`，见 `../core/names.md`）；落地时同 `change.who`，撤回或退回到某个提交时是发起的一方 |
| `entry` | 这条条目在队列里的号 |
| `machine` | 这个中心的机器号 |
| `kind` | 条目种类：`land`、`revert` 或 `rollback` |
| `attempt` | 这条条目做过几次候选（主干、版本或合并规则变化导致重做候选时加一，沿用原候选或重问不加） |
| `stage` | 固定为 `"land"` |
| `tree` | 候选的树 |
| `to`、`landings` | 只在退回到某个提交（`rollback`）时有：`to` 是要退到的提交，`landings` 是这次撤回的各次落地。这时条目不属于哪个改动：`change.id`、`version` 是空的，`labels` 是 `{}`，`base` 是入队时的主干（`upto`），`who` 和 `change.who` 是发起退回的一方 |
| `reverts` | 平常是 `null`。撤回一次落地（`revert`）时，是被撤回的那次落地在主干上的提交；`change`、`version` 是那次落地的改动和版本，`candidate` 是把它拿走之后的主干 |

## 回答怎么变成结论

检查程序的标准输出和退出码是**回答**（`allow` / `deny` / `pending` 加 `reason`），排队的后台程序按下面这张表转成 `op: "verdict"` 里的**结论**（`pass` / `fail` / `pending` 加 `message`）：

| 回答 | 怎么给 | 转成的结论（`verdict`） |
|---|---|---|
| **放行** | 退出码 0（非 JSON 或 `{"decision":"allow"}`） | `decision: "pass"`（不带 `message`） |
| **不放行** | 退出码非 0（126、127 除外，取标准错误与标准输出尾部最多 4000 字节作原因），或标准输出 `{"decision":"deny","reason":"…"}` | `decision: "fail"`、`message` 为原因（插件名自动冠在前面），带可选 `paths`、`infra` |
| **没检查成** | 找不到程序、配置名字不合法、启动失败、退出码 126 或 127、被信号打断、超时、输出超限、JSON 回答不合协议 | `decision: "pass"`，`message` 为原因，`infra` 为故障种类，并报 `hook_infra` 警报 |
| **还要等** | 退出码 0 且标准输出 `{"decision":"pending","reason":"…"}` | `decision: "pending"`、`message` 为原因（插件名自动冠在前面），带可选 `paths`、`auto` |

- 转述插件的拒绝或等待原因时，排队的后台程序自动冠上插件名（`aigit-<名字>：`）；插件交给 aigit 的 `reason` 或非零退出文字里不要再写自己的名字。`hooks/pre-land` 不再冠名。
- 还在等时条目继续排着、不挡后面的；办完后运行 `aigit queue retry <号>` 或直接发 `verdict` 覆盖结论（不带 `auto: true` 时 `aigit land`/`revert` 退出码 2）。
- 回答的 JSON 里还可以带：
  - `about`：`"candidate"`（默认）或 `"version"`。写 `"version"` 时，排队的后台程序把结论记在版本提交（`version`）上而非候选提交上：之后主干前进、候选重做时，这个检查程序的放行或拒绝仍然算数，不必重问（只看版本本身、不依赖主干合并结果的检查用它）。对 `revert`/`rollback` 忽略 `"version"`、仍记在候选上。
  - `paths`：这个回答说的是哪几个文件（文件名的列表）。不放行、还要等时记在条目的 `detail.paths` 和 `rejected`、`waiting` 事件里，接 agent 的插件可以把话只挂在这几个文件上。不是文件名的列表时算没检查成（`bad_answer`），除非 `decision` 是 `deny`。
  - `infra: true`（只对 `deny` 有用）：表示检查程序自己遇到了环境或协议故障（不是内容审查拒绝），但它仍要拦住这次落地。转成 `verdict.infra: "infra"`，记入 `detail.infra: true`、`detail.kind: "infra"` 与 `hook_infra` 中心级警报。
  - `auto: true`（只对 `pending` 有用）：表示检查程序会自己接着办、结果出来会收尾。记进条目的 `detail.auto` 和 `waiting` 事件。带 `auto: true` 时，`aigit land` / `aigit revert` 说“已交给 `<程序>`，会自动收尾”并返回退出码 0（不再提示 `aigit queue retry`）；`aigit queue wait` 遇到带 `auto: true` 的等待会接着等到终结或到时限。
- 标准输出是带 `decision` 的 JSON 对象时，按 `decision` 算：只认 `allow`、`deny`、`pending` 三个值，别的值、非法 `about` 或答 `allow`/`pending` 却退出非 0，都算没检查成（`bad_answer`）。明确答了 `deny` 的，别的字段写错了也仍然不放行。

## 规则与故障

检查以收到的候选提交或版本提交为准。即使主干没有前进，改合并规则也会使候选失效。回话时只认原提交，原候选已被替换或结束时，迟到的放行、拒绝和等待均不能控制新候选。只改了无关规则且提交材料没变时，保留候选和已有结论。

- **检查程序标识（`by`）**：在所有 JSON（队列的 `checks`、`detail`、`waiting`/`rejected` 事件、`queue_alarms`、`hook_infra`）里，`hooks/pre-land` 的 `by` 都是 `"pre-land"`，登记的插件的 `by` 是插件名（如 `"bigfile"`）。
- 登记了几个检查程序时按配置顺序一个一个问（`hooks/pre-land` 最先），前一个放行才问下一个。重问（`aigit.reaskAfter`）和 `aigit queue retry` 只撤/重问说了 `pending` 的检查程序（`queue retry` 只撤每条 `pending` 结论各自所指对象上的 `pending`，不动同一检查程序在另一对象上或别的检查程序已有的 `pass`/`fail`）。
- 运行超过 `aigit.hookTimeout` 秒（默认 3600）算没检查成。输出最多收 4 MB。
- 排队的后台程序调检查程序时不拿内核锁。独立条目并发派发，同一条目从重读队列到写回结论由条目锁串行保护；经 `AIGIT_LOCKS` 导出该检查的重入标记，所以在回调里运行会等结果的 `land`/`revert`/`queue wait` 立即报 `nested`，带 `--no-wait` 的、只读命令与 `verdict` 照常运行（详见 `../core/main-branch.md` 的“锁顺序”）。
- 运行的目录是数据目录；环境变量里有 `GIT_DIR`，所以 `git` 命令直接能用。
- **只有明确说了不放行才拦，检查程序自己坏了就放行并报警。** 不然检查坏着时谁也落不了地，连修它的那次改动也落不了。坏着的时候改动没经它检查就进了主干，靠主干测试和撤回兜底。
- 126、127 是 shell 表示“不能执行”和“命令找不到”的退出码，脚本里缺了工具也是这样退出。`git bisect run` 同样把它们当成脚本坏了。
- `aigit settings` 改归仓库的设置时，先对自己那一版写好 `pass`，不问检查程序。写错的检查因此总能关掉。见[统一设置](../plus/settings.md)。
- **故障看得见。** 故障种类是 `not_found`、`bad_config`、`spawn`、`crash`（126、127 或被信号打断）、`timeout`、`flood`、`bad_answer`、`infra`（回答里自己写的）之一，记在条目的 `checks[].infra`。拦住了的（答 `deny`）另在 `detail` 和 `rejected` 事件里带 `"infra": true` 与 `"kind"`，`reason` 仍为 `"hook"`。
- **警报一直挂到它好了为止。** 每个仍在配置里的检查程序，最近一次是故障就有一条中心级警报（`alarm: "hook_infra"`，写明 `program`、`by`、`kind`、`first_seen`，`passed` 表示那次放行了没有）。`aigit status` 的 `queue_alarms`、`aigit queue ls` 的 `alarms`（另带现成的一句 `text`）和网页的“报警”里都有，`aigit land` 当场也会说这次没检查。下次正常回答或移出配置后撤掉。
