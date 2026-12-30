# 任务卡（`aigit-card`）

**2026-12-30，任务卡格式 2。** 为什么做、哪些内容值得写、协作约定，见[任务卡设想](../ideas/task-card.md)。

agent 只做两件事：一件事开头写卡，结尾写结果。中间不要求它做任何协作的事，由程序从观察里补。

## 命令

让同一套任务要求反复生效，用 [自动派工规则](card-watch.md)。每次满足条件时开一张独立的卡，规则继续监听。

```
aigit card new --goal <目标> [--done-when <怎样算做完>] [--plan <打算>]
               [--bound <不能越过的边界>]…
               [--file <路径>]… [--alters <会改变的约定>]… [--test-change <已有测试：预期怎么变>]…
               [--after <卡号>]… [--follows <卡号>] [--replaces <旧卡号>]
               [--to <宿主> --model <模型> --effort <强度> [--speed standard|fast] [--on <机器>]]
aigit card new --append <派工卡号> --goal <下一项目标> [--plan <打算>] [--done-when <怎样算做完>] …
aigit card aliases
aigit card done [<卡号>] --result <结果> [--lesson <走不通的路>]… [--left <没做完或没验证的>]…
aigit card edit [<卡号>] [--also <另一张卡号>]… …  # 选项同 new，给了哪项换哪项
aigit card drop [<卡号>] [--result <原因>]
aigit card ls [--all | --related <卡号>] / show <卡号> [--recent [<条数>]] [--full] [--log]
aigit card say <卡号> --text <补充>
aigit card move <卡号> --on <机器> [--to <宿主>] [--model <模型>] [--effort <强度>]
aigit card stop [<卡号>] [--blocked <原因>]
aigit card continue <卡号> [--model <模型>] [--effort <强度>] [--speed standard|fast] [--say <补充>]
aigit card install / uninstall / status [--all-machines]
```

