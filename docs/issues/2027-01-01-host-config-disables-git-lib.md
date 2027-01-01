---
status: fixed
area: aigit-core
seen: 2027-01-01 ruihuas-MacBook-Air.local 26142507
---

# 宿主只传入远端访问配置，本地跟进也绕过内置 Git

**现象：** 一个等待跟进的文件、26 个目录，模拟 10 项临时远端配置时启动 854 次 Git，去掉这一组后 286 次。无临时配置且显式关库时也为 854 次。随后空跑三组分别为 30、0、30 次。

**重现：** 单机临时仓库，交替运行 queue run 三轮。临时键名、对照和核对方法见 docs/plan-native/background.md。

**影响：** 同批工作消耗的 CPU 时间中位数从 1.81 秒升至 4.99 秒。重复读配置、列引用与解析引用占了很大一部分。

**已知原因：** crates/aigit-core/src/inside/mod.rs 把 GIT_CONFIG_COUNT 的存在当成整组退出内置读取的条件，没有区分配置用途。

**处理：** 内核和插件按临时配置实际内容决定是否可用内置 Git。只有 credential、http 时保留本地读取，配置查询保留来源和原始顺序。包含本地项和异常输入时交给 Git。
