# 写时复制的工作目录（`aigit-readfs cow`）

> 现状（2026-12-10 负责人定）：留着、不再投入、稳定包默认不装。代码、测试和文档留在仓库里照常编、照常测；要用就用 `release/package.sh --with-readfs`（仅 Linux）打的包，或自己从源码编；出了错只修会影响别的部分的。

`../../ideas.md` 的“写时复制的工作目录”第二步。第一步是透明的读文件记录层（`../readfs.md`），这一步在它上面加两层：下层只读、几个目录共用（比如主干的一份检出），上层是这个目录自己的。开一个目录不用检出，只是挂上；改了什么就是上层里有什么。

做了分层和写时复制，量了开目录和构建要多久（这一篇）；做了下层锁协议、旧下层清理和在线换下层（`follow.md`）；以及统一的建目录路径、层身份核对、严格卸载和 `/tmp` 安全规则（`lifecycle.md`）。

## 怎么用

```
aigit-readfs cow connect <路径> [--name <名字>] [--store <下层库>] [--layer <层目录>] [--commit <提交>] [--repo <仓库>]
aigit-readfs cow unmount [<路径> | --layer <层目录>] [--repo <仓库>] [--lazy]
aigit-readfs cow run     [--lower <下层>] --layer <层目录> [--mountpoint <挂载点>] [--out <json>] -- <命令…>
aigit-readfs cow mount   [<路径> | --layer <层目录>] [--lower <下层>] [--mountpoint <挂载点>] [--repo <仓库>]
aigit-readfs cow status  [--layer <层目录>]
aigit-readfs cow lower   [--store <下层库>] --commit <提交> [--from <提交>] [--repo <仓库>]
aigit-readfs cow swap    --layer <层目录> --lower <新下层> [--old <旧下层>] [--path <路径>]…
aigit-readfs cow follow  [--layer <层目录>] [--store <下层库>]
aigit-readfs cow prune   [--store <下层库>] [--repo <仓库>] [--expire <时长>] [--layer <层目录>…] [--dry-run] [--auto] [--no-repo]
aigit-readfs cow init    --layer <层目录> [--store <下层库>] --branch <分支> [--mountpoint <挂载点>] [--commit <提交>] [--repo <仓库>]
```

`connect`、`unmount`、`lower`、`swap`、`follow`、`prune`、`init` 是工作树和跟主干用的，见 `follow.md` 与 `lifecycle.md`。层的状态严格分持久与活状态两份：持久事实只有层身份（`<layer>/id`）和当前下层（`<layer>/lower`，挂上或换下层提交后写入，不写 `<layer>/mountpoint`；工作树“家”挂载点按工作树 `<wt_gitdir>/gitdir` 现查）；活状态只有一份 JSON `<layer>/control`（含 `pid`、挂载点、套接字、下层、会话 `mount_id` 与层/锁 inode，挂上后原子写一次、卸载成功后再删除，不再写 `<layer>/pid`），活不活必须与 `/proc/self/mountinfo` 里的 `fsname = aigit-readfs.<layer_id>.<mount_id>` 对上。`cow run --mountpoint <临时路径>` 等临时挂载只写活记录，不改持久事实。

