# `aigit-upstream`：几台机器、几个人共用一个主干

第一版已做，在 `aigit-plus/aigit-upstream`。这一篇讲设计，“这一版还没做的”列出和设计不一样、还没做到的地方；实现的细节在 `impl.md`；Lean 模型找出的几处缺口（断网太久、取消、结果存在哪、主干被退回……）怎么定的，在 `gaps.md`。

## 要做到的

几个人、各自几台机器上的 agent 共用一个主干：别的机器上的改动几秒内看得见，冲突照样早发现，落地照样只排一个队。一个人的几台机器是同一个模型里只有一个人的情况。断网时本机照常干活，只是不落地。

权限和安全这一版不管：能 ssh 上服务器的人有全部权限。名字照 `../../core/names.md` 记三段（主人、机器、agent），不验身份。

插件叫 `aigit-upstream`，不叫 `aigit-sync`：`aigit sync` 已经是内核的命令（并入主干）。

## 形状

- **服务器上一个普通的 aigit 中心，就是上游。** 一个仓库（可以是裸仓库，见验收 93）加上 aigit。它收所有机器的版本，算冲突，排队，落地前问 hook，推进主干。主干只在这里推进，“已落地”只由它产生（`../../core/README.md` 的四条照旧）。落地之后的测试（`aigit-test`）也装在这里，测一遍就够。
- **每台机器上的本机中心照旧。** 本机的工作目录只和它打交道；`aigit-agent`、`aigit-crosscheck` 这些插件不为多机改。**不要跨机或跨目录拷贝 `.git/aigit/`**（每台机器应各自 `git clone` 并运行 `aigit init` 生成独立机器号）；同一机器号搬家或改主机名（`site` 只换一次）自动更新位置不报警，但在两个 `site` 之间来回切换（A→B→A）或同时开着两个活跃会话（含同主机名、同路径拷贝）时会被认出并报 `duplicate_machine` 警报、拒绝同步，需要删掉重复仓库的 `.git/aigit/` 重建中心。
- **`aigit-upstream` 装在每台机器上，是一个常驻服务，在两个中心之间搬东西。** 它是插件，不进内核：内核照旧不常驻，用的是现有的插件来往方式（`../../plugins/README.md`），加上 git 自己的推送和拉取。服务器那边的入口是 `aigit-upstream serve`，经 ssh 叫起。

为什么不只放一个普通的 git 远端（比如一个 GitHub 仓库）、让各台机器自己去抢着推主干：那样落地前的检查和测试只能在各人自己的机器上跑，漏装一台就绕过去了。几个人共用一个主干，要有一个地方统一排队、统一检查。

## 怎么连

照 git 的做法：配置 `aigit-upstream.remote` 写一个 git 远端的名字（`git remote add` 加的那种，地址是 `ssh://…` 或 `主机:路径`），并用 `aigit-upstream.role`（`client` / `server`，只看配置不看库文件，矛盾时各入口统一报 `role_conflict`）区分客户端与服务器角色。`aigit upstream install` 没配 `remote` 时照 git 选远端（非裸仓有 `origin` 用 `origin`，无 `origin` 且唯一远端用它并写入配置，否则停下列出现有远端并说明怎么配）；写客户端配置前先查 `remote.<名>.url` 并做一次只读 `info` 探针往返确认连得上（不建会话、不登记，旧服务器自动退回空机器 `hello`），不通不关本机落地也不写角色；支持在 `client`/`server` 之间直接换角色并可中断重跑；接上时若本机主干已和服务器分叉或曾在单机落过地，会记 `main_conflict` 并说明用 `aigit upstream reset` 接回去。未配 `remote` 且未装客户端钩子时不同步，只在本机；停用客户端运行 `aigit upstream uninstall`（连同 `install` 自动写入的 `remote` 一起撤掉，保留手工配的 `remote`）。

