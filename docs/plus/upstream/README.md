# `aigit-upstream`：几台机器、几个人共用一个主干

第一版已做，在 `aigit-plus/aigit-upstream`。这一篇讲设计，“这一版还没做的”列出和设计不一样、还没做到的地方；实现的细节在 `impl.md`；Lean 模型找出的几处缺口（断网太久、取消、结果存在哪、主干被退回……）怎么定的，在 `gaps.md`。

## 要做到的

几个人、各自几台机器上的 agent 共用一个主干：别的机器上的改动几秒内看得见，冲突照样早发现，落地照样只排一个队。一个人的几台机器是同一个模型里只有一个人的情况。断网时本机照常干活，只是不落地。

权限和安全这一版不管：能 ssh 上服务器的人有全部权限。名字照 `../../core/names.md` 记三段（主人、机器、agent），不验身份。

插件叫 `aigit-upstream`，不叫 `aigit-sync`：`aigit sync` 已经是内核的命令（并入主干）。

## 形状

- **服务器上一个普通的 aigit 中心，就是上游。** 一个仓库（可以是裸仓库，见验收 93）加上 aigit。它收所有机器的版本，算冲突，排队，落地前问 hook，推进主干。主干只在这里推进，“已落地”只由它产生（`../../core/README.md` 的四条照旧）。落地之后的测试（`aigit-test`）也装在这里，测一遍就够。
- **每台机器上的本机中心照旧。** 本机的工作目录只和它打交道；`aigit-agent`、`aigit-crosscheck` 这些插件不为多机改。**不要跨机或跨目录拷贝 `.git/aigit/`**（每台机器应各自 `git clone` 并运行 `aigit init` 生成独立机器号）；如果两台机器共用了同一个机器号，同步时会被认出并报 `duplicate_machine` 警报、拒绝同步，需要删掉重复仓库的 `.git/aigit/` 重建中心。
- **`aigit-upstream` 装在每台机器上，是一个常驻服务，在两个中心之间搬东西。** 它是插件，不进内核：内核照旧不常驻，用的是现有的插件来往方式（`../../plugins/README.md`），加上 git 自己的推送和拉取。服务器那边的入口是 `aigit-upstream serve`，经 ssh 叫起。

为什么不只放一个普通的 git 远端（比如一个 GitHub 仓库）、让各台机器自己去抢着推主干：那样落地前的检查和测试只能在各人自己的机器上跑，漏装一台就绕过去了。几个人共用一个主干，要有一个地方统一排队、统一检查。

## 怎么连

照 git 的做法：配置 `aigit-upstream.remote` 写一个 git 远端的名字（`git remote add` 加的那种，地址是 `ssh://…` 或 `主机:路径`），并用 `aigit-upstream.role`（`client` / `server`，默认不写按配置推导，矛盾时显式报冲突）区分客户端与服务器角色。未配 `remote` 且未装客户端钩子时不同步，和现在一样只在本机；停用客户端需运行 `aigit upstream uninstall`（单删 `remote` 会因 `aigit.landHere false` 报角色冲突并提示 `uninstall`）。

- **git 对象**（版本提交、主干）用 git 自己的推送和拉取传，走 git 的 ssh 设置。
- **一条常连的 ssh**：本机服务用 ssh 叫起服务器上的 `aigit-upstream serve <仓库路径>`（像 git 推送时叫起 `git-receive-pack`），连上就一直开着。往上一行一个请求，`serve` 持有一条 `aigit request --stream` 把转发请求原样交给服务器上的中心（流断了重开），另外加信箱的操作；往下，服务器那边一有事（别的机器记了版本、主干前进、落地有了结果、信箱来信）就推一行下来，不用本机去问。服务器上不用另起监听端口的服务，`serve` 跟着这条连接活着。
- **断了就重连**：隔一阵再连，越隔越久，最长一分钟；连上后按服务器的事件序号接着读，补上断开期间漏掉的。
- **测试时**用 `aigit-upstream.ssh`（照 `GIT_SSH_COMMAND`）换成本地命令，不连真服务器。