- `run`：挂上，在挂载点里跑命令，卸载，输出和 `aigit-readfs run` 同结构的 JSON，但用 `lower` 和 `layer` 代替 `source`。命令的环境里给 `AIGIT_READFS_MOUNT`、`AIGIT_READFS_LOWER` 和 `AIGIT_READFS_LAYER`（并显式清除可能从外层继承的 `AIGIT_READFS_SOURCE`）。退出码照 `run`。
- `mount`：挂上以后不退出，先打一行 `{"ok":true,"pid":…,"mountpoint":…,"lower":…,"layer":…,"layer_id":…,"mount_ms":…}`；标准输出管道提前关掉时先干净卸载再以 141 退出；经控制套接字收到 `stop`（`cow unmount`）时通过 `eventfd` 唤醒主线程（不给自己发 `SIGTERM`），卸载后再打一行退出 JSON（`"stopped":"unmount","signal":null`）；收到外部 `SIGINT`/`SIGTERM`/`SIGHUP` 时走懒卸载并如实汇报 `"stopped":"signal","signal":<号>,"lazy_unmount":true`（附五组访问记录）。对 `cow connect` 建的工作目录，卸载后只传 `<路径>` 即可重挂（`<路径>` 与 `--layer` 互斥）。
- `status`：层里一共改了什么，挂着的时候也能看（在写时复制工作目录里可省略 `--layer`；层目录不存在时明确报错，不返回空改动）：`{"ok":true,"layer":…,"mountpoint":…,"lower":…,"changed":[…],"deleted":[…],"opaque":[…]}`。三组互不相交：`changed` 是上层现存的文件和符号链接（不算目录）；`deleted` 是确实不再存在的路径（白名单里有且上层里不存在，删掉一个目录只记一条）；`opaque` 是上层重建或改名覆写过的目录（目录还在，但下层同名目录的旧内容被盖住）。编辑器原子保存（`mv .tmp file`）或删后重建的文件只出现在 `changed`，不会误报进 `deleted`。

层目录没有就建。可以用 `--mountpoint` 挂到任意空目录（没有就建），不给时工作树层默认挂回工作树家路径，独立层自动选 `$TMPDIR/aigit-readfs-<uid>/` 下的槽位，两条路径走同一套挂载点认领与检查（非目录或悬空符号链接报 `usage`，非空目录或已有挂载报 `busy`）。同一个层同时只能挂一次，下层、层目录和挂载点不能互相套着。进程被强杀以后的残留挂载点由 `aigit-readfs clean`（支持 `--mountpoint` / `--layer`）或下次同层挂载清掉。构建产物目录（如 `CARGO_TARGET_DIR`）应放在挂载点外面（每层一份，例如 `<层目录>/target`），原因见下面的“量到的”。

库：`Mount::cow(下层, 层目录)` 或 `Mount::cow_at(下层, 层目录, 挂载点)` 挂上，`lower()`、`translate()` 动态读取在线换下层后的当前下层，`layer()` 取层目录，用法和 `Mount::new` 一样；`aigit_readfs::changes(层目录)` 就是 `status`；`read_mountpoint(层目录)`（活挂载点或工作树家路径）、`stop_mount(层目录)`、`clean_mountpoint(挂载点)` 管挂载点与守护进程生命周期。

## 怎么做的

层目录里的持久文件有 `id`（32 位随机层身份）、`lower`（当前下层）、`tree/`（上层文件）、`whiteouts`（白名单）；运行时/暂存文件有 `control`（唯一活状态 JSON，卸载成功后删除）、`lock`（挂着期间持排他锁）、`run/ctl`（0700 目录里的控制套接字，路径超长或遇 `EOPNOTSUPP` 回退到经校验的私有临时目录）、`work/`（复制与换下层暂存）、`swap.pending`（换下层提交点，完成后删除）和 `mount.log`（`cow connect` 后台守护日志）。路径落到哪一层在 `layers/` 决定，照穿（`run`）是只有一层的特例，编号表、记录、挂载和清残留都没变。规则：

