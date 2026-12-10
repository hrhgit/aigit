# aigit-readfs：透明的读文件记录层

> 现状（2026-12-10 负责人定）：留着、不再投入、稳定包默认不装。代码、测试和文档留在仓库里照常编、照常测；要用就用 `release/package.sh --with-readfs`（仅 Linux）打的包，或自己从源码编；出了错只修会影响别的部分的。

把一个目录原样挂到一个临时挂载点，在挂载点里读写都照穿到原目录，只记下碰过哪些文件。它是写时复制工作目录的第一步（见 `../ideas.md`），第二步的分层和写时复制也做在它上面（`aigit-readfs cow`，见 `cow/README.md`）；它也是 `aigit-test` 运行时读集的来源（见 `test.md` 的“自动分块”，已接上）。

先只做 Linux（FUSE）。代码在 `aigit-plus/aigit-readfs`：一个库，一个命令 `aigit-readfs`。它不依赖内核代码；照穿模式（`run`）和底层 `cow` 命令可独立使用，`cow connect` 与 `cow follow` 经外部命令和 JSON 与 `aigit` 来往。

## 怎么用

```
aigit-readfs [-C <目录>] [--json] run [--dir <目录>] [--out <json>] -- <命令…>
```

挂上 `--dir`（默认当前目录），在挂载点里跑命令：当前目录在原目录里时，命令在挂载点里对应的位置跑，不然在挂载点的根上跑。命令行接受全局 `-C <目录>` 与 `--json`（照别的插件，无论传不传 `--json` 都输出固定 JSON，经 `aigit --json readfs check` 转发同样可用）。命令的环境里多两个变量：`AIGIT_READFS_SOURCE` 是原目录，`AIGIT_READFS_MOUNT` 是挂载点。命令结束后卸载，输出一个 JSON：

```json
{"ok":true,"exit_code":0,"signal":null,"source":"/abs/dir","mountpoint":"/tmp/aigit-readfs-1000/dir-…-0",
 "lazy_unmount":false,"read":[…],"written":[…],"stat":[…],"missing":[…],"listed":[…]}
```

路径都相对原目录、用 `/` 分隔，原目录自己写成 `.`。五组：

| 组 | 记什么 |
|---|---|
| `read` | 打开来读过的文件（只读或读写打开），读符号链接 |
| `written` | 打开来写、新建、截断、改权限或时间、删、改名的两头、建链接、建目录 |
| `stat` | 查过属性（存在、大小、修改时间）的文件，打没打开都算。构建缓存命中时源码只在这里 |
| `missing` | 找过、不存在的路径（比如编译器挨个试模块文件）。后来自己建出来的也在里面 |
| `listed` | 列过内容的目录 |

同一个文件可以在几组里。记的是打开的方式，不是真读了多少字节。

JSON 默认打到标准输出的最后一行（命令自己的输出也在标准输出上），要干净的 JSON 就用 `--out` 写到文件。标准输出管道提前关掉时安静退出，退出码 141（`cow mount` 会先卸载再以 141 退出，不留活挂载点）。出错时照插件的统一格式输出 `{"ok":false,"error":…,"message":…,"data":null}`，那句话同时写到标准错误。

**退出码。** 命令跑了就照传命令的退出码，被信号杀掉是 128 加信号号（JSON 的 `signal` 给出信号号）。aigit-readfs 自己的：

| 退出码 | 什么情况 | `error` |
|---|---|---|
| 125 | 挂不上或遇忙拒卸：这个系统不支持、没有 FUSE、找不到 `fusermount3`、挂载失败、目标目录非空/已有挂载、`cow unmount` 遇占用 | `unsupported`、`mount`、`busy` |
| 126 / 127 | 命令起不来 / 找不到 | `command` |
| 124 | 别的：卸不掉、写不了 `--out`、目标为非目录/悬空符号链接、配置/参数/冲突/未挂/仓库或中心未初始化/外部命令失败（被信号打断返回 `128+信号号`，`error` 为 `interrupted`） | `unmount`、`io`、`conflict`、`unmounted`、`name`、`config`、`usage`、`git`、`aigit`、`no_main`、`not_initialized`、`not_a_repo` |

照 `timeout`、`git bisect run` 的习惯挑了这几个数。命令自己也可能用它们，要分清就看 JSON 的 `ok`。

另外两条：`aigit-readfs check` 看这台机器能不能挂；`aigit-readfs clean [--mountpoint <目录> | --layer <目录>]` 清掉残留挂载与活记录（只强卸 `fsname` 属于 readfs 且层身份匹配或对应层确已失活的断连挂载，绝不卸载非 readfs 挂载或别层活挂载；对已失活的层无论是否需要卸载都会清掉其 `control`、控制套接字和 `run/ctl`，并顺手回收死 `*.ctl` 与 `clean-locks/` 锁文件）。

