---
status: open
area: aigit-web
seen: 2026-12-31 ruihuas-MacBook-Air.local 8ae7f5ec
---

# 远端留言未填完时点“算了”关不掉对话框

**现象：** Chrome 159 打开仓库状况页，接收会话或留言空着时点“算了”，对话框仍打开。TypeScript 版已复现。

**重现：** 从 /overview 点“给远端会话留言”，保持接收会话和正文为空，点“算了”。

**影响：** 取消也被要求填表。按 Esc 能退出。

**已知原因：** overview.html 把取消按钮也写成 submit，act.js 生成的 message-to 和 message-text 带 required，浏览器的必填校验阻止了表单关闭。
