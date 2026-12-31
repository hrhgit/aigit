---
status: open
area: aigit-daemon
seen: 2026-12-31 ruihuas-MacBook-Air.local 6dd8e9ad
---

# Linux 并行跑底座测试时，刚复制的程序偶尔无法启动

**现象：** 在 arm64 Linux 容器里跑原有黑盒测试，one_process_keeps_every_repository_going 在 tests/daemon.rs:157 启动复制出的 aigit-daemon 时，系统返回 errno 26（Text file busy）。

**重现：** 在 Linux 容器中运行 cargo test -p aigit-test-kit --test daemon -- --test-threads=6。本次并行运行出现一次，随后用 --test-threads=1 跑三条都通过。

**影响：** 换版交接测试在程序启动前就退出。

**已知原因：** 失败点在 fs::copy 之后的 command.spawn，尚未查清此时谁持有可写文件。
