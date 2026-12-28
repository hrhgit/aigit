# `aigit-agent` 的锁设计

[锁总览](README.md) · [内核、CLI 与主干](kernel.md) · [插件与安装](plugins.md)

## `aigit-agent` 的边界

`aigit-agent` 声明[宿主接口](../extensions.md)，`aigit-agent` 决定占位、回合、发布、送话和失败恢复，宿主适配器提供事实和执行结果。`aigit-agent` 的目录状态锁保护会话和待办。CLI 的 `aigit-work.lock` 保护真实工作目录。适配器不用取得其中任何一把锁，也不直接改 `aigit-agent` 状态。

当前[叫醒路径](../../../aigit-plus/aigit-agent/src/core/wake.rs)已把外部查询和宿主调用移出 `aigit-agent` 状态锁。其余 hook、送话和解析路径仍需逐项核对。下面的送话与会话规则是缩小临界区的目标。

目标是只在状态锁内合并内存状态、核对身份、更新会话、登记回执和原子替换。读取中心和 Git、解析宿主输入、计算差异、生成送话内容和等待外部响应放在锁外。重新取锁后核对该次操作所需的目录身份、会话代数、回合序号和消息摘要，条件变化就丢弃旧计算。

## 送话和回执

当前的 `pause`、`receipt`、`deferred` 和 `wake` 已经包含正确方向，目标方案统一它们的使用方式。

1. 锁内挑选待办并写入发送中的回执，回执包含会话代数、消息身份和内容摘要。
2. 保存后释放 `aigit-agent` 状态锁。
3. 锁外执行宿主叫醒或读取宿主事实。
4. 重新取锁，只在回执仍属同一会话且消息摘要未变时确认成功或登记失败。
5. 失败、超时或进程退出保留待办，允许下一轮重复送达。

回执不能证明外部副作用恰好发生一次。宿主适配器要按回执身份幂等，`aigit-agent` 要把“已送出但未确认”和“明确拒绝”分开保存。迟到回执不能确认新会话，也不能清除新回合产生的待办。

`turn_wait` 的[等待落地路径](../../../aigit-plus/aigit-agent/src/core/turn_wait.rs)在 `landing::wait` 期间、等待完成后的 `aigit status` 中心查询以及缺少 `detail.paths` 时的拒绝文件 `git diff` 期间都放开 `aigit-agent` 状态锁。放锁前捕获会话与快照字段（`session.id`、`hook_seq`、`repo.change`、`repo.version`、`repo.main`、`stir_seq`），重新取锁后经 `turn_is_fresh` / `can_settle_waited` 核对一致再纯内存应用 `settle_waited_precomputed`，仅归并本等待负责的字段，让并发 `tell` 附注与新 `on-event` 主干推进自然保留而不丢弃重试；若已被新会话或新版本取代则退出，其中新会话仍处同一 `(change, version)` 且未结束时按 S-12 保留 `land-env` 不打印旧回合告警。[并发回归](../../../aigit-plus/aigit-agent/tests/turn_wait_lock.rs)以确定性屏障覆盖锁外并发写入、迟到快照丢弃和 S-12 场景。

## 会话与宿主解析

[`SessionEnd`](../../../aigit-plus/aigit-agent/src/core/session/mod.rs) 先在目录状态锁内释放本会话的占位、关闭会话并保存。新会话可以复用同名占位，所以释放必须在交接前完成。随后放锁查询 `aigit status`，再轻量取锁。核对 `SessionGuard`（会话身份、代数、结束状态、宿主与绑定）与 `hook_seq` 一致（不再用文件戳拦截并发 `tell`），即可结算撤回和落地结果；期间若主干已由并发更新推进则以 `MainGuard::Preserve` 保留新主干。查询失败时会话已经关闭。查询期间若发生会话切换或新 hook，就丢弃旧结果，后续事件或刷新可以再核对中心。

[并发回归](../../../aigit-plus/aigit-agent/tests/session_end_lock.rs) 在实际 `status` 已读完中心、尚未返回时检查目录锁可用，覆盖撤回附注、查询失败、异名与同名会话重开，以及只写入 `tell` 而 `hook_seq` 未变的情况。

