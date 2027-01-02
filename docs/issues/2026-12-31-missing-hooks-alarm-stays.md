---
status: fixed
area: aigit-agent
seen: 2026-12-31 claude-code-dev 33ae05e8a
seen: 2027-01-01 ruihuas-MacBook-Air.local 56024e8d
---

# 修好 Codex 接入后，以前漏收的会话仍会一直报警

**现象：** 33ae05e8a 起，aigit status 对接入之后有过活动、却没有收到 hook 的 Codex 会话报 missing_hooks。只有收到该会话的 hook，或把会话归档，警报才会消失。已经结束、不会再打开的会话两样都不会发生。读代码得出，还没有在负责人的 Mac 上看到实际条数。

**重现：** 在信任失效时跑几个 codex exec 会话，恢复信任后再开一个新会话正常工作，看 aigit status 是否还列着前几个。

**影响：** Mac 上 12 月 29 至 31 日的会话多半都会列出来，真正新出现的漏收混在里面看不出，AI 查状态时也会反复看到。

**已知原因：** status/hooks.rs 按接入时间筛选会话，没有看后来是否已经恢复。可以改成：同一宿主之后已有新会话正常收到 hook，就不再报更早的会话，或合成一条只报数量。另外 status/hooks.rs 直接写了 codex 这个名字，与不在 aigit-agent 里写宿主特例的约定不符，应由宿主声明支持活动查询，再按同一规则处理各家。

**处理：** 按宿主和工作目录核对后来正常接入的会话，TestSilentHooks 覆盖失联警报与排除历史活动。
