# 有事件时被告诉：`on-event`

aigit 把发生的每件事记成一个事件，按序号排好。登记之后，新的事件会交给你。标准输入一行一个事件：

```json
{"change":"3c8a137cdc99d2845caafb79e62e3d2f","data":{"name":"demo","title":"b 的改动"},"kind":"opened","seq":3,"time":1796558845}
{"change":"3c8a137cdc99d2845caafb79e62e3d2f","data":{"base":"0f9cb57d…","seq":1,"tree":"c3434a30…","version":"e28fa2de…"},"kind":"version","seq":4,"time":1796558845}
{"change":"3c8a137cdc99d2845caafb79e62e3d2f","data":{"paths":["f.txt"],"with":"479a3c5554d02e64ac5660cee5803b83"},"kind":"conflict_found","seq":5,"time":1796558845}
{"change":"479a3c5554d02e64ac5660cee5803b83","data":{"paths":["f.txt"],"with":"3c8a137cdc99d2845caafb79e62e3d2f"},"kind":"conflict_found","seq":6,"time":1796558845}
```

（例子里的提交号截短了，实际是完整的。）每个事件有序号 `seq`、时间 `time`、种类 `kind`、是哪个改动的 `change`（和改动无关的是 `null`），其余在 `data` 里。凡是带改动号的地方都带有 `who`（三段名字，见 `../core/names.md`）；两个改动冲突的事件另带对方的 `with_who`。`aigit status --json` 的冲突（`status.conflicts`）里对方的名字原来叫 `who`，现在也叫 `with_who`，两个是同一个，用哪个都行。

全部 15 种事件的触发条件与 `data` 字段总表见 `kernel-interface/events.md`（不在此重复列出；以后会有新的种类，不认识的种类跳过，不要当成出错）。排队超时报警由 `aigit status` 现算（`queue_alarms`），不再记录 `queue_alarm` 事件。

## 怎么订、怎么收

- **按种类订阅。** 登记时可以只订阅关心的事件种类：`aigit plugin add <名字> --on-event --events <种类>`（`--events` 可重复，写入多值配置 `aigit.<名字>.events`；`aigit plugin remove` 从 `on-event` 撤掉时一并删除）。不配 `aigit.<名字>.events` 时收全部种类，和原来一样；配了之后，只有新事件里出现它订阅的种类时才拉起插件并只交订阅的种类，没匹配上的事件扫过一次后在该订阅者自己的投递锁下核实登记与过滤条件并条件推进 `event_seen:<名字>`，既不反复从头扫、不空起进程，也不会因过滤条件刚变更而跳过新订阅的事件。
- **从哪里开始。** 用 `aigit plugin add <名字> --on-event` 登记且中心已初始化时，当场记下初始游标（当前已落盘的最新事件序号），之后的事件直接交给你；`hooks/on-event`（以及建中心前或直接写 git 配置登记的插件）仍在第一条普通 aigit 命令开头记下游标（这条命令一开头做的事留下的也算），投递前缺游标也会自动补登；之前的都不补。要看之前的，自己运行 `aigit events --since 0 --json`；只要某几种时加 `--kind`。自己读、要从现在起看时，先问 `{"protocol":2,"op":"main"}` 的 `last_event`，从它往后读。
- **接没接住。** 退出码 0 表示这一批接住了：确认时核实登记、过滤条件与原游标未变后才往前推进 `event_seen:<名字>` 并清掉旧失败记录，撤掉后重装或变更过滤条件的旧回调不会覆盖新订阅的进度或写入旧退避。别的结果（退出码不是 0、崩溃、超过 `aigit.eventTimeout` 秒没结束，默认 60）都算没接住：这一批下次原样再给。
- **会重复。** 所以同一个事件可能给你不止一次。要么按 `seq` 记住处理到哪了，要么把处理写成做几遍都一样（见下面的建议）。交给你的序号已经落盘，断电后也不会被拿去给别的事件，所以按序号记位置是可靠的。还没交给任何人的最后几个事件，断电时可能丢掉，后来的事件会用上它们的序号；你没见过它们，所以不受影响。
- **几个程序各自独立有序。** 每个订阅者（包括 `hooks/on-event` 和 `aigit.onEvent` 里的每个插件）按稳定身份编码使用各自的投递锁（`event-locks/<编码>.event.lock`）和临时文件（`tmp/event-<编码>-<pid>.*`），互不清理对方临时文件，回调的 `AIGIT_LOCKS` 只导出该订阅者自己的锁：同一个订阅者按序互斥、不会同时投递两批，一个慢的（直到 `aigit.eventTimeout`）不耽误别的订阅者收取这一批或后续批次。
- **会晚到。** 没有常驻服务：通常由留下事件的命令或它启动的跟随程序在收尾时拉起 `aigit plugin run`，每批最多 1000 个。若要调用外部 `followCommand`，先触发投递。收到落地事件时工作目录可能还在跟随，请按事件中的提交读取内容。每个订阅者单独试拿自己的投递锁，空闲的立刻送，正忙的跳过并在放开自己的锁后复查补送；只有欠着事件的订阅者都在忙时才不再拉起新的 `plugin run`。升级前应先排空旧版投递进程；切换窗口内新版对 `event.lock` 持共享锁（新版之间并行，与旧版 `plugin run` 及格式升级持排他 `event.lock` 双向互斥），沿用既有 `event_seen:*`/`event_failed:*`（且 `seq <= event_seen` 的陈旧失败记录会被忽略并清理）。手动运行 `aigit plugin run` 会向空闲订阅者投递并汇总本次交出的数量，若有其他订阅者正在投递则返回 `running: true`。没接住之后先放 `aigit.eventRetry` 秒（默认 60）再试，连着没接住就每次加倍，最长一小时；重试也要等后面有命令运行才发生。要按时重试，在外面定时运行 `aigit plugin run`。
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

`change` 是 `null` 表示这个目录现在没有进行中的改动。改动落地后很快就关了，`dirs` 里就对不上了；要找某个改动（包括关掉的）是从哪个工作目录交上来的，用 `aigit show <改动> --json` 的 `dir`：

```json
"dir":{"machine":"9f1c…","path":"/work/demo/b","git_dir":"worktrees/b","id":"52ad…","attached":true,"gone":false}
```

`gone` 是 `true` 时目录已经没了；是 `null` 时目录在别的机器上，这里看不出。
