# 网页总览（`aigit-web`）

后端在 [aigit-plus/aigit-web](../../aigit-plus/aigit-web/)，用 Go 写。`main.go` 处理命令，`service.go` 管启停和状态，`server.go` 启动服务，`routes.go` 和 `hub.go` 处理 HTTP 和事件推送。

`--version` 直接返回版本。`status` 只查登记和运行状态，服务就绪时再问 `/api/health`。底座从 git 公共目录调用 `_tick`，锁已被占用就返回，空闲时才查启动登记。只有 `_serve` 会组装页面、监听端口和收集仓库数据。

2026-12-27 起首页是[工作记录](work.md)，这一篇讲的总览在 `/overview`，页面上叫“仓库状况”。

多个工作目录、几十个 agent 同时干活时，在某一个目录里敲命令看不全，也不好盯。网页把整个仓库的情况摆在一页上，有变化马上刷新。

## 形状

- 一个插件，常驻服务（插件可以常驻，见 `AGENTS.md`），不进内核：单机多目录就能直接用；仓库里若已有别处记进来的改动，也会按机器标注出来。**强依赖 `aigit-card` 插件**：在 `release/plugins/web.json` 中声明 `"requires": {"card": "^0.4.0"}`，`install` 与 `start` 会先核对 `aigit-card` 已安装且已在当前仓库启用，否则明确报错 `missing_dependency`。
- 哪台机器都能跑。几个人共用一个服务器时，跑在服务器上，大家看同一个页面。
- 只经命令和 JSON 拿数据：`aigit request` 的 `changes` 请求、`aigit dirs`、`aigit queue ls`、`aigit agent sessions`、`aigit agent messages`、各插件的 `status --json`（统一的 `alarms`、`held` 字段，见 `../ideas.md` 的“统一的报警出口”），主干和它上面的说明直接读 git。服务后台跑 `aigit events --wait` 监听新事件并推给页面（不登记 `aigit.onEvent`），页面不轮询。
- 在仓库根目录运行 `aigit run -- go build ./aigit-plus/aigit-web`，页面和脚本随程序一起编入。

## 怎么打开

- 默认只听本机（`127.0.0.1:7171`），在 `aigit-web.listen` 里配，写 `地址:端口` 或只写端口；不是本机的地址（比如 `0.0.0.0`）拒绝，错误码 `not_local`。
- 只答 `Host` 是 `127.0.0.1`、`localhost`、`[::1]` 的请求（端口不看，`ssh -L` 转发时浏览器里的端口不一样），防别的网站借浏览器来读。
- 在别的机器上看服务器的页面，用 ssh 转发（`ssh -L`）。不另开对外的端口，不做登录，和“能 ssh 上服务器的人有全部权限”一致（见 `../core/not-doing.md`）。
- 开到网络上（比如手机直接打开）要令牌，和上游的 HTTP 一起放后面。

## 页面上有什么

- **多机同步。** 从本机的 `aigit multi status` 读取共有主干和各机器的位置。现状单里仍活跃的机器即使没有工作目录也会列出，显示最近更新时间、滞后和过期情况。测试区显示配置的运行机、环境与等待原因。见 [共用测试](../multi/facts.md)。
- **各机派工。** 打开总览或点“刷新”时读取各机的派工状态、忙闲、可用 agent、系统、版本和更新时间。发卡先选机器，再按这台机器提供的名单选 agent、模型和思考强度。每台机器单独记住上次的选择。派工明确关闭的机器不能选，未知时显示未知，交给命令核对。
- **任务卡。** 每张卡只列一次。点“进度”读完整改动、落地、待落地、请求、回复、日志和最近操作。详细信息还没传齐时保留已收到的内容和提示。卡片变化时重读正在看的进度，也能手动刷新。未关闭的卡可以补话、换机器、停止或继续。
- **谁在改什么。** 按机器、目录列出：谁（名字三段，见 `../core/names.md`）、在改哪些文件、闲着、忙着还是卡住了。
- **会撞的地方。** 改动之间、改动和主干之间的冲突，交叉检查挑出来的会坏的调用。
- **主干。** 排着的条目、最近的落地和结果；主干的测试好没好，坏了是哪次落地、谁在修。
- **报警和没送出的话。** 各插件的报警，还挂在目录上、没交给 agent 的话。
- **要人决定的事。** 摆出几个选项和各自的后果（原来“给人看的总览”那一条）。

没有内容的块（会撞的地方、报警、没送出的话、要人决定的事）不显示。没有会话、没有改动、也没有别的事的目录收成一行“N 个目录空着”，点开能看。

## 先后

