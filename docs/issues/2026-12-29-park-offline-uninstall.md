---
status: open
area: aigit-park
seen: 2026-12-29 ruihuas-MacBook-Air.local ea0b6683
---

# 离线卸载停放插件后重连会把作者目录退回

**现象：** 审查卡 80b5a537 在本机两个中心复现，乙方作者目录的 api.txt 从 value=broken 变回 value=old。原提交仍在 Git 历史中。

**重现：** 乙同步停放能力和坏提交，离线卸载停放插件。甲据上次登记停下该提交。乙再连上接收停放。

**影响：** 作者目录在占位前跟随主干退回。

**已知原因：** 卸载会同时移除本机的能力声明和推进前回调。运行机仍有旧声明，接收机的 before_advance::prepare 在回调为空时直接放行。
