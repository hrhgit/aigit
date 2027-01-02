---
status: open
area: aigit-multi
seen: 2026-12-31 ruihuas-MacBook-Air.local f6ed8310
seen: 2027-01-02 ruihuas-MacBook-Air.local 5dc71c1c3
---

# 机器列表测试未生成 Git 跟踪文件时读文件失败

**现象：** macOS arm64 上，迁移前的 f6ed8310c 和本次工作目录中，机器列表与 status 的各字段对照通过，随后在 machines.rs 第 37 行读取 git-trace 时因文件不存在而失败。

**重现：** aigit test exec -- cargo test --locked -p aigit-multi --test all machines::machines_match_status_without_reading_history_or_work_trees -- --exact

**影响：** 未能继续核对是否多读历史或工作目录。设置 AIGIT_NO_LIB=1 强制调用外部 Git 后本例通过。

**已知原因：** 测试直接读取 GIT_TRACE 指定的文件。使用内置 Git 时可以没有外部 Git 调用，也就没有对应的跟踪文件。