1. 第一版只看不动手（已做）。
2. 第二版能动手：落地、重试、取消、撤回、给某个目录挂一句话（已做）。都调现有的命令，网页不另开后门。

统一的 `alarms`、`held` 和名字三段现已就位；个别插件未装或拿不到数据时，那一块写“没有数据”。

## 要测的

1. 两台机器、三个目录同时改：页面一两秒内显示每个目录在改什么、谁和谁撞了。
2. 主干测坏、修好：页面上的状态跟着变，不用刷新。
3. 服务停掉再起来：页面重连后补上中间的变化，不丢不重。
4. 一个插件没装：页面上那一块不显示，别的照常。
5. 第二版：网页上点落地，和命令行 `aigit land` 结果一样。

第 5 条和动手的别的测试在 `aigit-plus/aigit-web/tests/act.rs`（默认级）：在两个一样的仓库里各落地一次，一个用 `aigit land`、一个从网页，主干的树、落地提交的标题、落地次数、内核记下的事件都一样。

第一版的测试在 `aigit-plus/aigit-web/tests/web.rs`（默认级）：1 用一台机器上三个目录、经请求接口记进来的一个别的机器上的改动；2、4 用假的插件（改它的 `status` 输出）；3 停掉服务时记几个版本，重连后补上的序号正好是中间那些。

## 第一版怎么做的

### 命令

| 命令 | 做什么 |
|---|---|
| `aigit web install` | 经 `aigit plugin add web --status` 把 `web` 登记到 `aigit.status`（不自动起服务；幂等，加 `--json` 输出 `ok`、`installed`、`changed`） |
| `aigit web uninstall` | 服务在跑时先停掉，再从 `aigit.status` 撤掉登记（加 `--json` 输出 `ok`、`installed`、`changed`、`stopped`） |
| `aigit web start` | 没在跑就在后台起一个服务，等它能接收 HTTP 请求并写好 `server.json` 后给出地址。总览和工作记录由后台收集。已经在跑（或正在启动）就等其就绪后给出地址（`started: false`）。登记 `aigit.daemon.web`，由[定时核对](../plugins/daemon.md)在服务被杀后拉起 |

| `aigit web stop` | 撤掉启动登记，带着口令请服务自己退出（立即终止监听任务的 `aigit events --wait`），5 秒不退（或仍在启动窗口）就杀掉 |
| `aigit web status` | 是否已登记（`installed`）、在不在跑、是否正在启动（`starting`）、地址、进程号、推到第几个事件、连着几个页面。照插件的约定带 `alarms`（服务已就绪却问不通时有一条 `unreachable`）和 `held`（总是空的） |

每个仓库一个服务：靠数据目录下 `web/server.lock` 的文件锁保证只有一个，锁跟着进程走。占锁后先写 `"state": "starting"` 和当前进程号到 `web/server.json`（写到同目录的临时文件后改名），能接收 HTTP 请求时写成 `"state": "ready"` 和地址、口令。首份数据由后台收集。`start`、`stop`、`status` 在启动窗口里按真实进程号处理，不读崩溃留下的旧 `server.json`。日志在 `web/server.log`。服务不登记 `aigit.onEvent`，停服后没有事件钩子空跑。

服务锚定在稳定的主仓库顶层（普通仓库）或 git 公共目录（裸仓库）里跑命令，不绑在可删除的附属工作目录上。只跑看中心的命令，不跑 `aigit status`：它看的是一个目录，用不着。

### 配置

| 配置 | 默认 | 意思 |
|---|---|---|
| `aigit-web.listen` | `127.0.0.1:7171` | 听的地址，只能是本机；写 `0` 端口由系统挑（测试用） |
| `aigit-web.refresh` | `10` | 没有事件时隔多少秒重看一次；`0` 只靠事件 |
| `aigit-web.landings` | `15` | 最近的落地列几次 |

插件查找统一走命令行同一套 `aigit.pluginPath`（多值，绝对路径，先于 `PATH`）与两种路径配置 `aigit.<名字>.program`、`aigit.<名字>.registered`。服务启动后再把插件装进不在 `PATH` 里的目录，运行 `git config --add aigit.pluginPath <目录>` 立即生效、不用重启服务；不论排队的后台程序是由 `aigit-web` 还是别的 `aigit` 命令踢起，都能找到同一个插件。

### 拿数据和推送

