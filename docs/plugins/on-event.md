# 有事件时被告诉：`on-event`

aigit 把发生的每件事记成一个事件，按序号排好。登记之后，新的事件会交给你。标准输入一行一个事件：

```json
{"change":"3c8a137cdc99d2845caafb79e62e3d2f","data":{"name":"demo","title":"b 的改动"},"kind":"opened","seq":3,"time":1796558845}
{"change":"3c8a137cdc99d2845caafb79e62e3d2f","data":{"base":"0f9cb57d…","seq":1,"tree":"c3434a30…","version":"e28fa2de…"},"kind":"version","seq":4,"time":1796558845}
{"change":"3c8a137cdc99d2845caafb79e62e3d2f","data":{"paths":["f.txt"],"with":"479a3c5554d02e64ac5660cee5803b83"},"kind":"conflict_found","seq":5,"time":1796558845}
{"change":"479a3c5554d02e64ac5660cee5803b83","data":{"paths":["f.txt"],"with":"3c8a137cdc99d2845caafb79e62e3d2f"},"kind":"conflict_found","seq":6,"time":1796558845}
```

（例子里的提交号截短了，实际是完整的。）每个事件有序号 `seq`、时间 `time`、种类 `kind`、是哪个改动的 `change`（和改动无关的是 `null`），其余在 `data` 里。凡是带改动号的地方都带有 `who`（三段名字，见 `docs/core/names.md`）；两个改动冲突的事件另带对方的 `with_who`。`aigit status --json` 的冲突（`status.conflicts`）里对方的名字原来叫 `who`，现在也叫 `with_who`，两个是同一个，用哪个都行。

| `kind` | 什么时候 | `data` 里有什么 |
|---|---|---|
| `opened` | 开始了一个新改动 | `name` 作者，`title` 标题 |
| `version` | 改动发了新的一版 | `version` 这一版的提交，`base` 基线，`tree` 版本的树，`seq` 第几版 |
| `conflict_found` | 改动和主干或另一个改动撞上了，或撞上的文件变了 | `with` 另一个改动（`null` 表示和主干），`paths` 撞上的文件 |
| `conflict_cleared` | 撞上的地方没有了 | `with` 同上，`paths` 是空数组 |
| `branch_apart` | 对齐时发现分支和主干有冲突、没有共同祖先，或 git 拒绝把分支往前带。同一分支在同一提交上遇到同一种问题时只通知一次 | `name` 分支名，`at` 分支的提交，`main` 主干的提交，`kind` 是 `conflict`、`unrelated` 或 `blocked`，`paths` 是冲突文件（非冲突时为空数组），`blocked` 时另有 `why` 说明原因 |
| `enqueued` | 请求新入队、替换旧版本，或重试停在一边的请求 | `entry` 队列里的号。新入队和替换时有 `version` 和 `request_id`（排上它的请求的号，没带是 `null`），替换时另有 `replaces`（旧版本的提交）：这条记录从此是新请求的了。重试时有 `retry: true`；内核自己兜底重问时（`aigit.reaskAfter`）另有 `reask: true`。请求撤回时另有 `reverts`，被撤回的落地提交。请求把主干退回到某个提交时 `change` 是 `null`，`version` 是空的，另有 `to`（退回到哪个提交）和 `upto`（请求时的主干） |
| `candidate` | 候选做好了 | `entry`，`version`，`candidate`，`main` |
| `waiting` | 有程序说还要等 | `entry`，`kind`（`land`/`revert`/`rollback`），`version`，`message`。由插件或 `aigit.landHere` 回答时有 `by`；它说了哪些文件时有 `paths`，要先问它才能取消时有 `ask_cancel: true`，会自动收尾时有 `auto: true` |
| `queue_alarm` | 一个请求排上队超过 `aigit.queueAlarm` 还没离开队列，每个请求只记一次 | `entry`，`kind`（`land`/`revert`/`rollback`），`version`，`state`（现在卡在哪），`enqueued`，`waited`（排了几秒），`ahead`（前面几个），停在一边等时有 `by`、`message`；把主干退回的请求 `change` 是 `null` |
| `landed` | 落地了 | `entry` 对应的队列号（无本机排队记录时为 `null`），`version`，`main` 新的主干 |
| `reverted` | 一次落地被撤回了 | `entry` 对应的队列号（外部撤回时为 `null`），`landing` 被撤回的落地提交，`version` 它落的那一版，`main` 撤回它的提交，`reopened` 改动是不是因此重新打开 |
| `rejected` | 被退回 | `entry`，`kind`（`land`/`revert`/`rollback`），`version`，`reason`，`detail` 处理结果的详细信息（`conflict`、`main_moved`、`missing`、`hook`、`error` 均带给人看的一句话 `detail.message`；`main_moved`、`missing`、`error` 与环境故障类 `hook` 另带 `detail.infra: true`） |
| `noop` | 内容已经在主干里 | `entry`，`kind`（`land`/`revert`/`rollback`），`version`，`reason`，`detail` |
| `canceled` | 请求被取消，或被这个改动更新的一版顶替 | `entry`，`kind`（`land`/`revert`/`rollback`）。被顶替时另有 `version`、`reason`（`replaced`）和 `detail`：排着的更新的请求 `by` 或已经落了的 `landed`，和那一版 `version`（见 `docs/core/merge.md` 的“一个改动一条在排的请求”） |
| `closed` | 改动结束 | `reason` |
| `landings_dropped` | 主干被人用 git 退回或改写，或经 `op:"advance"`（`rewind: true`）挪走，有还算数的落地不在主干里了（重读第一父提交这条线时发现）。和改动无关，`change` 是 `null` | `from` 原来的主干，`main` 现在的主干，`landings` 丢下的每次落地（`landing` 落地提交，`change`，`version`，`paths` 它改了的文件），`carriers` 已经并过这些内容的进行中的改动（`change`，`landings` 它带着的落地提交，`paths` 这些落地改了的文件）：它们的目录下次落地会把这些内容带回主干；由 `op:"advance"`（`rewind: true`）触发且给了原因时另有 `why` |
| `main_advanced` | 主干动了 | `from`，`to`，`rewritten` 表示第一父提交线是否被改写。`external` 是第一父提交线上新增的非落地提交数（缺少 `Aigit-Change` 或 `Aigit-Version`；头一回撤回某次落地的撤回提交、把主干退回到某个提交的撤回提交不算），改写时为 `null`；由 `op:"advance"`（`rewind: true`）触发且给了原因时另有 `why` |
| `dir_connected` | `aigit connect` 建好新工作目录或首次接上已有工作目录之后。和改动无关，`change` 是 `null` | `dir` 工作目录绝对路径，`branch` 分支名（分离 HEAD 时为 `null`），`machine` 中心机器号 |