## 往上送什么

**版本。** 本机每个改动最新的一版：推到服务器的 `refs/aigit/v/<改动号>/<提交号>`，再在服务器上 `publish`。`previous` 写上次送到服务器的那一版（服务器只认接着它最新那版的，验收 10），`dir` 照原样，机器号就是本机的。平时两次同步之间的中间版本不送（冲突只看最新一版）；但已经请求落地的中间版本会按本机先后顺序补送再送最新一版，保证该版精确落地且服务器版本顺序不倒挂。本机关掉的改动，在服务器上也 `close`。

**落地与撤回请求。** `aigit upstream install` 给本机中心设上 `aigit.landHere false`（内核从根本上不自己推进主干，见 `gaps.md` 第 7 条），并把 `aigit-upstream` 登记在本机的 `aigit.preLand`、`aigit.onEvent` 与 `aigit.status`；普通落地、单次撤回（`revert`）和退回主干（`revert --to`，带着本机看到的主干 `upto`）走同一套转发。本机的处理程序问到它时：

1. 记下请求并回答“还要等”，同时带 `auto: true` 与 `ask_cancel: true`（原因：在服务器上排队），本机不落地。带 `auto: true` 后本机 `aigit land` 返回退出码 0 并说明“已交给 aigit-upstream，会自动收尾”，`aigit queue wait` 会接着等到远端收尾或超时；之后本机 `queue cancel`、关改动或原位换版本时，内核以 `stage: "cancel"` 先问：已经送上服务器的先等服务器确认取消（总预算 15 秒、不阻塞等 `pass.lock`，抢不到锁立刻答 `cancel_pending`），服务器已经在落/已落或同一版还有别的机器在排就拒绝（取消报 `cancel_refused`，原位换版本报 `held` 且 `aigit land` 退出码 2），断网或连不上则答 `cancel_pending`（原位换版本同样报 `held`）等重连收尾（`gaps.md` 第 4 条）。
2. 本机服务把版本送上去，在服务器上 `enqueue` 或 `revert`（单次撤回和退回主干带上本机发起人 `who`；同一改动本机多条待发落地请求时只发最新一版）。请求号用本机这条排队记录的号加上目标（`up/<机器>/<号>/<版本>`、`up/rev/…`、`up/rb/…`），内核排队记录持久保存它，断了重发或丢库恢复后只按精确请求号认（`new` 行也翻全队列），不会排两次也不会误认旧记录（`gaps.md` 第 2、3 条）。
3. 服务器有了结果：
   - 落了：本机拉回主干认出来（见下面“往下拿什么”）；若落地在同步前已被撤回或退回、导致本机条仍停在 `waiting` 且服务器主干上该版已不在，本机 `retry` 给出明确拒绝原因收尾，不挡住同版本重提；若本机主干分叉/带退回提交导致服务器主干上仍落着该版但本机跟不上，留在 `settling` 并在 `aigit upstream status` 说明原因与 `aigit upstream reset` 解法。
   - `noop`：先跟上主干再 `aigit queue retry`，让本机自然结成 `noop`。
   - `canceled`（或被更新版本在服务器原位顶替）：核对本机版本未变后调本机 `aigit queue cancel` 结成 `canceled`。
   - `rejected`（含服务器拒绝收下的 `main_moved`、`replaced` 等）：`aigit queue retry` 让本机重问，这次回答不放行，原因照抄服务器的。

服务器的结果由那条常连的 ssh 推下来，本机服务收到就处理。

**本机 `main` 分支上用 git 做的提交。** 推到服务器的 `refs/aigit/upstream/in/<机器号>`，再经 `main_in` 交给服务器照它自己的规则并进主干（`../../core/main-branch.md`），随后随主干拉回来。

## 往下拿什么

**主干。** 拉服务器的 `refs/aigit/main`，把本机主干移过去。只往前移：服务器主干包含本机主干时才移；本机有还没送上去的提交（上一条），先送上去再拉。主干被别人移动，本机中心本来就照常工作，并按主干历史认出哪些版本落了地（验收 11、14、93），在服务器上排着的那条请求，本机的记录也就记成已落地。

