# 怎么证，怎么测

负责人 2026-12-07 定的：多机同步从一开始就按能模拟来写，协议先在模型里证，再动手（`../ideas.md`、`../core/testing.md`）。旧插件就是这样在动手前后找出 26 条问题的（`formal/README.md`）。

## 先在模型里证

Lean 模型放 `formal/AigitFormal/Multi/`，旧的 `Upstream/` 留着对照。

2026-12-10 的两轮模型和复审保存在 [模型记录](model-findings.md)。现行的 `Exchange.lean` 和 `Schedule.lean` 证明下表性质的部分环节。重放、故障注入和真仓库场景接着检查实现。复现命令从仓库根目录运行。

```sh
formal/check.sh
cargo build
cargo test -p aigit-multi
cargo test -p aigit --test sim multi
cargo test -p aigit-test-kit --test web multi::
cargo test -p aigit-setup --test all multi::
AIGIT_TEST_LONG=1 cargo test -p aigit-multi -- --nocapture
```

要证的：

| 性质 | 说的是 |
|---|---|
| 共有主干只往后接 | 远端没被人换掉时，每次变化新提交都是旧提交的后代 |
| 靠拢 | 不再有新动作且网络通时，有限轮后各机主干与共有主干一致 |
| 落地不丢 | 每次本机落地最终要么在共有主干历史里，要么被带 `Aigit-Multi-Yield` 的退回撤下并留存在历史里 |
| 定局不动 | 进了共有主干的落地，同步程序不撤回 |
| 重做一轮不多做事 | 任何一步被杀重来，结果与未杀一致 |
| 各台认的一样 | 靠拢后，两台机器都有的版本落地记录一致 |
| 开关跟着所属机器 | 现状单没有则最终关；整张单子不在不关；旧单晚到不盖新单 |
| 一直往前走 | 多机争推时每回合至少进去一个 |

反例（把做法改错一点就坏）：先改本机主干再推、各保第一父提交线、靠版本引用在不在关改动、现状单不带序号。模型证不了的：git 合并结果、远端限额、时间。

### 2026-12-15 的适用范围

- 公有历史用追加的批次表示，父位置用历史长度表示。`Schedule.converges` 对任意交错证明，有限批次停止增长后，若每批以后都还有机会在本机中断之间完成读与发送，最终历史稳定且含每批，下一次跟进的机器能追上。允许任意多次抢输，未保证持续增加新工作的各方按时得到推送机会。
- `Exchange.accounted` 给定切分位置，核对生效的前缀与退回的后缀合起来完整。冲突位置和 Git 合并行为靠真程序重放，主干上的落地记录靠真中心核对。对定局、可达历史和各台归因，仍有旧模型的提交级性质和单独的侧边合并回归。
- `Exchange.accept` 与 `deliver` 只看一项改动，收到不同来源的单子按序号认新，未到基线等，暂停保留，已在本机关掉的保持关闭。主干检查与测试结论分别绑定候选和测试上下文。永久断网、人工改写、持续拒收、同号重装、进程杀死时磁盘上的中间状态各由对应场景界定。
- `formal/multi-golden.jsonl` 保存五种分叉。`formal/check.sh` 核对轨迹并跑变异，默认级 Rust 测试只读轨迹。

### 2027-01-02 的订阅和重连

- `Schedule.converges_pending` 只要求仍未送到的批次能继续尝试。订阅稳定、进度可补读、通知和处理都能轮到时，有限批次在任意有限台机器最终一致。可继续发布时，单机能追到每个给定位置。适用条件和反例见[多机证明](../plan-native/multi-proof.md)。
- `formal/verify_exchange.py` 改坏 52 处动作或条件，逐条要求 Lean 在指定定理内报错。`formal/check.sh` 还从 Lean 生成五种订阅计划，核对保存的 Mac 和 Linux 结果。重新驱动订阅程序、重放双机数据和复测开销的命令见[实测](../plan-native/multi-measurements.md)。
- Unix 测试 `notify::receive::tests::transport_receipts_precede_application` 让对端逐批等回执，核对本机还没处理时四批都已收到。它不依赖网络或事先保存的样本。

## 模拟：真程序，假网络

