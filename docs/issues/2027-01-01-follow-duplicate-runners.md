---
status: open
area: aigit
seen: 2027-01-01 ruihuas-MacBook-Air.local 26142507
---

# 同一主干反复查询会同时启动多份目录跟进程序

**现象：** Mac 上只开一个 request --stream，6 个目录等待跟进时，连查同一主干五次，同时观察到 5 个 queue run --background。查一次只观察到 1 个。两轮分别启动了 1119 次和 266 次 Git，均核对了文件与 HEAD。

**重现：** 临时仓库、单文件，无多机和插件。关自动拉起后落地，再恢复自动拉起，连续发五次 protocol 2 的 main 请求。宿主临时设置和实测见 docs/plan-native/background.md。

**影响：** 同一轮目录被多个程序同时查，重复读取配置与引用，空闲机器也可能持续吃满 CPU。

**已知原因：** request_cmd.rs 每行都收尾。queue/kick.rs 在只需跟进时看到待办即可启动，没有在启动前认领。几个进程可以同时读到同一待办。
