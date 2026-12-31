---
status: fixed
area: aigit-web
seen: 2026-12-31 ruihuas-MacBook-Air.local 398fa36c
---

# 整机高负载时插件状态变化偶尔未能在两秒内推送

**现象：** macOS arm64 8 核、系统一分钟平均负载超过 100 时，web 黑盒并行复跑有两次在 tests/plugins/snapshot.rs:90 超时，串行复跑也遇到一次。单独复跑该用例通过。

**重现：** 并行编译较多时运行 cargo test -p aigit-test-kit --test web -- --test-threads=2。用例从收到初始状态后改写 test 的依据文件，等待推送的失败状态。

**影响：** 偶发推送延迟或测试超时。单独运行 plugins::snapshot::snapshot_poll_refreshes_only_the_changed_plugin_before_the_full_refresh 可复核。

**已知原因：** Go 的 hub.go、原 TypeScript 的 hub.ts 和旧 Rust 的 hub.rs 都在一轮工作记录整理完毕后再等一秒核对快照。这段等待以及下一轮查询都在用例的两秒内，尚未测出各段在失败当时的耗时。

**处理：** Go 版从每轮开始计算快照间隔，把工作记录的采集耗时算进一秒内。原两秒断言和新增计时回归通过，原 51 条黑盒串行复跑全部通过。
