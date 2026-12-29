---
status: open
area: aigit-multi
seen: 2026-12-29 claude-code-dev f139b5d7
---

# 同步程序在跑时重跑 multi install 会等锁 30 秒后失败，配置没写进去

**现象：** aigit multi install aigit-dev --notify 在步骤 4 报“等待正在进行的多机操作释放锁超过 30 秒”，aigit-multi.notify 没有写入。当时常驻同步程序一轮接一轮，每轮 5 到 15 秒，两轮之间间隔很短，等锁的一方一直抢不到。

**重现：** 远端较慢（一轮 5 秒以上）且引用频繁变化时，保持常驻同步程序运行，再跑 aigit multi install <远端> --notify。

**影响：** 已接入的仓库没法用文档里的命令改设置。绕过：git config aigit-multi.notify true，常驻程序会自己读到；也可以先 aigit multi stop 再 install（未试）。

**已知原因：** install 写配置时要拿 round.lock，最多等 30 秒，常驻程序每轮都拿同一把锁，没有让路的办法。
