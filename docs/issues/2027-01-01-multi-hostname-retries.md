---
status: open
area: aigit-multi
seen: 2027-01-01 192.168.0.14 c44397d6
---

# 主机名变化后同一仓库反复报机器号冲突并重试

**现象：** Mac 的机器号和仓库路径与已收到的现状单一致，系统返回的主机名发生变化。22:17:02 起同步报 duplicate_machine，到 22:20:10 切换主程序前已有 11 次，换版后仍反复出现。同步进程在跑，多个轮次失败。

**重现：** 在同一仓库对照已收下的本机现状单和本轮 site，核对机器号与路径相同、主机名不同。查看 aigit multi status --json 的 last_round.error_code 和本机同步日志。

**影响：** 同步无法完成。65.03 秒内同步程序、已回收子进程和常驻请求子进程合计用 9.184 CPU 秒，约占一核 14.1%。现场用 aigit multi stop 暂停，保留登记和远端身份。

**已知原因：** aigit-pro/aigit-multi/src/lib.rs 的 site 由主机名和路径组成，identity.rs 的 classify_self_manifest 遇到 site 不同即拦截。现场证据能解释拦截原因，尚需区分主机名变化和真实的第二份仓库，并保住原有撞号保护。