**别的机器的版本。** 拉服务器上别的机器的改动的最新一版，在本机中心 `publish` 进来。改动号是随机的，各机不会撞；`dir` 是它们那台机器的，本机说不了在不在（`gone` 是 `null`）。这样本机中心自己就会算本机改动和它们的冲突，发出平常的事件，`aigit-agent` 照常把话挂在文件上。服务器也算同样的冲突，排队落地以服务器的为准；本机算的是给本机的 agent 看的。别的机器关掉的改动，本机也 `close`；服务器上直接关掉了本机自己的改动时，本机最新版等于已送出版本且无在途请求就跟着关，本机已有未送新版本时不关、记警报 `server_closed:<改动>`。

**给本机目录的话（信箱）。** 服务器上的插件要对别的机器上的目录说话，比如 `aigit-test` 的“请修”，现在会因为目录在别的机器上留在 `held` 里（`dir_remote`）。`aigit-upstream` 给每台机器一个信箱：

- 服务器上的插件用 `aigit upstream at <改动号> [--stdin] [--input-json] -- <aigit 命令的参数…>`（`kit::tell` 走 `--input-json --json` 结构化往来），比如 `aigit upstream at 3f9a --stdin -- agent tell --key aigit-test --todo --paths-from - --text …`：这个改动的目录在哪台机器，就把这条命令（含可选标准输入）放进那台机器的信箱，返回信件号与信箱标识 `mail_box`；目标目录就在服务器本机时直接运行，失败时退出码非 0 并按插件规范返回 `ok: false`/`error`/`message` 及 `data.*`。改动没记着目录，报 `dir_unknown`，不放。
- 那台机器的本机服务收到后，先查目录在不在并向服务器 `mail_take` 登记 `taken`（扛住本机 `state.db` 丢失），再在那个目录里运行 `aigit -C <目录> <参数…>`（透传标准输入；输出为带布尔 `ok` 的 JSON 对象时按 `ok` 判成败，否则按退出码），跑完回报服务器，服务器确认后删掉本机 `state.db:mail` 中的待报记录（若 `mail_done` 回包丢失，下次同步自动补报）。信的状态全仓统一用服务器那一套（`new`、`taken`、`done`、`failed`、`aborted`、`dir_gone`），以服务器 `mail.db` 为准；客户端只记自己正在跑（带口令的 `taken`）或尚未回报的结果。信箱带持久随机标识，信箱更换时所有信箱请求统一回 `ok: false, error: "stale_mailbox"`，客户端丢弃旧信箱待报结果并写日志；两端按同一规则在 30 天后清理已结束的信（`done`/`failed`/`aborted`/`dir_gone`）。目录确实没了回报 `dir_gone`，留在服务器的 `aigit upstream status` 里；查本机改动遇到瞬时错误留待下次重试。本机未回报的信出现在本机 `aigit upstream status`（`local_mail:<状态>:<号>`），服务器上停在 `new`/`taken` 超过 `alarmAfter` 报 `mail:stale:<号>`，不认识的状态值报 `mail:unknown:<号>` 且可 `dismiss`。放信的插件按 `aigit upstream mail show <号> --json` 查完整载荷、精确终态与 `dismissed`（区分已清除的失败信与已跑完的 `done`），也可用 `aigit upstream mail ls` 查看摘要列表；只读查询均不建库、不建锁、不切 WAL。
- 只能放 aigit 的命令，不能放任意程序。
- `aigit-test` 遇到目录在别的机器上时改用 `at --stdin -- agent tell … --paths-from -` 和 `mail show <号> --json` 闭环（校验 `mail_box`/`change`/`dir` 与确认调用的 `confirmed: true`，发 `--checking` 前也先查上一封回执），之后的撤话、确认、`--checking` 也一样；没装 `aigit-upstream`（命令起不来或报错）时照旧留在 `held` 里（`dir_remote`）。话照旧不插话：到了本机，由 `aigit-agent` 按它的规矩说；那台机器上的 agent 全闲着时，照常叫醒（`../agent/wake.md`）。