- **读**：先找上层，再找下层；下层被白名单盖住的看不见（上层祖先已是普通文件时直接报 `ENOTDIR`，绝不穿透下层目录）。目录的内容是上层的加上下层里上层没有、没被盖住的（上层超过 16 项时用哈希表判重）。
- **写与校验**：打开来写、截断、改权限属主时间、建硬链接之前，先把文件复制到上层（上面的目录一起建好），再在上层改；`O_TRUNC` 或 `truncate(0)` 打开仅在下层的普通文件直接建 0 字节上层文件并继承权限与时间，不整文件拷贝。复制只读下层目录（如 `0555`）后往里放子项时临时放开 `u+wx` 并在完成后恢复，失败由守卫清理 `work/copy-*`。`create(O_EXCL)`、`rename`/`exchange`、`link` 都在复制前校验存在性、类型和目录非空等前置条件，失败调用不会在 `tree/` 留下未改动副本。写模式打开（或新建）的上层文件被 `unlink` 后，仍经已打开句柄支持 `ftruncate`、`fchmod`、`futimens`、`fchown`。首次对新建或刚上浮的上层文件调 `fsync` 时同步上层父目录链，并支持 `fsyncdir` 透传。复制先写到 `work/`，写完再改名进去，中途断了不会留下半个文件，并保留权限和修改时间。
- **删**：校验类型与空目录后，若下层存在则先将路径写入白名单并 `sync_data` 落盘，再删上层。一个路径记进白名单，下层在它和它下面的就都看不见了；上层在同一个路径上新建的照样看得见。
- **改名**：先校验全部前置条件再把要搬的整个复制到上层（删掉的不复制），目标仅在下层是目录时才记 opaque 白名单（普通文件覆写由上层直接盖住，省去多余白名单与落盘）。所需白名单先落盘再在上层改名，中途断电或失败既不会让源从下层复活，也不会把旧下层目录内容混进目标。对调（`RENAME_EXCHANGE`）先验两边存在再两头都复制上来。
- **白名单与并发**：白名单一行一个路径，只往后追加，每次新增先写盘并 `sync_data` 再更新内存集合（写失败不改内存），读取时丢弃没有换行的残缺尾行，挂上时整理重写并落盘。层操作由 `RwLock`（`cow.op`）隔离读（`lookup` 从 `locate` 到 `nodes.lookup` 整段、`do_setattr` 从 `copy_up` 到改属性整段、`list`/`open`/`readlink`）与结构变更（`create`/`mkdir`/`mknod`/`symlink`/`remove`/`rename`/`link`/`swap`）：普通文件在锁内完成打开与句柄登记，`FUSE_CREATE` 打开已有 FIFO 与 `FUSE_OPEN` 走同一条放锁后打开路径防阻塞。目录元数据与首次 `fsync` 父目录同步标记按 inode 跟踪（不按打开句柄），避免在线换下层和并发打开间错位。
- 层目录锁、挂载点锁与下层锁统一经 `aigit-plugin-kit::fsutil::FileLock` 实现：拒绝符号链接，丢掉时显式 `unlock()`；普通认领与换下层不做 2 秒重试（遇活跃持有者立刻报 `busy`），仅在控制端启动交接窗口保留 2 秒 `CONTROL_HANDOFF` 短等待。
- 打开文件时让内核留着页缓存（照穿时不留），理由见“量到的”。名字和属性也让内核缓存 60 秒（照穿是 1 秒）：下层只读，上层只经挂载点改，换下层时逐个路径通知内核丢掉，缓存不会对不上；`git status`、aigit 记快照这样把整个目录扫一遍的，第二次起几十毫秒（冷的时候 2000 个文件要一秒多）。代价是 `stat` 只在内核真问到这一层时才记进 `stat`。
- `written` 是这次挂着时改过的（和 `run` 一样）；层里一共改了什么用 `status`。

和 Linux 的 overlayfs 是一回事，没直接用它：普通用户挂 overlayfs 要在用户命名空间里，挂出来的东西别的进程看不见；白名单要建字符设备，也要特权。

## 限制

- 只有 Linux（FUSE），和 `run` 一样。
- 已经打开来读的文件，别人再打开来写时才复制上来，先打开的那个读的还是下层原来的内容（和 overlayfs 一样）。
- 改名一个下层的大目录要把整个目录复制一遍，开销随目录里的文件数和大小增长。改名本来就少。
- 只复制得了文件、目录和符号链接；下层的管道、设备文件不能改（`EOPNOTSUPP`）。
- 硬链接只在上层里算：下层两个名字是同一个文件的，复制上来以后就是两份。
- 改下层会让挂着的目录看到一半新一半旧：下层要当只读的用，要换就整个换（`cow swap`，见 `follow.md`）。

## 量到的

2026-12-07 晚上实测。WSL2，32 核，78 GB 内存；同时有五个 agent 在这台机器上编译和跑测试，负载在 15 到 60 之间跳（每行写了量的时候的负载），单次的数抖得厉害，只看量级。下层是主干 `b199d97` 的一份导出（457 个文件，5 MB）。原始数据和脚本在工作目录外面，没进仓库。

**开一个目录本来就快，慢的是第一次构建和跑测试。**

