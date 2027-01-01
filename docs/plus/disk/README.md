# `aigit-disk`：把工作目录里能还的空间还回去

> 已实现：`install`/`uninstall`、`du`、Mac 上的 `compare`、`clean`（手动与自动）、`prune`（手动回收整个工作目录）、`status` 与两条警报；`dedup` 尚未实现且不留空壳命令。不改内核，只用现有 git 与 aigit 接口。

并行越多，工作目录越多。git 的工作目录之间只共用 `.git`：检出的文件、装的依赖、构建输出各存各的，也没有谁知道哪个目录已经没人用了。这个插件只管一件事：**把工作目录里不丢东西就能还回去的空间还回去，并让占用看得见。** 不丢东西的还法有三种：能重新生成的，没人用时删掉（`clean`，已做）；整个目录的内容都已经在主干里的，删掉整个目录（`prune`，已做）；内容相同的，只存一份（`dedup`，未做）。

只需回收测试留下的进程和临时文件时，使用 [`aigit run -- cargo test`](../run.md) 等命令即可，无需启用自动磁盘清理。

## 各篇

| 篇 | 讲什么 |
|---|---|
| `README.md` | 总览、命令与配置表、现状与决定记录 |
| `rules.md` | 清什么、缓存使用判断、一圈循环、脱开后台跑、删法、删整个工作目录（`prune`）、未实现项、规则在猜的地方、不做的 |
| `schema.md` | 状态文件 `state.json`、`du`/`compare`/`clean`/`prune`/`status` 的固定 JSON 字段、警报与 `reason` 词表 |
| `perf.md` | 开发机初测、20 工作目录 / 20 万文件重度实测、门槛判断进程数与耗时、要测的情况 |

## git 缺的，aigit 有的

| git 缺的 | aigit 手里有的 |
|---|---|
| 不知道一个目录什么时候没人用了，清理靠人（`git worktree remove`、`prune`） | 每个目录有没有改动在做（`aigit dirs`），有没有工具正在里面跑（`aigit hold`） |
| 把被忽略的文件一律当成能丢的：`git worktree remove` 连目录里的 `.env` 一起删，不问（2.56 上试过）；`git clean -X` 也是 | 被忽略的文件不在任何版本里，弄没了找不回来，aigit 不悄悄动它（`../../core/workdir.md` 并入时的检查） |
| 工作目录之间不共用内容 | 知道全部工作目录在哪，可以横着比 |

git 的邮件列表上提过给忽略规则加一种“忽略但要留着”的写法（<https://lore.kernel.org/git/xmqqsf3nl2b3.fsf@gitster.g/>），本机的 git 2.56 里没有。它进了正式版以后，“清什么”就照它：被忽略、又没标成要留着的，才算能丢。

## 看：`aigit disk du`

每个工作目录（`git worktree list` 里的全部，含主检出；跳过裸仓库与盘上已消失的目录）分五块报大小：检出的文件、缓存、生成物（来自本工作目录绑定清单 `aigit-generated.json` 或匹配 `aigit.generated`）、其它被忽略的、没人管的（没跟踪也没忽略）。同时报这个目录有没有改动在做、有没有被 `hold` 占着、工作区干不干净、内容是不是全在主干里（与 `prune` 共用同一判定，允许“并入主干”合并提交）；每块缓存凭什么认它是缓存、最后一次被写是什么时候、现在清不清得了、清不了是为什么（如空间够用、最近写过或被 `aigit hold` 占着）。再加中心的数据目录（`<git 公共目录>/aigit`，别的插件的缓存也在里面，同一插件、同一结论的超过五块时文字里合成一行，JSON 照列全部）、各份共享编译结果的大小、耗时与命中次数，以及各个文件系统的剩余空间。`du`、`clean -n`、自动的一圈共用同一套找、量、判断逻辑。

派活的一方可以拿它找“内容全在主干里、没人在用”的目录接着用，不新建：构建输出认路径，换一个目录不能用，同一个目录接着用就一直有效，省盘，也省一次冷构建。插件只给事实；派给谁不归它管（派活在 aigit 外面）。