## 本机服务

- **谁来起。** 照 git 的 `fsmonitor--daemon`：配了 `aigit-upstream.remote` 之后，本机第一次需要同步时由插件拉起（它登记在本机 `aigit.onEvent` 并按正向事件清单订阅 `aigit.upstream.events`，被告诉事件时看一眼服务在不在），之后一直跑着；也可以用 `aigit upstream start|stop`。每个仓库一个，靠文件锁保证只有一个。
- **往上。** 本机有事件（记了版本、请求了落地……）就被告诉，攒 `aigit-upstream.interval` 秒（默认 1）一起送。
- **往下。** 服务器推下来的马上处理：拿进别的机器的版本、移动主干、在目录里运行信箱里的命令、`queue retry`。别的机器上的改动一两秒内就到；一台机器上的 agent 全闲着，服务器来的“请修”照样马上挂到那个目录上。
- **服务没在跑**（被停了、还没起来）：不丢东西，只是晚。本机照常干活，攒着的版本和请求等它起来再送。
- **不想常驻也能用**：`aigit upstream` 在前台连一次、送一次、拿一次就退出。测试也用它。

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
| `aigit-upstream`（服务器端状态） | 服务器 | 运行 `aigit upstream install --server` 设 `aigit-upstream.role = server` 并只登记到 `aigit.status`，让服务器的 `aigit status` 展示异常/滞留信、掉线机器、`duplicate_machine`、`apart` 与 `lands_here_disabled` 警报（不设 `aigit.landHere false`，退役机器可用 `aigit upstream machine forget <前缀>` 注销） |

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
- 断网时取消已经送上服务器的请求拿不到服务器即时答复，内核留在 `cancel_pending` 等重连后由同步收尾；若断网期间服务器已经落了，仍以服务器主干为准并记 `cancel_late` 警报（`gaps.md` 第 4 条）。
- 裸服务器仓库如果没有关联工作目录，内核 `aigit status` 仍要求在工作目录里运行；这类纯裸仓需直接看 `aigit upstream status`，带工作目录的服务器运行 `aigit upstream install --server` 后即可在 `aigit status` 里看到服务器端警报。

## 术语表

| 词 | 意思 |
|---|---|
| `apart` | 只指服务器对某台机器的主干分叉汇总：`main_in` 查出来的记 `apart:<机器>`，客户端经 `hello`/`client_alarms` 上报的记 `client_apart:<机器>`，两键互不覆盖。客户端自身按原因分别记 `rewound` 与 `main_conflict`（注：内核 `aigit status` 的 `mirror.state = "apart"` 指单机本地 `main` 分支和 `refs/aigit/main` 分开，与此不同） |
| `rewound` / `main_conflict` | 客户端主干分叉警报：`rewound` 指服务器主干被 git 退回且本机主干仍带着被退掉的提交；`main_conflict` 指本机 `main` 分支提交与服务器主干冲突、带非法落地说明行或双方分叉 |
| 信箱状态（`MailState`） | 两端与 `aigit-plugin-kit` 统一一套：`new`（待领）、`taken`（本机已领在跑，带口令）、`done`（跑成）、`failed`（失败）、`aborted`（中断不再重跑）、`dir_gone`（目录已删）。以服务器 `mail.db` 为准，客户端只留待报结果，确认即删 |
| 退回主干 vs 主干被退回 | `revert --to`（`rollback`）是经队列提交的有序退回；`rewound` 是主干被人用 git `reset`/强推改写 |

## 现在不做的

- 权限、验身份：所有人全部权限。以后放在传输那一层，内核只收到验过的名字。
- 一台机器先在本机落地、再整批送上去（“中心套中心”，见 `../../ideas.md`）。
- HTTP 和令牌：先只做 ssh。
- 几个服务器。
