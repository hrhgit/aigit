---
status: fixed
area: aigit
seen: 2026-12-30 ruihuas-MacBook-Air.local 8a1985d4f0df3813869297c2ab90c358bca72d1a
seen: 2026-12-31 ruihuas-MacBook-Air.local 978684e8
seen: 2026-12-31 claude-code-dev 2824ffa6
seen: 2026-12-31 ruihuas-MacBook-Air.local a1bb29b5
seen: 2027-01-02 ruihuas-MacBook-Air.local 8411c7423
---

# 平台代码检查把安装中断测试的 cfg!(debug_assertions) 判成了平台调用

**现象：** Mac 上定向运行 workdir_changes::platform_code_lives_in_one_file，报 crates/aigit/src/pkg/transaction.rs mentions cfg!(。从 8a1985d4f 原样导出、空 target 重编也在同一处失败。

**重现：** cargo test --locked --offline -p aigit --test workdirs workdir_changes::platform_code_lives_in_one_file -- --exact

**影响：** 该检查在原主干和改用运行时路径的副本中都失败。

**已知原因：** b7c75a847 引入的 interrupt_after 用 cfg!(debug_assertions) 控制中断测试，检查按字面禁止了所有 cfg!(。

同一检查还有第二处不过：crates/aigit/src/pkg/install.rs:224 直接写了 ".exe"，也是 b7c75a847 引入的。检查遇到第一处就停，读目录的次序不同，所以 Mac 和 Linux 报的文件不一样，两处要一起改。

**处理：** 安装和恢复统一从内核的平台模块取系统标记，中断注入改按调试构建编译。检查只放行实际的平台文件，并覆盖新共用库。工作目录 290 项和安装恢复 15 项通过。
