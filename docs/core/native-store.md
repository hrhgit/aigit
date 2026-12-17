# 自研存储引擎

自研引擎为内核数据提供同机、单用户的索引存储。Git 对象和引用仍是主干内容与历史的依据。引擎目前是实验后端，默认构建和安装包仍使用 SQLite。

## 构建与测试

    cargo build -p aigit --features native-store
    cargo test -p aigit-store
    cargo test -p aigit --features native-store --test kernel_events
    cargo test -p aigit --features native-store --test kernel_verdicts
    cargo test -p aigit --features native-store --test kernel_requests
    cargo test -p aigit --features native-store --test queue_golden

`native-store` 在编译时选择内核后端，不能在同一个程序运行期间逐中心选择。新建实验中心时写入 AIGITDB1。SQLite 中心由 native 构建明确拒绝，不做迁移。命令行自己的 `cli/state.db` 仍为 SQLite。

## 文件与索引

内核继续使用 `.git/aigit/state.db` 这一路径。AIGITDB1 文件由 4 KiB 页头和追加区组成。页头含格式标识、当前已发布日志长度和事件持久化水位。追加区包含键值记录、索引页和根页水位。

所有内核记录和二级索引处在一个按字节排序的 Copy-on-Write B+ 树中，扇出为 32。事务先在内存中合并同键更新，再复制受影响的叶页和祖先页，生成一个追加帧。帧完整写入后才以原子水位发布。写锁由操作系统文件锁提供，读请求固定一个已发布根快照。每 256 KiB 扩展日志预留空间，读取映射复用该空间。

索引行沿用 JSON 值编码。事件序号在同一事务内递增。普通写可只发布到进程可见，交付事件序号的请求会在响应前同步日志；同步写在释放写锁后调用 `sync_data`。

## 已完成范围

- 有序单键读取、正反向区间扫描、限量读取、覆盖和删除。
- 一个事务中的多条变更、嵌套保存点、读快照、事件序号与持久化水位。
- 多进程写锁和固定旧根的并发读取。
- 内核发布、队列、事件、冲突、落地记录、差异缓存和合并缓存的 native 适配。
- Native 队列轨迹、请求、事件、结论、落地事实以及真实 aigit 六档目录并发测试。

目前默认路径仍是 SQLite。试验仓库应使用新建临时中心，不与 SQLite 中心共用数据目录。

## 尚未处理的事项

这些事项先记在这里，进入最终收尾阶段前再与负责人确认处理范围。

- 进程或断电中断时日志尾部、已发布长度及持久化水位的检查和恢复。
- 日志记录校验、损坏时的诊断和修复入口。
- 追加日志的回收与压实。Copy-on-Write 会重复写受影响的索引页，文件会持续增长。
- Windows、macOS 和不同文件系统上的映射、锁与同步行为验证。
- native 中心的全量 CLI 测试适配。现有不少测试直接用 SQLite SQL 查询或篡改内核表。
- 发布及入队临时请求、回执在进程中断后的识别与清理。

上述事项没有由实验测试证明安全。跨平台状态和断电状态也没有在本轮性能数据中覆盖。
