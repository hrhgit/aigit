---
status: open
area: aigit-web-kit
seen: 2026-12-31 ruihuas-MacBook-Air.local 43cd979c
---

# 工作记录清单视图中较长标题旁的“自动”徽章会竖向折成两行

**现象：** 在工作记录页（/）切换到“清单”视图时，标题较长的自动任务行中，“自动”徽章被挤压在截断标题与右侧时间信息之间，纵向折成“自 / 动”两行。

**重现：** 打开工作记录页（/），点击“清单”和“两周”，查看包含较长中文标题的自动卡行（如任务转交类自动卡）。

**影响：** 仅影响清单视图局部排版观感，不影响点击查看详情。

**已知原因：** aigit-plus/aigit-web-kit/src/page/work.css 中该徽章缺少 white-space: nowrap 或 flex-shrink: 0 约束。
