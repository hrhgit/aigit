# 写时复制目录的生命周期、身份与安全规则

这一篇定下 `aigit-readfs cow` 在层状态、统一收场、挂载点认领、身份核对、配置读法与安全校验上的规则。

## 1. 层的状态：持久的一份，活的一份，其余现算

- **持久事实**：层目录只持久保存 `<layer>/id`（32 位随机层身份）、`<layer>/lower`（当前下层，由挂载或换下层提交写入）、`<layer>/tree/` 与 `<layer>/whiteouts`。工作树侧只在 `<wt_gitdir>/config.worktree` 记 `aigit-readfs.layer` 与 `aigit-readfs.layerId`；默认 `store` 不写死进工作树（仅显式传 `--store` 时写入），修改仓库 `aigit-readfs.store` 立即生效。层目录不再写 `<layer>/mountpoint` 或 `<layer>/pid`：工作树的“家”挂载点按 `<wt_gitdir>/gitdir` 现查；`cow run --mountpoint <临时路径>` 等临时挂载只写活记录，不碰持久事实。
- **唯一活记录**：挂载活期间只有 `<layer>/control` 一份 JSON（记 `pid`、挂载点、套接字、下层、会话 `mount_id` 及层/锁 `(dev, ino)`），挂上成功后原子写入，卸载成功后再删除。活不活不轻信文件本身，必须与 `/proc/self/mountinfo` 里的 `fsname = aigit-readfs.<layer_id>.<mount_id>` 对上；读 `mountinfo` 出错直接报错，不猜挂没挂。
- **进程内不缓存会变的状态**：`Mount::lower()`、`Mount::translate()` 动态读 `Cow.lower` 现值；目录元数据与首次 `fsync` 父目录同步标记按 inode 跟踪（不按打开句柄）；挂载期间定时刷新下层 `last_used` 按距上次刷新的墙钟定时触发，与控制套接字是否收到事件无关。

## 2. 统一建目录与统一收场

- **建目录只走一条路**：`cow connect` 与 `cow init` 共用 `cli::setup::setup_cow_worktree`（`SetupMode::{Init, Connect}`）与同一套 `Rollback`。前置校验、硬链接复用前驱下层、bare 仓写 `core.bare = false`、兼容 `worktree.useRelativePaths`、`git worktree add --lock` 一步加锁、零子进程原子写 `config.worktree` 与 `aigit.followCommand = "aigit readfs cow follow"` 全部统一。进入前屏蔽 `SIGINT`/`SIGTERM`/`SIGHUP`，工作树建立、`aigit connect <目录>`（独立线程排空 stdout/stderr 防管道死锁）与后台守护握手均轮询中断信号（注：`lower::build` 里的 `git ls-tree`/`cat-file --batch` 同步执行，强杀后的 `.tmp-*` 由回滚与 `prune` 清理）。`cow connect --commit` 核对中心已初始化后直接按目标提交建目录，再调 `aigit connect <目录>` 登记，支持非主干基线（不快进、不开改动，后续 `aigit sync` 照常追平）。
- **一个收场函数**：`teardown::teardown(target, How::{Polite, Lazy})` 负责卸载 FUSE、停守护、删 `<layer>/control`、套接字与 `run/ctl`。控制端 `stop`、`Session::unmount`（信号与 `Drop`）、`cow unmount` 全部卸载分支、`Rollback`、`terminate_failed_daemon` 与 `clean` 六条路径全部调它；控制端 `swap` 与 `stop` 共用统一 `control_call`（交接期统一等待 `CONTROL_HANDOFF = 2s`）。
- **遇忙只有一套规则**：
  - `strict_unmount` 遇忙在短收尾时间（`RELEASE_SETTLE = 2s`，从 20ms 起翻倍退避）内重试，给内核异步释放留出窗口；到时仍忙才判 `Busy`。`How::Polite` 报 `busy`（退出码 125）并列出 `data.holders`，保持挂载与守护存活、绝不降成懒卸载。`holders.rs` 按挂载 `st_dev` 认占用者并反解 `/proc/<pid>/maps` 八进制转义；若 `EBUSY` 而读不到任何占用者，明确提示“可能有读不到的进程（别的用户或权限限制）”。
  - `How::Lazy` 才执行懒卸载。`cow unmount` 默认 `Polite`、传 `--lazy` 用 `Lazy`（不提供 `--force` 别名）。
  - 进程即将退出时（外部 `SIGINT`/`SIGTERM`/`SIGHUP` 或 `Drop`）走 `Lazy`，并在退出 JSON 如实写 `"lazy_unmount": true`。`stop` 通过 `eventfd` 唤醒主线程（不给自己发 `SIGTERM`），退出 JSON 写 `"stopped": "unmount", "signal": null`，与外部信号 `"stopped": "signal"` 明确区分。
  - `clean` 清残留不看卸没卸成：对应层不活时即删其 `control`、套接字与 `run/ctl`，并回收 `clean-locks/` 及遗留槽位 `.lock`/`.clean.lock`。