都有 `--json`。只有 `--goal` 和 `--result` 必填。各项写什么见[每一项写什么](#每一项写什么)，`aigit card new --help` 里也有。`--file` 是仓库相对路径，说不准的写目录，以 `/` 结尾。`--bound` 写做的时候不能越过的，比如“不推送”“不改内核”，一条写一个。`--after` 是要等的卡，`--follows` 是接着哪张已结束的卡做，`--replaces` 是接替哪张还没结束的卡。不写卡号就是本会话现在开着的那张。卡号是 8 位十六进制，可以只写开头几位，不唯一时报错并列出候选。

给同一个会话排下一件事，用 `aigit card new --append c81f --goal "补上刚才的回归测试"`。可以提前排，也可以做完再加。连续指定同一卡号时，按已看到的顺序接到队尾。新卡有自己的目标、步骤、边界和结果。用 `card show` 看新卡，`append` 是紧挨着的前一张卡，`waiting_for` 列出还在等的卡。可以再写 `--after` 加其他前置任务。

新开卡、请求开头的 `agent-turn-start` 和省略卡号的 `edit`、`done`、`stop`、`drop` 要在工作目录里运行，否则报 `not_a_worktree`。其他命令也能在公共 Git 目录（通常是 `.git`）里运行。在那里按卡号操作时，忽略环境里的 `AIGIT_AGENT`。

`aigit card ls --all --json` 附带 `revision`。加 `--summary` 省去各卡的 `requests`、`reply` 和 `turns_available`，仍保留从最后回复提取的结果。摘要与详情各用自己的版本号。反复查同一仓库的程序可以把上次的值传给 `--if-revision`。卡、会话记录、主干和有关改动都对得上时，返回 `unchanged: true`，程序继续使用上一次的 `cards`。仅有排队等无关事件时推进查询位置。有变化时返回所选列表和新的 `revision`。派工状态用 `aigit card status --json` 的 `sent`，直接读取本机保存的派工卡。

写了 `--to` 或用 `--model` 指定模型快捷词，就会派给别的 agent 做，见[派出去的卡](#派出去的卡)。

## 每一项写什么

| 选项 | 写什么 | 什么时候不写 |
|---|---|---|
| `--goal` | 要做成什么，只写一行。列表和提醒里只显示第一行 | 必填 |
| `--done-when` | 能核对的结果，包括要跑通哪些测试 | 目标本身说清了 |
| `--plan` | 步骤、背景、先读哪些文件。派给别人做时写在这里 | 小事 |
| `--bound` | 这件事特有的、不能越过的边界 | 项目说明（如 `AGENTS.md`）里已有的 |
| `--file` | 预计要改的文件 | 不改文件 |
| `--alters` | 别人照旧写就会出错的变化：接口、格式、数值含义 | 没有这种变化。“不改产品行为”不用写 |
| `--test-change` | 哪些已有测试的预期会变、要删或停用 | 没有。要跑的测试写进 `--done-when` |
| `--result` | 做成了什么、和原打算不同的地方 | 必填 |
| `--lesson` | 试过走不通的路和原因 | 没有 |
| `--left` | 还没做的，或做了但没验证的，比如“没编译”“没实测” | 都做完并验证过 |

- 目标有换行或超过 120 字时，`new` 和 `edit` 在 `note` 里提示把步骤挪到 `--plan`，卡照样写成。
- 写了 `--left` 的卡照常关闭，也照常放行等它的卡。列表上标出还剩几项，派出去的卡报信时一并带上。再写一次结果时，以最后一次的为准。
- `--replaces` 开新卡的同时把旧卡关成 `closed/replaced`，在 `replaced_by` 记下新卡号，旧卡原有的结果和停下的原因保留。旧卡还在跑就和放弃一样叫停。旧卡在别的机器上时，新卡先开好，关闭的请求转给执行机。旧卡已经结束时报 `closed`，不开新卡。同一会话直接开新卡替换旧卡时，也记 `replaced_by`。旧卡已写结果、只等落地时不替换，它保持 `active`，落地后照常关闭，这期间不写卡号的命令都指新卡。
- 没更新的机器不认得 `left` 和 `replaced_by`：由它写结果或转存时会丢掉这两项，请它接替旧卡时按放弃处理。

## 存什么

每张卡一个文件，`<公共 git 目录>/aigit/card/<卡号>.json`，整份原子替换。

写文件前后查是否已有开着的卡，先按会话或目录从 `card/current/` 找卡号，再读对应卡文件核对状态和归属。提示缺失、损坏或过期时，在原有写锁内重查本机卡，补回提示或按需开卡。删除提示后可以重建。

```json
{"format":2,"id":"c81f03aa","goal":"…","done_when":null,"plan":null,"bounds":["不改内核"],
 "files":["src/scan.rs"],"alters":["Input 不再带 state 字段"],"tests":[],"minutes":null,
 "after":[],"follows":null,
 "agent":"codex/01a2…","dir":"/w/a","main":"<提交号>","start":1798384000,
 "end":null,"state":"active","result":null,"lessons":[],"left":[],"replaced_by":null}
```

`minutes` 是旧卡上的预计分钟，命令行不再收，字段保留。

`state` 由下一步谁推动决定。暂停和关闭时同时记 `reason`。说明写在 `result`，程序只读固定取值判断。

| `state` | 谁推动 | `reason` |
|---|---|---|
| `waiting` 等待 | 条件到了程序自动开工，包括等前置卡、等派工和等自动重试 | 空 |
| `active` 正在做 | 做卡的 agent，已写结果还有改动待落地也算 | 空 |
| `paused` 暂停 | 人或其他 agent 决定是否继续 | `stopped` 被叫停、`blocked` 做不下去、`failed` 启动失败或续跑用尽 |
| `closed` 关闭 | 无需继续 | `done` 做完、`dropped` 放弃、`replaced` 同一会话开新卡替换了旧卡 |

- 做不下去用 `aigit card stop --blocked "缺少接口约定"`。所有暂停的卡和带 `wait` 的定时等待卡都能 `continue`（后者会清掉 `wait` 提前续做）。派出去的先回到 `waiting`，保留已有目录和会话。已完成的派工卡要原会话做下一件事，用 `new --append <卡号>`。只记录和旧卡的关联，用 `new --follows <卡号>`。
- `--after` 要求前置卡为 `closed/done`，而且历次换机和当前执行记录中的每份交付都在本机主干上生效。已核实无改动的卡完成后即可放行。缺交付记录、落地尚未同步或前置卡还在做时继续等。只要有一份交付被撤回或停放，后续卡就暂停为 `blocked`，结果写明卡号和原因。同一版本重新落地或停放被放回后，可以 `continue` 重新核对。也可用 `edit --after` 修改前置卡。`waiting_for` 由查询当场列出还在等的前置卡。
- 自己做的卡写了结果后，程序先核对目录是否还有没记下的文件差异，再看本卡的版本是否已落地。已经记在别的会话名下的独有改动不挡住收场。如果较新的同目录版本代为落地，程序核对本卡的改动在落地里是否保留。丢掉的改动须由本卡后来的落地补齐，程序会核对原版差异确实包含在补交中。目录删前已核对过，或目录已删且仍可从已落地记录确认交付时，可以正常结束。还没记齐或没落地时保持 `active`，下次查询、写卡或定时核对时再检查。派出去的由派工程序收场。
- 派出去的卡另有 `to`、`model`、`effort`、`on`、`by`、`by_dir`、`published`（发出时间）和 `log`。`start` 是首次开工时间。`order` 存指令时间 `at` 和补充的话 `say`。输出中的 `order.stopped` 由暂停状态计算。定时等待时另带可选字段 `wait`（`reason`、`check_at`、`since`），不升格式号。
- 进程是否在跑见 `aigit dispatch status`。发到别的机器的卡用 `confirmed` 表示对方是否已接到最新指令。`landed` 和 `live_landings` 列出当前执行端的落地和仍然生效的提交。`delivery` 给出全卡交付清单，每项有 `version` 和 `commit`。`[]` 表示已核实无改动，`null` 表示完整清单尚不可用。
- 换机时带过去的草稿要在接手后的落地中核对。接手后本卡落地的新版可以接替草稿里同一文件的旧内容。接手确认时记下接手目录的版本号，晚到的落地沿 Git 版本的接续关系核对。只把草稿写进接手目录时，交付清单仍为 `null`，后续卡继续等。
- **会话由观察得到。** 先看 `AIGIT_AGENT`。没有时问 [`aigit agent whoami`](agent/identity.md)，由宿主报出会话号，报不出就记 `null`。记 `null` 的卡按目录对，同一处还有会话对得上的卡时先归那张。
- 卡文件和跨机快照的 `format` 均为 2。旧格式报错并保留原文件。换版前先清点旧卡，由负责人安排旧卡和 received 里的旧快照归档，几台机器一起换版。旧快照留在原位会阻止同一来源的替换和注销。

## 算出来的，不另存

- **这张卡实际改了什么。** 同一会话、版本时间从开卡起，到写完结果后这个会话的下一次请求之前，改动都算它的。写结果常常早于这一轮的落地，所以不在写结果那一刻截止。没有会话标识的版本，同目录只有一张开着的卡（或写完结果后同一轮才落地的原卡）时归它，分不清时不归任何卡，不能算到已结束的旧卡。查询、收场和放行都用这一处结果。
- **没写结果的卡。** 被替换等未写结果的卡在查询时用请求记录里最后一次停下时说的话展示，标 `result_from: "reply"`。派出去的卡正常退出却没写结果时记为 `paused/blocked`，把最后一句话写进原因，不算完成也不放行后续卡。
- **没写卡时的自动兜底。** 登记了 `aigit-agent.onWrite.card = v1` 后，AI 写文件前（`BeforeTool`）或通过 shell 实际改完文件时（`AfterTool`），若当前会话还没有开着的卡，会自动生成并落盘一张 `auto: true` 的任务卡（目标取当前请求原话首行，没有原话时取修改路径，预计文件填本次路径），并在上下文里告知卡号和重合提醒；后续 `aigit card edit` 补充计划会转为正式手写卡。对于更早未走 hook 的遗留改动，查询时仍按请求临时兜底为自动卡。

## 写完卡当场告诉它

负责人 2026-12-27：需要时可以去读别人的信息，但要尽量减轻 AI 在这方面的负担。所以主动给的只有几行，详情按需查。

`new` 的回答里，有关的卡**一共最多 3 条**，每条一行：卡号、是谁、目标、为什么有关。没有就什么都不列。JSON 里是 `related`，每条带 `why`。按这个顺序挑：

| `why` | 哪些卡 |
|---|---|
| `files` | 别人开着的卡（含自动的），预计或实际的文件和这张重合。目录和它下面的文件算重合 |
| `alters` | 别人开着的卡写了 `alters` 或 `tests`，文件和这张在同一个模块目录（路径前两段） |
| `lesson` | 已结束的卡，动过同样的文件，留下了 `lessons` |

超出的，和别的模块里写了 `alters` 或 `tests` 的，只在末尾报一个数，附 `aigit card ls --related <卡号>`。JSON 用 `more` 给出这个数。自己会话的卡不算“别人”。只告知，不占位。

需要时自己查：

- `aigit card ls --related <卡号>`：有关的全部列出，包括别的模块会改约定的。
- `aigit card show <卡号>`：一次给全，不用再跑别的命令。卡上写的、实际改的文件、落地提交、用户的原话、最后停下时说的话都在。

`show` 的 JSON 在 `card` 里给出整张卡，`actual` 是文件，`landed` 是主干提交，`pending` 是还开着且最新版未落地的改动号。按时间列出 `requests`，每项有 `start`、`text`、`reply`，顶层 `reply` 是最后一次回复。请求记录不可用时 `turns_available` 为 `false`，缺少的原话或回复留空。自动卡的号码按会话、开始时间和该秒内的顺序算，基线取首次归入的版本。

按版本的 `who.agent` 和 `created` 对卡，时间精度为秒。起止都算在内，同秒换卡时优先归给新卡。目录取改动记录里的路径。首次从中心建立版本和落地索引，之后一次取开着的改动所在目录和新事件，按改动号批量补齐变化。查询过程中主干改写或几批回答的事件位置不同，就用同一份中心快照重建。会话按各自版本更新，文件差异按版本与基线复用。`card/cache/` 只存能从中心、Git 和会话记录重算的数据。卡文件出错时在标准错误和 JSON 的 `errors` 里列出文件，其他卡照常可用。

## 请求开头的一句话

`aigit-agent` 加一个通用的口子，别的插件也能用：

| Git 配置 | 值 | 意思 |
|---|---|---|
| `aigit-agent.turnStart.<名字>` | `v1` | 每次请求开头问一次 `aigit-<名字> agent-turn-start --json` |
| `aigit-agent.onWrite.<名字>` | `v1` | 写文件前（`phase: "before"`）或 shell 等未申报写路径的工具改完文件后（`phase: "after"`）问一次 `aigit-<名字> agent-on-write --json` |
| `aigit-agent.origin.<名字>` | `v1` | 送出主干并入的来源附注时，问一次 `aigit-<名字> agent-origin --json`，格式见[送话](agent/delivery.md#问插件这次落地在做什么) |

标准输入和标准输出各一个 JSON：

```json
{"protocol":1,"agent":"codex","session":"01a2…","dir":"/w/a","start":1798384000}
```

```json
{"ok":true,"protocol":1,"text":"…"}
```

- `text` 为 `null` 就什么都不说。有话就并进这次 hook 本来的回复。宿主在请求开头带不了话的，不问。
- 几家一起问，每家限时 1 秒，`text` 最多 1000 个字符，超过就截断并标明。没登记时不增加任何进程。
- 失败、超时、协议不对，只写标准错误，不影响记版本、送话和落地。
- 子 agent 的开始不算请求，不问。

`aigit-card` 在这里说：

- 没有开着的卡：“要改文件的话，动手前先写一张任务卡：`aigit card new --goal …`。只是问答不用写。”
- 有开着的卡：“当前任务卡 c81f：〈目标〉。接着做不用管它，换了一件事就写新卡，做完写一句结果：`aigit card done --result …`。”
- 上次请求开头以后，别人新开的、文件和当前卡重合的卡，附 1 张。

中途和请求结束时都不说话。

别人落地的文件第一次被读到或改到时，来源附注会写明那次落地属于哪张手写卡：卡号、目标首行和 `alters`。自动卡的目标只是当时的原话，不用它，附注照旧给提交标题。

## 派出去的卡

怎么用、怎么启动 agent，见[派工](dispatch.md)。这里只讲卡这一边和给派工插件的接口。

### 模型快捷词

`aigit card aliases` 列出当前可用的约定。加 `--json` 读取 `aliases`，每项有 `name`、`to`、`model` 和 `effort`。

```sh
aigit card new --goal "复核扫描结果" --model sol
aigit card new --goal "复核扫描结果" --model sol --effort xhigh
```

本仓库约定 `sol` 代表 Codex 的 `codex/gpt-6.2-sol`，默认强度 `high`。也可以临时指定强度。快捷词按原样匹配，写了 `--to` 时直接使用给出的模型名。发卡时仍按目标机器核对模型和强度。普通派卡和 `card watch new` 都在创建时保存完整配置，改约定只影响之后新建的卡和规则。

在仓库的 `.aigit/config` 中给 `[aigit-card]` 加一行 `modelAlias = sol codex codex/gpt-6.2-sol high`，落地后各机采用。每行依次写快捷词、宿主、完整模型名和默认强度，快捷词不能重复。也可以用 `aigit settings set aigit-card.modelAlias 'sol codex codex/gpt-6.2-sol high'`，一次给出要保留的全部约定，每条单独加引号。

- `new --to` 不会换掉发卡人现在开着的卡。排队、等前置、启动失败且核实没有改动的卡可以用 `edit` 改派。见[按卡号换配置](dispatch.md#按卡号换配置)。
- 本机排着的卡到达 `wait.check_at` 且所有 `--after` 前置条件满足后可以开工。已经开工、还没结束的卡也一起告诉，让派工插件发现中断了就接着做。到点后由定时核对（`aigit daemon` 每分钟调 `_tick`）、写卡和请求开头的检查通知派工。
- agent 运行 `done` 只写下结果，卡仍是 `active`。改动落到主干后由派工插件运行 `end`，这时才是 `closed/done`，等它的卡也才开工。
- 本机没有登记派工插件时，`new --to` 报 `no_dispatcher`，不留下没人管的卡。
- 派工通过 `AIGIT_CARD_ID` 和 `AIGIT_CARD_EXECUTION` 把卡号和执行号传给宿主。卡用它核对目录和会话。会话可在本轮第一次请求开头认上。

| Git 配置 | 值 | 意思 |
|---|---|---|
| `aigit-card.ready.<名字>` | `v1` | 写完卡、收到请求或多机刷新以后，有该做的就运行 `aigit-<名字> cards-ready --json` |

标准输入是 `{"protocol":1,"cards":["c81f03aa"],"stop":[]}`，每次给出全部该做的卡，可能重复，在做的由插件跳过。`stop` 是被叫停和刚放弃的，还在做的由插件停下，停住了再回答。插件起好后台进程就回答 `{"ok":true}`。没接下的写在标准错误和 `new` 回答的 `told` 里，卡继续排着，下次写卡时再告诉。

| 命令 | 做什么 |
|---|---|
| `aigit card dispatch-state <卡号>… --json` | 按输入卡号返回 `cards`，每项包含是否要开工或续做的 `wanted`、`dispatch_revision` 和本轮执行字段。查不到的卡单独报错。有待分配目录的卡时，`claimed` 一并给出本机尚未收场的派工目录 |
| `aigit card start <卡号> --dir <目录> [--log <文件>] [--expect <执行版本>] [--sync-dir]` | 认领后进入 `active`，写下新的执行号，并清掉上轮结果和 `wait`。从中断的 `active` 重新启动时必须带上查到的 `dispatch_revision`。首次分配目录时，带 `--expect` 会再次核对占用，`--sync-dir` 让复用的目录在交接前跟上主干 |
| `aigit card retry <卡号> --expect <执行版本> [--wait <原因码> --check-at <秒>]` | 回到 `waiting`，沿用目录、会话、模型和思考强度。到点前可以带上当前的 `dispatch_revision` 更新 `check_at`，同一原因保留 `since` |
| `aigit card end <卡号> --expect <执行版本> [--error <原因> \| --blocked <原因> \| --dropped <原因>]` | 收场为 `closed/done`。出错记 `paused/failed`，未写结果退出记 `paused/blocked`，修复被放弃记 `closed/dropped` |

`end` 和 `retry` 都用本轮查到的 `dispatch_revision` 写入。任务卡已经换机、换轮或收到新指令时会拒绝迟到的操作。

`wait.started_order_at` 记录开始这次等待时的指令号。更新下次检查时间或换机失败后恢复等候时沿用它。

宿主在工作目录调用 `aigit card launched --json` 上报本轮启动。标准输入是一行 JSON，可先报会话，再报告实际配置。失败时用 `error` 给出原因码，未知字段可省略。

```json
{"protocol":1,"host":"codex","session":"原会话号","model":"codex/gpt-6.2-sol","effort":"xhigh","speed":"standard","confirmed":true}
```

**指定别的机器时**，发卡和执行两端沿用同一个卡号，各写自己这边的记录。列表只显示一张，详情会带上实际会话、目录、改动、落地提交和执行机器。接单确认看 `confirmed`，实际程序运行情况看 `running`，未上报时为 `null`。跨机器的往返靠定时同步。

`card say` 先停下当前一步，再把话交给原会话。跨机用 `message send`，返回的 `delivery.message.id` 可用于查收件结果。换机接手依赖草稿同步传递已记版本，保留卡上全部内容，交接记录以结构化列表保存并在接手后从原机器快照移除，详见[派工](dispatch.md)。

## 登记

`install` 登记 `aigit.status`、`aigit-agent.turnStart.card`、`aigit-agent.onWrite.card` 和 `aigit-agent.origin.card`，以及下文的两项多机配置。`uninstall` 撤掉登记，卡的文件留着。`status` 报开着、暂停和排着几张。JSON 里的 `overdue` 保留，总是空的。

不装 `aigit-agent` 时命令照常能用，只是没有开头那句话，会话要靠 `AIGIT_AGENT`。

## 第二步：跨机器和网页

### 卡怎么过机器

走现成的[事实同步](../multi/protocol.md)，需要多机启用现状单（`--drafts` 或 `--no-drafts`）。`install` 多登记两项，没装多机时它们不起作用。主干上有 `.aigit/config` 时由仓库定，`install` 不写它们，见[统一设置](settings.md)：

| Git 配置 | 值 |
|---|---|
| `aigit-multi.fact.card` | `v1:both` |
| `aigit-multi.factRefresh.card` | `60` |

- **发。** `aigit card multi-facts --json` 答 `refresh`：把本机要发的卡写成一个 blob，引用是 `refs/aigit/facts/card`。本机每发一份不同内容就递增 `revision`。内容没变就不动引用。`new`、`edit`、`done`、`drop` 写完卡也更新一次，别的机器不用等满一分钟。更新失败只写标准错误，卡照样写成。
- **收。** 答 `receive`：把每个来源的 blob 存成 `<AIGIT_DIR>/card/received/<机器号>.json`，拒收缺少序号或序号回退的快照。缺席的来源保留最后一份快照供核对执行去向，隐藏它的普通卡和待处理请求，派工卡标记执行机事实暂缺。某一家读不懂时在 `result.peer_errors` 报出机器号和原因，留着它上一份，别家照收。同步继续收尾，`aigit multi status` 报 `peer_error`，收到可用的新快照后撤掉警报。
- **只发自己机器的卡，不转发收来的。** 同一卡号由各端各自上报本地记录。额外请求和答复放在 `relay` 里。

```json
{"format":2,"revision":1,"cards":[{"id":"c81f03aa","goal":"…","files":[],"actual":[],"landed":[],"last":1798384600,"…":"…"}]}
```

未关闭的卡、派工卡、仍被依赖的卡以及最近 14 天的其他卡都参加同步。每张带上 `actual`、`landed`、`pending`、`result`、`result_from`、`auto`、`last`，有定时等待时带上可选的 `wait`。完成结果可连同 `delivery` 转述。收到的快照缺清单时，需等执行端的完整记录。本机按收到的清单逐份核对自己的主干。普通卡摘要中单段文字最多 1000 字，文件摘要列前 100 个，另记 `actual_total`。派工目标和结果保留全文。`card show`、`card ls` 和网页上的派工卡均显示等待原因与到点时间。

`show --full` 取原话、回复和完整改动列表，`--log` 取派工日志 `log_text`，`--recent` 取会话近况。跨机读取优先使用已同步的会话近况。需要执行机提供详情时，第一次查询登记请求并返回 `details_pending: true`，同步后用原命令读取。执行机读不到时会返回 `details_error`。

### 收到以后

- `ls --all`、`ls --related`、`show`、`new` 当场给的几条，都把别的机器的卡算进来。JSON 每张卡多一个 `machine`，本机的是 `null`。给人看的一行末尾写“在 〈机器号前 8 位〉 上”。
- 别的机器的卡永远算“别人”，目录和会话碰巧同名也不算自己的。按卡号做 `edit`、`done`、`drop`、`stop`、`continue` 或 `move` 时，普通卡发给开卡机，派工卡发给当前执行机。只有那台机器改卡，其他机器跟随显示。
- 对方离线时先把请求留在本机，等同步后处理。命令显示“尚未生效”，JSON 给出 `request` 和 `pending: true`。用 `show <卡号>` 看 `operations` 中对应的答复。执行机核对卡的版本、执行轮次和停续指令。内容已变时返回 `changed`，重新查看后再决定。已答复的请求从双方快照清理，重复送达的成功请求沿用原答复。
- `edit <卡号> --also <卡号> --also <卡号> --goal …` 一次发出同一份修改。每张卡分别核对，JSON 的 `operations` 逐张列出结果。每批只发布一份快照。
- 请求开头那句话也看别的机器新开的重合卡，仍然最多附 1 张。收来的卡已经带着实际文件，不用再比较版本。

**很久没动的卡不算相关。** 每张卡算一个 `last`：它名下的请求和版本里最晚的时间，都没有就用开卡时间。开着但 24 小时没动过的，`related` 和请求开头不提，`ls` 仍列出。本机和别的机器同一条规则，这样关了机的机器和丢下不做的事不会一直占着提示。

### 网页

`aigit-web` 问 `aigit card ls --all --summary --json`，没装 `aigit-card` 就没有卡，不算出错。`aigit-site` 从每张现状单的 `fact-card` 读，只取那台机器自己的。两边都交给 `aigit-web-kit` 整理，`/api/work` 的每个会话多一个 `cards`，只放手写的卡，按开始时间排。两边都按事实摘要的文字和文件上限展示。对不上会话的卡按机器和目录找会话，找不到就不显示。

页面只加三处，不加新页：

1. **会话的名字**先用最近一张卡的目标，没有卡再用标题，再用第一句原话。
2. **点开一次请求**，如果有卡盖着那段时间，显示这张卡：目标、怎样算做完、状态、结果、走不通的路、预计要改的文件，和预计之外也改了的文件。实际改的全部文件在下面的落地里，不重复列。没有原话时，标题用卡的目标。盖着的有几张时取开始得最晚的。
3. **搜索**能搜到卡的目标、结果和文件。

### 顺手修

请求没有结束时间（被打断、没看到结束）时，现在会算进之后的每一张卡。改成：还在进行或等后台的才算没有结束，别的算到同一会话的下一次请求开始为止。`last_seen` 是整个会话最近的动静，不是这次请求的，只当上限用。页面画请求长短时同一条规则。

### 要测的

11. 两台机器各写一张卡，各同步一次，互相 `ls --all` 看得到，`machine` 对。甲改了结果再同步，乙看到新的。甲注销后乙这边消失。
12. 别的机器开着的卡和我要改的文件重合，写卡和请求开头都会提到，且一共不超过原来的条数。24 小时没动的不提。
13. 内容没变时，`refresh` 前后引用是同一个对象号。没装多机时，写卡照常，不报错。
14. 来源 blob 损坏或格式不认识：报出是哪台，留着上一份，别家照收。
15. 在另一台机器上改卡、写结果或放弃，执行机按本机规则处理。排队和暂停时写结果被拒绝。离线时保留请求，重连后核对最新内容，重复送达只生效一次。
16. `/api/work` 里卡挂在对的会话上，`aigit-web` 和 `aigit-site` 对同一份数据给出一样的 `cards`。没装 `aigit-card`、没有 `fact-card` 时照常，`cards` 是空的。
17. 被打断的老请求不会算进后来的卡。

## 以后再做

- 冲突说明里附上对方的卡，`aigit line try` 改用卡。
- 按以往实际用时校准，等的卡落地时通知，测试红了对上改预期的卡。
- 到时间强制中断。

## 要测的

1. 写卡、改卡、写结果，再读回来一致。只写目标也行。
2. 甲开着的卡要改 `src/a.rs`，乙写卡预计改 `src/`，乙当场看到甲，甲什么都不收到。
3. 甲没写卡但已经改了 `src/a.rs`，乙写卡时看到一张自动的卡，目标是甲的原话。
4. 甲写了 `alters`，在同一模块但文件不重合，乙写卡时看得到。在别的模块时只算进末尾的数，`ls --related` 能列出。有关的超过 3 张时只列 3 张。
5. 卡上写了一个文件，实际动了两个并落地一次，`show` 列出实际的两个文件和那次落地。
6. 同一会话开新卡，没写结果的旧卡变成 `closed/replaced`，用最后说的话顶上。写过结果的留着等落地。
7. 请求开头：没卡、有卡、有新的相关卡三种话。插件超时、出错、协议不对时，hook 照常回复和记版本。没登记时不起进程。
8. 宿主带不了话、子 agent 开始时，不问插件。
9. 两个会话同时写卡，两张都在。卡文件损坏或格式不认识，照实报出，别的卡照常。
10. 装上、拿掉都能重跑，拿掉后卡还在。
