---
status: fixed
area: aigit-test
seen: 2026-12-29 ruihuas-MacBook-Air.local 7488d6af
---

# 派工超时用例可能在模拟 agent 启动前耗尽期限

**现象：** Mac 使用 Nextest 0.9.154 运行 `aigit-test` 的 195 条测试时，194 条通过，`repair::a_repair_times_out_and_is_reported_by_status` 在等待 `agent starts` 时超时。用 Nextest 单独重跑也失败。两次的派工日志都显示“自动修复超过 10 分钟”，都没有生成模拟 agent 的启动记录。同一检出中用普通 Cargo 单独重跑通过，用时 10.20 秒。

**重现：** 在启用 Nextest `ci` 配置的检出中运行下列第一条命令。查看测试临时仓库的 `.git/aigit/dispatch` 下对应的日志和 `bin/aigit-agent.starts`。第二条用普通 Cargo 跑同一个用例。

```sh
cargo nextest run -p aigit-test --profile ci -E 'binary_id(=aigit-test::all) & test(=repair::a_repair_times_out_and_is_reported_by_status)'
cargo test -p aigit-test --test all repair::a_repair_times_out_and_is_reported_by_status -- --exact
```

**影响：** 当派工启动前的准备耗时较长时，测试无法验证运行中的派工超时，可能使整轮检查报失败。

**已知原因：** `aigit-plus/aigit-test/tests/repair.rs` 在解除派工暂停前把期限改成 `now() + 5`。`aigit-plus/aigit-dispatch/repair.go` 在启动前也检查期限。准备超过五秒时派工先到期，测试仍等待模拟 agent 写启动标记。

**处理：** 派工已去掉启动、执行和落地时的期限判断。repair::an_overdue_repair_still_starts_and_lands 将交出时间前移 601 秒，核对总状态报警后原卡仍可启动并通过候选检查落地。