## 3. 挂载点一条认领路与全入口身份核对

- **不再按 `.lock` 分两轨**：默认槽位（`$TMPDIR/aigit-readfs-<uid>/` 下自动选名）与显式挂载点走同一五步认领：统一路径规范化（`aigit_plugin_kit::fsutil::normalize_path`，末段 `ENOTCONN` 时规范父目录再拼末段）→ 跨 `$TMPDIR` 清理锁 → 挂载点目录锁（`FileLock`，普通认领不设 2 秒重试，遇活持有者立即报 `busy`）→ 唯一死挂载处理 → 目标检查（存在但非目录报 `usage`，悬空符号链接报 `usage`，非空目录报 `busy`，已有挂载报 `busy`）。
- **死挂载一个函数**：`clean_dead_mount_locked` 持清理锁复核内核 `kernel_mount_id`、`fsname` 层身份与 500ms 超时的复用探活线程 `statfs(ENOTCONN)`；只强卸 `fsname` 属于 readfs 且层身份匹配、或对应层确已失活的断连挂载；别层的挂载报 `busy`（交显式 `clean` 处理），非 readfs 挂载绝不卸载报 `busy`。`cow connect`/`cow init` 预清理、`clean --layer` 与 `clean_one_mount` 均共用它。
- **全入口身份核对**：`MountIdentity` 为 6 字段（`layer_id`、`mount_id`、层与锁的 `dev`/`ino`，不含 `pid`），`identity_matches` 核对全部 6 个字段，防止 `cp -a` 副本篡改或卸掉原活挂载。`cow mount`、`cow run --mountpoint`、`Mount::cow_at`、`cow unmount`、`clean` 全部调用统一的 `verify_mount_identity` 与 `verify_expected_layer_id`：工作树登记了 `layerId` 时，层目录缺失、`<layer>/id` 缺失或不等均报 `conflict`。找仓库统一按 `--repo`、当前目录、层 `tree/.git`、下层库 `<store>/.repo` 顺序（核对已知工作树时合并去重候选仓库）；都找不到时只许挂到不是任何已知工作树的空目录。

## 4. 共享 `/tmp` 安全校验、配置读法与过渡兼容

- **私有目录与套接字安全校验一个函数**：集中在 `src/linux/security.rs`（`O_NOFOLLOW | O_DIRECTORY`、`st_uid == geteuid()`、`mode & 0o077 == 0` 且父目录不可被他写或带 sticky 位），`verify_private_dir_fd`、`create_private_dir`、`verify_socket_safe`、`remove_if_dead_socket` 共用。
- **配置与工作树发现一套读法**：读配置统一走一次 `git --git-dir=<wt_gitdir> config --includes --null --get-regexp ...`（认 `config.worktree`、`[include]`、空值清空，工作树未挂也能读，无手写 INI 解析）；工作树枚举（含主工作树）与 `layer_of(wt_gitdir)` 全线共用；“下层属于该库”统一经 `lower::commit_in_store` 先规范化再验 `is_commit_hex`。
- **配置键**：插件自有配置在 `aigit-readfs.*` 命名空间（内核键 `aigit.followCommand` 固定写 `"aigit readfs cow follow"`）：

