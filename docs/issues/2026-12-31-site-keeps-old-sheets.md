---
status: open
area: aigit-site
seen: 2026-12-31 ruihuas-MacBook-Air.local c98dba07
---

# 站点刷新后仍保存每个旧版本的现状单和卡片

**现象：** 核对常驻程序时发现，站点跨请求按提交号保存解析后的现状单、消息和卡片。机器引用前移后，旧条目仍留在表里。根据代码判断，尚未实测进程内存。

**重现：** 保持同一个站点进程和页面连接，让同一台机器反复发布新现状单。每次刷新后对照当前机器数和 sheets.entries、sheets.raw.Parsed 的条数。

**影响：** 机器数稳定时，站点保留的解析结果仍会随现状单版本数增加。

**已知原因：** server.go 的 pages 复用同一个 site。sheets.go 的 read 向 entries 追加，aigit-multi-kit/manifest.go 的 Sheets.Load 向 Parsed 和 Errors 追加，刷新时都没有移除已离开当前引用的条目。这些表独立于 aigit-go-kit 的 Git 对象缓存。