- 后台监听任务直接跑内核的 `aigit events --since N --wait 30 --json`，有新事件就唤醒采集任务。只在有页面连着时监听，没人看时服务不跑任何周期性的命令。页面切到后台标签会断开，切回来从最后的序号接上，中间的事件由中心补齐。停服时立刻终止正在等待的子进程，不留孤儿进程。有页面连着时，被事件叫醒或到了 `refresh` 秒，就从记着的序号起读新事件，逐个推出去，再整理总览和工作记录，变了才推。一阵连着来的事件等 150 毫秒合成一次。没有页面连着时暂停周期重看，这时直接读接口，离上次整理超过 1 秒就在后台重看一次。读总览和工作记录时先给最近一次整理好的内容，需要刷新就叫醒后台线程。服务启动后，第一次采集完成前，接口返回 `loading: true`。
- 为什么还要隔一阵重看：插件的状态（测试测完了、会话忙闲、话送出去了）变了不发事件。只是服务在有页面打开时重看，页面不轮询。要省掉它，得给插件补一个“状态变了”的事件出口，这一版没做。
- 一次 `changes` 请求读取所有进行中改动的最新版、目录和冲突。首次见到的版本统一用 `git diff-tree --stdin` 列文件（每版最多展示 200 个），以后按提交复用。补查旧落地的缓存也有上限（256 条）。
- 普通刷新和重连按事件号补读。工作记录只在首次整理或重建时补读此前的历史，后续直接使用这一轮推送的事件。
- `agent status` 提供警报和待送数量。有待送消息时再用 `agent messages` 查正文，只显示本仓库发出的消息，按收件人当前所在的目录归组。大文件插件用摘要。同一轮查任务卡和派工时，把任务卡的回答直接交给 `dispatch status --from-card`，省去派工再次查询。其他插件的 `status` 查询沿用 `aigit status` 的调用约定。
- 网页并行查询登记在 `aigit.status` 的插件（网页自身除外），也会查 `agent`、`test`、`crosscheck`、`bigfile`、`mergedriver`。其他插件要在网页显示状态，需用 `aigit plugin add <名字> --status` 登记。只登记落地检查或事件处理的程序可以只从标准输入读请求。网页经 `aigit-go-kit` 按 `aigit.<名字>.program`、`aigit.<名字>.registered`、`aigit.pluginPath`、`PATH` 找程序。找不到或插件说 `installed: false` 且没有警报和留存话，算没装。查询失败报在 `errors` 里。一条命令最多等 10 秒。
- 页面连接时每秒核对插件状态快照，从每轮开始计时，整理工作记录的耗时也算在这一秒内。只重问依据变化的插件。常规总览和没有快照的插件沿用 `aigit-web.refresh`。设成 `0` 时只由事件和请求触发刷新。没有页面连接时暂停定时核对。快照格式见 [插件状态](../plugins/status.md)。
- 页面用 SSE 连着 `GET /api/stream`（同时最多 128 个连接，满时回 503）。事件带 `id`（aigit 的事件序号），总览不带。浏览器断线重连时带上最后一个 `Last-Event-ID`（自己重连时用 `?since=`），服务从中心补上中间的事件，再给现在的总览。事件存在中心里、不在服务里，所以服务重启过也补得上，不丢不重。补到一半读不出来时推一条 `gap`，页面上说明。

### 接口

| 地址 | 给什么 |
|---|---|
| `GET /`、`/api/work`、`/api/turn` | 工作记录，见 [work.md](work.md) |
| `GET /overview` | 总览页面（HTML、CSS、JS 手写，`go:embed` 编进程序） |
| `GET /api/state` | 现在的总览，JSON |
| `GET /api/stream` | SSE：`hello`（`id` 是现在的序号）、`aigit`（一个事件，原样）、`state`（新的总览）、`work`（工作记录变了）、`gap` |
| `GET /api/models` | 本机的 `aigit agent models --json` |
| `GET /api/models?all=1` | `aigit dispatch models --all-machines --json` 的 `machines` |
| `GET /api/models?on=<机器>` | `aigit dispatch models --on <机器> --json`，切换目标时重新读取 |
| `GET /api/card?id=<卡号>` | `aigit card show <卡号> --full --log --recent --json` |
| `GET /api/sessions` | 打开远端留言框时只读 `aigit message sessions --json` |
| `GET /api/health` | `pid`、`seq`、`clients` |
| `POST /api/stop` | 优雅退出（停掉监听和采集任务、断开 SSE 连接并清理 `server.json`）；要带 `server.json` 里的口令 |
| `POST /api/do` | 动手，见“第二版怎么做的” |

`/api/state` 的字段固定，只加不改：

