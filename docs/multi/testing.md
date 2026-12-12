# 怎么证，怎么测

负责人 2026-12-07 定的：多机同步从一开始就按能模拟来写，协议先在模型里证，再动手（`../ideas.md`、`../core/testing.md`）。旧插件就是这样在动手前后找出 26 条问题的（`formal/README.md`）。

## 先在模型里证

Lean 模型放 `formal/AigitFormal/Multi/`，旧的 `Upstream/` 留着对照。

模型里有：几台机器，各有一条主干和一个中心；一个远端，是一组引用，只会“接在后面才收”；每台机器的同步程序。动作包括本机落地、撤回、记版本、关改动，以及一轮内的每一步；任何两步之间可插入别机动作、被杀、推送做成但回答丢、远端换空。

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

## 模拟：真程序，假网络

- 远端调用只在 `src/remote.rs` 一处（强制 `LC_ALL=C`），分问（`ls-remote`）、拉（`fetch`）、推（`push`）；故障注入与暂停协议在 `src/remote_fault.rs`（`AIGIT_TEST_ERRORPOINT`、`AIGIT_TEST_PAUSE`）。测试全部用本地临时裸仓库，不连任何真实远端。
- 随机 3 机收敛场景已在 `tests/trunk_three_machines.rs`；内核六条不变量联动核对与模型轨迹重放等模型照改过协议重做后接入。

## 当前测试套（`aigit-pro/aigit-multi/`）

默认级 `cargo test -p aigit-multi` 覆盖以下模块（不连真实远端）：

