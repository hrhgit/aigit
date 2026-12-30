---
status: open
area: aigit-test
seen: 2026-12-30 claude-code-dev 157aa675
---

# 编译后只清旧产物，不清旧的增量编译记录，占了缓存一半多

**现象：** aigit test exec 在 Cargo 命令结束后会清掉同一个 target 里的旧编译结果，但 target/debug/incremental 不在内。每次包的编译条件变了，就多一份目录，旧的一直留着。

**重现：** 2026-12-30 在 claude-code-dev 上，三个工作目录的 incremental 合计 14.8 GB。aigit-disk-tight 有 309 份，分属 61 个目标，其中 aigit_plugin_kit 27 份。每个目标只留最近写过的两份，删掉 334 份，腾出 9.1 GB。

**影响：** 占掉编译缓存一半多，触发磁盘空间不足的警报。aigit disk 只能整个删掉 target，会连还要用的一起清掉。

**已知原因：** 清理旧结果的代码在 aigit-plus/aigit-test，只看 build 和 deps 里的产物。可以在同一步拿着 Cargo 的锁，按目标名留最近写过的几份增量记录。留两份还是更多，要量一下改动后重编慢多少。
