# 现有模块如何重组

2026-12-14 · 主体模块分工已落地，见[实施进展](progress.md)。[返回总览](README.md) · [实施计划](plan.md) · [插件之间的接口](extensions.md) · [锁设计](locks/README.md)

判断分工是否合适，先拿三件事来试。修暂存保护时，几个写入入口能否同时受益。改变落地时机时，是否需要逐家改宿主。接入第五家时，能否保留原有安装程序和 `aigit-agent`。

## 什么需要放在一起

以 `f96976635` 为止的 200 个主线提交为样本，按第一父提交比较 Rust 生产源码。9 次改到 `mainhook/` 时都同时改了 `workdir/`，其中 8 次也改了 `mirror/`。样本含多次大重构，先用它找线索，再看谁实际作决定。

[普通同步](../../crates/aigit/src/workdir/sync.rs)、[主分支更新](../../crates/aigit/src/mirror/branch.rs)和 [Git 提交后的处理](../../crates/aigit/src/mainhook/post_commit.rs)已经共用 `WriteStep`。让这条路径继续负责检查和恢复。只要目标与现场相同，暂存内容是否会被覆盖、上一步是否完成，就应得到相同答案。

| 改造前分散的位置 | 当前归属 | 调用方仍要决定什么 |
|---|---|---|
| `workdir/apply`、`real_index`、`index_undo`、`recover_files` 中的写入与恢复 | `workdir/write`，统一检查 HEAD、索引、文件和写盘记录 | `sync`、`mirror`、`mainhook` 各自确定目标、持有的锁与业务收尾 |
| `workdir/follow_steps`、`catch_up`、`follow` | 工作目录内的一次跟随，复用同一写入路径 | 调度者选择哪些目录现在要跟，单个目录按自身状态决定能否写 |
| `workdir/snapshot`、`tree_snap`、`scan` 中的取样逻辑 | `workdir/snapshot`，对外提供观察到的内容与范围 | 发布、状态和同步各自选择所需范围 |
| `agent` 的 `hook_land`、`timing`、`landing_state`、`outcome` | `core/landing`，只有这里改变自动落地的进度和结论 | 各种触发入口提供当时的事实和确切版本 |
| `agent` 的 `deliver`、`deliver_notes`、`note`、`premise` | `core/delivery`，统一判断话是否还有效、该给谁、是否已经交付 | 冲突、撤回和测试等来源说明事实与需要的动作 |

## 什么需要分开

| 作用范围 | 目标分工 | 当前边界 |
|---|---|---|
| 一次命令或流式请求 | `aigit` 的 `session` 协调准备与收尾，`center` 保留句柄、请求及命令行存储 | [CenterSession](../../crates/aigit/src/session.rs) 的调度职责与 [Center](../../crates/aigit/src/center/handle.rs) 的请求职责分开。外层直接用 `Center::ask`，已删除工作目录层的转发 |
| 整个仓库的检查执行 | CLI 的 [queue](../../crates/aigit/src/queue/) 负责检查派发、重试和警报 | 释放检查锁后才走访目录或做 Git 维护。候选和原子落地仍由内核 `queue` 决定 |
| 调度工作目录 | CLI 的 [follow](../../crates/aigit/src/follow/) 负责发现目录、分配执行机会和唤醒 | 已接入[目录独立追平](follow/README.md)，按目录分页核对进度；`workdir` 决定能否写、怎样恢复，`mirror` 负责主分支对齐 |
| 订阅者的交付进度 | `aigit` 的 `plugin/events` 管批次、游标和重试，`plugin/exec` 管调用 | 按订阅者保序。一家未完成时，其他家能接住下一批 |
| 工具、任务与回合 | `aigit-agent` 的 [hold](../../aigit-plus/aigit-agent/src/core/hold/) 管占位，[session](../../aigit-plus/aigit-agent/src/core/session/) 管会话和角色 | [各家适配器](extensions.md)提供工具事实和回话能力。`aigit-agent` 统一处理未知、重复和迟到的事件 |
| 一次合并与一次排队 | 内核 `merges` 核实合并结果，`conflict` 选择比较范围，`queue` 复核候选 | [求值和写提交分开](merge.md)，历史拒绝和等待候选共用当前输入的计算 |
| 一次测试 | `aigit-test` 分开选择测试块、判断依据、执行命令、提交整轮结果 | `engine` 协调流程，`runner` 只报告实际执行，`round_commit` 统一落盘。跳过与通过有各自的依据 |

## 什么时候值得新增一个包

锁也按资源边界归属模块。`workdir` 负责目录写锁，`mirror` 负责分支锁，内核负责队列事务，`plugin/events` 负责订阅者投递锁，`aigit-agent` 负责目录状态和叫醒锁。调度器只能记录目标和等待原因，不能替这些模块持有资源锁。

- 在已有成员内先按职责收拢代码。需要共享计算时优先复用小范围库接口，如 `aigit-graph` 提供给测试和交叉检查的代码分析。只有独立使用或编译期隔离确有收益时再新增 crate。
- [宿主共用库](../../aigit-plus/aigit-agent/host-kit/src/)集中处理 Rust 适配器的有界帧、按需查询和写出回执。[Claude Code](../../aigit-plus/aigit-agent/adapters/claude/README.md)、[Codex](../plus/agent/hosts/codex.md)、[agy](../plus/agent/hosts/agy.md) 和 [dsh](../plus/agent/hosts/dsh/README.md) 的独立程序通过同一入口处理各自的事件、装卸和叫醒。发行清单由随包适配器目录中的声明生成。`aigit-agent` 保留会话归属、是否落地和何时叫醒的决定。其他语言直接使用 v1 协议，无需链接这些库。
- 需要在 `aigit-agent` 发布后由第三方独立安装、升级或卸载时，给使用它的插件开放一个扩展点。宿主包可以在工作区外开发，接口只依赖其与 `aigit-agent` 约定的命令和 JSON。
- `setup` 和 `disk` 各自独立，按[文件归属](content.md)交接证据。`aigit-plugin-kit` 只共用有多个实际调用者的通用机制。多机留在 `aigit-pro`，本轮不为它改变本机内核。

## 每次只切换一个决定

每项改造跟随[对应的行为验收](plan.md)。先补反例和成功对照，再建立唯一判断入口，逐个接入并删除旧判断。最后才归组文件、收窄 Rust 可见性。移动源码与修改行为分开提交，避免其他任务在大批路径上同时遇到冲突。

复查时按独立需求列出改到的生产模块和同一条规则的修改点，抽查两项可并行需求是否仍需编辑同一份名单。测试、文档和纯路径移动单列。新宿主无需改公共名单，新增落地信号无需改各家适配器，新增写入入口无需复制恢复判断，作为最先验证的三项结果。
