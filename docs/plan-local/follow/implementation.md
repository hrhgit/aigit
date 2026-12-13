# 独立追平的实施与验收

[总览](README.md) · [调度](scheduling.md) · [一致性](consistency.md) · [锁设计](../locks/README.md) · [本机计划书](../plan.md)

本项以 `938a7b10a` 为行为对照。它只改变目录调度，不改变内核落地顺序、发布顺序、文件保护、宿主协议和显式 `sync`。生产入口一次只切换一种调度方案。

## 设计模型

`model.py` 抽象一个目录、一次无通知的主干前进、一次本地请求、目录锁释放和处理中断。新版模型不保存领取槽，当前模型遍历得到 2,824 个状态、6,918 次转换和 4 个终态。去掉读取主干或条件确认后均能得到反例。模型没有模拟真实 Git、SQLite 崩溃和宿主回调，这些由下列集成场景覆盖。

## 实施分工

| 阶段 | 改动范围 | 完成条件 |
|---|---|---|
| F1 单目录入口 | `workdir/{mod,catch_up,done,worktree,origin}.rs` | 身份核对早于恢复，锁内只做复核和写入，给出实际进展和阻挡 |
| F2 轻量调度 | `follow/` 与 `center/cli_db.rs` | 目标、目录行、`poke` 和条件结算可独立测试，不建 `slot` 或 `claim` 表 |
| F3 镜像与回调 | `mirror/`、`workdir/follow.rs`、`plugin/exec.rs` | 主检出只有一条推进路径，外部回调和临时文件隔离 |
| F4 反例和测量 | `tests/`、`bench/` | 同一屏障脚本覆盖基线和新方案，真实 Git 状态证明最终内容 |
| F5 真实入口 | `session.rs`、`queue/`、`workdir/{connect,publish,sync,state}.rs` | 自动、手动、流式和显式入口都用同一目录尝试 |
| F6 删除旧路径 | 主持方统一改文档和内部断言 | 验收通过后删整轮走访锁、领取表和重复重试 |

## 状态与 SQLite

目标状态使用现有 CLI SQLite。目录行至少包含 `dir_id`、`gitdir`、`checked`、`poke`、`reason`、`dependency` 和 `wait_id`。不增加执行槽、进程号或领取记录。

验证下面三种查询的计划和并发行为。

```sql
CREATE TABLE follow_dir(
    dir_id TEXT PRIMARY KEY,
    gitdir TEXT NOT NULL,
    checked INTEGER NOT NULL,
    poke TEXT,
    reason TEXT,
    dependency TEXT,
    wait_id TEXT
);

-- 两个互斥的部分索引查询，合并时去重并补足批次
SELECT dir_id
FROM follow_dir
WHERE poke IS NOT NULL
ORDER BY checked, dir_id
LIMIT :batch;

SELECT dir_id
FROM follow_dir
WHERE poke IS NULL AND checked < :round
ORDER BY checked, dir_id
LIMIT :batch;
```

扫描和结算都使用短事务。工作者在锁外执行，回写时按 `dir_id`、旧 `checked`、旧 `poke` 和 `epoch` 条件更新。条件失败表示有新请求，不能重试旧结果。

## 必测先后

| 场景 | 必须看到的结果 |
|---|---|
| A 有长时间占位，B 连续落地两次 | B 的目录两次独立追平，不等待 A |
| 最后一个占位释放且主干不再前进 | 释放后的目录仍能被双向复查带到目标 |
| 两个进程同时选同一目录 | 只有一个取得目录锁，另一个不写错误、不覆盖状态 |
| 扫描中接入、移名和重建路径 | 身份按 `dir_id` 区分，旧结果不能写新目录 |
| 主干在锁外计算期间前进 | 旧计划被条件复核丢弃，新目标留在下一轮 |
| 目录锁、分支锁和索引锁忙 | 只暂缓该目录，其他目录继续 |
| 写文件、索引或引用中断 | 由现有写盘证据恢复，未知状态保全现场 |
| 自身落地随后被撤回 | 按主干历史吸收落地和撤回，不复活已撤内容 |
| `AIGIT_NO_RUNNER=1` | 显式 `queue run` 仍能处理，自动启动只被关闭 |

沿用已有验收编号 `#12`、`#53–57`、`#80`、`#110`、`#126`、`#161`，新增场景放入对应 CLI 集成测试。慢回调和外部命令用屏障，禁止用固定睡眠判断先后。

## 性能对照

基线和候选在同一主机轮换运行。使用 1、8、16、32 个目录和连续多波主干变化，分别测试内置 Git 和纯 Git 模式。记录主干收齐时间、空闲目录 P50/P95、最慢可运行目录、最后一次释放到追平、全仓枚举、SQLite 写事务、锁等待、Git 调用和进程拉起。

目标是一个目录忙时其他目录的延迟不随忙目录外部回调线性增长。若新增的条件写和扫描成本超过收益，保留轻量查询和按需校准，不能退回整轮完成锁。

## 切换和删除

切换前停止旧后台执行者，保留真实写盘日志、本地绑定、事件游标和 agent 回执。首次启动只从 Git 和目录事实重建新调度状态。旧调度数据不迁移，旧入口不与新入口并行运行。禁止用移动主干、删调度库或重置工作树回退。

验收通过后删除 `Walker` 的整轮串行协调、`spread.lock`、`spread_seen`、`reset_seen`、`hand_over`、持久化 `slot` 和 `claim`、回调整批串行分支及只为它们存在的清理逻辑。把测试从“其他目录没有动”改成“其他目录可以独立完成”。
