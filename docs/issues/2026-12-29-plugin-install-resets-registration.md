---
status: fixed
area: aigit
seen: 2026-12-29 ruihuas-MacBook-Air.local fe552c83
---

# 重跑 card 或 dispatch 的 install 后，独立插件的入口被改回旧聚合包

**现象：** Mac 临时仓库中，card 和 dispatch 登记到独立包后，两个 --version 都是 38ee10e5。依次运行 aigit card install、aigit dispatch install 后，两者都回到 77344629。message 仍为 38ee10e5，新会话投递结果为 unsupported。

**重现：** 用 77344629 聚合包，PATH 里有随包旧程序。把 aigit.card.registered 和 aigit.dispatch.registered 设为 38ee10e5 独立包的 current/bin 入口，运行上述两条 install，前后比较两个插件的 --version --json。

**影响：** 消息已同步到收件机，无法开新会话。重新登记两个独立包入口后，同样的双仓库测试可自动开工且只派一次。

**已知原因：** card 和 dispatch 安装时都会经 aigit plugin add 登记，需核对重选程序时对已登记路径的处理。

**处理：** 重跑登记沿用仍存在的程序入口，原入口丢失时可重新查找。回归覆盖同名旧程序在搜索路径中和原入口被移除两种情形。
