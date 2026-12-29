---
status: fixed
area: crates/aigit/src/pkg
seen: 2026-12-29 ruihuas-MacBook-Air.local 495b9579
---

# 整包升级接口时用执行安装的旧程序核对新插件

**现象：** 任务卡 a13eff8b 提供的实测结果显示，旧 aigit 拒绝同包升级接口的新 core 和新插件。

**重现：** 准备一份新 core 和新插件使用相同新接口版本的包，用旧 aigit 执行 plugins apply --from 指向该包。

**影响：** 目标组合彼此匹配，整包切换仍被拒绝。

**已知原因：** check_kernel_interface 比较的是当前执行命令的程序支持的接口版本。求解出的目标 core 版本未参与这一步。

**处理：** 读包只核对清单，选定目标组合后按目标核心接口检查所有插件。整包换版、单独换版拒绝、整批回退与单独回退拒绝已验证。
