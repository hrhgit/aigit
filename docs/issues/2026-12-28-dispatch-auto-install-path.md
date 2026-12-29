---
status: fixed
area: aigit-dispatch
seen: 2026-12-28 windows-wsl f1af7df9
---

# 由后台自动启用派工时，记下的 PATH 可能找不到各家 agent

**现象：** 仓库设置打开派工后，各机由后台进程运行 aigit dispatch install。它把当时的 PATH 记进 aigit-dispatch.path，后台的 PATH 往往没有用户装 agent 的目录。读代码发现，还没有实机出现。

**重现：** 一台没启用过派工的机器，从仓库设置收到 aigit-setup.dispatch.enabled=true，由后台底座自动装上，再看 git config aigit-dispatch.path。

**影响：** 派给这台机器的卡可能启动不了 agent。在平常的终端里重跑一次 aigit dispatch install 就好。

**已知原因：** register 每次都用当前进程的 PATH 覆盖（aigit-plus/aigit-dispatch/src/main.rs）。

**处理：** 启用和重装派工时合并当前与已保存的搜索路径。回归让服务在没有用户工具目录的环境里重装，再由实际派工调用该工具。
