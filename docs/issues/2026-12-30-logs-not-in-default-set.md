---
status: fixed
area: release
seen: 2026-12-30 claude-code-dev 4d42253a
---

# 默认安装不带 aigit-logs，文档却说命令直接能用

**现象：** release/bundle_manifest.py 的 DEFAULT_SET 里没有 logs，所以大包里带着 aigit-logs，但按默认组合安装时不会装它。docs/plus/README.md 的插件表写的是“不用装：命令直接能用”。

**重现：** 用默认组合装一次大包，再跑 aigit logs。只看过清单和安装代码，没有实际装一遍确认。

**影响：** 新用户照文档跑 aigit logs 会找不到命令。绕过：aigit plugins install logs。

**已知原因：** DEFAULT_SET 是手写名单，加 aigit-logs 时没有一起加。

**怎么修的：** 默认组合改为照清单算，包里有的全装，只去掉清单里标了 `frozen` 的。
