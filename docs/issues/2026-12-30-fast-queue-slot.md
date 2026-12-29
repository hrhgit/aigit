---
status: open
area: aigit-test
seen: 2026-12-30 ruihuas-MacBook-Air.local 14f2e57c
---

# 同仓库两个自动快检占满两路名额，其中一路只在等锁

**现象：** Mac 上 `aigit test jobs --json` 的上限为 2。两个 `_fast` 都指向同一仓库，均为 `running`，只有第一个带 `cargo check` 命令。`lsof` 显示两者打开同一份 `test/fast/worker.lock`，对第二个进程采样 1 秒，39 次都停在 `flock`。

**重现：** 在同一仓库的后台快检尚未结束时再落一次，等两个 `_fast` 登记后从另一个终端执行 `aigit test exec -- /bin/sleep 1.2`。看 `aigit test jobs --json` 里的 `source`、`state` 和 `command`。

**影响：** 本机三条探针等了 248 秒仍未启动，随后手动撤掉探针。队列只剩一路快检运行时重试，三条相同命令依次执行，合计约 4.3 秒。

**已知原因：** `src/main.rs` 先调用 `schedule::enter`，`src/worker.rs` 的 `fast_round` 随后才等工作目录锁。`src/schedule.rs` 的 `can_start` 按已开始的任务数分配名额。可让同一仓库的自动快检只占一路，允许后续能运行的任务先用空位。需保留历史查询期间到达的主干更新，见 `src/fast.rs` 的 `wake`。