- **git 对象与 ssh 命令**：版本提交与主干用 git 自己的推送和拉取传；控制通道、推拉与 `install` 分叉拉取共用同一套 ssh 取法：配了 `aigit-upstream.ssh` 用它（显式配 `"ssh"` 也覆盖环境），没配时用环境变量 `GIT_SSH_COMMAND`，都没有才用 `ssh`。
- **一条常连的 ssh**：本机服务用 ssh 叫起服务器上的 `aigit-upstream serve <仓库路径>`（像 git 推送时叫起 `git-receive-pack`），连上就一直开着。往上一行一个请求，`serve` 持有一条 `aigit request --stream` 把转发请求原样交给服务器上的中心（流断了重开，推拉与调用共用同一个超时），另外加信箱的操作；往下，服务器那边一有事（别的机器记了版本、主干前进、落地有了结果、信箱来信）就推一行下来，不用本机去问。服务器上不用另起监听端口的服务，`serve` 跟着这条连接活着。
- **断了就重连**：隔一阵再连，越隔越久，最长一分钟；事件序号只用来标明“从哪开始等新事件”，连上后按两边内核当前快照对账，断线或服务器恢复备份也不漏。
- **测试时**用 `aigit-upstream.ssh` 或 `GIT_SSH_COMMAND` 换成本地命令，不连真服务器。

## 往上送什么

**版本。** 客户端不另存已送/已导缓存表：每轮同步各做一次 `latest(open=true)` 比对两边的开放改动（按提交号，不按事件序号），只把服务器缺的版本推到 `refs/aigit/v/<改动号>/<提交号>` 并 `publish`（`previous` 直接取服务器当前最新版，验收 10；`dir` 和机器号照原样）。平时两次同步之间的中间版本不送（冲突只看最新一版）；已经在本机排队等落地的中间版本会按先后顺序补送再送最新版，保证精确落地且服务器版本顺序不倒挂。本机关掉的改动在服务器上带 `unless_queued: true` 调 `close`，是否还在排由内核自己判断。

**落地与撤回请求。** `aigit upstream install` 给本机中心设上 `aigit.landHere false`（内核从根本上不自己推进主干，见 `gaps.md` 第 7 条），并把 `aigit-upstream` 登记在本机的 `aigit.preLand`、`aigit.onEvent` 与 `aigit.status`；普通落地、单次撤回（`revert`）和退回主干（`revert --to`，带着本机看到的主干 `upto`）走同一套排队对账，客户端不另存请求状态表（`state.db` 只留极小的 `want_cancel` 与 `denials` 交接表）：