| 测试文件 | 覆盖范围 |
|---|---|
| `src/*` 单元测试 | 配置解析与默认值（含 `alarmAfter`）、GitHub URL、现状单序列化（含 `synced_shared`）与 `next_seq`/`is_newer`、`identity` 五态分类、故障规则解析、`landed` 线性/合并带入时间与 `keepDays=0`、让路退回说明格式与识别、常驻调度/`read_daemon_pid` 存活核对与 `daemon.log` 截断、`state.json` 独立 `config_error`/按远端 `offline_since`/旧格式兼容、`alarms` 现算 |
| `tests/remote_unit.rs` | `ls-remote`/`push --porcelain` 解析、全部远端错误分类（离线/权限/只读/`chmod 000`/钩子拒收） |
| `tests/versions_sync.rs` | 双方改同文件算冲突（1）、换新版删旧引用、基线未到 `waiting`（9 前半）、对面关了与排队保护（11 前半）、`landed` 未进本机主干不关、本地手动关 `closed_here`、远端换空恢复（12） |
| `tests/identity_and_faults.rs` | 重号停机与 `--moved`（13）、`forget` 与重装接回（14）、旧现状单不盖新单（20）、`format`/`merge_rules` 警报、每两步间被杀恢复（7）、推送成功回答丢失（8）、断网重连（6） |
| `tests/install_status.rs` | `install` 五步报错码与步骤号、`--dry-run`（含 `changed: false`）、幂等重跑、失效 `program`/多值配置/全局 `versions=false`/`github.com` 保留用户 `pushInterval`、`--main-only`（22 前半）、`status` 只读不碰远端、`--help`/文档/登记点一致 |
| `tests/daemon_and_events.rs` | `on-event` 0 git 进程、事件拉起双机同步与两把锁（`run --once` 不跳过）、`idleExit` 自动退出、暂停强杀恢复 |
| `tests/regressions_f01_f05.rs` | F-01…F-05 回归（旧单中断不覆写、无关 `forget` 不覆写、`install` 不推空单、CAS 失败与互忘不删活跃引用、版本拒收不换单不消警报） |
| `tests/regressions_f06_f09.rs` | F-06…F-09 回归（落地后再发新版关改动保留落地版、同改动多次落地均保留、无 `Aigit-Machine` 对端改动归属与卸载保护、手工 `git push main` 后补推 `landed`） |
| `tests/regressions_push_and_sweep.rs` | 三步推每两步及超 150 条批间强杀/丢回复恢复、每日清扫（删本机孤儿、保留未知改动与他机引用） |
| `tests/regressions_f21_f25.rs` | F-21…F-25 回归（回拨/重装 `seq` 不倒退、`StaleLease` 高格式与拉取错分类、空远端不复活过期落地、`forget` 分批失败与重跑补扫、中文 locale/只读裸仓/主干钩子拒收） |
| `tests/regressions_daemon_and_state.rs` | F-11…F-20 与 F-26…F-33 回归（`keepDays` 变更与每小时计时、收对端时并发本机发布、全拒不空转计数、`push_deferred` 下 `idleExit` 不提前退、坏配置不刷屏且独立 `config_error` 不盖成功轮、`state.json` 删除不丢 `forgotten` 警报、`versions` 切换恢复 `waiting`、`uninstall` 坏配置与离线重跑、坏对端隔离/切远端/消失机器/孤儿暂存清理） |
| `tests/trunk_follow_and_merge.rs` | 落后跟上（含工作目录盘上内容与 `--main-only`）、并行无冲突分叉合并（父提交顺序与说明）及静默收敛 |
| `tests/trunk_yield.rs` | 抢输让路（`Aigit-Multi-Yield` 退回提交、保留先到内容、`aigit-agent` 转述撤回）、多笔只退最早冲突落地、二次冲突退回 `merge-base` |
| `tests/trunk_main_conflict.rs` | `main` 手工提交/人工 `aigit revert` 冲突停下报 `main_conflict`（版本照推照收、`git revert` 后恢复）、`alarmAfter`/`not_shared` 警报 |
| `tests/trunk_rewritten.rs` | 远端强推改写 `status` 现算 `remote_rewritten`（含丢 `state.json` 后即刻从现状单识别）、收版本关闭等待 `synced_shared` 与未同步撤回（`model-findings.md` 第 3 处）、空转指纹含 `site` 与按远端 `offline_since` 跨切换保留 |
| `tests/trunk_faults.rs` | 推合并提交后 `advance` 前强杀恢复无多余合并提交、并发新落地重并收敛、排着让路退回不重复排且 `status` 展示 |
| `tests/trunk_three_machines.rs` | 3 台机器固定种子交错落地与同步随机场景：最终主干一致、收敛、每笔落地要么生效要么被本机 `Aigit-Multi-Yield` 退回 |
| `tests/remote_timeout.rs` | 远端命令超时强杀进程树、记 `timeout` 与 `offline_since`（不另报警）、分批推中途超时恢复、`remoteTimeout=0`、`status` 报本轮卡住、常驻超时退避恢复与断言失败不留残留进程、每轮远端命令次数合并校验 |
| `tests/daemon_upgrade_and_health.rs` | 升级切换 `current`/替换程序后常驻一轮内自退出并由事件拉起新程序、程序不可读时不退出、`status` 报旧版本常驻与丢 `state.json` 兜底、连不上本机中心记日志不刷屏与 `center` 警报、同目录/`AIGIT_EXE` 找 `aigit`、多轮后 `/proc` 零僵尸子进程 |
| `tests/ux_lifecycle_and_messages.rs` | `install` 后后台常驻自启且不靠本机事件收对端落地、未运行报 `not_running`、`stop`/`start` 停用不被事件拉起与恢复补齐、`run` 两种情形输出、`merge_rules` 警报与改齐自动重发、`--dry-run` 顺序/机器计数不含已注销/进行中快照一致/“等下一轮推上去”、让路提交分段与只含让路的合并说明 |
| `tests/version.rs` | `version` 文本与 JSON 契约 |
| `tests/bench_large.rs`（`AIGIT_TEST_LONG=1`） | 3 机 × 200 改动（600 改动）量空转耗时/进程数、1 版收发耗时/进程数与远端字节数（实测结果见 `versions.md`） |

## 留待后续轮次测的情况

- **模型轨迹重放与内核六条不变量联动核对**：等下一轮 Lean 模型照改过协议重做后接入。
- **19, 21**：服务器通知程序 `wait` 与降级轮询、新机器 `aigit setup --remote` 零基础全流程演练。
- **持续要量的**：不同远端（含 GitHub）端到端延迟、对象增长与回收、GitHub 限额、抢输收敛耗时。
