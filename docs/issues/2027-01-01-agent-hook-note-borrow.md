---
status: fixed
area: aigit-agent
seen: 2027-01-01 ruihuas-MacBook-Air.local 21c52be8a
---

# 处理收件箱时借用冲突，全仓测试程序无法编译

**现象：** Rust E0502，aigit-plus/aigit-agent/src/core/delivery/hook.rs:186 写 state.inbox.notes[i] 时，第 138 行取出的 w 还要在第 195 行传给 overwrite::is_first。

**重现：** 导出 21c52be8a，在独立目录执行 aigit test exec -- cargo test --workspace --locked --offline --no-run。

**影响：** 阻塞全仓编译测量。本轮全仓对照固定在引入此改动前的 bb13f413e。

**处理：** 判断和取来源都直接读 state.inbox.notes[i]，不再借着旧引用；主干 5baf1f31 起能编译。
