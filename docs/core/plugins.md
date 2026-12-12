# 插件

内核以外的功能做成插件。一个插件是一个叫 `aigit-<名字>` 的程序，放在 `aigit.pluginPath` 配置的目录或 PATH 里的某个目录下（只认写全了的绝对目录；空项和相对路径不找）。名字是一个普通的词：字母、数字和 `-`、`_`、`.`，以字母或数字开头。Windows 上程序可以是 `.exe`、`.cmd`、`.bat`，或者没有扩展名的脚本（用 git 自带的 sh 运行）。

插件和 aigit 之间有五种来往，哪一种都不用改 aigit（另可为特定目录配 `aigit.followCommand` 接管跟上主干时的写文件，见 `../plugins/follow.md`）：

| 来往 | 怎么接上 | aigit 给它什么 | 它怎么回答 |
|---|---|---|---|
| 落地前被问 | `aigit plugin add <名字> --pre-land`（写 `aigit.preLand`） | 参数 `pre-land`；标准输入是候选的 JSON | 放行、不放行、还要等，见 `merge.md` 的“落地前看结论与排队的后台程序” |
| 有事件时被告诉 | `aigit plugin add <名字> --on-event [--events <种类>…]`（写 `aigit.onEvent` 与可选 `aigit.<名字>.events`） | 参数 `on-event`；标准输入一行一个事件 | 退出码 0 表示接住了 |
| 被问情况 | `aigit plugin add <名字> --status`（写 `aigit.status`） | 参数 `status --json`，`aigit status` 时 | 一个 JSON 对象，`alarms`、`held` 汇总进 `aigit status` |
| 加命令 | 不用登记 | `aigit <名字> 参数…` 原样转给它，在运行命令的那个目录里；`--json` 写在名字前面也交给它；找不到程序报 `plugin_not_found` | 它的退出码就是这条命令的退出码 |
| 自己去查、去做 | 不用登记 | 所有命令加 `--json`；`aigit request`（`--stream` 时一行一个）；`aigit events --since N --kind K --wait S`；`aigit queue wait <号>` | |

拿掉一个插件：`aigit plugin remove <名字>`（可加 `--on-event`、`--pre-land` 或 `--status` 只撤一个点；没登记不报错）。几个插件各登记各的，互不影响。从 `on-event` 撤下来（各层配置里都没有了）时，它被告诉到哪、上次没接住的等待也一起忘掉（删除 `event_seen`/`event_failed`）：再登记就从那时起，中间的不补；从 `pre-land` 撤下来（各层配置里都没有了）时，它的环境故障警报记录（`hook_health:<名字>`）也一并删除。`plugin` 只写本仓库的配置；全局、系统或 include 里还登记着时，`remove` 回答 `installed: true` 和还在的点 `still`，文字里说要去那里撤。

**三个点一条规则。** 一个点上要叫的程序，是数据目录里 `hooks/<点>` 这个文件（有的话），再加配置里为这个点登记的每个名字，按配置里写的顺序；同一个名字写两遍只算一次。叫插件时第一个参数是点的名字，所以一个程序可以同时接几个点；`hooks/` 里的文件不带这个参数（`hooks/status` 也不带 `--json`）。被叫起的程序都能从环境变量里拿到 `AIGIT_EXE`（叫起它的那个 aigit 程序）和 `AIGIT_DIR`（数据目录，固定为 `<git-common-dir>/aigit`，只读提示、不是覆盖开关）。以后加新的点也按这条规则。

**插件程序在哪，由配置说了算，和是谁踢起的无关。** 命令行找任何插件程序（三个点、`plugin ls` 与外部命令 `aigit <名字>`）走同一套逻辑（`crates/aigit/src/plugin/locate.rs`），顺序固定：先看登记时记下的 `aigit.<名字>.program`（有这条配置就只认它，不在了明说带着配置名，不另找），没有就按顺序找多值配置 `aigit.pluginPath`（每条须是存在的绝对目录，默认空），再找调用者的 `PATH`。`aigit plugin add` 同样先按 `aigit.pluginPath` 再按 `PATH` 找 `aigit-<名字>` 并记进 `aigit.<名字>.program`（再 `add` 一次重记；没找到时原来记的不动；每个点都撤掉时这条也撤掉）。`aigit.pluginPath` 里写了相对路径或找不到的目录时，忽略这一条并在 `aigit status` 的插件部分提示一次（`--json` 的 `plugin_path_warnings`），不报错停下；找不到插件时的报错提示用 `git config --add aigit.pluginPath <目录>`。这样不管排队的后台程序、投递事件的后台程序是由哪个进程踢起来的，各自的 `PATH` 是什么，都能稳定找到装在 `PATH` 外的插件。