- 远端调用只在 `src/remote.rs` 一处（强制 `LC_ALL=C`），分问（`ls-remote`）、拉（`fetch`）、推（`push`）；故障注入与暂停协议在 `src/remote_fault.rs`（`AIGIT_TEST_ERRORPOINT`、`AIGIT_TEST_PAUSE`）。测试全部用本地临时裸仓库，不连任何真实远端。
- 随机 3 机收敛见 `tests/trunk_three_machines.rs`。`crates/aigit/tests/sim/multi.rs` 用两台真中心演练中间一次落地冲突、后面还有独立改动的交错，逐步查内核六条不变量。
- 小型手动同步场景可用 `Cluster::replay_cases`。停掉后台同步后，把各轮相同的准备步骤做一次，再逐轮从同一份状态开始。保存和还原前都检查进程和锁。远端、各台机器的仓库、中心、工作目录和配置一起在原路径还原，只读的程序目录和夹具持有的运行锁留在原处。每一轮仍运行真实命令。设了 `AIGIT_TEST_KEEP` 时每轮都单独建仓，方便检查各轮现场。
- 目前只有 12 个中断点和 5 条模型轨迹复用准备步骤。快照把普通文件内容留在内存里，重建时保留文件权限和修改时间。涉及大仓库、符号链接、程序升级、文件身份、计时或后台并发的测试各自新建试验场。
- 对应的扩展包回归还有 `aigit-setup/tests/multi.rs`、`aigit-web/tests/multi.rs`、`aigit-{test,web,crosscheck}/tests/merge_trunk.rs`、`crates/aigit/tests/release/package.rs`，分别检查接入、总览、侧边归因和各发行包。

每台克隆机器的 `TestRepo` 各自持有一把排他锁，子命令通过 `AIGIT_RUN_LOCK` 继承锁文件的绝对路径。常驻同步程序在等待下一轮时至多每秒只读探测一次，文件消失或锁已释放就正常退出，并回收本机中心的 `aigit request --stream`。远端离线时，只要启动该服务的运行仍在，就照常退避重试。未设置变量时遵循原有常驻规则。

## 当前测试套（`aigit-pro/aigit-multi/`）

默认级 `cargo test -p aigit-multi` 覆盖以下模块（不连真实远端）：