**写时复制。** `aigit-readfs cow connect|unmount|run|mount|status|lower|swap|follow|prune|init` 把一个层目录叠在一个只读的下层上挂出来：输出统一用 `lower` 和 `layer`（`cow run` 环境给 `AIGIT_READFS_LOWER`、`AIGIT_READFS_LAYER`，并清除外层继承的 `AIGIT_READFS_SOURCE`），`cow status` 报告互不相交的 `changed`、`deleted`、`opaque`，支持指定挂载点、一条命令建可用工作目录、默认严格卸载（遇忙报 `busy` 列出占用者，强卸须显式 `--lazy`）和带共享锁保护的旧下层清理，详见 `cow/README.md`、`cow/follow.md` 与 `cow/lifecycle.md`。

**库。** `Mount::new(目录)` 挂上（写时复制用 `Mount::cow(下层, 层目录)` 或 `Mount::cow_at(下层, 层目录, 挂载点)`），`mountpoint()` 是挂载点，`lower()` 和 `layer()` 给出写时复制的下层与层目录（`lower()` 与 `translate()` 动态读取在线换下层后的当前下层），`record()` 随时拿到目前为止的记录（不用卸载），`unmount()` 卸载并交出记录；丢掉 `Mount` 也会卸载。`check()`、`clean_stale()`、`clean_mountpoint()` 和命令的两条一样。

## 怎么做的

- **照穿。** 每个请求照原样转给原目录里的同一个路径：读、写、建、删、改名（包括 `RENAME_NOREPLACE`、`RENAME_EXCHANGE`）、硬链接、符号链接、权限、属主、时间、截断、`fallocate`、`fsync`、`fsyncdir`、`statfs`。新建的文件按调用方的 umask 定权限。mmap 照常能用（读写都试过）；`O_APPEND`、`O_TRUNC` 照传。
- **编号。** 挂载点里的 inode 号是这一层按路径发的，改名时跟着走，删掉或换下层解绑以后打开着的文件和目录照样能读、改属性和 `fstat`，新查找拿到全新编号避免页缓存与类型切换错乱。仅经 `readdir` 预分配、尚未被内核 `lookup` 的提示节点（`lookups == 0`）受上限约束并按 LRU 淘汰，避免长时挂载或大目录扫描内存无界膨胀。这张表和系统无关（`nodes.rs`）。
- **挂载点放哪。** 每个用户一个私有目录 `$TMPDIR/aigit-readfs-<uid>/`（`O_NOFOLLOW | O_DIRECTORY` 打开并校验 `uid == euid`、`mode & 0o077 == 0`，遇符号链接或过宽权限直接拒绝，建好后规范化路径使含符号链接的 `$TMPDIR` 仍与 `/proc/self/mountinfo` 对得上），挂载点叫 `<目录名>-<路径的哈希>-<号>`。同一个目录每次挂到同一个地方，构建工具记的绝对路径就不会每次都变：cargo 不会因为路径变了就重编，可编进程序里的绝对路径（`CARGO_MANIFEST_DIR`）还是上次的挂载点，上次的已经卸掉了，用到它的测试就会失败（见 `cow/README.md` 的“量到的”）。同一个目录同时挂几次，号往上加。
- **挂载点认领与被杀之后。** 默认槽位（自动选在 `$TMPDIR/aigit-readfs-<uid>/` 下）与显式挂载点走同一条五步认领路径：统一路径规范化（`aigit_plugin_kit::fsutil::normalize_path`，末段 `ENOTCONN` 时规范父目录再拼末段）→ 跨 `$TMPDIR` 清理锁 → 挂载点目录锁（`FileLock`，遇活跃持有者立刻报 `busy`，不做 2 秒盲等）→ 统一死挂载处理 → 目标检查（非目录/悬空符号链接报 `usage`，非空目录/已有挂载报 `busy`）。清理残留时单次读 `/proc/self/mountinfo`（读表失败直接报错，不猜挂没挂），复核内核 `kernel_mount_id`、`fsname` 层身份与 500 毫秒超时的复用探活线程 `statfs(ENOTCONN)`，确认断连后再懒卸载并回收锁与死套接字。没用 FUSE 自带的 `auto_unmount`：它要 `allow_other`，普通用户得先改 `/etc/fuse.conf`。
- **信号与退出。** 挂载前屏蔽 `SIGINT`/`SIGTERM`/`SIGHUP` 由独立线程接收：子进程启动前就收到信号则直接跳过启动并干净卸载；非交互终端运行时为子命令建独立进程组，收到信号向整个进程组转发（宽限期内继续转发后续信号，2 秒仍未退出补发 `SIGKILL`），回收子进程后在同一把锁内记 `child_reaped` 杜绝 PID 复用误杀与退出码覆写。
- **卸不干净。** 严格卸载遇忙会在短收尾时间（2 秒内翻倍退避）重试，给内核异步释放留出窗口。`run` 中命令主动留在后台的进程到时仍在用挂载点时，改成懒卸载：挂载点马上从路径上拿掉，那些进程用完再真正断开，此时 `lazy_unmount` 为真，记录截到卸载这一刻。写时复制守护挂载的 `cow unmount` 默认严格卸载，到时仍被占用报 `busy`（退出码 125）并列出占用进程，保持挂载存活不丢数据；显式 `--lazy` 才执行懒卸载（见 `cow/lifecycle.md`）。
- **系统相关的代码**全部集中在 `src/linux/`（挂载与私有目录、安全校验、挂载表与探活、占用者扫描、信号、控制套接字服务端/客户端、文件系统与操作），`src/linux/` 之外不含 `cfg(unix)` 或 `libc` 调用；用 `fuser` 库，不依赖 libfuse；别的系统编译得过，所有入口统一报 `unsupported`。
- 内核缓存属性和名字 1 秒，读内容走内核的页缓存。

