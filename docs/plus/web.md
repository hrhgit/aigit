# 网页总览（`aigit-web`）

第一版（只看不动手）已做，在 `aigit-plus/aigit-web`；第二版（能动手）还没做。负责人 2026-12-07 定的：多机同步配一个网页前端，原来排在最后的“给人看的总览”一起做进去。

几台机器、几个人、几十个 agent 同时干活时，在某一台机器上敲命令看不全，也不好盯。网页把整个仓库的情况摆在一页上，有变化马上刷新。

## 形状

- 一个插件，常驻服务（插件可以常驻，见 `AGENTS.md`），不进内核，也不属于 `aigit-upstream`：单机也能用；接了上游，本机中心里已经有别的机器的版本，同一个页面就看得到所有机器。
- 哪台机器都能跑。几个人共用一个服务器时，跑在服务器上，大家看同一个页面。
- 只经命令和 JSON 拿数据：`aigit ls`、`aigit show`、`aigit dirs`、`aigit queue ls`、`aigit agent status --json`、各插件的 `status --json`（统一的 `alarms`、`held` 字段，见 `../ideas.md` 的“统一的报警出口”），主干和它上面的说明直接读 git。有事件就推给页面（登记在 `aigit.onEvent`），页面不轮询。
- 页面和脚本编进程序里，`cargo build` 就能出，不引入另一套前端构建工具。

## 怎么打开

- 默认只听本机（`127.0.0.1:7171`），在 `aigit-web.listen` 里配，写 `地址:端口` 或只写端口；不是本机的地址（比如 `0.0.0.0`）拒绝，错误码 `not_local`。
- 只答 `Host` 是 `127.0.0.1`、`localhost`、`[::1]` 的请求（端口不看，`ssh -L` 转发时浏览器里的端口不一样），防别的网站借浏览器来读。
- 在别的机器上看服务器的页面，用 ssh 转发（`ssh -L`）。不另开对外的端口，不做登录，和“能 ssh 上服务器的人有全部权限”一致（见 `../core/not-doing.md`）。
- 开到网络上（比如手机直接打开）要令牌，和上游的 HTTP 一起放后面。

## 页面上有什么

- **谁在改什么。** 按机器、目录列出：谁（名字三段，见 `../core/names.md`）、在改哪些文件、闲着、忙着还是卡住了。
- **会撞的地方。** 改动之间、改动和主干之间的冲突，交叉检查挑出来的会坏的调用。
- **主干。** 排队的请求、最近的落地和结果；主干的测试好没好，坏了是哪次落地、谁在修。
- **报警和没送出的话。** 各插件的报警，还挂在目录上、没交给 agent 的话。
- **要人决定的事。** 摆出几个选项和各自的后果（原来“给人看的总览”那一条）。

## 先后

1. 第一版只看不动手（已做）。
2. 第二版能动手：落地、重试、撤回、给某个目录挂一句话。都调现有的命令，网页不另开后门。

原来排在多机同步之后。第一版先做了：统一的 `alarms`、`held` 和名字三段有就用，没有就退回旧字段，那一块写“没有数据”。

## 要测的

1. 两台机器、三个目录同时改：页面一两秒内显示每个目录在改什么、谁和谁撞了。
2. 主干测坏、修好：页面上的状态跟着变，不用刷新。
3. 服务停掉再起来：页面重连后补上中间的变化，不丢不重。
4. 一个插件没装：页面上那一块不显示，别的照常。
5. 第二版：网页上点落地，和命令行 `aigit land` 结果一样。

第一版的测试在 `aigit-plus/aigit-web/tests/web.rs`（默认级）：1 用一台机器上三个目录、经请求接口记进来的一个别的机器上的改动；2、4 用假的插件（改它的 `status` 输出）；3 停掉服务时记几个版本，重连后补上的序号正好是中间那些。第 1 条“两台机器”的真场景等 `aigit-upstream` 做了再补。

## 第一版怎么做的

### 命令

| 命令 | 做什么 |
|---|---|
| `aigit web start` | 没在跑就在后台起一个服务，等它整理出第一份总览、写好 `server.json` 再返回，给出 `url`。顺带登记 `aigit.onEvent`。已经在跑就只给出地址（`started: false`） |
| `aigit web stop` | 带着口令请服务自己退出，5 秒不退就杀掉 |
| `aigit web status` | 在不在跑、地址、进程号、推到第几个事件、连着几个页面。照插件的约定带 `alarms`（服务在跑却问不通时有一条 `unreachable`）和 `held`（总是空的） |
| `aigit web install`、`uninstall` | 只登记、撤掉 `aigit.onEvent` |

每个仓库一个服务，照 `upstream.md` 的本机服务：靠数据目录下 `web/server.lock` 的文件锁保证只有一个，锁跟着进程走。地址、进程号、口令写在 `web/server.json`，日志在 `web/server.log`。服务没在跑时 `on-event` 什么也不做，不替人起服务：总览是看的时候才要。

服务在 `start` 时所在的工作目录里跑命令（`aigit agent status` 要在工作目录里跑；不在工作目录里就用 git 公共目录）。只跑看中心的命令，不跑 `aigit status`：它看的是一个目录，用不着。

### 配置

