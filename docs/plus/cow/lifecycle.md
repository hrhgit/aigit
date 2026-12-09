# 写时复制目录的生命周期、身份与安全规则

这一篇定下 `aigit-readfs cow` 在建目录、挂载认定、卸载、共享 `/tmp` 校验和配置键上的四条统一规则。

## 四条规则

### 1. 建目录只走一条路

`cow connect` 与 `cow init` 共用同一个建工作树入口（`cli_setup::setup_cow_worktree`）和同一套 `Rollback`：

- **前置校验一致**：拒绝悬空符号链接、已有活挂载（即使目标目录看起来为空）、非目录/非空目录；自定义 `--layer` 拒绝符号链接、已有活层锁或非空目录，绝不在校验前截断 `mount.log` 或写 `tree/.git`。
- **配置与路径一致**：`--store` 对 `connect`、`init`、`lower`、`follow`、`prune` 均可选，统一走 `config::resolve_store`；自动硬链接复用前驱提交下层；bare 仓库在新链接工作树的 `config.worktree` 写 `core.bare = false`；`.git` 与 `gitdir` 指针支持 `worktree.useRelativePaths = true`。
- **中断与安全回滚**：进入建目录前屏蔽 `SIGINT`/`SIGTERM`/`SIGHUP`，所有外部命令与后台守护握手均轮询中断信号并设握手超时（默认 30 秒，可用 `AIGIT_READFS_MOUNT_TIMEOUT_MS` 调整，失败附 `mount.log` 尾部）；中途失败或收到信号时统一回滚挂载、工作树、自定义 `--layer` 和分支，若卸载超时仍挂着或持锁则中止删底层目录以保活挂载；回滚干净后重跑原命令即可恢复。
- **诚实追赶与显式拒绝**：`cow connect` 追赶主干时严格传播 `swap_online` 错误，绝不吞错谎报 `lower`/`base`；传入 `--commit` 前先核对中心已初始化，非当前主干提交显式报 `usage` 拒绝（指向 `cow init --commit`，避免静默快进或对分叉提交误开改动）。

### 2. 一个挂载由层目录本身认定，不靠路径猜

- **层与会话身份**：每个层目录创建时原子写入 32 位十六进制随机 `<layer>/id`，每次挂载生成本次会话身份 `MountIdentity(layer_id, mount_id, layer_dev/ino, lock_dev/ino, pid)`，写进 JSON 格式 `<layer>/control`、`<layer>/pid`，并编码进 FUSE 挂载来源名 `aigit-readfs.<layer_id>.<mount_id>`（可见于 `/proc/self/mountinfo`）。
- **全链路核对**：
  - 客户端发送 `swap` / `stop` 前先比对当前层目录和层锁的真实 `(dev, ino)` 与 `<layer>/control` 里的 `MountIdentity`，服务端收到请求再核对全字段——`cp -a` 复制出来的层副本因 inode 不同当场被拒，绝不能卸掉或篡改原活挂载。
  - `cow mount` 挂上前核对层自身 `tree/.git` 指向的工作树配置及目标挂载点登记的 `aigit-readfs.layer` / `aigit-readfs.layerId`：层目录被 `mv` 走或另一无关层试图顶替挂载点时均报 `conflict` 拒绝。
  - 层目录不存在时 `cow status` 明确报错，不再静默返回空改动。
- **统一死挂载清理**：删掉按目录名猜槽位的判断；`clean` 单次扫描 `/proc/self/mountinfo` 中全部 `fuse.aigit-readfs` 条目（跨任意 `$TMPDIR`、不依赖 `.lock` 文件）：有槽位 `.lock` 走 `.clean.lock` + `.lock`，其余走跨 `$TMPDIR` 清理锁并在持锁期间复核 `kernel_mount_id` 与死挂载身份，彻底消除清理与重挂之间的 TOCTOU。

### 3. 卸载不说谎

