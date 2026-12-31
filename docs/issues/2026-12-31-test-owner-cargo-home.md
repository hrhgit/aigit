---
status: open
area: aigit-test-kit
seen: 2026-12-31 ruihuas-MacBook-Air.local 398fa36c
---

# 锁测试子进程在临时目录重编依赖，等服务启动超时

**现象：** macOS 上跑 web 的 killed_owner_stops_background_web_service，父进程等 120 秒失败。子用例 owner_process 最后用时 225 秒，期间进程树显示它在运行 cargo build -q -p aigit --bin aigit，rustc 读取临时仓库下 .cargo/registry 里的依赖。

**重现：** 未设置 CARGO_HOME 时，运行 cargo test -p aigit-test-kit --test web。若在主测试进程准备好 aigit 后构建输入又更新，子进程检查时会重编。

**影响：** 重编时间计入等待服务启动的时间，负载高时会误报，随后同目录其他程序也可能重新编译。可在本轮命令里显式指定平时使用的 CARGO_HOME。

**已知原因：** run_lock_owner 在 TestRepo::command 指定的临时 HOME 里调用 aigit_bin。没有显式设置 CARGO_HOME 时，Cargo 的缓存目录跟着 HOME 变了。
