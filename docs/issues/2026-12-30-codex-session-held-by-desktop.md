---
status: open
area: aigit-dispatch
seen: 2026-12-30 claude-code-dev 2fceec4d
---

# 桌面端开着 Codex 会话时，派工续做会一直撞锁失败

**现象：** 2026-12-30 Mac 上卡 4fa06608 续做四次都报 thread already has an active writer。占着会话写锁的是 ChatGPT 桌面端拉起的 codex app-server。派工重试也没用，卡先显示 paused(failed)，后来是 waiting 且 running=true，看不出要人去桌面端关掉这个会话。

**2026-12-31 再次出现：** 卡 90eacd45 写完结果约 15 分钟后，用 `card new --append` 接着派 172c1d44，报同样的错，状态为 paused(failed)。`card continue` 一次后，状态在 waiting 和 active 之间来回变，running 一直为 true，launch 一直未确认。这次没查是哪个进程占着写锁。绕过：用 `card new --replaces` 换新会话做。
