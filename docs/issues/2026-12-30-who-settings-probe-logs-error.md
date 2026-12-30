---
status: fixed
area: aigit-agent
seen: 2026-12-30 claude-code-dev ea423241
---

# 列设置项时 aigit-who 把 settings 当成路径，每次记一条错误日志

**现象：** aigit settings 会挨个问各命令有哪些可设置的项。aigit-who 没有这个子命令，把 settings 当成要查的文件，报 path 错并写进日志。

**重现：** aigit settings，再看 aigit logs who。

**影响：** 功能不受影响，日志里多出和真问题无关的错误。

**修复：** 由设置命令标明探测身份。各插件略过探测时的退出错误，平时直接运行仍照常记录，程序崩溃和警告也照常记录。
