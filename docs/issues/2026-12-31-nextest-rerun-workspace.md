---
status: open
area: aigit-test
seen: 2026-12-31 ruihuas-MacBook-Air.local 79455e74
---

# 定位失败提交时，复跑单条测试仍让整个工作区参与编译

**现象：** Mac 上以 79455e74 为目标的远程测试，在 27 个不同提交上复跑了同一条 aigit-agent::all 测试 host_wake_external::unconfirmed_wake_skips_reidle_relaunch_and_never_leaks_across_session_switch。现场看到 cargo test --no-run --workspace 和最多 8 个并行 rustc。27 次是复测次数，实际重编了哪些包尚未统计。

**重现：** 用当前 .aigit/config 让主干测试定位一条 Nextest 失败用例首次出错的提交。查看 phase=bisecting 的记录和 Cargo 子进程，核对每次切换提交后的编译参数。

**影响：** 每个候选提交都要检查整个工作区，可能重编无关包。同期 8 核机器 CPU 空闲为 0%，另有 Git 等后台活动，尚未单独量出复测的开销。

**已知原因：** 共享配置 block.nextest.rerun 带 --workspace，-E 只筛选运行的测试。aigit-plus/aigit-test/src/bisect/rerun_eval.rs 的 eval_rerun 展开模板后直接执行，未走 test exec 的自动缩小范围。待验证按测试所属包和目标缩小编译范围，例如本例用 -p aigit-agent --test all。对照同一批提交的复测结论和耗时，核对旧提交上用例尚不存在时的结果。
