---
status: open
area: aigit-line
seen: 2026-12-31 ruihuas-MacBook-Air.local 3ee689cf
---

# 放弃实验时接受 -m 但丢掉说明

**现象：** 原 Rust 版接受 aigit line try end --none -m "说明"，放弃实验时没有保存这段说明。Go 迁移保留了原来的行为。

**重现：** 在独立工作目录开始一次实验，运行 aigit line try end --none -m "说明"，再用 aigit line try list 查看实验。也可在无实验的目录运行，Rust 版返回 no_experiment，说明参数已被接受。

**影响：** 使用者可能以为这段说明已经记下来。

**已知原因：** Rust 命令给 -m 写了 requires = "land"，但与结束方式的参数组一起使用时，--none 或版号仍能和 -m 一起通过解析。放弃和选择分支不接收这段说明。