| 测试文件 | 覆盖范围 |
|---|---|
| `src/*` 单元测试 | 配置解析与默认值（含 `alarmAfter`）、GitHub URL、现状单序列化（含 `synced_shared`）与 `next_seq`/`is_newer`、`identity` 五态分类、故障规则解析、`landed` 线性/合并带入时间与 `keepDays=0`、让路退回说明格式与识别、常驻调度/`read_daemon_pid` 存活核对与 `daemon.log` 截断、`state.json` 独立 `config_error`/按远端 `offline_since`/旧格式拒绝、`alarms` 现算 |
| `tests/remote_unit.rs` | `ls-remote`/`push --porcelain` 解析、全部远端错误分类（离线/权限/只读/`chmod 000`/钩子拒收） |
| `tests/versions_sync.rs` | 双方改同文件算冲突（1）、换新版删旧引用、基线未到 `waiting`（9 前半）、对面关了与排队保护（11 前半）、`landed` 未进本机主干不关、本地手动关 `closed_here`、远端换空恢复（12） |
| `tests/cluster_replay.rs` | 跨轮还原远端引用、机器身份、中心、工作树、配置、删改的文件和空目录，核对结束时的清理 |
| `tests/identity_and_faults.rs` | 重号停机与 `--moved`（13）、`forget` 与重装接回（14）、旧现状单不盖新单（20）、`format`/`merge_rules` 警报、每两步间被杀恢复（7）、推送成功回答丢失（8）、断网重连（6） |
| `tests/install_status.rs` | `install` 五步报错码与步骤号、`--dry-run`（含 `changed: false`）、幂等重跑、失效 `program`/多值配置/全局 `versions=false`/`github.com` 保留用户 `pushInterval`、`--main-only`（22 前半）、`status` 只读不碰远端、`--help`/文档/登记点一致 |
| `tests/daemon_and_events.rs` | `on-event` 0 git 进程、事件拉起双机同步与两把锁（`run --once` 不跳过）、`idleExit` 自动退出、暂停强杀恢复 |
| `tests/regressions_f01_f05.rs` | F-01…F-05 回归（旧单中断不覆写、无关 `forget` 不覆写、`install` 不推空单、CAS 失败与互忘不删活跃引用、版本拒收不换单不消警报） |
| `tests/regressions_f06_f09.rs` | F-06…F-09 回归（落地后再发新版关改动保留落地版、同改动多次落地均保留、无 `Aigit-Machine` 对端改动归属与卸载保护、手工 `git push main` 后补推 `landed`） |
| `tests/regressions_push_and_sweep.rs` | 三步推每两步及超 150 条批间强杀/丢回复恢复、每日清扫（删本机孤儿、保留未知改动与他机引用） |
| `tests/regressions_f21_f25.rs` | F-21…F-25 回归（回拨/重装 `seq` 不倒退、`StaleLease` 高格式与拉取错分类、空远端不复活过期落地、`forget` 分批失败与重跑补扫、中文 locale/只读裸仓/主干钩子拒收） |
| `tests/regressions_daemon_and_state.rs` | F-11…F-20 与 F-26…F-33 回归（`keepDays` 变更与每小时计时、收对端时并发本机发布、全拒不空转计数、`push_deferred` 下 `idleExit` 不提前退、坏配置不刷屏且独立 `config_error` 不盖成功轮、`state.json` 删除不丢 `forgotten` 警报、`versions` 切换恢复 `waiting`、`uninstall` 坏配置与离线重跑、坏对端隔离/切远端/消失机器/孤儿暂存清理） |
| `tests/trunk_follow_and_merge.rs` | 落后跟上（含工作目录盘上内容、先手动 `git pull` 保留原提交与 `--main-only`）、并行无冲突分叉合并（父提交顺序与说明）及静默收敛 |
| `tests/trunk_yield.rs` | 抢输让路（`Aigit-Multi-Yield` 退回提交、保留先到内容、`aigit-agent` 转述撤回）、从最早改到冲突文件的落地起整段退回、二次冲突退回 `merge-base` |
| `tests/trunk_main_conflict.rs` | `main` 手工提交/人工 `aigit revert` 冲突停下报 `main_conflict`（版本照推照收、`git revert` 后恢复）、`alarmAfter`/`not_shared` 警报 |
| `tests/trunk_rewritten.rs` | 远端强推改写 `status` 现算 `remote_rewritten`（含丢 `state.json` 后即刻从现状单识别）、收版本关闭等待 `synced_shared` 与未同步撤回（`model-findings.md` 第 3 处）、空转指纹含 `site` 与按远端 `offline_since` 跨切换保留 |
| `tests/trunk_faults.rs` | 推合并提交后 `advance` 前强杀恢复无多余合并提交、并发新落地重并收敛、排着让路退回不重复排且 `status` 展示 |
| `tests/trunk_three_machines.rs` | 3 台机器固定种子交错落地与同步随机场景：最终主干一致、收敛、每笔落地要么生效要么被本机 `Aigit-Multi-Yield` 退回 |
| `tests/run_lock.rs` | 强杀启动者后的锁释放和常驻程序、中心流退出，含远端先离线、恢复后继续同步、锁文件删除及无变量运行 |
| `tests/remote_timeout.rs` | 远端命令超时强杀进程树、记 `timeout` 与 `offline_since`（不另报警）、分批推中途超时恢复、`remoteTimeout=0`、`status` 报本轮卡住、常驻超时退避恢复与断言失败不留残留进程、每轮远端命令次数合并校验 |
| `tests/daemon_upgrade_and_health.rs` | 升级切换 `current`/替换程序后常驻一轮内交接给新程序，不等事件、程序不可读时不退出、`status` 报旧版本常驻与丢 `state.json` 兜底、连不上本机中心记日志不刷屏与 `center` 警报、同目录/`AIGIT_EXE` 找 `aigit`、多轮后 `/proc` 零僵尸子进程 |
| `tests/ux_lifecycle_and_messages.rs` | `install` 后后台常驻自启且不靠本机事件收对端落地、未运行报 `not_running`、`stop`/`start` 停用不被事件拉起与恢复补齐、`run` 两种情形输出、`merge_rules` 警报与改齐自动重发、`--dry-run` 顺序/机器计数不含已注销/进行中快照一致/“等下一轮推上去”、让路提交分段与只含让路的合并说明 |
| `tests/version.rs` | `version` 文本与 JSON 契约 |
| `tests/bench_large.rs`（`AIGIT_TEST_LONG=1`） | 3 机 × 200 改动（600 改动）量空转耗时/进程数、1 版收发耗时/进程数与远端字节数（实测结果见 `versions.md`） |
| `tests/exchange_model.rs` | 五种模型分叉，核对父提交、退回范围、工作树、落地记录、事件、队列、重跑 |
| `tests/sources.rs` | 只拉来源与主远端同时提供同一张单，断网、恢复、晚到、关闭、仅主干隔离 |
| `tests/notify.rs`、`tests/notify/link.rs` | 19，模拟往返 200 毫秒时两秒内应用、接收端远端读命令计数、主远端断开后直连、缺包或机器号错配时回退、重连补齐、纯 Git 轮询、协议不兼容、连续推送回信迟到、推送超时与进程回收 |
| `tests/service.rs` | 登录启动预演、登记、强杀后接手、重跑、卸载与文件归属 |
| `tests/facts.rs` | 多家提供方、选择方向、独立失败、卸装与 v1 接口 |
| `tests/facts/transfer.rs` | 实测推拉的 Git 包和对象数、断线重连、跳过中间快照、重复块、清理缓存、删除事实和格式 1 拒收 |
| `tests/shared_tests.rs` | 指定运行机、三机红绿、作者待办、JUnit 消失和恢复、过期、环境、超时、运行机切换、未见草稿的落地和自动测试 |
| `tests/server.rs` | 裸仓库预演与创建，重复安装，快进、拒收、临时对象、最终提交、身份、通知 |
| `tests/github.rs` | GitHub 私有仓库、规则集、重跑、候选和抢先后换提交，使用模拟 `gh` 与本地裸仓库 |