1. **`pre-land` 钩子**：两个阶段直接从内核输入拿中心机器号 `machine`（旧内核未传时在 `compat` 回退读 `op:"main"`，两阶段读失败一律答环境故障 `deny` 带 `infra: true`）。`stage: "land"` 全程只读不写库、不连网——查 `denials` 里有内容拒绝原因就直接答拒绝，否则回答“还要等”带 `auto: true` 与 `ask_cancel: true`（`aigit land` 退出 0 并说明交给 `aigit-upstream` 自动收尾，`aigit queue wait` 等远端收尾）。本机 `queue cancel`、`close` 或原位换版本时，内核以 `stage: "cancel"` 先问：先只读查 `denials`（已内容拒绝或服务器已取消直接放行，不碰锁、不连网）；否则只对连不上/超时（`offline`）记录 `want_cancel` 并答 `cancel_pending` 等重连收尾；其它错误（如换服务器 `server_changed`、同号冲突 `duplicate_machine`、协议错或本机中心不可用）一律按环境故障拒绝（`deny` 带 `infra: true`），不放行也不谎报断网；连上后直接发 `op:"cancel"(if_request)`（一个请求号被取消就是最终的，还没排到也会被内核永久记下撤回，之后再到一律以 `withdrawn` 拒收）——单方撤回后若同条还有别机在排，条留着继续落地，所有请求方都撤回才真的取消该条，两种结果都放行本机取消；服务器已经在落或已落则答 `cancel_refused` 拒绝。
2. **每轮对账与定死请求号**：请求号由“机器号、本机条目号、种类、版本或目标”定死为 `up/<机器>/<号>/<种类>/<目标>`（兼容旧格式 `up/<机器>/<号>/<版本>` / `up/rev/…` / `up/rb/…` 解析集中在 `compat` 至 2027-03-01），同一件事永远同一个号，内核 `asked` 表永久记住，重发不会排两次。列服务器在排请求只有一处：单次 `op:"queue"` 带 `request_prefix: "up/"`，回来按请求号解析出机器再过滤（客户端按本机过滤，`aigit upstream status` 不过滤、按机器分组并标出已注销机器的在排条目）。每轮同步对比本机活跃队列（`queue(all=false)`）与服务器本机在排列表及 `op:"entry"`，缺的且本机 `denials` 里没有记录的才送（`enqueue`/`revert` 带 `who`），本机已不存在或记有 `want_cancel` 的就带 `if_request` 取消，原位换版自然先撤旧号再发新号。
3. **统一收尾映射**（只写一处）：
   - 落了：内核 `enqueue`/`revert` 与迟到 `cancel` 回答都带完整条目字段与 `live`（旧内核缺 `live` 时在 `compat` 补查一次 `op:"entry"`，不再默认 `live = true`）。先跟上服务器主干；若本机条仍停在 `waiting`，看条目回答的 `live`——`live == false`（已被撤回或退回）记 `denials` 并 `op:"retry"` 明确拒收；`live == true` 但本机主干分叉跟不上，留在 `waiting` 并在 `aigit upstream status` 说明 `aigit upstream reset` 解法。
   - `noop`：先跟上主干再 `op:"retry"`，自然结成 `noop`。
   - `canceled` 或 `withdrawn`：核对本机版本未变后先在 `state.db:denials` 记一条“服务器已取消”，再经本机长连接发 `op:"cancel"`（由 `pre-land` 见 `denials` 直接放行，不再靠环境变量另起进程）结成 `canceled`；若本机已取消但服务器已经在落或已落，统一记 `cancel_late:<请求号>` 警报并直接拿迟到 `cancel` 回答里的完整条目收尾。
   - 内容拒绝（hook 拒绝、冲突、`main_moved` 等）：写 `denials` 并 `op:"retry"` 让本机拒收；服务器环境故障（`detail.infra`）、`busy`、`stale_session` 或断流一律留待下轮重试，不变成客户端拒绝。

服务器的结果由那条常连的 ssh 推下来，本机服务收到就处理。

**本机 `main` 分支上用 git 做的提交。** 推到服务器的 `refs/aigit/upstream/in/<机器号>`，再经 `main_in` 交给服务器照它自己的规则并进主干（`../../core/main-branch.md`），随后随主干拉回来。

## 往下拿什么

**主干。** 拉服务器的 `refs/aigit/main`，把本机主干移过去。只往前移：服务器主干包含本机主干时才移；本机有还没送上去的提交（上一条），先送上去再拉。主干被别人移动，本机中心本来就照常工作，并按主干历史认出哪些版本落了地（验收 11、14、93），在服务器上排着的那条请求，本机的记录也就记成已落地。

**别的机器的版本。** 经单次 `latest(open=true)` 拿到服务器上别的机器开着的改动，按提交号比对（不按事件序号），只把本机缺的版本拉过来在本机中心 `publish`。改动号是随机的，各机不会撞；`dir` 是它们那台机器的，本机说不了在不在（`gone` 是 `null`）。这样本机中心自己就会算本机改动和它们的冲突，发出平常的事件，`aigit-agent` 照常把话挂在文件上。服务器也算同样的冲突，排队落地以服务器的为准；本机算的是给本机的 agent 看的。服务器上关掉的远端改动，本机带 `unless_queued: true` 补关；服务器上直接关掉了本机自己的改动时，若本机最新版与服务器一致且无排队请求则跟关，本机已有未送新版本时不关、记警报 `server_closed:<改动>`。

**给本机目录的话（信箱）。** 服务器上的插件要对别的机器上的目录说话，比如 `aigit-test` 的“请修”，现在会因为目录在别的机器上留在 `held` 里（`dir_remote`）。`aigit-upstream` 给每台机器一个信箱：