**整仓超额、缓存超额或磁盘余量不足时，清到够用就停。** 普通缓存先清最久没写的。共享编译结果还参考重编耗时、占用、命中和连续回收记录。多次因余额不足而放弃保存同一份结果时，可以提前从其它空闲共享结果里腾位置。见[清理规则](rules.md#共享编译结果)。

工作目录可用 [文件分类声明](../files.md) 登记额外的缓存目录和私密文件。块内有声明为私密的文件时整块保留；带缓存标记的目录里没声明的手写文件仍会随之删除，直接跑 `cargo clean` 也会删除构建目录里的手写文件。

## Mac 日常计量

设了整仓上限 `aigit-disk.maxProjectSize` 的仓库直接使用。自动清理和手动 `clean` 在核算项目时更新 `disk/usage.json`。下次可以按上次的目录清单提前核实文件，与查找缓存同时进行。正常上报的变化可让程序放弃过早读到的结果。即使系统没报，也以本轮量到的大小为准。没有额外开关，无需先跑对账。

`aigit disk du --json` 和设置上限后的 `aigit disk clean -n --json` 可借用记录，不更新。看 `project.scan` 或清理日志里的 `scan` 就能核实本轮读了什么。[字段](schema.md#mac-日常计量记录) · [什么时候更快](../../plan-native/cleanup-incremental-mac.md#正式清理与预演)

## 在 Mac 上核对跨轮计量

运行 `aigit disk compare` 会分别完整计量和尝试沿用上次目录明细，逐项核对两遍的结果。首次两边都完整读取，之后每轮交换先后。只在两边一致时更新本机的 `<数据目录>/disk/compare.json`。这份文件本身也占项目空间，下轮按实际大小计入。程序退出就停止读取系统的变化记录。

对不上时退出码为 1，报告首个差异，保留旧账。若有编译或清理同时写文件，等写入结束再核对。仍有差异时保留 `--json` 输出，运行 `aigit disk compare --rebuild` 从头核对。原记录损坏或格式不支持时，先将该文件移出项目留存再运行。核对会花两遍时间，日常查占用仍用 `du`。清理、写入预留和工作目录回收都不读取 `compare.json`。[报告字段](schema.md#mac-跨轮计量对账) · [实测](../../plan-native/cleanup-incremental-mac.md)

## 命令、`status` 和配置

| 命令 | 做什么 |
|---|---|
| `aigit disk install` / `uninstall` | 登记、撤掉 `aigit.onEvent` 和 `aigit.status`、`aigit.daemon.disk`（经 `aigit plugin add disk --on-event --events version --events landed --events closed --events dir_connected --status`），别的不改 |
| `aigit disk du [--json]` | 现在量一遍各工作目录、缓存与中心数据目录，见“看” |
| `aigit disk compare [--rebuild] [--json]` | 仅 Mac。核对两种整仓计量和模拟清理结果，写对账记录，不删除文件。`--rebuild` 本轮不沿用旧明细 |
| `aigit disk clean [-n] [--now] [<工作目录>…] [--json]` | 现在清一圈，规则和自动的一样。`-n`（`--dry-run`）试取现有编译锁，模拟清理，不写状态。`--now` 跳过空间和时间条件，仍保留占位、使用中的锁和内容保护。给 `<工作目录>…` 时只动这些目录里的缓存，别的照量、照报 |
| `aigit disk prune [-n] [--expire <时间>] [<目录>…] [--json]` | 只手动：回收满足 6 条安全条件的整个工作目录（先清缓存再 `git worktree remove`，不加 `--force`，分支留着并提示可用 `git worktree add` 找回）。`-n` 只列会删哪些、为什么留哪些，不拿锁不动手；`--expire` 收 `now` 或 `7d`/`24h` 等，不给读 `aigit-disk.pruneExpire` |
| `aigit disk status [--json]` | 严格只读：不扫目录、不建目录、不建锁、不写文件，读上一圈记下的数与共享编译可预留的余额，现算警报与剩余空间 |

`aigit-disk sweep` 是内部命令（`--help` 中隐藏），由 `on-event` 在通过门槛后脱开拉起执行一圈自动清理，跑完即退出。

| 警报 `kind` | 什么时候 | 什么时候撤 |
|---|---|---|
| `low_space` | 上一圈结束时仍紧且无可清（`exhausted`），并且此刻现算依然空间紧。正文给出剩多少、线是多少、最大的几块各是什么、为什么没动；`since` 用上一圈开始时间 | 此刻空间回到线以内（现算自动撤） |
| `clean_failed` | 同一块缓存连着 3 圈删不掉（比如没有权限，在工作目录里的带 `dir`），或自动整圈连着 3 圈失败（不带 `dir`） | 删掉了或不再算缓存；整圈失败的在下一圈跑成后撤 |

| 配置 | 默认 | 管什么 |
|---|---|---|
| `aigit-disk.auto` | `true` | 有事件时自动清；`false` 时只在手动运行 `clean` 时清 |
| `aigit-disk.cache` | 没有 | 另外当成缓存的被忽略目录，可以写多条，写法和 `.gitignore` 的一行一样（比如 `node_modules`） |
| `aigit-disk.idle` | `3600`（秒） | 多久之内写过的不清，空间紧也不动；`0` 表示不看写入时间 |
| `aigit-disk.interval` | `600`（秒） | 整数秒，空间紧时普通事件两圈之间至少隔多久；`closed` 和 `landed` 不等，失败后仍按此间隔重试 |
| `aigit-disk.minFree` | `20g`，最多取磁盘总量的四分之一 | 剩余空间低于这条线就触发清理。支持百分数（如 `10%`）或大小（`k`/`m`/`g`，1024 进制，如 `20g`），写了就按写的算 |
| `aigit-disk.maxProjectSize` | 不设 | 本机整仓占用上限，包含所有登记的工作目录和 Git 公共目录，如 `80g`。超额时回收缓存，仍超额就报警。支持预留的共享编译副本用同一份余额。外部写入仍可能超额 |
| `aigit-disk.maxSize` | 不设 | 另设的缓存合计上限，大小写法同上 |
| `aigit-disk.pruneExpire` | `7d` | 目录多久没人碰才能整个删，支持 `now` 或 `s`/`m`/`h`/`d`/`w` 时长 |
| `aigit.generated` | 没有 | 插件公共约定（见 `../../plugins/conventions.md`）：用户或其它工具声明的被忽略、可重生成路径，可写多条；`du` 合并本目录绑定清单 `aigit-generated.json` 单列成“生成物”，`prune` 删整个目录时按清单和证据根核实后才跟着删（见 `rules.md` 的“生成物的依据”），平时 `clean` 不动 |

配置写错时一律返回错误码 `config` 并指出键名和非法值，不悄悄退回默认值。

## 要内核知道的

没有。用到的都是现成的：`git worktree list --porcelain -z`，`git ls-files --others --ignored --exclude-standard --directory -z`，`aigit dirs --json`，`aigit -C <目录> hold --list --json`，事件订阅，`status` 的警报出口，外部命令。插件数据放在 `<数据目录>/disk/`：`state.json`、`lock`、`build-budget.json` 与两把编译额度锁、`trash/`、`prune-stage/`、`preserved/`、`sweep.log`（其中 `prune-stage/` 存回收中途的生成物暂存，`preserved/` 存无法安全放回原处的持久保留副本，均不随 `trash/` 清空）。

以后要是想在新目录建好时给它备好依赖（从别的目录复制一份，文件系统支持时不占空间），才会碰到缺口：事件是留下它的那条命令结束以后才送的，赶不上 agent 自己开始装依赖，两边会同时写一个目录。那需要“目录建好时当场叫到”的一个时机，是给命令行加接口的事，到时候过 `AGENTS.md` 的三问；现在不提。

## 先后与决定记录

1. 第一版（已完成）：`install`/`uninstall`、`du`、`clean`（自动和手动）、`status` 和两条警报。哪个系统、哪种文件系统上都有用。
2. `prune`（已完成）：`aigit disk prune` 回收做完的整个工作目录，并引入 `aigit.generated` 公共约定（`aigit-setup` 写、`aigit-disk` 读），`du` 与 `prune` 共用内容全在主干的判断。
3. 未做：`dedup`（先做 Linux 上能交给内核的，再做 macOS）；新目录建好时备好依赖（要先有接口）；工作目录外面的缓存。

负责人 2026-12-10 定了直接做，以下结论沿用：

1. 名字：插件 `aigit-disk`，命令 `aigit disk`。定了。
2. 默认清什么：只认自己带标记的和配置里写的；代价是 Node 项目要配一行才清 `node_modules`，`python -m venv` 的 `.venv` 也要配。另一个选法是照 git，被忽略的都算能丢，没有选。
3. 自动清默认开。2026-12-30 负责人定：按时间来，空间紧时把旧的清掉，不再查进程。此前按进程占用判断，有些系统读不到进程就完全不清，读得到时编译一结束又马上清掉还要用的缓存。2027-01-01 负责人定：`prune` 也不查进程。Linux 上常有几个进程读不全，结果一个目录都回收不了。
4. 进不进默认安装（`aigit setup` 一起装上）：进。2026-12-30 负责人定，插件默认都启用。
5. 排进了 `../../plan.md` 的“五步之外在做的”。