- **默认严格卸载，遇忙报 `busy` 并列出占用者**：`cow unmount` 经控制套接字发 `stop` 后，守护进程先调用严格 `fusermount3 -u`（不带 `-z`），绝不先掉 `BackgroundSession` 触发懒卸载；若挂载点被打开句柄、工作目录或脏 `MAP_SHARED` `mmap` 占用，保持挂载与守护进程完全存活、数据完好无损，返回退出码 125、`error: "busy"` 及 `data.holders`（占用进程的 `pid`/`comm`/`kinds`/`paths`）。只有显式传 `--lazy` 才回退 `fusermount3 -u -z` 并如实返回 `"lazy_unmount": true`。
- **绝不谎报未挂**：控制套接字连不上时，仅在核对属于本层且确已断连后顺手清理；若挂载表或层锁仍活着，明确报 `unmount`（或副本报 `conflict`）并以非零退出，不再返回 `ok: true, unmounted: false`。
- **不死锁、不卡死**：控制线程用 `eventfd + poll` 替代自连套接字路径唤醒，`Control::drop` 即使套接字被删或层目录被 `mv` 走也在毫秒级退出；探活 `statfs(ENOTCONN)` 带 500 毫秒超时，被 `SIGSTOP` 冻结的挂载不会卡死全局 `clean` 也不会被误卸。
- **套接字回退与清理**：控制套接字绑定遇 `EOPNOTSUPP`（如 9p/DrvFs/部分 NFS）自动回退到经校验的私有临时目录；`clean` 与卸载顺手清理无监听进程的死 `*.ctl` 套接字。

### 4. 共享 `/tmp` 下的安全校验

照 OpenSSH 与 tmux 的做法，`create_private_dir` 与控制套接字客户端 `verify_socket_safe` 统一校验：

- 目录以 `O_NOFOLLOW | O_DIRECTORY` 打开并经 `fstat` 核对 `st_uid == geteuid()` 且 `(st_mode & 0o077) == 0`（仅属主可读写进入），拒绝任何符号链接、非目录、异属主或组/其他用户有权限的目录；
- 连接控制套接字前核对套接字本身为当前用户所有的真实套接字（非符号链接）且父目录满足同样 `0700` 属主校验；不对直接拒绝，不降级不绕过。

## 配置键与过渡兼容

插件自有配置统一迁至 `aigit-readfs.*` 命名空间，不再占用内核 `aigit.*`（内核接口键 `aigit.followCommand` 保持不变）：

| 新键 | 旧键（过渡兼容） | 作用 |
|---|---|---|
| `aigit-readfs.store` | `aigit.cowStore` | 下层库路径（支持 `~` 展开；相对路径在普通仓相对仓根、bare 仓落在仓内；读取尊重 `config.worktree`） |
| `aigit-readfs.layer` | `aigit.cowLayer` | 工作树绑定的层目录路径 |
| `aigit-readfs.layerId` | — | 工作树绑定的 32 位层身份号 |
| `aigit-readfs.pruneExpire` | `aigit.cowPruneExpire` | 旧下层宽限期（默认 `7d`，支持 `never`/`now`/`0`/时长） |
| `aigit-readfs.autoPrune` | `aigit.cowAutoPrune` | `cow follow` 后台自动清理阈值（默认 32，0 关闭） |

兼容逻辑集中在 `aigit-plus/aigit-readfs/src/config.rs` 一处：读取时新键优先、未设新键时回退旧键，新写入只写新键。删除条件：旧版工作树迁移完毕并发布下一版本后整体删除。

## `cow connect` 开销实测

2026-12-09 release 构建实测（WSL2 32 核 / ext4，2 KB 文件分 40 目录，系统负载 15.0，每格 3 次取中位数；原始脚本在工作目录外）：

| 规模 | 模式 | 基线（负载 9.8–13.2） | 本轮中位（wall / 内） | 细分（`lower` / `mount` / `index` / `sync`） |
|---:|---|---:|---:|---|
| 500 文件 | 首次冷建 | 689.3 ms | **566.9 / 562.2 ms** | 38.4 / 43.7 / 211.9 / 136.2 ms |
| 500 文件 | 复用下层 | 550.7 ms | **527.4 / 514.0 ms** | 4.0 / 51.1 / 227.1 / 60.9 ms |
| 3000 文件 | 首次冷建 | 1398.6 ms | **1396.2 / 1378.2 ms** | 148.0 / 43.4 / 725.4 / 136.6 ms |
| 3000 文件 | 复用下层 | 1096.7 ms | **978.2 / 966.7 ms** | 2.5 / 48.5 / 679.9 / 90.8 ms |

新增层身份文件、安全目录校验、中断检查和统一建目录入口未带来性能退化，仍以经 FUSE 的 `git reset` 建索引（`index_ms`）为主。