- 服务器上的插件用 `aigit upstream at <改动号> [--stdin] [--input-json] -- <aigit 命令的参数…>`（`kit::tell` 走 `--input-json --json` 结构化往来，并把已查到的 `machine`/`dir` 一并传入，避免 `at` 二次查 `show`），比如 `aigit upstream at 3f9a --stdin -- agent tell --key aigit-test --todo --paths-from - --text …`：
  - 这个改动的目录在哪台机器，就把这条命令（含可选标准输入）放进那台机器的信箱，返回信件号 `id`（同时保留旧字段 `mail` 作过渡兼容）与信箱标识 `mail_box`；
  - 目标目录就在服务器本机时直接运行，失败时退出码非 0 并按插件规范返回 `ok: false`/`error`/`message` 及 `data.*`；改动没记着目录，报 `dir_unknown`，不放。
- 那台机器的本机服务取信、执行并回报：
  - 取信（`op:"mail"`）、取走（`mail_take`）与回报（`mail_done`）都带上 `hello` 记下的 `mail_box`（不采信回答里带来的 `mail_box`）；服务器这三项只认当前会话的机器号（请求里 `machine` 不一致报 `machine_mismatch`，动别机信件报 `not_found`）。
  - 收到信后先查目录在不在，先在 `state.db:mail` 落盘带随机口令的 `new` 行，再向服务器 `mail_take` 登记 `taken`（扛住本机 `state.db` 丢失），随后在那个目录里运行 `aigit -C <目录> <参数…>`（透传标准输入；输出为带布尔 `ok` 的 JSON 对象时按 `ok` 判成败，退出码 0 判失败时统一算 1，写进信箱的失败结果按 64 KiB 截断）。
  - 跑完回报服务器，服务器确认后删掉本机 `state.db:mail` 中的待报记录（若 `mail_done` 回包丢失，下次同步自动补报）。
  - 信的状态全仓统一用服务器那一套（`new`、`taken`、`done`、`failed`、`aborted`、`dir_gone`），以服务器 `mail.db` 为准；客户端 `state.db:mail` 记发 `mail_take` 前落盘的 `new` 口令、正在跑的 `taken` 口令以及尚未回报的结果。
  - 信箱带持久随机标识，信箱缺失或更换时所有信箱请求统一回 `ok: false, error: "stale_mailbox"`，客户端三处走同一处理函数丢弃旧信箱待报结果并写日志；两端按同一规则在 30 天后清理已结束的信（`done`/`failed`/`aborted`/`dir_gone`）。
  - 目录确实没了回报 `dir_gone`，留在服务器的 `aigit upstream status` 里；查本机改动遇到瞬时错误留待下次重试。
  - 信件号字段名全仓统一叫 `id`（`at` 回答、`mail_take`/`mail_done` 入参、`status.alarms[]`、`op:"mail"`、`mail ls`/`show` 与 `status.mail[]`；旧字段 `mail` 留作过渡兼容）。本机未回报的异常信出现在本机 `aigit upstream status`（`local_mail:<状态>:<号>`），服务器上停在 `new`/`taken` 超过 `alarmAfter` 报 `mail:stale:<号>`，不认识的状态值报 `mail:unknown:<号>` 且可 `dismiss`。
  - 放信的插件按 `aigit upstream mail show <号> --json` 查完整载荷、精确终态与 `dismissed`（区分已清除的失败信与已跑完的 `done`），也可用 `aigit upstream mail ls` 查看摘要列表；只读查询均不建库、不建锁、不切 WAL。
- 只能放 aigit 的命令，不能放任意程序。
- `aigit-test` 遇到目录在别的机器上时改用 `at --stdin -- agent tell … --paths-from -` 和 `mail show <号> --json` 闭环（校验 `mail_box`/`change`/`dir` 与确认调用的 `confirmed: true`，发 `--checking` 前也先查上一封回执），之后的撤话、确认、`--checking` 也一样；没装 `aigit-upstream`（命令起不来或报错）时照旧留在 `held` 里（`dir_remote`）。话照旧不插话：到了本机，由 `aigit-agent` 按它的规矩说；那台机器上的 agent 全闲着时，照常叫醒（`../agent/wake.md`）。

## 本机服务

