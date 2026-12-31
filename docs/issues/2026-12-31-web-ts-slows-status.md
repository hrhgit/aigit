---
status: open
area: aigit-web
seen: 2026-12-31 claude-code-dev 59182d0d
---

# aigit-web 换成 TypeScript 后，每次 aigit status 和底座每分钟的核对都多花一百多毫秒

**现象：** aigit status 会运行 aigit-web status --json，底座每分钟运行 aigit-web _tick。Linux（2 核）各跑 8 次取中位数，status 从 20 毫秒变成 143 毫秒，_tick 从 2 毫秒变成 129 毫秒，--version 从 2 毫秒变成 182 毫秒。一次 status 占的内存从 4 MB 变成 55 MB。Rust 版是本机装着的 0.4.1-dev.470，新版是 target/debug 里 Deno 编出的单文件程序，两版编译配置不同，但差距主要在 Deno 启动。

**重现：** 对两版程序各跑 aigit-web status --json、_tick、--version 计时。

**影响：** aigit status 被 agent 和测试反复调用，本机带插件一次约 600 毫秒。aigit-site 迁完后也是同样的启动开销。

**已知原因：** 每次都要启动整个 Deno 运行时，程序 68 到 111 MB。迁移时只比了服务的启动和空闲内存，没有比这几个短命令。
