# 上手、命令、配置、状态和警报

`aigit-multi` 负责主干和传输。需要共享草稿、共用主干测试或配置远端检查时，可分别接入 [版本](versions.md)、[测试](facts.md)、[自建远端](server.md) 和 [GitHub](github.md)。

## 上手：每件事一条命令

默认的安装包带着 `aigit-multi`（支持 Linux、Windows 和 macOS，见 `../release.md`）；用 `install.sh` / `install.ps1` 装完后即可直接用，升级和退回时随 `current` 一起切换。升级后同步程序下一轮自己换成新版本，不用手工停。

两台机器可从一个空的专用裸仓库开始。下面用两台都能访问的路径演示，远程机器可换成 SSH 地址。

```sh
# 远端建空裸仓库（须带 --initial-branch=main，否则默认 HEAD 指向 master）：
git init --bare --initial-branch=main /srv/demo.git

# 机器 1（已有 git 仓库和至少一个提交；新建仓库时分支名须与远端一致，如 git init -b main 或按远端的来；不传 --machine-name 默认用主机名）：
aigit setup --remote /srv/demo.git --machine-name laptop

# 机器 2（克隆后一条命令配齐中心、插件、机器名与多机同步）：
git clone /srv/demo.git demo
cd demo
aigit setup --remote origin --machine-name desktop
```

两台都通过 `aigit setup` 接入，本机插件（含 `aigit-mergedriver`）自动装成一致，合并规则指纹自然对齐。机器名存在本仓库 `aigit.machineName`（不传 `--machine-name` 时沿用已有配置或默认主机名），随时可用 `git config aigit.machineName <名字>` 修改（详见 `../core/names.md`）。

## 选模式

| 接入命令示例 | 效果 |
|---|---|
| `aigit setup --remote origin --main-only` | 仅推送主干，适合只允许主分支的远端 |
| `aigit setup --remote origin --no-drafts` | 共用主干、现状单和已登记的事实，例如测试结论 |
| `aigit setup --remote origin --drafts` | 还会共享未落地版本和工作目录信息，能提前发现冲突 |
| `aigit multi install origin --notify --also laptop` | 已有中心接入，订阅变化和对象，增设只拉来源 |
| `aigit multi install origin -n` | 预演，输出计划和机器信息 |

普通远端初次安装默认共享草稿，`setup --remote` 和 `multi install` 重跑时沿用原选择。切换模式请明确给出一个模式选项。`--main-only` 限制以后的收发，早先已推到远端的引用仍然存在。需要清掉原来的草稿与现状单时，在仍启用现状单时先 `multi uninstall`，再按所需模式接入。启用 `--also` 和推前候选检查需要现状单。

