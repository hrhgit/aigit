---
status: open
area: aigit-daemon
seen: 2026-12-30 claude-code-dev 71f05114
---

# Mac 上插件会在两秒内起几百个短命进程，系统安全检查也跟着忙

**现象：** 2026-12-31 01:43:32–33（北京时间），Mac 系统日志里有 553 个不同进程号的 aigit 插件触发安全检查：multi 245、agent 140、card 70、versions 49、logs 28、message 14、board 7，同期 syspolicyd 写了 1728 条日志。当时插件是 0.4.1-dev.442，刚好有一个 Codex 会话结束回复。只抓到这一次，没有逐进程 CPU 时间，谁叫起来的、多久一次、升到 470 后还有没有，都没查。