- **谁来起。** 照 git 的 `fsmonitor--daemon`：配了 `aigit-upstream.remote` 之后，本机第一次需要同步时由插件拉起（它登记在本机 `aigit.onEvent` 并按正向事件清单订阅 `aigit.upstream.events`，被告诉事件时看一眼服务在不在），之后一直跑着；也可以用 `aigit upstream start|stop`。每个仓库一个，靠文件锁保证只有一个。
- **往上。** 本机有事件（记了版本、请求了落地……）就被告诉，攒 `aigit-upstream.interval` 秒（默认 1）一起送。
- **往下。** 服务器推下来的马上处理：拿进别的机器的版本、移动主干、在目录里运行信箱里的命令、`queue retry`。别的机器上的改动一两秒内就到；一台机器上的 agent 全闲着，服务器来的“请修”照样马上挂到那个目录上。
- **服务没在跑**（被停了、还没起来）：不丢东西，只是晚。本机照常干活，攒着的版本和请求等它起来再送。
- **不想常驻也能用**：`aigit upstream` 在前台连一次、送一次、拿一次就退出（`hello` 带 `daemon: false`，服务器只显示最后一次来的时间，不报 `machine_offline`）。测试也用它。

## 断网

- 送不上、拿不下：本机照常，本机的几个目录照样互相看得见、照样发现冲突；别的机器的改动停在上次拿到的那一版。
- 落地请求停在“还要等”，联网后送上去。断网时不落地。
- 连不上超过 `aigit-upstream.alarmAfter` 秒（默认 300）记一条警报，`aigit upstream status` 看得到。本机服务一直在重连，连上就接着送和拿。

## 插件装在哪

| 插件 | 装在哪 | 为什么 |
|---|---|---|
| `aigit-test` | 服务器 | 测主干，测一遍就够；“请修”经信箱送到那台机器 |
| 落地前的检查（`aigit.preLand`） | 服务器 | 统一检查，谁也绕不过 |
| `aigit-agent` | 每台机器 | 接本机的 agent |
| `aigit-crosscheck`、`aigit-bigfile` | 每台机器 | 别的机器的版本已经拿进本机中心，本机就能算 |
| `aigit-mergedriver` | 服务器和每台机器 | 两边都在合并，规则要一样 |
| `aigit-web` | 服务器 | 几个人看同一个页面；只听本机，别的机器用 ssh 转发打开，见 `../web.md` |
| `aigit-upstream`（服务器端状态） | 服务器 | 运行 `aigit upstream install --server` 设 `aigit-upstream.role = server` 并只登记到 `aigit.status`，让服务器的 `aigit status`（含裸仓库中心）展示异常/滞留信、掉线机器、`duplicate_machine`、`apart` 与 `lands_here_disabled` 警报（不设 `aigit.landHere false`，全局明细看 `aigit upstream status`，退役机器可用 `aigit upstream machine forget <前缀>` 注销并删干净它的引用） |

合并规则（`merge.*` 配置和 `info/attributes`）本机和服务器不一样时，本机算出的冲突会和服务器的不同。`aigit upstream status` 比一比两边的合并规则指纹（`../../core/merge.md`），不一样就提醒。

## 要测的情况

在一台机器上用几个仓库扮服务器和几台机器，`aigit-upstream.ssh` 换成本地命令。

从一开始就按能模拟来写：连服务器的那条连接和时钟都写成可以替换的。测试时在一个进程里放服务器那一端和几台机器的本机服务（中心仍是真的仓库），它们之间是一张假网络，按种子丢、延迟、重复、打乱消息，断线，杀掉本机服务；出错时打印种子，能重放。下面每一条各写一个确定的测试，也都放进这个模拟里随机组合着跑。协议先在 Lean 模型里证明，见 `../../core/testing.md` 的“参考模型”；模型找出的设计要补的地方列在 `../../../formal/README.md` 的“设计要补的”。

