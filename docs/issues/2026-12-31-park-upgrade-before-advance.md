---
status: open
area: aigit-park
seen: 2026-12-31 ruihuas-MacBook-Air.local bb81e2b1
---

# 升级放回并发用例偶尔在 advance 前就结束

**现象：** Mac 上整组跑时 upgrades::an_old_caller_landing_during_restore_forces_a_new_judgment 等了 120 秒没等到 gate/candidate。查看时 _reconcile 已退出，未拿到当次退出原因。

**重现：** cargo test -p aigit-park --test all -- --nocapture --test-threads=4 出现一次。单独复跑通过，改用 3 个测试线程跑整组 48 条也通过。

**影响：** 该次没有执行到旧调用方抢先落地的步骤。

**已知原因：** 原因待查。races::race 现在检测到工作进程提前结束就打印其输出，再现时可据此定位。