- `seq`：总览看到第几个事件；`time`；`repo`。
- `machines[].sync` 来自现状单，含 `written`、`main`、`synced_shared`、`stale`、`missing`、`forgotten`、`facts`。`main.tests.shared` 来自 `aigit-test`。多机页面和接口用例见 `aigit-plus/aigit-web/tests/multi.rs`。
- `machines`：每台机器 `machine`（机器号，本机直接从中心 `{"op":"main"}` 的 `machine` 拿，不知道在哪的是 `null`）、`name`（三段名字里的机器名，没有是 `null`）、`local`、`dirs`。每个目录 `dir`、`branch`、`change`、`title`、`who`、`who_text`（照 `../core/names.md` 的写法，没有 `who` 退回 `name`）、`files`、`files_total`、`conflicts`、`versions`、`landed`、`updated`、`gone`、`agent`、`state`。本机的目录来自 `aigit dirs`，闲着的也列；别的机器上的、目录已经没了的进行中的改动按 `changes` 的 `dir.machine` 分，未知机器改动始终 `local: false`。
- 每个目录还有 `version`、`version_seq`：改动最新的一版和它的序号（第二版加的，落地按钮用）。
- `state`：`busy`、`idle`、`stuck`（按现状：有报警、和主干冲突或有未完成的要办话 `todo: true`；`agent.blocked` 只是历史累计次数，不把健康目录标成 `stuck`，页面上只作统计提示）、`none`（没有会话或会话结束了）；没装 `aigit-agent` 或别的机器上的目录是 `null`。忙闲取自 `agent sessions`。同一目录有会话正在工作或等待时显示 `busy`，全部空闲才显示 `idle`。
- `cards`：各机的派工卡，取自 `aigit card status --all-machines --json` 的 `sent`。读不到时是 `null`。
- `conflicts`：每对改动一项，`a`、`b`（和主干撞是 `null`）、`paths`、`since`。`crosscheck`：交叉检查还在的命中（`other` 为 `null` 时 `b` 是 `null`，已关闭改动优先从主干落地补全标题与三段名字），没装是 `null`。
- `main`：`commit`、`queue`（排着的条目）、`landings`（主干最近几步的提交：按第一父提交线的步排先后，同一步里由合并提交带进来的侧边提交跟在那一步下面，带 `change`、从 `Aigit-Machine`/`Aigit-Agent` trailer 读出的三段 `who`、`note` 和从说明里认出的 `tests`，已关闭改动也保留三段名字）、`tests`。`tests` 装了 `aigit-test` 用它的 `status`（`state` 是 `pass`、`fail`、`flaky`、`unknown`，`failures` 读 `culprit` 对象生成 `culprit_landing`（含 `external`）对上落地的改动，超出最近 `landings` 窗口时按提交号补查，改动还开着就是 `fixer`；仅 `flaky` 不触发 `tests_failing` 决策），没装退回主干提交上 `tests: pass|fail|flaky` 的说明，都没有是 `null`。
- `alarms`、`held`：各插件的 `alarms`、`held` 合在一起，每项加 `plugin`；`aigit-agent` 等带 `dirs` 的插件收完每个目录下面的条目后，仍保留顶层不带 `dir` 的仓库级报警（如 `corrupt_state`），不重复收目录级汇总。坏了的落地前检查取自 `aigit queue ls` 的 `alarms`，`kind` 是 `hook_infra`，`plugin` 是检查程序名。
- `decisions`：要人决定的事，每项 `kind`、`title`、`detail`、`since`、`options`（`label`、`effect`）。一条规则：挑出光靠 agent 办不了的。现在有四种：会话结束了还有没办完的事（`session_ended` 报警）、排着的条目在等检查程序回答（`waiting`）、主干测坏了却没人在修（`tests_failing`）、改动还开着目录却没了（`dir_gone`）。第一版只列出来。
- `plugins`：问过的插件，`state` 是 `ok`、`missing`、`failed`。`errors`：没成的命令，`what` 和 `message`。

拿不到的那一块是 `null`，页面上写“没有数据”；没装的插件那一块（交叉检查、忙闲、测试）不显示。

### 还没做

- 开到网络上要的令牌。
- 插件状态变了的事件出口（见上面“为什么还要隔一阵重看”）。

## 第二版怎么做的

### 一个动手的接口

`POST /api/do`，请求体 `{"op": …}`，一套规则：只调现有的命令，命令的回答原样放在 `answer`。