1. 两台机器改同一处：几秒内两边都发现冲突，两边的 agent 都在改到那个文件时被告诉。
2. 两台机器同时请求落地：服务器排成一条直线，每个请求恰好落一次；两边拉回主干后都认出自己的落地，本机不多出提交。
3. 服务器上的 hook 不放行：本机的请求退回，原因照抄服务器的。
4. 送上去之后、拿到回答之前断了：重连后不重复排队，落了的照样认出来。
5. 断网时本机照常记版本、发现本机内的冲突，落地停着；联网后送上去落地。
6. 本机 `main` 分支上用 git 做的提交：送到服务器并进主干，拉回来后两边主干一致，本机主干从不往回走。
7. 服务器的 `aigit-test` 怪到另一台机器上的落地：“请修”经信箱送到那台机器，在那个目录里说出来；同一封取两次只说一次。
8. 别的机器的改动在本机 `show` 里 `who` 三段齐全，冲突提示写的是对面的名字。
9. 三台机器、每台 20 个改动：量一次同步的时间、送和拿的数据量随改动数怎么长。
10. 本机服务在送到一半、拿到一半时被杀掉再起来：不丢、不重复排队、不重复跑信箱里的命令。
11. 一台机器上的 agent 全闲着：服务器来的“请修”一两秒内挂到目录上，并叫醒那个会话。

## 这一版还没做的

- 经信箱的确认拿不到远端命令的即时回答：`aigit-upstream` 不自动重跑中断的信；`aigit-test` 已改为按 `aigit upstream mail show <号> --json` 精确查终态（能区分被人 dismiss 的失败信与正常 `done`），若前封信未 `done` 会重发完整请修，但在主干没有新一轮测试触发前仍需人看警报处理。
- “一台机器上的 agent 全闲着时叫醒那个会话”（11 的后一半）：信到了照常交给 `aigit-agent`，叫不叫醒是它的事，这里没有测。
- 某个旧版在首次同步时被跳过（当时没请求落地、服务器已经收了更新的版本），之后再专门请求落那个旧版时，不能倒序补发（会倒退服务器最新版），会明确拒绝、要求改落新版。正常的“请求落 v1 后继续编辑发 v2”会按序补送 v1 再发 v2，照常精确落地 v1。
- 服务器主干被 git 退回、或者本机 `main` 分支上的提交和服务器冲突并不进去时，不自动处理：客户端按原因记 `rewound` 或 `main_conflict` 警报（服务器汇总为 `apart:<机器>` 与 `client_apart:<机器>`）并停下，由人运行 `aigit upstream reset` 或手工合并处理（`gaps.md` 第 8、9 条）。
- 断网时取消请求拿不到服务器即时答复，内核留在 `cancel_pending` 等重连后由同步收尾；若断网期间服务器已在落或已落，仍以服务器结果为准并记 `cancel_late:<请求号>` 警报（`gaps.md` 第 4 条）。

## 术语表

| 词 | 意思 |
|---|---|
| `apart` | 服务器对某台机器的主干分叉汇总：`main_in` 查出来的记 `apart:<机器>`，客户端经 `hello`/`client_alarms` 上报的记 `client_apart:<机器>`，两键互不覆盖。客户端分叉警报只有一格、只有 `rewound` 与 `main_conflict` 两个名字，不再写 `apart`（接上已分叉旧仓库时 `install` 也记 `main_conflict`；注：内核 `aigit status` 的 `mirror.state = "apart"` 指单机本地 `main` 分支和 `refs/aigit/main` 分开，与此不同） |
| `rewound` / `main_conflict` | 客户端唯一一格主干分叉警报（同一时间最多一条）：`rewound` 指服务器主干被 git 退回且本机主干仍带着被退掉的提交；`main_conflict` 指本机 `main` 分支提交与服务器主干冲突、无共同祖先、带非法落地说明行或接上时已分叉 |
| 信箱状态（`MailState`） | 两端与 `aigit-plugin-kit` 统一一套：`new`（待领）、`taken`（本机已领在跑，带口令）、`done`（跑成）、`failed`（失败）、`aborted`（中断不再重跑）、`dir_gone`（目录已删）。以服务器 `mail.db` 为准，客户端只留待报结果，确认即删 |
| 退回主干 vs 主干被退回 | `revert --to`（`rollback`）是经队列提交的有序退回；`rewound` 是主干被人用 git `reset`/强推改写 |

## 现在不做的

- 权限、验身份：所有人全部权限。以后放在传输那一层，内核只收到验过的名字。
- 一台机器先在本机落地、再整批送上去（“中心套中心”，见 `../../ideas.md`）。
- HTTP 和令牌：先只做 ssh。
- 几个服务器。
