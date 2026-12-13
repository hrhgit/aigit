# 验收测试：请求协议、事件、名字与插件接口

67. 登记了要告诉事件的程序：从 aigit 第一次看到这个登记起，之后的事件按顺序交给它，之前的不补；没有新事件不叫它。
68. 程序没接住：位置不动，同一批事件下次再给它；别的程序不受影响，也不重复收到。
69. 没接住的程序过一阵再试（默认一分钟起，连着没接住每次加倍，最长一小时），这期间不反复叫它。
70. 程序迟迟不结束：到时间就终止，算没接住。
71. 没有人去运行投递事件的后台程序：留下事件的那条命令自己在后台拉起它。欠着事件的订阅者都在送的时候不再拉起新的，新来的事件由各自在送的那个放锁后复查补送；仍有空闲订阅者欠着事件时照常拉起。日志长了就从头写。
72. 被告诉事件的程序可以运行任何 aigit 命令：hook 里“不能等”的标记和 git 自己的环境变量不传给它；在它启动的地方，aigit 命令找得到仓库。
73. 同一个订阅者同一时刻只有一个程序在送：第二个跳过忙的订阅者（全忙时立刻返回），事件不会送两遍。
74. `hooks/on-event` 这个文件同样收到事件；`aigit plugin ls` 列出每个点上登记的程序和各自的情况。
75. `aigit dirs` 列出这个仓库里已接入的工作目录，和各自正在做的改动。
76. 谁都没登记时什么都不多做：不起送事件的程序，不留它的文件。
77. `aigit <名字>` 找插件和上面两个点是同一种找法；名字不是一个普通的词就不去找。
78. `docs/plugins/examples/aigit-tell` 这个示例插件能用：撞上时在两个目录里各留一张便条，写明和谁、在哪些文件上；便条不算进改动；撞上的地方没有了，便条拿走。
108. 已去掉（请求号，2026-12-09）。
109. 已去掉（请求号，2026-12-09）。
114. 请求写的格式版本不是中心认的版本（现只认 2）：拒绝，报 `protocol` 和中心认的范围，改动和队列都不动；`aigit request` 的回答里有中心认到的版本。
115. 已去掉（请求号，2026-12-09）。
127. 格式不对的请求（不是 JSON、版本不对、带已去掉的 `request_id`）什么都没做就被拒绝，错误回答里带中心认到的版本。
130. 插件登记之后，第一条命令开头做的事留下的事件也交给它。
146. `aigit --json <插件> …` 和 `aigit <插件> --json …`：插件收到的参数一样，两处都写了只交一个。
148. 记版本时设了 `AIGIT_AGENT` 和 `aigit.machineName`：版本提交带 `Aigit-Machine`、`Aigit-Agent`，`show`、事件和给 hook 的输入里 `who` 三段齐全；都没设时机器名是主机名，agent 是 `null`。
149. 落地提交照抄它落的那一版的 `Aigit-Machine`、`Aigit-Agent`；从别的仓库推过来的版本落地、再把主干拉回去，名字都在。
150. `AIGIT_AGENT` 或 `aigit.machineName` 写法不对：记版本的命令报 `bad_name`，这一版不记。
151. 早先没有这两行的版本：`who` 里机器和 agent 是 `null`，别的照常。
152. `changes` 带 `ids` 一次给出一批改动最新的一版，按问的次序一个号一项；找不到的那一项说 `not_found`，不连累别的；不带 `with` 时不含全部版本等明细。`ids` 不是列表、超过上限时整个拒绝。
153. 落地请求带 `files`：落地提交第一行列出这次落地让主干变了的文件，按做候选那一刻的主干算；主干上已经一样的文件不列，多了写“等 N 个文件”。不带时照旧。
155. `status` 的冲突里对方的名字既叫 `who`，也叫 `with_who`，两个一样；给人看的 `status` 只说现在的冲突，“新消息”里不列冲突出现和消失的事件。
163. `changes` 按 `ids`、`open: true`、`all: true`（最多一个）与筛选 `attached: true`、`dir_id`、`heads` 组合查询（AND），都不写报 `usage`；每项含 `latest_landed`、`first_base`、`opened_seq`、`last_landing` 与三组计数，按 `with`（`versions`/`conflicts`/`landings`/`queue`/`dir`）附明细；顶层 `main` 和 `last_event` 来自同一快照。
164. `events` 带 `kinds` 只给这几种、带 `exclude` 不给这几种，两个能一起写；没有合适的事件时 `next` 也越过看过的。`aigit events` 的 `--kind`、`--exclude` 是同一回事。`main` 的回答带 `last_event`，就是最新事件的序号。
165. `changes` 的每项和每个冲突（以及命令行 `status`、`show`）都带 `opened_seq`：那个改动 `opened` 事件的序号。
166. `aigit queue wait <号>`：落了退出码 0；检查程序说还要等 2；被拒报 `rejected`；加 `--settled` 时还要等也接着等，`--timeout` 到了还在排退出码 3、`timed_out` 为真；号不存在报 `not_found`。
167. `aigit request --stream`：一行一个请求、一行一个回答，按次序；不是请求的那一行回答它的错误（带 `protocol`）后接着读；空行跳过；读到头退出；排进队列的条目照样被处理。
168. `aigit plugin add <名字> --status` 登记到 `aigit.status`：`aigit status` 只问这个点上的插件和 `hooks/status`，只接事件、落地前被问的插件不被问状态；`plugin ls` 列出这个点；撤掉 `aigit.status` 且无 `hooks/status` 时不再问任何插件（原回退询问 `preLand`/`onEvent` 的过渡已于 2026-12-09 去掉）。
169. `aigit plugin add` 记下插件程序在哪（`aigit.<名字>.registered`，用户显式指定的 `aigit.<名字>.program` 优先且装卸均保留）：调用者的 PATH 上没有它时，落地前问、问状态、`aigit <名字>`、`plugin ls` 都找到登记的那一个；记下的程序不在了明说（带配置名），不去 PATH 上另找；每个点都撤掉时这条配置也撤掉。
170. 几个被告诉事件的程序各自独立有序投递：一个慢的（直到 `aigit.eventTimeout`）不耽误别的收取第一批及后续批次。
171. 撤掉插件再登记：从再登记起的事件交给它，中间的不补，上次没接住的等待也不留；只在本仓库以外的配置里登记着时，`plugin remove` 回答 `installed: true`、`still` 列出还在的点。
172. 被告诉事件、落地前被问、被问情况的程序拿到 `AIGIT_DIR`，拿不到调用者的 `GIT_COMMON_DIR`、`GIT_PREFIX` 等指路的变量；只有被问情况的带 `AIGIT_IN_PLUGIN_STATUS`；`aigit <名字>` 不带 `AIGIT_DIR`。被杀的程序在数据目录 `tmp/` 里留下的临时文件，由下一个拿同一把锁（事件投递按各自订阅者锁隔离）的清掉，不碰其他订阅者的临时文件。
173. `aigit <名字>` 找不到 `aigit-<名字>`：报 `plugin_not_found`，`data` 里有 `program`。
185. 请求带 `on_disk: true` 时回答里交出的序号（`next`、`last_event`、`opened_seq`）一律截到 `events_durable` 不刷盘；`status` 里的被拒只在被拒的版本仍是当前最新版本且未落地、且 `last_entry_state == "rejected"` 时显示，不靠 200 条事件窗口。
186. `events` 排除 `main_advanced` 的查询走部分索引（同号 `publish` 重放部分已去掉，请求号，2026-12-09）。
192. `expect` 三处条件写：`enqueue to`（`expect.main` 必填）、`advance`（`expect.main` 祖先检查）、`cancel`（`expect.version`）；写不存在的提交都算对不上报 `changed`，不报 `not_found`。