| 配置 | 默认 | 意思 |
|---|---|---|
| `aigit-web.listen` | `127.0.0.1:7171` | 听的地址，只能是本机；写 `0` 端口由系统挑（测试用） |
| `aigit-web.refresh` | `10` | 没有事件时隔多少秒重看一次；`0` 只靠事件 |
| `aigit-web.landings` | `15` | 最近的落地列几次 |

### 拿数据和推送

- 一个线程负责拿数据：`on-event` 敲门（`POST /api/poke`）或到了 `refresh` 秒，就从记着的序号起读新事件（`aigit events --since`），一个个推出去，再整理一遍总览，变了才推。一阵连着来的事件等 150 毫秒合成一次。
- 为什么还要隔一阵重看：插件的状态（测试测完了、会话忙闲、话送出去了）变了不发事件。只是服务在重看，页面不轮询。要省掉它，得给插件补一个“状态变了”的事件出口，这一版没做。
- 每个进行中的改动跑一次 `aigit show`、对它最新的一版跑一次 `git diff-tree` 列文件（最多 200 个）；`ls` 里版本数、冲突数、落地数都没变、也没有新事件提到它时用上次的，不重跑。
- 要问的插件：登记在 `aigit.preLand`、`aigit.onEvent` 里的，加上 `agent`、`test`、`crosscheck`、`bigfile`、`mergedriver` 里 PATH 上有程序的，几个一起问。PATH 上没有、或者它说 `installed: false`，算没装；装了但没成，算坏了，报在 `errors` 里。一条命令最多等 10 秒。
- 页面用 SSE 连着 `GET /api/stream`。事件带 `id`（aigit 的事件序号），总览不带。浏览器断线重连时带上最后一个 `Last-Event-ID`（自己重连时用 `?since=`），服务从中心补上中间的事件，再给现在的总览。事件存在中心里、不在服务里，所以服务重启过也补得上，不丢不重。补到一半读不出来时推一条 `gap`，页面上说明。

### 接口

| 地址 | 给什么 |
|---|---|
| `GET /` | 页面（HTML、CSS、JS 手写，`include_str!` 编进程序） |
| `GET /api/state` | 现在的总览，JSON |
| `GET /api/stream` | SSE：`hello`（`id` 是现在的序号）、`aigit`（一个事件，原样）、`state`（新的总览）、`gap` |
| `GET /api/health` | `pid`、`seq`、`clients` |
| `POST /api/poke` | 叫服务去读新事件（`on-event` 用） |
| `POST /api/stop` | 退出；要带 `server.json` 里的口令 |

`/api/state` 的字段固定，只加不改：

- `seq`：总览看到第几个事件；`time`；`repo`。
- `machines`：每台机器 `machine`（机器号，不知道在哪的是 `null`）、`name`（三段名字里的机器名，没有是 `null`）、`local`、`dirs`。每个目录 `dir`、`branch`、`change`、`title`、`who`、`who_text`（照 `../core/names.md` 的写法，没有 `who` 退回 `name`）、`files`、`files_total`、`conflicts`、`versions`、`landed`、`updated`、`gone`、`agent`、`state`。本机的目录来自 `aigit dirs`，闲着的也列；别的机器上的、目录已经没了的进行中的改动按 `show` 的 `dir.machine` 分。
- `state`：`busy`、`idle`、`stuck`（有报警、和主干冲突或落地被挡过）、`none`（没有会话或会话结束了）；没装 `aigit-agent` 或别的机器上的目录是 `null`。忙闲看 `aigit agent status` 的 `idle`，旧版没有时看最近一次 hook 是不是在 2 分钟内。
- `conflicts`：每对改动一项，`a`、`b`（和主干撞是 `null`）、`paths`、`since`。`crosscheck`：交叉检查还在的命中，没装是 `null`。
- `main`：`commit`、`queue`（排队的请求）、`landings`（主干第一父提交线上最近的提交，带 `change`、`who`、`note` 和从说明里认出的 `tests`）、`tests`。`tests` 装了 `aigit-test` 用它的 `status`（`state` 是 `pass`、`fail`、`unknown`，`failures` 里的 `culprit_landing` 对上落地的改动，改动还开着就是 `fixer`），没装退回主干提交上 `tests: pass|fail` 的说明，都没有是 `null`。
- `alarms`、`held`：各插件的 `alarms`、`held` 合在一起，每项加 `plugin`；`aigit-agent` 的在每个目录下面，加上 `dir`。
- `decisions`：要人决定的事，每项 `kind`、`title`、`detail`、`since`、`options`（`label`、`effect`）。一条规则：挑出光靠 agent 办不了的。现在有四种：会话结束了还有没办完的事（`session_ended` 报警）、落地请求在等插件回答（`waiting`）、主干测坏了却没人在修（`tests_failing`）、改动还开着目录却没了（`dir_gone`）。第一版只列出来。
- `plugins`：问过的插件，`state` 是 `ok`、`missing`、`failed`。`errors`：没成的命令，`what` 和 `message`。

拿不到的那一块是 `null`，页面上写“没有数据”；没装的插件那一块（交叉检查、忙闲那一列、测试）不显示。

### 还没做

- 第二版的动手。
- 开到网络上要的令牌。
- 插件状态变了的事件出口（见上面“为什么还要隔一阵重看”）。
