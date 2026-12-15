# 独立追平的实施与验收

[总览](README.md) · [调度](scheduling.md) · [一致性](consistency.md) · [锁设计](../locks/README.md) · [本机计划书](../plan.md)

以 `938a7b10a` 为行为对照，现有 CLI 已接入按目录分页的跟随调度。内核落地顺序、发布顺序、文件保护、宿主协议和显式 `sync` 各自保留原有边界。具体测试结果和未跑范围见[实施进展](../progress.md)。

## 实施分工

| 阶段 | 已接入 | 后续核验 |
|---|---|---|
| F1 单目录入口 | [工作树](../../../crates/aigit/src/workdir/worktree.rs)按唯一目录号选取，锁前轻量读号、锁内单趟复核早于恢复，重复身份全部停下 | 继续覆盖管理目录被替换、挂载中断、非 UTF-8 路径 |
| F2 轻量调度 | [CLI 调度库](../../../crates/aigit/src/follow/db.rs)保存目标、目录、定向请求、瞬时等待与 `inventory_issues`，空闲 `queue run` 跳过全量枚举，全量枚举时按 `is_gitdir_gone` 清理失效目录行 | 继续测多页慢回调下的写放大与跨进程限流 |
| F3 镜像与回调 | [目录尝试](../../../crates/aigit/src/follow/spread.rs)在本目录锁内调用跟随，主检出复用 `mirror`，跨线程按调用链继承锁 | 评估慢回调持有本目录写锁、主检出对齐先于普通目录的影响 |
| F4 反例和测量 | 单目录模型、真实 CLI 屏障和 Git 内容断言 | 补齐多页慢回调、全部线程阻塞和多进程重复扫描的性能对照 |
| F5 真实入口 | [队列入口](../../../crates/aigit/src/queue/mod.rs)与后台复用 `FollowRun`，接入时按需唤醒。发布和显式同步沿用各自业务规则 | 复跑流式请求、主检出、无通知推进和当前格式日志恢复 |
| F6 删除旧路径 | 已去掉整轮走访锁、全仓完成水位和转交路径。测试等待实际目录和订阅者写入结束 | 旧数据不迁移。当前调度表缺失时重建，继续检查其他状态未被重置 |

## 设计模型

[model.py](model.py) 抽象一个目录、一次无通知的主干前进、一次本地请求、目录锁释放和处理中断。遍历得到 2,824 个状态、6,918 次转换和 4 个终态。分别去掉重读主干、两侧复查之一、确认条件、轮次条件或计划复核都能得到反例。模型没有覆盖分页、公平性、真实 Git、SQLite 崩溃和宿主回调。

## 必测先后

| 场景 | 必须看到的结果 | 入口 |
|---|---|---|
| 前一页尚未确认，继续取后面的任务 | 每页最多 32 行，后续页仍可取。目录表缺失后重建目标会更换 `epoch` | [分页与重建](../../../crates/aigit/src/follow/db/tests.rs) |
| A 的回调停住，B 连续跟上两笔落地 | B 无须等 A。并发回调不会继承兄弟目录的锁 | [follow_parallel_callbacks](../../../crates/aigit/tests/follow_parallel_callbacks.rs) |
| A 仍在回调，B 放掉最后一个占位，主干不再变 | 另一个 `queue run` 在 A 返回前补跟 B，慢回调期间检查和事件仍可前进 | [runner_wakeup](../../../crates/aigit/tests/runner_wakeup.rs) |
| 同一目录被两次选中，第一次尝试读到的主干已经过期 | 新主干、目录内容和确认记录都不能倒退 | [spread_follow](../../../crates/aigit/tests/spread_follow.rs) |
| 扫描后移名、改目录号、重建同一路径 | 身份失配不能恢复到新目录 | [spread_identity](../../../crates/aigit/tests/spread_identity.rs) |
| 目录锁或索引锁忙 | 仅暂缓这个目录，释放后可追平，不忙等 | [spread_lock_retry](../../../crates/aigit/tests/spread_lock_retry.rs) |
| 队列状态变化 | `queued` 时保留目录，`waiting` 时按空闲目录处理，不替换待落地版本 | [spread_guards](../../../crates/aigit/tests/spread_guards/main.rs) 和 [spread_follow](../../../crates/aigit/tests/spread_follow.rs) |
| 主干已变但缺少目标，或主干没变却丢了目录表 | 普通命令能唤起重建，旧观察失效，其他订阅游标保留 | [catch_up_spread](../../../crates/aigit/tests/catch_up_spread.rs) 和 [cli_state_recovery](../../../crates/aigit/tests/cli_state_recovery.rs) |
| 写文件、索引或引用中断，或自身落地随后被撤回 | 按写盘记录恢复，未知现场保留，已撤内容不复活 | [单目录恢复](consistency.md) |
| `AIGIT_NO_RUNNER=1` | 关闭自动启动，显式 `queue run` 仍能处理 | [队列与调度](../dispatch.md) |

沿用验收编号 `#12`、`#53–57`、`#80`、`#84`、`#110`、`#126`、`#161`。检查自动唤醒时只观察 Git、文件、调度行或事件接收记录。`Lab::settle` 会主动运行队列，不能用它证明后台自己醒来。测试暂停和故障注入会切换到串行执行，验证线程并发用真实回调屏障。

## 性能对照与下一步

在同一主机轮换基线和候选，分别跑内置 Git 和纯 Git。覆盖 1、8、16、32 个目录，再用 33 和 65 个目录跨页。阻塞第一页中的一个回调，核对最后一页在其返回前能否推进。再占满全部 4 个线程，分别测同进程后续任务和另一进程主动校准。

记录主干推进时间、空闲目录 P50/P95、最慢可运行目录、最后一次释放到追平、工作树枚举、SQLite 写事务、锁等待、Git 调用和进程拉起。优先量出全表登记、并发重复扫描和持有目录锁执行外部回调的成本，再决定是否缩小临界区或增加跨进程限流。

## 切换边界

旧数据不兼容、不迁移。当前格式的派生进度可重新发现。重建时不能改写主干、删除未结写盘日志、清空其他状态或重置工作树。