| 做法 | 开目录 | 第一次 `cargo test` | 其中编译 | 负载 |
|---|---|---|---|---|
| `aigit connect`（五次） | 0.11–0.22 秒 | | | 0.5–38 |
| `git worktree add` 检出 | 0.07–0.20 秒 | 173、185 秒（另一次 132 秒，有一个测试失败） | 25–27 秒 | 16–55 |
| 同上，加 sccache（缓存是空的 / 已有） | | 326 / 164 秒 | 2 分钟 / 20 秒 | 18–27 |
| 同上，加 sccache、关增量编译（先放进缓存 / 已有） | | 183 / 183 秒 | 20 / 13 秒 | 19–31 |
| `cow mount` 挂上（`target/` 在上层里） | 0.04–0.08 秒 | 247、261、266、279 秒 | 24–33 秒 | 17–27 |
| 同上，`target/` 放在挂载点外面、每层一份 | 0.09–0.12 秒 | 246、266 秒 | 25 秒、1 分钟 | 45–63 |
| 同上，再加 sccache（已有缓存） | 0.10–0.12 秒 | 178、192 秒 | 13 秒 | 31–54 |

- 开一个目录：检出和挂上都在零点几秒，挂上的进程里算是 50–70 毫秒。本仓库小，检出本来就不慢；写时复制在这里省下的不是时间，是磁盘：每个目录不用再有一份检出。
- 第一次 `cargo test` 两三分钟，编译只占 25 秒左右，剩下都是跑测试。按内容共用的编译缓存（sccache，缓存在工作目录外面）把编译从 25 秒压到 13–20 秒，缓存是空的时候反而更慢；整个第一次 `cargo test` 省不了多少。
- `target/` 放在上层里，测试慢一半左右：测试要起几百次程序，每次找文件、查属性都要经这一层到用户态转一圈。`target/` 放在挂载点外面（每层一份）、加上 sccache，负载 30–50 时和不挂差不多；不加 sccache 的两次量的时候负载 45–63，比不出来。
- 起程序原来更慢：打开文件时没让内核留着页缓存，每起一次都要经这一层把可执行文件重读一遍，一个 15 MB 的程序起 50 次 0.44 秒（不挂 0.05 秒）。写时复制时改成留着（下层只读，上层只经挂载点改，缓存不会对不上），降到 0.06 秒。`run` 照穿时没改：原目录可能被绕开挂载点改。
- 上层里只有 `.git` 文件和改过的源码时是几 KB；`target/` 在上层里时 3.6 GB（关了增量编译 2.7 GB）。

**几个目录不能共用一个 `target/`。** 第二个目录拿第一个目录编出来的 `target/`，cargo 认为什么都不用重编（0.2 秒就“编完”）：它记的源码路径是相对的，覆盖层里没改过的文件修改时间也和下层一样。可编进程序里的绝对路径（`env!("CARGO_MANIFEST_DIR")`）还是第一个目录的：本仓库有一个测试因此找不到文件；第一个目录还挂着的话，测试会悄悄读那个目录的文件。sccache 加 `SCCACHE_BASEDIRS`（把路径前缀去掉再算缓存键）也一样：试过两个目录，第二个目录的 `aigit-plugin-kit` 整个从缓存拿，里面编进去的是第一个目录的路径，它的 `build_bin` 会到第一个目录里去跑 `cargo build`。

所以共用构建这样做：`target/` 每个目录一份、放在挂载点外面（比如层目录里，`CARGO_TARGET_DIR=<层目录>/target`）；sccache 只共用第三方的包，不设 `SCCACHE_BASEDIRS`，工作区自己的包每个目录各编一次（上面最后一行设了，所以编译比这样做少几秒）。

**量的时候顺带看到的。** 用 `aigit connect` 接出来的目录量了五次，三次失败：`cargo test` 跑到一半，aigit 把主干的新内容并进了这个目录（它只看有没有 aigit 命令在跑），编译读到一半旧一半新的文件。后来改用 aigit 不碰的 `git worktree add --detach`，固定在同一个提交上量。这正是跟主干时“什么时候换”要避开的（`follow.md`）。