以后会有新的种类。不认识的种类跳过，不要当成出错。

规则：

- **按种类订阅。** 登记时可以只订阅关心的事件种类：`aigit plugin add <名字> --on-event --events <种类>`（`--events` 可重复，写入多值配置 `aigit.<名字>.events`；`aigit plugin remove` 从 `on-event` 撤掉时一并删除）。不配 `aigit.<名字>.events` 时收全部种类，和原来一样；配了之后，只有新事件里出现它订阅的种类时才拉起插件并只交订阅的种类，没匹配上的事件扫过一次就把 `event_seen:<名字>` 往前推，不再反复从头扫也不空起进程。
- **从哪里开始。** 登记之后第一条 aigit 命令起的事件交给你（这条命令一开头做的事留下的也算），之前的不补。要看之前的，自己运行 `aigit events --since 0 --json`；只要某几种时加 `--kind`。自己读、要从现在起看时，先问 `{"op":"main"}` 的 `last_event`，从它往后读。
- **接没接住。** 退出码 0 表示这一批接住了，下次从后面的给。别的结果（退出码不是 0、崩溃、超过 `aigit.eventTimeout` 秒没结束，默认 60）都算没接住：这一批下次原样再给。
- **会重复。** 所以同一个事件可能给你不止一次。要么按 `seq` 记住处理到哪了，要么把处理写成做几遍都一样（见下面的建议）。交给你的序号已经落盘，断电后也不会被拿去给别的事件，所以按序号记位置是可靠的。还没交给任何人的最后几个事件，断电时可能丢掉，后来的事件会用上它们的序号；你没见过它们，所以不受影响。
- **几个程序同时送。** 每个程序在自己的线程里被告诉、各记各的位置：一个慢的（直到 `aigit.eventTimeout`）不耽误别的。
- **会晚到。** 没有常驻服务：事件是留下它的那条命令结束后，由后台拉起的一个程序送的，一次最多 1000 个。没接住之后先放 `aigit.eventRetry` 秒（默认 60）再试，连着没接住就每次加倍，最长一小时；重试也要等后面有命令运行才发生。要按时重试，在外面定时运行 `aigit plugin run`。
- **你能做什么。** 这时 aigit 不拿着任何锁在等你，所以任何 aigit 命令都能运行，等结果的 `aigit land` 也行。
- **在哪里运行。** 仓库的 git 公共目录（一般是主仓库的 `.git`）。在这里直接运行 aigit 的命令找得到仓库。要在某个工作目录里做事，用 `aigit -C <目录> …`。

**建议：事件只当成“该去看看了”，真实情况去查。** 收到一批事件时，有的可能已经过时（比如撞上的那个改动刚刚落地了）。稳妥的写法是：事件里有自己关心的种类，就用 `aigit status --json` 之类的命令查现在的情况，按现在的情况做事。这样重复给、晚到都不会出错。下面的完整例子就是这样写的。

**从事件找到工作目录。** 事件里只有改动号。`aigit dirs --json` 列出这个仓库里每个已接入的工作目录和它正在做的改动：

```json
{"dirs":[
  {"branch":"aigit/a","change":null,"dir":"/work/demo/a","labels":{},"title":null},
  {"branch":"aigit/b","change":"3c8a137cdc99d2845caafb79e62e3d2f","dir":"/work/demo/b","labels":{},"title":"b 的改动"}],
 "ok":true}
```

`change` 是 `null` 表示这个目录现在没有进行中的改动。改动落地后很快就关了，`dirs` 里就对不上了；要找某个改动（包括关掉的）是从哪个目录交上来的，用 `aigit show <改动> --json` 的 `dir`：

```json
"dir":{"machine":"9f1c…","path":"/work/demo/b","git_dir":"worktrees/b","id":"52ad…","gone":false}
```

`gone` 是 `true` 时目录已经没了；是 `null` 时目录在别的机器上，这里看不出。