## 现状单增量测量

运行 `cargo test -p aigit-multi --test all facts::transfer:: -- --nocapture`。用两个临时仓库和一个本机裸远端。先同步 849,172 字节的合成消息和约 33 KB 的版本清单，再连续五轮各加一条短消息。每轮核对收方拿到的完整对象和原始字节，五轮结束核对版本块号。两个方向每包至多 20,000 字节、6 个对象。

推送在临时 `receive-pack` 入口取包，拉取用 `GIT_TRACE_PACKFILE` 取包。字节数从 `PACK` 开始计算，含打包的全部 Git 对象，协议握手和网络封装另计。计时包含本机 `multi run --once` 整轮。首次同步单独列出。

Git 2.56.1，发布版，旧版取 `48ae0788`。相同样本，新旧两组同时跑，各做三次首次同步和 15 轮追加。表中为中位数，括号内为最小到最大值。首次和追加两个方向的包大小、对象数均相同。

| 项目 | 格式 1 | 格式 2 |
|---|---:|---:|
| 首次每包字节 | 381,969 | 411,869 |
| 首次每包对象 | 4 | 118 |
| 追加每包字节 | 382,021（381,988–382,050） | 11,689（11,648–11,712） |
| 追加每包对象 | 4 | 5 |
| 追加发方整轮毫秒 | 3,187（731–4,958） | 2,607（660–4,672） |
| 追加收方整轮毫秒 | 2,221（451–3,351） | 1,871（522–3,400） |

测试时本机有其他编译任务，耗时波动较大。首次传齐所有块，后续只传换掉的块、现状单及其树和提交。块号清单和父提交列表随事实总量增长，多处同时修改也可能换掉更多块。

## 真机与测量

- 21，`aigit setup --remote` 从空裸仓库和新克隆接入。Linux 和 Windows 临时路径下安装发行包，跑预演、重复接入、共享草稿、暂停、追上、共享测试和卸载。Linux 另用 OpenSSH 回环、两个身份与临时裸仓库验证通知。机器与命令的实测记录见 [工作记录](../../worklog/2026/2026-12-15-multi.md)。
- 性能脚本统计 600 个改动下的空转、发送、接收、Git 进程数与远端对象增量，见 [版本交换](versions.md)。远端命令次数见 [SSH](ssh.md)。公网延时、GitHub 限额与云端 Actions、macOS 登录实际启动仍需对应环境测量。
