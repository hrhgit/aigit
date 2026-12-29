---
status: fixed
area: aigit-test
seen: 2026-12-29 ruihuas-MacBook-Air.local 03f3824f
---

# 接收机升级后修复命令漏掉本机旧测试库，多机同步仍失败

**现象：** Mac 从 77344629 升到 03f3824f，aigit test install --repair 移开 received/state.db 后仍报 test/state.db 格式 3，当前只认 4。再次运行仍报同一个错误。

**重现：** 本机先跑过测试，改为接收其他机器的测试结论。两份状态库都留在旧格式，升级后执行 aigit test install --repair，再核对 aigit multi status。

**影响：** 同步反复失败，主干和任务卡状态滞后。实测在测试空闲并持有 worker.lock 时把本机旧库及其附属文件移入 test/incompatible/ 后，同步恢复。

**已知原因：** state.rs 的 repair_format 只处理 shared::db_dir 返回的目录。接收机返回 received，但共享结论处理仍会打开本机库。

**处理：** 修复持同一把测试锁核对本机和接收两份库，分别保留旧库。双库格式 3 的回归覆盖两次修复和重新接收。