`aigit plugin ls` 列出三个点上登记的每个程序：找到的程序在哪里，找不到是为什么；被告诉事件的程序订阅了哪些种类（`events`，空数组表示全部）、还有多少个事件没送到，上次为什么没送成。`aigit status` 并行问 `status` 点上的每个程序（插件若在 `.git/aigit/<名字>/status.json` 写了状态文件则直接读文件不起进程，否则运行 `aigit-<名字> status --json`，单个时限 `aigit.pluginStatusTimeout`，默认 10 秒），把警报和未交出的话汇总到 `plugins` 字段；找不到程序、超时或输出不是 JSON 对象时记为 `ok: false` 并写明原因。只接事件、只在落地前被问的插件不用写 `status`，也就不被问；`status` 点上一个都没有时就不问谁。

## 有事件时告诉

- **给什么。** 一行一个事件，和 `aigit events --json` 给的事件一样，按序号从小到大，一次最多 1000 个，多的分几次。
- **从哪里开始。** 用 `aigit plugin add <名字> --on-event` 登记且中心已初始化时，当场记下它的初始 `event_seen:<名字>` 游标（当前已落盘的最新事件序号），之后的事件直接交给它；放在数据目录里的 `hooks/on-event`（以及建中心前或直接改 git 配置登记的插件）仍在第一条普通 aigit 命令开头发现并记下游标，这条命令自己留下的也算（它开头对齐分支、结束目录已经不在的改动时留下的也在内）；投递前若发现缺游标也会走同一路径补登。之前的不补；要看之前的，用 `aigit events --since 0` 自己读。
- **接没接住。** 退出码 0 是接住了：确认前核实登记、过滤条件与原游标一致后才推进 `event_seen:<名字>` 并删掉旧 `event_failed:<名字>`（撤掉重装或更改过滤条件后，旧回调不会确认新进度也不会写入旧退避）。别的结果都算没接住：退出码不是 0、崩溃、超过 `aigit.eventTimeout` 秒没结束（默认 60）、输出超过 4 MB、程序找不到。没接住时位置不动，同一批下次再给。所以一个事件可能给不止一次，插件按事件的序号认重复。每个程序各记各的位置，一个没接住不耽误别的。
- **隔多久再试。** 没接住之后先放 `aigit.eventRetry` 秒（默认 60），连着没接住就每次加倍，最长一小时。
- **各自独立有序。** 每个订阅者（含 `hooks/on-event`）在独立线程和独立投递锁（`event-locks/<稳定编码>.event.lock`）下按序投递，并用按订阅者隔离的临时文件（`tmp/event-<稳定编码>-<pid>.*`），各自只清自己的残留临时文件：一个慢的不耽误别的订阅者收取当前批次和后续批次，也不会被同一订阅者并发重入。
- **谁来送。** 没有常驻服务。一条命令结束时，只要还有空闲且未在退避期内的订阅者欠着匹配事件，就在后台拉起 `aigit plugin run`；正在投递的订阅者由其持有者在放开锁后复查补送，全部欠着事件的订阅者都在忙时不再拉起空进程。升级前应先排空旧版投递进程；`aigit plugin run` 进场先检查 `event.lock` 是否被旧版或格式升级排他占用以及各订阅者锁，全忙时立即返回 `running: true` 不做准备工作；实际投递期间新版对 `event.lock` 持共享锁（与旧版/格式升级的排他锁双向互斥，新版之间互不挡路），并行投递给全部空闲订阅者并沿用原有 `event_seen:*`/`event_failed:*` 游标及退避记录（另有订阅者在忙时 `running` 仍为 `true`）。它说的话记在数据目录的 `plugin.log` 里；这个文件和 `queue.log` 一样，超过 1 MB 就从头写。重试也是由后面的命令拉起的：仓库里一直没有命令运行，欠着的事件就一直欠着。要按时重试，在外面定时运行 `aigit plugin run`。
- **它能做什么。** 被告诉的程序在 git 的公共目录里启动，环境里没有 `GIT_DIR`、`AIGIT_HOOK`、`AIGIT_NESTED`，`AIGIT_LOCKS` 只导出该订阅者自己的投递锁（不带其他订阅者的锁）；持锁情况与嵌套调用规则见 `main-branch.md` 的“锁顺序”。因为不拿队列锁和工作目录锁，它可以运行 `status`、`publish`、`land` 等命令；要在某个工作目录里做事，用 `aigit -C <目录> …`。
- **从事件找到目录。** 事件里有改动号。`aigit show <改动> --json` 的 `dir` 是这个改动最近一次从哪个工作目录交上来的、目录还在不在（`gone`），改动落地关掉之后也有。`aigit dirs --json` 列出这个仓库里已接入的每个工作目录、它所在的分支和现在正在做的改动。

事件的种类和字段见 `docs/plugins/kernel-interface/events.md`，订阅与投递规则见 `docs/plugins/on-event.md`。

送事件不在内核里。内核只把事件按序号记下；送是命令行这一层做的：按序号读事件，再叫程序，和外面自己写一个读事件的程序是一回事。

给写插件的人看的说明在 `docs/plugins/README.md`：每种输入的例子，和一个完整的小插件 `docs/plugins/examples/aigit-tell`（改动撞上别的改动时，在它的工作目录里留一张便条）。

aigit-plus（接各家 agent、落地之后测试这几个插件）的设计在 `docs/plus/README.md`。