| 新键 | 旧键（过渡兼容） | 作用 |
|---|---|---|
| `aigit-readfs.store` | `aigit.cowStore` | 下层库路径（支持 `~`；普通仓相对仓根、bare 仓落在仓内） |
| `aigit-readfs.layer` | `aigit.cowLayer` | 工作树绑定的层目录路径 |
| `aigit-readfs.layerId` | `aigit.cowLayerId` | 工作树绑定的 32 位层身份号 |
| `aigit-readfs.pruneExpire` | `aigit.cowPruneExpire` | 旧下层宽限期（默认 `7d`，支持 `never`/`now`/`0`/时长） |
| `aigit-readfs.autoPrune` | `aigit.cowAutoPrune` | `cow follow` 自动清理阈值（默认 32，0 关闭） |

- **过渡兼容集中一处**：四处旧格式兼容全部集中在 `aigit-plus/aigit-readfs/src/compat.rs` 并各注明删除条件：① 旧 `aigit.cow*` 配置键（工作树全部迁完后连续两个稳定版删除）；② 旧 `aigit.followCommand` 中的 `--layer`（旧工作树失效后删除）；③ 旧单行 `<layer>/control`（旧守护升级重启后删除）；④ 旧 `$TMPDIR/aigit-readfs-<uid>/<fnv>.ctl` 回退路径（旧守护退出后删除）。

## 5. 测试专用与调优环境变量

全部集中在 `aigit-plus/aigit-readfs/src/testhook.rs`（以及 `fusermount3` 定位），未设置时零开销：

| 环境变量 | 用途与约束 |
|---|---|
| `AIGIT_READFS_TEST_PAUSE` | **仅测试用**。`<点名>:<目录>[,…]` 注入确定性暂停，每点强制带 30 秒超时上限，绝不在持 `cow.op` 写锁期间暂停 |
| `AIGIT_READFS_TEST_SOCKET_UNSUPPORTED_PREFIX` | **仅测试用**。命中路径前缀时模拟套接字 `EOPNOTSUPP`，测试回退到私有临时目录 |
| `AIGIT_READFS_TOUCH_INTERVAL_MS` | **仅测试/调优用**。覆盖挂载期墙钟定时刷新下层 `last_used` 的间隔毫秒（默认 30 分钟） |
| `AIGIT_READFS_MOUNT_TIMEOUT_MS` | 覆盖后台 `cow mount` 握手超时毫秒（默认 30 秒，须长于 2 秒 `CONTROL_HANDOFF`） |
| `FUSERMOUNT_PATH` | 覆盖 `fusermount3` 可执行文件路径（测试与特殊环境适配） |

## 6. 子进程数与开销实测（改前 vs 改后）

2026-12-09 release 构建实测（WSL2 32 核 / ext4，200 文件仓库与 50 候选 `packed-refs` 库，每格 3–5 次取中位数；原始脚本与数据在工作目录外）：

| 场景 | 改前子进程数 | 改后子进程数 | 改前耗时 | 改后耗时 | 说明 |
|---|---:|---:|---:|---:|---|
| `cow connect`（首次冷建） | 24（含 `git` 17） | **14**（含 `git` **7**） | 514.8 ms | 547.9 ms | `git` 子进程降 **58.8%**；总耗时以 FUSE `git reset` 与 `aigit sync` 为主 |
| `cow connect`（复用下层） | 22（含 `git` 15） | **11**（含 `git` **4**） | 478.2 ms | **444.3 ms** | 总子进程数减半（**-50.0%**），`git` 降 **73.3%** |
| `cow follow`（首次冷增量） | 8（`git` 8） | **4**（`git` **4**） | 41.7 ms | **30.0 ms** | 子进程数减半（**-50.0%**），耗时降 **28.1%** |
| `cow follow`（复用下层） | 5（`git` 5） | **2**（`git` **2**） | 22.4 ms | **18.6 ms** | 子进程数降 **60.0%**，耗时降 **17.0%** |
| `cow prune`（`packed-refs`，50 候选实删） | 54（`git` 54） | **5**（`git` **5**） | 312.7 ms | **42.9 ms** | 直读 `packed-refs` + 邮戳缓存，子进程降 **90.7%**、快 **7.3×** |
| `cow prune`（`packed-refs`，50 候选 dry-run） | 3（手写 INI） | 5（真 `git config`） | 5.1 ms | 7.7 ms | 统一走 `git --git-dir config --includes` 修复 `[include]` 与作用域偏差 |
