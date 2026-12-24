# 四个插件的重复判断复查

以 `958b6feb` 为起点，按[原复核表](review.tsv)中 `both` 和 `flow` 的命中项整理代码。各入口继续独立处理自己的例外。用[工作区扫描](rescan.py)再查同一范围，并逐项核对新调用处。

| 范围 | 原来报告 | 原来值得共用 | 整理后报告 | 原命中仍报告 |
|---|---:|---:|---:|---:|
| aigit-agent 的 src/core | 26 | 13 | 8 | 0 |
| aigit-test 的 src | 3 | 2 | 1 | 0 |
| aigit-multi 的 src | 3 | 3 | 0 | 0 |
| aigit-bigfile 的 src | 1 | 1 | 0 | 0 |
| 合计 | 33 | 19 | 9 | 0 |

剩余 9 组都能对应到上次判为误报的条件和函数。比如访客展示和回合交接已经共用投递资格，两处仍分别判断是否接收文件来源附注。另一个例子是运行机和接收机都看强制重跑选项，前者决定挑哪些测试，后者要拒绝不适用的选项。原表的第 34 组来自 aigit-graph，属于误报，未纳入这四个插件。

## 逐项核对

下表前 13 项的路径相对 `aigit-plus/aigit-agent/src/core`。同一处共用判断可能处理多条提示。

| 判断 | 共用位置 | 入口保留的区别 |
|---|---|---|
| 列表和警报中的有效提醒 | `delivery/select.rs` 的 `is_current_for_status` | 等回执时仍可见，警报排除撤回，列表另筛来源附注 |
| 有效待办 | `delivery/select.rs` 的 `is_active` 和 `is_active_todo` | 警报再筛过期项，回合结束还看收件人 |
| 目录是否有工作 | `state.rs` 的 `repo_work` | 正在落地或有主干冲突时不报闲置未落地 |
| 活动落地请求 | `snapshot.rs` 的 `is_active_landing` | 触发处还要匹配当前版本 |
| 落地失败来源和类型 | `landing/outcome.rs` 的 `is_landing_failure` | 撤回、筛选和保留指定键各自处理 |
| 按文件逐个办结 | `delivery/note.rs` 的 `settles_per_file` | 路由仍按同伴提醒的来源和键识别 |
| 主干更新附注 | `caught_up.rs` 的 `is_note` 和 `has_unfinished` | 撤销和休眠时隐藏有各自用途 |
| 无文件的普通核心附注 | `delivery/note.rs` 的 `is_unattached_core_note` | 清理时保留指定长期保存的附注 |
| 能否续行 | `delivery/turn.rs` 的 `can_hand_over` | 等待确认和实际交接分别处理 |
| 是否可用磁盘缓存 | `config_cache.rs` 的 `disk_cache_dir` | 临时 Git 配置绕开缓存，宿主按原顺序查目录 |
| 最后一个任务占位解除 | `hold/mod.rs` 的 `released_last_task` | 同一时刻比较更新前后，访客不触发本地落地 |
| 是否撤回发布失败 | `delivery/refresh.rs` 的 `should_withdraw_publish_failed` | 叫醒仍在锁外查询，锁内应用 |
| 主干冲突压下同因失败 | `landing/outcome.rs` 的 `is_suppressed_by_main_conflict` | 提交时通过 `mark_due_next_turn` 只标记核心待办 |
| 测试失败或不稳定 | aigit-test 的 `state.rs` 中 `is_problem` | 结算和展示共用，单独归因仍只看失败 |
| 测试首次运行 | aigit-test 的 `auto.rs` 中 `block_is_cold` | 有记录时间就跳过读库，二分检查继续用缓存 |
| 是否共享现状单 | aigit-multi 的 `install.rs` 中 `sheets` | 预演列出配置，实际安装才写入。关闭草稿仍可分享现状单 |
| 上次同步是否完整 | aigit-multi 的 `state.rs` 中 `last_round_complete` | 两个入口分别检查本地变化与过期条件 |
| 本机让路提交 | aigit-multi 的 `trunk_segment.rs` 中 `is_own_yield_commit` | 主干分类还看父提交数，历史查询保留原窗口 |
| 应统计的普通文件 | aigit-bigfile 的 `files.rs` 中 `should_count` | 各处保留自己的大小和删除判断 |

[综合排序](ranked.tsv)的 7 对命中有 2 对与有效待办等规则重合。另 5 处分别共用 `refresh_unread_text` 更新未读文案、`reset_delivery` 清旧回执、`replace_origins` 更新来源及标记、`seen_at_other_head` 比较读过的文件版本、`clear_unused_due_tree` 清空到期路径关联的版本。

## 如何复查

在仓库根目录执行。第一条使用固定提交核对原表，第二条读取工作区，包括新增 Rust 文件。

```sh
uv run --with-requirements bench/dispersion/requirements.txt python -B bench/dispersion/evaluate.py
uv run --with-requirements bench/dispersion/requirements.txt python -B bench/dispersion/rescan.py
```

工作区扫描比较条件、相对路径和函数名，忽略行号移动，新增条件或出现新函数时标为待复核。相同文件里同名方法仍可能混淆。抽出公共函数后条件组会消失，改名也可能产生同样结果，所以需要结合上表和行为测试核对。此结果不能说明其他写法下没有重复。

## 验证记录

四个插件默认测试首轮结果如下。工作区同时存在其他开发中的修改。把 `958b6feb` 单独解出并构建，再用相同测试名复跑首轮失败项，对照失败断言和原因。

| 插件 | 通过 | 失败 | 对照结果 |
|---|---:|---:|---|
| aigit-agent | 841 | 18 | 18 项在原版相同位置失败，涉及收件人、会话、子任务占位和落地 |
| aigit-test | 141 | 0 | 首次运行、二分与状态相关用例通过 |
| aigit-multi | 150 | 5 | 共享测试 3 项和配置损坏后同步 1 项在原版复现。远端超时 1 项新旧版单跑都通过，工作区重跑该组 6 项全通过 |
| aigit-bigfile | 61 | 0 | 普通文件和排除路径的检查通过 |

另加一项临时配置测试后重跑配置组，5 项通过。新用例在 `AIGIT_NO_LIB=1` 下也通过。以上不将复跑计入首轮总数。现有失败未改断言，也未据此变更收件人和同步规则。未跑全仓和长时测试。

## 新办法找到的其他位置

[新算法和复核表](next/README.md)基于重构前的固定提交。回到工作区又检查了看板和消息的批量对象读取、readfs 的改名与交换、disk 的清理统计、crosscheck 的主干责任查询、plugin-kit 的配置缓存失效。对应的重复动作仍能在两处看到。它们属于后续候选，本次没有据此更改这些插件。新表里还会出现本轮已整理的回执等动作，不能把不同来源的结果简单相加。
