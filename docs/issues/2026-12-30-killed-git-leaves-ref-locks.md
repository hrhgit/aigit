---
status: open
area: aigit
seen: 2026-12-30 claude-code-dev 20e01e2b
---

# 落地时 Git 挪分支中途被杀，留下的引用锁要人删，提示却说稍后再试

**现象：** Linux 上用含 2c526458 的程序跑随机中断，第 19 次后 sync 一直报“这个目录里有别的 git 操作正在更新引用或索引，稍后再试”，再跑几遍也不恢复，当时没有任何相关进程。

**重现：** crash.py aigit 60 7，时机随机，不一定每次出现。也可以在一步写盘没做完时，手工留下工作目录的 HEAD.lock 和 refs/heads/<分支>.lock。

**影响：** 这个目录停住，直到有人删锁。确认没有 git 在跑后，把两个锁都挪走，再跑一次 aigit sync 就恢复，实测内容没丢。

**已知原因：** Git 更新分支时同时持有 HEAD.lock 和分支的锁，被 SIGKILL 就留下，Git 自己也不会清。报错在 crates/aigit/src/workdir/write/finalize.rs，没说是哪个锁、放了多久。至少应写出锁的路径和存在时间。能不能自动清掉，要看怎样确认没有 Git 还在用它。

**已补诊断：** `aigit status` 和受阻的 `aigit sync` 会列出各锁的路径、距上次写入的时间和处理步骤。对 Git 的共享锁还没有可靠的归属证据，仍需在确认仓库里的 Git 都退出后由人挪走。实测与平台核对见[中断试验](../plan-native/native-trials.md)。
