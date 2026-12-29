---
status: open
area: crates/aigit/src/pkg
seen: 2026-12-29 ruihuas-MacBook-Air.local 495b9579
---

# Windows 可能无法替换正在运行的常驻程序入口

**现象：** 按入口发布代码推断，Windows 上运行中的程序可能占用待替换的入口。尚未在 Windows 验证。

**重现：** 待验证。用 Windows 包安装并启动 web 或 multi，保持服务运行，执行 plugins apply 切到另一份程序，检查入口、退出码和服务状态。

**影响：** 升级可能在发布入口时失败，常驻进程也就无法经新入口交接。

**已知原因：** Windows 入口发布需要替换可执行文件，运行中的映像可能限制替换。
