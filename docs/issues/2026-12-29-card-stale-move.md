---
status: fixed
area: aigit-card
seen: 2026-12-29 ruihuas-MacBook-Air.local 1e7e6abe
---

# 迟到的换机请求仍能停掉重新开工的任务

**现象：** 三个临时仓库里，乙刚按新指令开工，卡为 active，order.say 为 newer。同步旧请求后，乙的卡转为 waiting，执行目标变为丙，order.say 清空。

**重现：** 沿用 aigit-card/tests/facts.rs 的三机交接用例。甲派给乙，乙认领并把进度同步给丙。丙先发 card move 到自己，暂不推送。乙依次执行 card stop、card continue --say newer、card start。再同步丙、乙，检查乙的卡。

**影响：** 迟到请求能打断已按新安排开工的会话，并把工作交给先前指定的机器。

**已知原因：** relay::apply 核对 generation 后对 Move 免查 order，直接暂停当前执行者并尝试交接。应区分首次处理旧请求与续办同一请求已经发起的暂停。

**修复：** 在 `relay::Outbox` 中按请求键记录进行中换机的阶段与原任务快照；首次处理对 `Move` 同样严格核对轮次与指令时间，过期请求直接以 `changed` 拒绝；已受理等待旧进程退出的换机按进度续办，交接失败时恢复原任务并把原因答复给请求方。
