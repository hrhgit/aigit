# 前 7 条架构复核与整理记录

## 范围

本轮根据架构复核意见检查内核、CLI 会话和 `aigit-multi`。目标是修掉真实的结构不顺，避免为了形式统一把已经成立的边界重新抽象一遍。第 8 条 native store 按负责人安排单独处理，本轮不接线、不迁移，也不清理相关文件。

## 逐条结论

### 1. 主干转移后的结算入口

原意见把现状描述成两套投影状态机，这一点不准确。主干移动后的 Git 到 SQLite 投影原本就统一经过 `Store::record_main_inner` 和 `history::apply_reconcile`。实际不顺在于入口有多个小包装，并且 `store/reconcile` 与 `queue` 互相调用。

本轮新增 `MainTransition`，把普通主干转移、共享主干转移和落地后的候选清理收进 `Store::record_main_transition`。候选引用删除也归到 `Store`，减少 `queue` 反向暴露的存储细节。双向模块依赖仍保留，因为彻底拆开会改变当前恢复和队列推进边界，后续另行设计。

### 2. Git 与 SQLite 两阶段写入

原意见认为 `pass`、`advance` 和 `reconcile` 各自重写了投影协议，核查后属于夸大。Git 引用先 CAS 移动，再由统一 reconcile 事务记录事实，是跨 Git 和 SQLite 时保持单恢复路径的现有设计。撤回、回滚和共享主干也已经走这条路径。

本轮不增加第二套事务抽象，只收拢了主干转移入口，避免重复包装继续增长。

### 3. 请求生命周期

内核对外仍只有 `request::handle` 这一条请求入口，内部的 reconcile、pass 和 finish 函数没有暴露给插件。真实问题是 `Store` 同时承载存储句柄和请求期缓存，CLI 的 `Center`/`CenterSession` 还需要调用方在长流程中记得清理缓存。

本轮将内核 `Store` 的三个请求期缓存收进 `RequestState`。`Store::done()` 统一清理规则指纹和主干缓存，刷新错误仍由请求入口在生成回执后取走，避免跨请求丢失警告。CLI 的 `Center::done()` 仍保留为跨外部插件、等待和锁循环的显式 cache fence，没有把这些边界改成自动 Drop，以免改变请求结束时机。

### 4. CLI 会话模式

`CenterSession` 原先用多个 prepare 包装入口和 `FinishOpts` 布尔字段拼出隐式模式矩阵，调用方容易误配。本轮改为 `PrepareMode` 和 `FinishMode`，统一使用 `CenterSession::open(mode)` 与 `finish(mode)`，删除旧的 `prepare_*` 和 `open_for_request` 包装入口。队列运行、插件运行、hook 和普通写命令的差异由模式表达。

### 5. 多机事实源与回退顺序

插件分库和工作目录状态分层是架构边界，不应简单合并。真实问题集中在多机 `synced_shared` 的快照和回退顺序分散。本轮新增 `TrunkSnapshot` 与 `resolve_trunk_snapshot`，让 `round`、`status` 和 `prepare_step` 共享同一套事实读取顺序。`LastRound` 作为同步进行中的一致性快照仍保留，Manifest 作为状态丢失时的重算材料仍保留。

### 6. 插件扩展模型

`fact`、`drafts` 和 `check` 的配置项和子操作确实不同，但传输语义也不同。通用事实是 blob，草稿带父提交和基线，检查使用候选分支。当前强行抽象统一能力提供方会增加底座复杂度，且没有第二个实现验证抽象边界。

本轮不改协议。现有 `protocol.md` 和 `Config::from_pairs` 已集中说明和解析三类能力。后续若出现第二家同语义实现，再按实际共性提取接口。

### 7. `aigit-multi` 同步轮职责

同步轮已有阶段结果类型，核心问题是阶段共享 `&mut State`，错误记录和阶段计算耦在一起，`round_push` 同时承担检查、推送、共享主干推进和旧引用清理。

本轮将 `step3_trunk` 对 `State` 的访问改为只读，并新增 `apply_trunk_state` 在外层统一应用主干阶段的持久状态。这里的“只读”只针对多机状态对象，阶段仍会通过 `CenterConn` 执行 Git/内核规划所需的 advance、merge 和冲突处理，这些副作用是现有语义的一部分，没有强行拆掉。`round_push` 拆为 `prepare_push` 和 `execute_prepared`，明确推送前检查、延迟和实际执行的边界。`prepare_push` 仍接收可变状态，因为检查失败和最后试推时间的落盘时机是现有错误语义的一部分，暂不为此引入克隆或增量状态协议。

## 验证

- `cargo fmt --all -- --check`
- `cargo check -p aigit-core`
- `cargo check -p aigit`
- `cargo check -p aigit-multi`
- `cargo test -p aigit-core --lib`，39 个通过
- `cargo test -p aigit --bin aigit --no-fail-fast`，77 个通过
- `cargo test -p aigit-multi --lib`，19 个通过
- CLI 跨层定向测试，55 个通过
- 多机定向集成测试，16 个通过
- `git diff --check`

本轮没有创建 Git commit，也没有处理第 8 条 native store。工作树中原有的其它文件变化未清理。
