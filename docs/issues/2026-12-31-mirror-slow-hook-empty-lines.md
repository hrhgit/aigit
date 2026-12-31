---
status: open
area: crates/aigit
seen: 2026-12-31 ruihuas-MacBook-Air.local a1bb29b5
---

# 分支慢钩子并发落地测试偶发读到空文件

**现象：** Mac 的 mirror_races::a_slow_hook_on_the_branch_does_not_hold_up_landings 在 common/mod.rs:305 改第八行时读到零行。

**重现：** aigit test exec -- cargo test -p aigit --test main_recovery

**影响：** 默认并发 297/298，测试在准备改动时中断。三线程重跑时该项通过。

**已知原因：** 尚未定位写文件的一方。