| `op` | 要的字段 | 跑的命令 |
|---|---|---|
| `land` | `change`，`version`（不给是最新一版） | `aigit request`，请求 `{"protocol":2,"op":"enqueue","change","version","message":""}` |
| `retry`、`cancel` | `entry` | `aigit queue retry <号>`、`aigit queue cancel <号>` |
| `revert` | `landing`（主干上的落地提交） | `aigit revert <提交> --no-wait` |
| `tell` | `dir` 或 `change`，`to`、`text`、`todo`、`paths` | 未给地址时从 `agent files --wrote` 选写入者，按文件及轮末条件调用 `agent say` |
| `card` | `goal`、`to`、`model`、`effort`，可选 `done_when`、`bounds`、`files`、`on` | `aigit card new --by=web --goal=… --to=…`，见[派工](dispatch.md) |
| `card-stop`、`card-continue` | `card`，继续时可选 `say` | `aigit card stop <卡号>`、`aigit card continue <卡号> [--say=…]` |
| `card-say` | `card`、`text` | `aigit card say <卡号> --text <正文>` |
| `card-move` | `card`、`on` | `aigit card move <卡号> --on <机器>` |
| `message` | `on`、`to`、`text`，可选 `path`、`todo` | `aigit message send <机器> <正文> --to-agent <宿主>/<会话号> [--path <文件>] [--todo] --json` |

- 落地不跑 `aigit land`：它先在那个目录里 `sync`，会动 agent 正在用的文件，也够不着别的机器上的目录。发的是 `aigit land` 发的同一个 `enqueue`，说明留空（用改动的标题），所以主干上的结果一样；落的是页面上看到的那一版，目录里还没记下的修改不算。那个目录之后照常跟主干。
- 排进队的（落地、重试、撤回）照 `aigit land` 那样等结果：隔一会儿发一次 `{"protocol":2,"op":"queue","entry":<号>}`，2 秒没动就在后台拉一个 `aigit queue run`，最多等 120 秒。到时还在队里就说 `pending`，结果随事件推到页面。
- 挂话只挂本机 `aigit dirs` 列出的目录，别的机器上的目录显式拒绝。每句话一个新键，不顶掉之前挂的。没装 `aigit-agent` 时命令失败，原因照样给页面。
- 远端留言从“各机派工”或远端目录打开。按机器选已有会话，文件栏填一个仓库内路径，保留路径中的空格。勾选“要它办的事”才传 `--todo`。留言或补话已保存、还在等同步时，操作记录显示“排上了”。换机器、停续等操作的回执在卡片进度里看。
- 回答的字段固定：`ok`、`op`、`command`、`answer`、`entry`（排进队的条目最后的样子）、`pending`、`error`、`message`。落了、主干已有、检查程序说要等算成；被拒是 `rejected`，取消是 `canceled`，`message` 照内核的 `reason` 和 `detail` 说。命令自己报错时 `error`、`message` 用它的；若报错提到“没有找到程序”且尚未说明，附带一句提示配 `git config --add aigit.pluginPath <目录>`（立即生效、不用重启服务）。请求本身不对（字段缺、号不是十六进制、`op` 不认）是 400 `usage`，什么也不跑。改动号、提交号只认十六进制，不会被当成命令的选项。
- 做完马上唤醒采集任务，不等事件。

### 怎么防别的网页

服务只听本机，可别的网页也能让浏览器往 `127.0.0.1` 发请求。只看的接口照旧只查 `Host`。`/api/do` 做任何事之前一条条查，哪条不对都回 403、什么也不做：

1. `Host` 是本机的名字（防 DNS 重绑定）。
2. 必须带 `Origin`，而且就是 `http://` 加上 `Host`。浏览器发 POST 一定带它；`ssh -L` 转发时两边一起变，照样对得上。
3. 带了 `Sec-Fetch-Site` 的要是 `same-origin`。
4. `Content-Type: application/json`，加口令头 `X-Aigit-Web-Token`：别的网站发这样的请求要先预检，服务不答应预检。
5. 口令对得上。服务每次起来新生成一个（操作系统给的 128 位随机数），写进 `server.json`，放进发给页面的 HTML 的 `<meta>`。别的网站读不到这个页面，也就拿不到。`stop` 用的也是它。

所有回答都带 `X-Frame-Options: DENY` 和 `frame-ancestors 'none'`，别的网页不能把总览嵌进去骗人点按钮。用 curl 动手要自己带上 `Origin` 和 `server.json` 里的口令：能读这个文件的人本来就有全部权限。

### 页面上

- 按钮在相关的那一行：目录那行“落地”“挂一句话”（本机、装了 `aigit-agent`），排着的条目“重试”“取消”，最近的落地“撤回”。用鼠标时停到那一行才显示。
- 点了先弹确认框，说清会做什么：落地哪个改动的第几版、哪个目录、有没有冲突；撤回哪次落地。撤回回不去，要先勾上“我知道这一步回不去”才能点。
- 结果列在“刚才的操作”里：成没成、跑的命令、`message`，命令的回答可以展开看原样。之后的变化随事件推来，不轮询。