`--also` 可重复指定，先用 `git remote add` 登记对应远端。每个来源各用一条连接。订阅失败的来源改用轮询。升级顺序和各连接的状态见[自建远端](server.md#升级顺序)。同步程序在登录后自动启动、被杀后再起来，靠 `aigit setup` 默认装的[后台底座](../plugins/daemon.md)。暂停期间不会自己起来。

`aigit multi install <远端>` 里的 `<远端>` 是 git 远端名（传 URL 且未配置该远端时报 `usage`）。按五步执行，报错均带步骤号并停在当步，不悄悄降级；重跑幂等补齐；`--dry-run` 不写任何引用或配置，JSON 带 `changed: false`：

1. **核对本机**：最先读配置（读不出来立刻停，什么都没写）；核对 git >= 2.45、中心已初始化（经 `main` 请求，未初始化时提示运行 `aigit setup`）、插件程序可定位（自动登记 `aigit.multi.registered` 失效时重新登记，用户指定的 `aigit.multi.program` 失效时先报错）。
2. **核对远端**：远端名存在且连得上；连不上报 `offline`，无权限/认证失败报 `auth`。
3. **核对历史**：先核对本机主分支名与远端已有活跃机器现状单及远端已有分支是否一致，不一致在动手前停下报 `branch_mismatch`（不改仓库、不劈成两条分支）；远端有 `main` 时核对共同提交，无共同提交报 `unrelated`。
4. **写配置与登记**（持 `round.lock`）：用 `--replace-all` 写 `aigit-multi.remote`（`--main-only` 写 `versions = false`），清除本机旧的 `aigit-multi.paused`；`github.com` 仅在用户未自设 `pushInterval` 时写 `30` 并说明；登记 `aigit.onEvent`（6 种事件）和 `aigit.status`，再重读生效配置（全局 `versions = false` 时照实反映）。
5. **第一轮同步与启动常驻**：走一轮写出第一份主干与现状单（远端拒收 `refs/aigit/*` 照常报 `refs_refused`；被注销接回与 `--moved` 搬家直接作为本轮参数），释放 `round.lock` 并在后台拉起常驻同步程序。首轮失败仍报错，由常驻继续重试。开始前明说未落地内容和主机名/路径会推上去（`versions = false` 时不说）。

**等多久**：无订阅时默认每 5 秒问一次远端：对面发布或落地后约 5 秒内看见；双机并发无冲突落地约 2 轮（实测约 10 秒）双向收敛；抢输让路需 2～3 轮（退回、合并推送、对端拉回，实测约 10～16 秒）两边才完全收敛。

**跨机撤回**：撤回别的机器的落地请传主干上的落地提交号（`git log` 查看），例如 `aigit revert <落地提交号>`；传改动号时，这台机器没见过那次改动的会在主干最近一万个提交里按 `Aigit-Change` 尾注找它的落地提交，再早的请改传落地提交号。

**日常命令**：接了 agent 宿主后，改动由 hook 自动发布、落地；在终端里手动试用时，改完文件运行 `aigit publish`（让别的目录和机器看见）或 `aigit land`（落地到主干）。

## 命令

| 命令 | 做什么 | 状态 |
|---|---|---|
| `aigit multi install <远端> [--dry-run] [--moved] [--main-only]`（完整模式选项见上表） | 接上远端并写 `aigit-multi.remote`，登记 `aigit.onEvent`、`aigit.status` 和 `aigit.daemon.multi`，跑第一轮并拉起后台常驻 | 已做 |
| `aigit multi uninstall [--json]` | 先撤掉 `aigit.onEvent`、`aigit.status` 和 `aigit.daemon.multi` 登记，再持 `round.lock` 注销并清扫所管理的远端引用、清掉 `aigit-multi.remote` 等配置和 `multi/` 目录。其他插件的登记由各家管理；远端清理失败时留着远端配置以便联网重跑补清；本机中心、主干、改动不动 | 已做 |
| `aigit multi stop [--json]` | 写本机 `aigit-multi.paused=true`，等常驻正常放锁退出后返回（保留配置与远端身份，可重跑） | 已做 |
| `aigit multi start [--json]` | 清掉 `aigit-multi.paused` 并启动后台常驻，下一轮照常补齐停着期间两边内容（可重跑） | 已做 |
| `aigit multi run [--once [--json]]` | 同步程序。前台跑时在标准错误先印远端、问远端间隔和 Ctrl-C 退出提示；已有常驻在跑时说“同步程序已在运行（PID n）”并退出 0。`--once` 等 `round.lock`（最多 30 秒）自己跑一轮，不因常驻在跑就跳过；常驻模式不收 `--json` | 已做 |
| `aigit multi status [--json]` | 全的状态（不碰远端、不写插件文件；问中心走 `aigit request`，和任何 `aigit` 命令一样会顺带向已登记插件投递欠着的事件） | 已做 |
| `aigit multi machines [--json]` | 只列有哪些机器，不读主干历史，也不核对工作目录。别的程序按名字或短号找机器时用它。每行和 `status` 的 `machines[]` 相同，另带 `installed`、`remote`、`versions`、`fact_aliases` | 已做 |
| `aigit multi forget <机器> [--json]` | 持 `round.lock` 注销一台对端机器（排除本机同名），换已注销单并删/清扫其远端引用、关本机手里它的改动；重跑也会补扫残留引用 | 已做 |
| `aigit-multi wait <仓库> [--once]` | 手动观察变化，输出 v1 JSON 行。常驻连接使用 `--connected` 和[协议 2](subscription.md) | 已做 |

## 同步程序、两把锁与 `multi/` 目录

- **两把锁**：`<数据目录>/multi/daemon.lock`（同时只跑一个常驻，活着就拿着）；`<数据目录>/multi/round.lock`（跑一轮、`forget`、`uninstall`、`install` 写阶段拿，最多等 30 秒，等不到报 `busy`）。
- **拉起（`on-event`）**：读完标准输入，探测 `daemon.lock`；已在跑时立即退出（0 个 git 进程）；未停用（`aigit-multi.paused` 不为 `true`）且没人拿锁即脱开拉起后台 `aigit-multi run`。被事件拉起的 `run` 若见 `daemon.lock` 正被拿着，等 1 秒再看一次，仍被拿着才退出。
- **常驻循环**：只有一处算“下次何时醒”，正常轮询按 `pollInterval`，本机事件与远端增量可以提前唤醒。订阅正常时直接用核对过的引用与对象，每分钟用当前快照检查定时任务，欠推时按节流间隔再试。出错不空转（指数退避最长 60 秒）；推送节流按“上次**试**推的时间”算；默认 `idleExit = 0` 不因闲着退出，设非 0 时有出错或欠推（`push_deferred`）也不退；每轮醒来比对启动时的程序文件（保留 `current` 软链/联接路径，先用文件身份+长度+修改时间快判，有变再算 FNV-1a-64 内容摘要），已换成新版本就记日志、放锁并沿原启动路径交接（读不到文件时不退出）；找本机 `aigit` 优先用 `AIGIT_EXE`，其次同目录，最后查 `PATH`；起中心流失败时同一原因记一次日志、写入 `last_round`（错码 `center`）并出 `center` 警报；常驻服务用 `AIGIT_NO_RUNNER=1` 只读流[从上次事件号等本机新事件](../plan-native/multi-local-wait.md)，等待期间照常处理配置和远端消息，另开连接跑每一轮同步，跑完即关；运行中配置读不出来时留用上一份好配置、记一次日志并出 `config` 警报，配置文件再变才重读；发现不再登记、`aigit-multi.remote` 没了或 `aigit-multi.paused=true` 即正常放锁退出。
- **`<数据目录>/multi/` 目录**（`uninstall` 全删）：`daemon.lock`、`round.lock`、`state.json`、`daemon.log`（超过 1 MiB 原地截掉前半）。

`state.json` 保存运行记录，丢了也不影响主干与版本正确性（`synced_shared` 会回退到远端本机现状单，两处都没有才退回 `merge-base`）：

| 字段 | 记什么 | 丢了会怎样 |
|---|---|---|
| `fingerprint` | 上一完整轮的输入指纹（事件序号、主干、合并规则、机器名、位置 `site`、配置、远端引用、交接固定的版本等）。本机现状单号按换单成功的回执更新，其余保留轮首值 | 下一轮多做一次完整核对，结果不变 |
| `machine_counts` | 活跃和已注销的机器数，只在指纹命中时复用 | 重算一次 |
| `sources`、`notification`、`subscriptions` | 只拉来源、订阅总体状态和各连接详情 | 下一轮更新 |
| `check` | 待推提交、候选分支、检查进度、说明和时间 | 根据远端候选分支重新核对 |
| `last_round` | 上一轮远端、时间、耗时、成败、错误码/说明、`peer_errors` 及该轮结束时的主干快照（`shared_main`、`synced_shared`） | `status` 暂不显示上一轮记录与瞬时远端错，下一轮重新记上 |
| `offline_since` | 按远端记下连续离线起点时间 | `status` 暂不显示离线起点，下一轮离线重新记上 |
| `applied` | 每台对端机器上次用过的现状单 OID、当时本机主干、是否用完整 | 下一轮对各台重核一次（`publish`/`close` 均幂等） |
| `last_push_attempt_at` | 上次试推的 Unix 秒 | 下一次推送不受上一次 `pushInterval` 节流 |
| `push_deferred` | 上一轮是否有被节流延后的推送 | 下一轮按指纹重算，有待推项仍会照常推 |
| `last_expire_check_at` | 上次检查 `keepDays` 过期的时间 | 下一轮立刻检查一次过期 |
| `last_sweep_at` | 上次清扫孤儿引用的时间 | 下一轮立刻清扫一次 |
| `synced_shared` | 按远端记下上次合上共有主干的提交号 | 回退到远端本机现状单；两处都没有才退回 `merge-base`（此时认不出刚发生的强推） |
| `trunk_alarm` | 主干停下时挂出的 `main_conflict` 警报（`remote_rewritten` 改在 `status` 现算） | 下一轮重新核对并挂回 |
| `config_error` | 常驻运行中读配置失败的记录（独立于 `last_round`，不覆盖真实同步轮结果） | 下一次配置重读失败重新记上 |
| `round_started_at` | 当前正在跑的一轮的开始时间（Unix 秒；本轮结束即清空） | `status` 暂看不出当前这一轮跑了多久或是否卡住，下一轮开始重新记上，不影响正确性 |
| `daemon_version` | 当前在跑的常驻同步程序版本串（`aigit-multi --version`） | `status` 暂看不出常驻是否在跑旧版本，下一轮重新记上，不影响自退出换新与正确性 |
| `daemon_pid` | 当前在跑的常驻同步程序进程号（Windows 读锁文件受阻时的回退，读时核对进程存活） | `run`/`start` 暂不显示 PID，不影响互斥与正确性 |

## 配置

都在 git 配置里，都有默认值；值非法直接报 `config` 错并指出键与值。

| 配置 | 意思 | 默认 | 状态 |
|---|---|---|---|
| `aigit-multi.remote` | 定先后的远端（git 远端名） | `install` 写 | 已做 |
| `aigit-multi.paused` | 是否停用同步（`stop` 写 `true`，`start` 清除）；停着时事件不拉起常驻且不出未运行警报 | `false` | 已做 |
| `aigit-multi.versions` | 是否启用现状单，`false` 时只同步主干 | `true`（`--main-only` 写 `false`） | 已做 |
| `aigit-multi.pollInterval` | 无订阅时隔几秒问一次远端 | `5` | 已做 |
| `aigit-multi.pushInterval` | 两次试推之间至少隔几秒 | `2`（`github.com` 写 `30`） | 已做 |
| `aigit-multi.idleExit` | 本机多少秒无事件自动退出（有错或欠推时不退）；`0` 不退 | `0` | 已做 |
| `aigit-multi.keepDays` | 落过地版本进共有主干后再留几天；`0` 表示进了共有主干就不留 | `14` | 已做 |
| `aigit-multi.staleDays` | 机器多少天没来标 `stale: true`；`0` 关闭标记 | `30` | 已做 |
| `aigit-multi.alarmAfter` | 远端连得上时，本机落地多少秒还没进共有主干才报 `not_shared`；`0` 关闭 | `600` | 已做 |
| `aigit-multi.remoteTimeout` | 单条远端 git 命令的时限（秒），超时强杀整棵进程树并记 `timeout`；`0` 不限 | `120` | 已做 |
| `aigit-multi.also` | 只拉的远端名，可多值 | 无 | 已做 |
| `aigit-multi.notify` | 为主远端和启用的只拉来源订阅内容，显式 `false` 同时关闭自定义命令 | `false` | 已做 |
| `aigit-multi.waitCommand` | 自定义双向订阅命令，未设 `notify` 时自动启用，每条连接通过 `AIGIT_MULTI_REMOTE` 标明远端 | 无 | 已做 |
| `aigit-multi.drafts` | 版本提供方，`off` 停用 | `v1:versions` | 已做 |
| `aigit-multi.fact.<名字>` | `v1:publish`、`v1:receive` 或 `v1:both` | 无 | 已做 |
| `aigit-multi.factRefresh.<名字>` | 对已登记发布的事实提供方调用 `refresh` 的最短间隔，单位为秒 | `0` 表示不调用 | 已做 |
| `aigit-multi.check` | 共有主干推前检查，`v1:<名字>` 或 `off` | 无 | 已做 |

## 状态与 `--json`

各命令 `--json` 在不同分支下字段集合固定（`forget` 始终带 `name`、`install --dry-run` 带 `changed`、`uninstall` 照实带 `installed`/`still`）。`aigit multi status --json`：

```json
{"ok": true, "installed": true, "paused": false, "remote": "origin", "versions": true, "running": true,
 "version": "aigit-multi 0.3.0 (…)", "daemon_version": "aigit-multi 0.3.0 (…)", "daemon_outdated": false,
 "drafts": true, "service": false, "sources": {}, "notification": "listening", "check": null,
 "subscriptions": {"origin": {"mode": "listening", "incompatible_protocol": null, "invalid_batch": false}},
 "last_round": {"at": 0, "ms": 0, "ok": true, "error_code": null, "error": null},
 "current_round": null,
 "offline_since": null,
 "trunk": {"local": "<提交>", "shared": "<提交或 null>", "synced_shared": "<提交或 null>",
           "relation": "same", "unshared_landings": 0, "pending_yield_rollbacks": []},
 "machines": [{"machine": "…", "name": "…", "site": "…", "branch": "main", "self": false, "written": 0, "seq": 0,
               "main": "…", "synced_shared": "…", "drafts": true, "facts": ["test"],
               "changes": 0, "stale": false, "forgotten": false, "missing_on_remote": false}],
 "waiting": [{"change": "…", "machine": "…", "commit": "…", "base": "…"}],
 "closed_here": [{"change": "…", "machine": "…"}],
 "recent_yields": [{"landing": "…", "yield_commit": "…", "change": "…", "title": "…", "dir": "…", "at": 0}],
 "alarms": [{"kind": "duplicate_machine", "text": "…", "since": 0}],
 "held": []}
```

`local_record` 要核对各工作目录里的真实文件，比其余部分慢，所以 `--json` 默认不带，加 `--local-record` 才给。文字输出总会核对。数据来自 `aigit status --json --record-only`。其中 `gap` 和 `unknown` 来自当前目录的 `record` 和其他目录的 `record_dirs`。有未记改动或未能核对时，文字另给本机目录数。同步状态与推拉数量仍描述已经记下的内容。

一屏里的“上一轮 / 共有 / 上次合上”从同一份快照读：正在跑一轮时（`round.lock` 被拿着），`current_round` 为 `{"started_at": 0, "elapsed_secs": 0, "timeout_secs": 120, "stuck": false}`，文字输出标出“这一轮进行中”并展示上一轮写完时的主干快照；超过 `aigit-multi.remoteTimeout`（非 0）时 `stuck` 为 `true`，直接标出本轮已卡住。各处机器数统一为“共 N 台（含本机）”，已注销的不计入并另列“已注销 M 台”。本机有落地还没推上去且常驻在线运行时，文字输出说明“等下一轮推上去”。本机最近 24 小时内发生过抢输让路时，在主干行下给一行“近期让路”提示（列出最新被撤落地、所在目录与 `git show` 命令），无近期让路或超过 24 小时后不再出现。停用时首行简写“已停”、同步程序行写“已停（aigit multi start 恢复）”且不出未运行警报；未停用而常驻没在跑时同时提示并出 `not_running` 警报。常驻在跑且 `daemon_version` 与当前 `version` 不同时 `daemon_outdated` 为 `true`，文字输出提示“同步程序还在跑旧版本，下一轮会自己换”；`last_round.error_code` 为 `center` 时提示“同步程序连不上本机中心：<原因>”。

## 警报

警报字段统一为 `kind`、`text`、`since`（`text` 不写插件名）。`duplicate_machine`、`forgotten`、`format`、`merge_rules`、`branch_mismatch`、`not_running`、`remote_rewritten` 均现算；`config` 读独立字段 `config_error`；`last_round` 类警报只认当前 `remote`。

| 警报 | 什么时候 | 办法 | 状态 |
|---|---|---|---|
| `not_running` | 已接上远端、未停用（`paused=false`）且常驻同步程序没在跑 | 运行 `aigit multi start` | 已做 |
| `auth` | 远端拒绝（无权限、只读、主机密钥不对、仓库不存在等） | 修好权限或认证 | 已做 |
| `refs_refused` | 连接和其它引用正常，仅 `refs/aigit/*` 被拒 | 换远端或改用 `--main-only` | 已做 |
| `gate` | 服务器接收检查拒绝或候选检查失败 | 按说明继续修正或撤回，再同步 | 已做 |
| `fact_plugin` | 已登记的插件无法给出结果 | 核对程序、登记和插件状态 | 已做 |
| `remote_error` | 其它未归类远端错误（原样带 git 报错） | 按报错排查远端 | 已做 |
| `duplicate_machine` | 另一处用同一机器号 | 拷贝则重 `aigit init`；搬家则 `install --moved` | 已做 |
| `forgotten` | 本机已被注销 | 重跑 `aigit multi install <远端>` 接回 | 已做 |
| `format` | 现状单格式不受支持 | [各机一起升级和重新发单](remote.md#从格式-1-升级) | 已做 |
| `merge_rules` | 合并规则指纹与对端不一致（如只有一台装了 `aigit-mergedriver`） | 在两台各跑一次 `aigit setup` | 已做 |
| `branch_mismatch` | 远端活跃机器用的主分支名与本机不同（`install` 动手前亦用同一规则拦截） | 统一主分支与 `aigit.main`（如 `git checkout <分支> && git config aigit.main <分支>`） | 已做 |
| `config` | 运行中读配置失败（留用旧配置） | 修好 git 里的 `aigit-multi.*` | 已做 |
| `center` | 常驻同步程序连不上本机中心（找不到 `aigit` 或请求流起不来） | 检查 `aigit` 安装位置与 `PATH`，查看 `daemon.log` | 已做 |
| `peer_error` | 某台对端现状单、版本或插件数据处理失败（已隔离不挡别台） | 按警报里的机器名查看；插件数据格式不受支持时到那台机器上升级 aigit 再同步一次 | 已做 |
| `unrelated` | `install` 时主干无共同提交（安装出错码） | 人工决定留哪边 | 已做（安装报错） |
| `main_conflict` | 分叉冲突且本机主干段含第三类提交（手工提交、人工撤回等） | 在检出 `main` 的目录里 `git revert <提交>` | 已做 |
| `remote_rewritten` | 拉下的共有主干不是 `synced_shared` 的后代（远端被强推改写） | 还没定，先别动远端，叫负责人看 | 已做 |
| `not_shared` | 远端连得上且本机落地超过 `aigit-multi.alarmAfter` 未进共有主干 | 查看 `aigit multi status` 或跑 `aigit multi run --once` | 已做 |

不报警的：断网与远端命令超时（均写 `offline_since`，`last_round.error_code` 记 `offline` 或 `timeout`）、主干因别人先推被拒（落后/分叉）、`waiting`、`stale`。插件数据格式不受支持（`code` 为 `format`）而那台机器很久没来（见 `aigit-multi.staleDays`）或已注销时，`peer_error` 不进警报：本机没有能做的事。它仍在 `last_round.peer_errors` 里，`aigit multi status` 的文字输出列在那台机器下面。

SSH 的连接设置与各场景远端命令次数见 [经 SSH 的远端](ssh.md)。
