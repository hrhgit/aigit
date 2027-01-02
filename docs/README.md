# aigit 的文档

[AIGit 自主版本管理设计讨论稿](plan-native/README.md)持续记录新系统的已定方向、待定问题和相关实验。

2026-12-31 的[`aigit-agent` 底座方案](plan-agent/README.md)讲怎样用 Go 从头写底座：统一各家宿主的事件和操作，插件和脚本都能拿来编排（前 4 步已做完，见[先后](plan-agent/move.md#先后)）。

2026-12-26 的[并行协作改进计划](plan-collaboration/README.md)列出检查失败归属、定向测试、状态展示、快速编译诊断和汇合验收。

[统一设置设计稿](ideas/settings.md)讲哪些设置归仓库、哪些归机器，以及还没做的插件清单、共享范围和 `aigit-web` 里的设置页。已经能用的部分见 [plus/settings.md](plus/settings.md)。

[插件互查状态](ideas/plugin-state.md)讲插件之间怎么查得轻、怎么知道回答旧没旧。状态快照和 `aigit multi machines` 已实现，直接读快照还没做。

[问题记录](issues/README.md)是发现了但还没解决的问题，一个问题一个文件，里面有写法。用 [`aigit issue`](plus/issue.md) 来写和查，为什么这样做见[设计稿](ideas/issues.md)。

先读 `core/README.md`：目标、内核只做四件事、名词、本机和多机。再按要做的事读下面对应的篇。

设计文档都放在这里，分层和代码对应：`crates/` 对 `core/`，`aigit-plus/<插件>` 对 `plus/<插件>`，`aigit-pro/<插件>` 对 `multi/`（多机同步 `aigit-multi` 已可用，见 `multi/usage.md`）。独立外部服务插件放在 `aigit-integrations/`。怎么装、怎么卸的说明跟着插件包放，不在这里。

已完结的前期计划记在 `plan.md`（本机五步与 `v0.3.0`）、`plan-kernel-tighten.md`（内核格式 3 收紧）和 `plan-revert.md`（落地被撤回以后的目录行为、通知和实测）。想过、值得做、但还没排进计划的事，记在 `ideas.md`。稳定版的版本号、打包、安装与退回流程见 `release.md`。

2026-12-14 推进中的[本机并行协作架构](plan-local/README.md)从工作目录、内核和插件三侧梳理职责：[实施计划书](plan-local/plan.md)列四批改造与验收条件，[目录独立追平](plan-local/follow/README.md)与[锁重设计](plan-local/locks/README.md)记录并发调度优化，[进展记录](plan-local/progress.md)跟踪四家宿主迁出、效率收口与待补的跨平台/真机验收。

2026-12-16 的[前 7 条架构复核与整理记录](../worklog/2026/2026-12-16-architecture-review.md)说明了内核主干转移、CLI 会话、多机事实读取和同步轮边界的判断、改动与暂不处理项。第 8 条 native store 不在该记录的实施范围内。

## 内核：`core/`

| 篇 | 讲什么 |
|---|---|
| `README.md` | 目标、内核只做四件事、名词、本机和多机 |
| `storage.md` | 数据怎么存 |
| `parallel-engine.md` | 脱离 Git 线性主干的资源分片并行引擎 |
| `names.md` | 名字：主人、机器、agent 三段，存在哪、在哪里看到 |
| `merge.md` | 合并只有一条规则；收版本、发现冲突、排队和落地、落地前看结论 |
| `merge-check.md` | 冲突检测怎么算：批量交给 git、结构快路径的条件、合并规则和缓存键、最低 git 版本 |
| `workdir.md` | 工作目录这一边：改动什么时候开始和结束、并入主干、跟上主干 |
| [record-check.md](core/record-check.md) | 核对未记改动、状态与自动补记 |
| `main-branch.md` | `main` 分支和主干自动对齐 |
| `plugins.md` | 内核给插件开的接口，为什么这样开 |
| `kernel-line.md` | 命令行和内核之间的线：命令行直接用内核库的清单 |
| `commands.md` | 命令 |
| `platforms.md` | 能在各种系统上用 |
| `performance/` | 速度；`README.md` 是初测和索引，各次实测按主题各一篇 |
| `acceptance/` | 必须处理的情况（验收测试，按主题拆成四篇，测试里按编号引用） |
| `testing.md` | 测试分级、运行方式和编写约定 |
| `not-doing.md` | 现在不做的 |

## 插件接口：`plugins/`

| 篇 | 讲什么 |
|---|---|
| `README.md` | 插件是什么、来往总表、最小例子和各篇索引 |
| [base.md](plugins/base.md) | 统一插件管理底座（`crates/aigit`）：清单与安装包合一、依赖图、全仓升级与热切换 |
| `pre-land.md` | 落地前被问：`pre-land` |
| `on-event.md` | 有事件时被告诉：`on-event`，订阅与投递规则 |
| [packages.md](plugins/packages.md) | `aigit plugins` 管理本机独立发行包 |
| `status.md` | 插件状态快照公开格式、写给 `status` 看的话、看插件的情况 |
| [`logs.md`](plugins/logs.md) | 插件日志：`aigit logs`、日志格式和插件里怎么记 |
| `follow.md` | 替 aigit 往工作目录里写主干的新内容：`aigit.followCommand` |
| `commands.md` | 当命令用、自己去查和做 |
| `kernel-interface/` | 内核接口清单：总表与配置在 `README.md`，读请求、写请求、事件、错码各一篇 |
| `data-compatibility.md` | 插件数据跨版本兼容草案：基础内容、附加内容与适用边界 |
| `multi-machine.md` | 多机使用的本机接口、侧边落地与本机目录归属 |
| `conventions.md` | 插件的约定 |
| `environment.md` | 环境和 Windows |
| `example-tell.md` | 一个完整的例子：`aigit-tell` |
| `examples/aigit-tell` | 一个能用的小插件 |

## aigit-plus：`plus/`

| 篇 | 讲什么 |
|---|---|
| `README.md` | 一圈怎么转、警报、不做的、先后 |
| `agent/README.md` | `aigit-agent`：接各家 agent，总览、名词对照与各篇地图 |
| `agent/hooks.md` | 接进宿主、hook 时刻表、热路径开销、`aigit agent tell` 与读记录 |
| `agent/landing.md` | 落地边界、验证过的版本、按内核现状算落地结果、冲突与主干并入 |
| `agent/holds.md` | 目录占位（`hold`）与回合结束统一决策表 |
| `agent/state.md` | 状态文件、侧车、单条读路径、损坏重建、锁、配置和 `status` |
| `agent/context.md` | 中心级共用上下文的第一阶段命令、边界和后续注入建议 |
| `agent/subagents.md` | 子 agent 唯一登记表 `session.agents`、遗忘淘汰与单遍目录定位 |
| `agent/delivery.md` | 统一送话队列、`Note::finished()`、主干并入与动态警报 |
| `agent/premise.md` | 话看的是哪一版：`--version`、`--main` 和 `--checking`，前提变了先等说话的插件确认 |
| `agent/wake.md` | 叫醒闲着的会话：规则、口令与局限 |
| `agent/hosts/` | 四家宿主唯一对照表（`README.md`）与各家适配细节 |
| `agent/host-wire.md` | 外部宿主适配器协议 v1（登记、装卸、正向 hook、回执、换会话、反向叫醒与诊断） |
| `agent/host-setup.md` | 外部宿主批量装卸协议（`aigit-agent host setup`） |
| [agent/who.md](plus/agent/who.md) | `aigit who` 查询文件写入历史 |
| [agent/turns.md](plus/agent/turns.md) | `aigit agent turns` 查看本机请求记录，支持按时间筛选 |
| [review.md](plus/review.md) | `aigit review` 检查相似代码 |
| [run.md](plus/run.md) | `aigit-run`：耗资源的命令排队执行，别的插件怎么接 |
| [test.md](plus/test.md) | `aigit-test` 主干测试、按块结算和配置 |
| [test-failures.md](plus/test-failures.md) | 按失败条目归因、三种判定、`rerun`/Nextest 配法与统一待办对账 |
| [test-local.md](plus/test-local.md) | `aigit test local` 选块 |
| [test-narrow.md](plus/test-narrow.md) | `aigit run` 要测的范围写大了自动缩小 |
| [test-fast.md](plus/test-fast.md) | 主干快速编译与本地检查对照 |
| [test-trim.md](plus/test-trim.md) | 编译后清掉不会再用到的旧结果 |
| [park.md](plus/park.md) | 主干编译失败时停下整次落地，修好后放回 |
| `bigfile.md` | `aigit-bigfile`：大文件和热点文件，给规范、提醒、列热点、出拆分任务 |
| `crosscheck.md` | `aigit-crosscheck`：提前发现不碰同一个文件的冲突 |
| `graph.md` | `aigit-graph`：代码里谁引用谁，几个插件共用（库和命令已做，已接进 `aigit-crosscheck` 和 `aigit-test`） |
| `platform.md` | `aigit platform`：查看本机系统和 Git 文件设置 |
| `mergedriver.md` | `aigit-mergedriver`：合并驱动，解掉两边在同一处各插几行的假冲突 |
| `readfs.md` | `aigit-readfs`：透明的读文件记录层，把目录照穿着挂出来、记下碰过哪些文件（写时复制工作目录的第一步；已冻结，默认不装） |
| `cow/` | `aigit-readfs cow`：写时复制的工作目录（已冻结，默认不装）。`README.md` 讲分层、开目录与构建实测；`follow.md` 讲 `cow connect`/`unmount`/`prune`、下层锁协议与在线跟主干；`lifecycle.md` 讲统一收场、挂载点认领、层身份核对、配置读法与安全校验 |
| [`files.md`](plus/files.md) | `aigit-files`：分类被忽略的文件，报告可能进版本的私密文件 |
| [`line.md`](plus/line.md) | `aigit-line`：目录线、按目录撤回和实验 |
| [`card.md`](plus/card.md) | `aigit-card`：任务卡，开头写打算、结尾写结果 |
| [`dispatch.md`](plus/dispatch.md) | `aigit-dispatch`：发任务卡就自动启动指定的 agent |
| `disk/` | `aigit-disk`：把工作目录里能还的空间还回去（已做 `du`、`clean`、`prune`、`status` 和警报，以及 `aigit.generated` 约定；总览在 `README.md`，规则、JSON 与性能各一篇） |
| `setup.md` | `aigit-setup`：一键初始化中心、安装插件并接入各家宿主 hook |
| [issue.md](plus/issue.md) | `aigit-issue`：记下和了结问题，攒反复出现的候选，自带 skill |
| [settings.md](plus/settings.md) | `aigit settings`：整个仓库共用的设置，各机自动采用；插件怎么报出自己的设置 |
| `setup-extra-hosts.md` | `aigit setup --host <id>`：单独接入与管理额外或随包宿主 |
| `performance/` | aigit-plus 插件实测（`aigit-graph`、`aigit-readfs`） |
| `upstream/README.md` | `aigit-upstream`：多机同步（已停用，搁置重做，见 `plan.md`；重做的方案在 `multi/`） |
| `upstream/impl.md` | `aigit-upstream` 停用前的实现记录（不编、不测、不打包） |
| `upstream/gaps.md` | Lean 模型找出的多机同步缺口记录（供重做参考） |
| `web.md` | `aigit-web`：网页总览（第一版只看、第二版能动手，都已做） |
| `work.md` | `aigit-web` 的首页：各会话的每次请求、改动和落地，按机器和时间看 |

## 多机（aigit-pro）：`multi/`

各机照常在本机落地，由一个普通的 Git 远端确定共有主干的顺序。第 0–4 步的程序在 `aigit-pro/`。从 [上手](multi/usage.md) 选择只共用主干、再共享结论或同时共享草稿。验证范围见 [测试](multi/testing.md)。本机接口见 [多机与本机](plugins/multi-machine.md)。

| 篇 | 讲什么 |
|---|---|
| `README.md` | 要做到的、六条规矩、形状、一轮、和以前定的不一样的地方、先后与部署时的选择 |
| `remote.md` | 远端上放什么：三种引用、现状单、留多久、机器号重了、远端是 GitHub 时 |
| `versions.md` | 在做的版本怎么互相看见：推什么、怎么收、基线没到、对面关了 |
| `trunk.md` | 主干怎么合到一起：一轮里主干这一步、抢输、两级落地、人自己用 git |
| `facts.md` | 机器之间只搬事实，不带话；两台机器怎么算出同一个答案；结论怎么共用 |
| `protocol.md` | 版本、事实与主干检查的 v1 JSON 接口 |
| `server.md` | 自建服务器、接收检查、身份、通知、直连和测试机 |
| `site.md` | 独立部署的工作记录页：直接读服务器上的裸仓库，只看不动手（设计稿） |
| `turns.md` | 会话和请求在机器之间全文共享（设计稿，暂缓） |
| `github.md` | GitHub 私有仓库、规则集与候选检查 |
| `ssh.md` | SSH 连接和各场景的远端命令次数 |
| `plugins.md` | 这个系列（aigit-pro）拆成哪几个插件：多机推拉、数据模型、共享黑板、消息和独立外部集成 |
| [records.md](multi/records.md) | 设计稿：任务卡、消息这类记录改存数据库，机器之间直接传变化 |
| [max.md](multi/max.md) | `aigit-board` 共享黑板与 `aigit-message` 智能体消息的命令、合并方式、可见范围和扩展边界 |
| `usage.md` | 上手、命令、配置、状态和警报 |
| `testing.md` | 怎么证，怎么测：模型、模拟、要测的情况、要量的 |
| `model-findings.md` | Lean 多机模型的历史复审、现行证明及其前提 |
| `revert-findings.md` | 单机落地被撤回后的早期实测记录（现行方案见 `plan-revert.md`） |