宿主绑定、子 agent lineage、叫醒地址和配置解析属于锁外工作。沿用 `SessionGuard` 的思路，在锁内捕获会话代数、宿主和绑定摘要，锁外解析后再取锁复核。

复核失败时按场景处理。

| 变化 | 处理 |
|---|---|
| 同一宿主的回合序号前进 | 丢弃旧结果，保留新回合 |
| 会话结束 | 不接收迟到的宿主结果 |
| 宿主绑定被替换 | 明确拒绝旧适配器，不改新绑定 |
| 目录路径重新接入 | 视为新目录身份，旧回执不适用 |
| 解析失败 | 保存可重试的失败事实，不占写锁等待外部程序 |

宿主适配器不需要知道目录锁。它只通过稳定命令和 JSON 返回事实、能力或执行结果。宿主适配器可以用 Rust、TypeScript、Python 或其他适合该宿主的语言。

## 清理目录状态

[`prune_missing`](../../../aigit-plus/aigit-agent/src/core/prune.rs) 在锁外一次收集辅助文件和临时文件。每个已扫描的状态键只处理一次，锁忙留到下轮。状态读取或目录探测出错时保留原文件。清理前非阻塞取得目录状态锁和已有的叫醒锁，再核对状态类型、目录路径和存活情况。无路径的损坏状态和孤儿键需在锁内重查工作树清单，清单读不全时保留文件。

删除锁文件时仍持有相应的锁，放锁后禁止按旧路径重试。Linux 上还会核对打开的文件与路径指向同一 inode。[清理回归](../../../aigit-plus/aigit-agent/tests/prune_errors.rs)覆盖读错、忙锁、工作树清单残缺、当前会话与孤儿文件。大量孤儿同时出现时，逐键重查清单的成本仍需测量。

## 叫醒

`wake_with` 已按下列顺序处理 `<key>.wake.lock` 和 `aigit-agent` 状态锁。

1. 持 `aigit-agent` 状态锁检查会话能否叫醒，非阻塞尝试叫醒锁。锁忙时写入 `wake_dirty` 并保存，交给当前叫醒者复查。
2. 取得叫醒锁后，在状态锁内清除本轮 `wake_dirty`、保存快照。放开状态锁去读配置和查询 Git、aigit。回来应用刷新时核对会话、空闲状态、`stir_seq` 和 `hook_seq`。
3. 选中待办并登记本次发送，放开状态锁调用宿主。回来核对 `session_gen`、会话和本次待办标记。回合已经变化时不能把新空闲状态覆盖掉。
4. 若有新工作且仍能叫醒，继续复查。最多 4 轮，仍未收敛则记 `wake_failed`。正常返回时在仍持状态锁的情况下释放叫醒锁，避免交接时漏掉新的 `wake_dirty`。

普通叫醒用 `read_token` 只读令牌。`ensure_token` 先读，缺失时才拿 `wake-token.lock`，拿到后重读再决定是否原子创建。[并发回归](../../../aigit-plus/aigit-agent/tests/wake_token_lock.rs)覆盖持锁期间读取已有令牌和六进程首次创建。

## 目录独立追平

agent 在原本要发布的回合或任务边界调用 `publish --catch-up`，需要一起释放占位时用 `publish --release-hold <键> --catch-up`。CLI 核清自身落地、保护本地版本，再按条件跟随。独立 `hold --release` 只改变本地占位。适配器只需报告任务和回合事实。

主干变化由 CLI 公布新目标，目录接入和瞬时锁释放按需写 `poke`。后台按[追平调度](../follow/scheduling.md)处理。占位期间仍可读取中心和处理宿主事实。改变工作树前必须经过 CLI 的目录写锁和文件保护。

## 目标删除的热点

验收通过后优先删除以下宽临界区。

- hook 中包含中心查询或宿主解析的目录锁持有段。
- turn 处理把回复生成和发送准备放在状态锁内的部分。
- 以全量 `seen` 读取作为普通 hook 必经步骤的路径。

保留 `lock_light`，但把它定义成“只读主状态后准备短更新”，不能成为第二套状态写入口。所有写入仍回到一个条件确认路径。