## 开销

详细的数在 `performance/readfs.md`。本仓库上：

- **构建产物目录必须放在挂载点外面**（如 Rust 用 `CARGO_TARGET_DIR` 指定到挂载点外的目录，其他语言同理）。产物目录留在挂载点里时，编译中间文件与测试进程反复起停的每次读写、查属性、建删临时文件都要经 FUSE 到用户态转一圈：本仓库实测 `target/` 留在挂载点里跑 `cargo test` 慢约 2.2 倍（见 `test.md`；写时复制时还会把几 GB 产物写进上层，见 `cow/README.md`）。把产物目录挪到挂载点外后，`cargo build`、`cargo test` 与不挂基本分不出差别，工作区源码仍经过挂载点被正常记入读集。
- 小操作多的命令慢得明显：`git status` 从 0.02 秒到 0.2 秒，把 403 个文件全读一遍从 0.01 秒到 0.17 秒。每个文件第一次打开、查属性都要到用户态转一圈。
- 每次挂载的固定开销 20–40 毫秒。

## 限制

- 只有 Linux，要有 `/dev/fuse` 和 `fusermount3`（`fuse3` 包）。WSL2 可以。容器里通常要额外放开。
- 只有挂载的用户自己能进挂载点（没开 `allow_other`），所以命令不能换用户跑。
- 硬链接的两个名字在挂载点里是两个 inode 号（`nlink` 照实给）。`st_ino` 是这一层发的号，和原目录里的不一样，`git status` 在挂载点里第一次会重新比对文件内容。
- 不支持扩展属性（`xattr`）和文件锁请求：扩展属性报不支持，文件锁由内核在本机处理（同一台机器上照样互斥）。
- 绕开挂载点直接改原目录的，挂载点里最多晚 1 秒看到。
- 只记经过挂载点的。命令用绝对路径直接读原目录、读挂载点外面的文件（比如 `~/.cargo` 里的依赖、`CARGO_TARGET_DIR`），都不记。
- **读集会不全。** 构建缓存命中时，编译器根本不跑，源码不会被打开，只会被查一下修改时间（在 `stat` 里，不在 `read` 里）。所以读集只增不减，隔一阵从干净的构建整套跑一次、用那次的结果重新记（见 `test.md`）。

## 以后

- **接 `aigit-test`（已做）。** 不编进这个库，只经命令：每块测试用 `aigit-readfs run --dir <测试目录> --out <json>` 跑；读集取 `read`、`stat` 和 `missing`，并进这块以前的读集。`check` 不过就只用依赖图加手写的块。同一个目录总挂到同一个地方，构建缓存一直有效；经挂载跑本仓库的 `cargo test` 慢约 2.2 倍，见 `test.md`。
- **写时复制（`aigit-readfs cow`，已做）。** 见 `cow/README.md`、`cow/follow.md` 与 `cow/lifecycle.md`：路径落到哪一层由 `layers/` 一处决定（照穿时只有一层），删除记在白名单（`whiteouts.rs`），编号表、记录、挂载和清残留都没变。已补全指定挂载点与不依赖 `$TMPDIR` 的控制套接字、一条命令 `cow connect`/`unmount`（默认严格卸载，遇忙报 `busy`）、层身份核对与共享 `/tmp` 安全校验、不卸载换下层（`aigit.followCommand`）以及带共享锁保护的旧下层清理（`cow prune` 与顺带清理）。
