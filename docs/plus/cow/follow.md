# 写时复制的目录跟主干

换掉下层就是跟主干。下层按主干的提交一份一份地建，只读，几个目录共用；覆盖层目录是仓库的一个 git 工作树，配成 `aigit.followCommand`（`../../plugins/follow.md`）以后，主干一动，aigit 照它对别的目录的规则判断，判断能并就叫 `aigit-readfs cow follow` 换下层，HEAD、索引和 `caught_up_from` 还是 aigit 做。

## 怎么用

不写任何配置，一条命令建好、挂好并让 aigit 认领一个写时复制工作目录（也可以经 `aigit readfs cow connect` 转发）：

```sh
aigit-readfs cow connect /path/to/w2 [--name <名字>]    # 建好即挂在 /path/to/w2，status/publish/跟主干立即可用
aigit-readfs cow unmount /path/to/w2 [--lazy]           # 停下后台挂载并严格卸载（遇忙报 busy；--lazy 懒卸载）
aigit-readfs cow mount   /path/to/w2 &                  # 之后要重挂时只传工作目录路径即可
aigit-readfs cow prune   [--expire 7d] [--dry-run]      # 清理不再使用且过宽限期的旧下层
```

- `connect`：照 `aigit connect` 校验名字（第一段不能是 `main`、`v`、`cand`、`abandoned`，分支 `aigit/<名字>`），先核对中心已初始化并取当前主干提交（`--commit` 仅接受当前主干提交，非主干显式拒收）。默认下层库在 `<数据目录>/cow/lowers`（git 配置 `aigit-readfs.store` 可改，支持 `~` 与 bare 仓内相对路径），默认层目录 `<gitdir>/aigit-cow`。与 `init` 共用同一条建目录路径与回滚机制（见 `lifecycle.md`）：持下层共享锁直至挂载接手、bare 仓写 `core.bare = false`、兼容 `worktree.useRelativePaths`、写 `aigit.followCommand` 与 `aigit-readfs.{layer,layerId,store}`、独立会话起后台 `cow mount`、`git reset` 建索引、`aigit sync` 认领并严格传播追赶 `swap` 错误。输出兼容 `aigit connect --json`（`ok`、`path`、`branch`、`base`），另带 `layer`、`layer_id`、`lower`、`store`、`pid` 和各步耗时。
- `unmount`：按 `--layer` 或工作目录路径找到层并核对层身份，经控制套接字发 `stop` 默认严格卸载（遇占用报 `busy` 并列出占用进程，保持挂载存活；加 `--lazy` 才懒卸载）；套接字不可达但挂载或层锁仍活时明确报错，不谎报 `ok:true`；守护已被强杀则顺手清理属于本层的断连残留（详见 `lifecycle.md`）。
- `init`：底层分步入口，与 `connect` 共用同一建目录函数与回滚（支持省略 `--store`、自动硬链接复用前驱下层、裸仓与相对工作树路径），只在进程内挂上建完索引即卸载，输出统一包含 `workdir`/`path`、`commit`/`base`、`layer_id`、`store`。
- `lower`：在下层库里建一个提交的那一份，`<库>/<提交号>`（可省 `--store` 走默认配置）。给了 `--from <提交>` 而库里有那一份时，持 `from` 共享锁把没变的文件硬链接过来，只流式写变了的；若文件系统不支持硬链接（`EXDEV`/`EOPNOTSUPP` 等）则退化为全量复制并在 stderr 告警、JSON 带 `link_warning`。已经有了就直接复用（`reused`）。输出 `{"ok":true,"lower":…,"commit":…,"reused":…,"linked":…,"written":…,"ms":…}`。
- `swap`：把层的下层换成另一个。`--path` 是两个下层不一样的路径；显式 `--old` 会校验存在并持共享锁。挂着时经 `<layer>/control` 核对层身份后交给挂着的进程换（`"mounted":true`，非 UTF-8 路径附十六进制字节编码无损传递），没挂着时直接改层目录里记的下层（`"mounted":false`）。输出里 `dropped` 是扔掉的多余副本，`unwhited` 是去掉的白名单。
- `follow`：给 `aigit.followCommand` 用（可省 `--store`）。标准输入是 aigit 给的 JSON。建 `new_main`（及必要的 `old_main`）下层并全程持共享锁直至在线换下层完成（复用 `build` 的 `diff-tree` 不重复算；层未挂着时报 `unmounted`，绝不离线改写 `<layer>/lower`）。换完后若**已过宽限期的下层数**超过 `aigit-readfs.autoPrune`（默认 32，0 关闭）且过冷却期，照 `git gc --auto` 脱离到后台跑 `cow prune --auto`（输出带 `"prune_started":true`），不阻塞返回内核 `settle`。成了退出码 0、打一行 JSON（`swap` 的输出加 `built`、`paths`、`follow_ms`）；没成按插件的出错格式打一行、退出码非 0。
- `prune`：清理下层库里不再被引用、已过宽限期、且没有活进程锁着的旧下层以及孤儿 `.tmp-*`/`.trash-*`。宽限期支持 `never`、`now`、`0`、秒数或 `s`/`m`/`h`/`d`/`w`，默认读当前工作树/仓库配置 `aigit-readfs.pruneExpire`（默认 `7d`，与内核 7 天保留期对齐）与 `aigit-readfs.store`（尊重 `config.worktree` 覆盖）；`--dry-run` 只看结果不写盘不删；`--layer` 额外保护不经 git 工作树挂的层（不存在报错）；`--auto` 供后台顺带清理用；默认必须在仓库内或传 `--repo`，仓外仅传 `--store` 直接报错拒绝，只有对独立下层库显式传 `--no-repo` 才跳过仓库引用收集。输出 `{"ok":true,"store":…,"dry_run":…,"expire_secs":…,"pruned":[…],"pruned_tmp":[…],"kept":{"main":…,"referenced":…,"mounted":…,"recent":…},"ms":…}`（`never` 时 `expire_secs` 为 `null`）。

库：`aigit_readfs::swap`、`swap_online`、`stop_mount`、`wait_unmounted`、`read_lower`、`read_mountpoint`、`cow_mountpoint`、`clean_mountpoint`、`lower::build`、`lower::prune`、`lower::auto_prune_if_needed`、`lower::parse_expire`。

## 怎么做的

### 1. 下层的锁协议（一套）

所有下层锁经 `aigit-plugin-kit::fsutil::FileLock` 实现（拒绝符号链接、`Drop` 时显式 `unlock()`），锁文件集中在 `<库>/.locks/`；建锁或拿锁无权限时一律报错，绝不静默无锁放行。非提交号普通目录不在 `.locks/` 建锁，不留孤儿锁。

- **建下层**：先持 `.locks/.tmp-<提交>-<pid>-<序号>.lock` 排他锁（`lock_exclusive_checked`）再建临时目录，一直持到 `rename(&tmp, &target)` 之后才删锁放锁；硬链接读 `from` 期间持 `.locks/<from>.lock` 共享锁；发布前先持目标 `.locks/<提交>.lock` 共享锁（`build_held`）并交由 `connect`/`init`/`follow` 一路护到挂载或 `swap` 接手，消除构建到挂载的无锁空窗。
- **用下层**：挂载、换下层的新旧两个下层、硬链接读 `from`，均持 `.locks/<提交>.lock` 共享锁（`lock_shared_checked`，拿锁后核对 `dev`/`ino` 防删锁分裂）。
- **挂载期间保活**：挂载、换入、换走和卸载都刷新锁文件修改时间，挂载期间控制线程每 30 分钟刷新一次 `last_used`，避免长跑挂载被强杀后宽限期失效。
- **清理**：先拿 `.prune.lock` 串行化；对单个下层非阻塞抢 `.locks/<提交>.lock` 排他锁（记录是否本次新建锁，历史无锁旧下层不因建锁被续命），**拿到排他锁之后重新核对引用和宽限期**；确认可删后先持 `.locks/.trash-<提交>-<pid>-<序号>.lock` 排他锁再改名、删提交锁、放提交锁，全程持垃圾锁 `remove_dir_all` 后再删垃圾锁。孤儿 `.tmp-*`/`.trash-*` 同样持排他锁并复检存在后再删，绝不先放锁再删。

### 2. 清理（一条路）

手动 `cow prune` 与 `cow follow` 后台 `cow prune --auto` 走同一个执行函数、同一把 `.prune.lock`（手动阻塞、自动非阻塞）、同一个 `.last-prune` 冷却与退避文件、同一套配置读取（非法统一报 `config`）。

- **引用根集采不全就报错中止**：主干（`refs/aigit/main`）、主工作树及 `<common_dir>/worktrees/*/`（默认 `aigit-cow`、`aigit-readfs.layer`、兼容旧 `aigit.cowLayer` 和 `aigit.followCommand`）、显式 `--layer`，优先零子进程直接读松散引用与 `config.worktree`（遇 `[include]`/`[includeIf]` 或打包引用回退 `git`）。除 `NotFound` 和 `git config` 返回 1 外，任一错都中止清理，绝不降级误删。
- **触发与删除同一口径**：自动清理先查 `.last-prune` 冷却（不启动 `git`），再按同一宽限期口径（默认 `7d`，支持 `never`）只统计**已过宽限期的下层与孤儿数**，超过 `aigit-readfs.autoPrune`（默认 32）才 `spawn_detached` 到后台跑 `cow prune --auto`。高频主干下份数超 32 但未过期、或实际删了 0 份时，冷却从 5 分钟起指数退避至 6 小时，不再反复空扫。

### 3. 换下层（一个事务）

- **统一规划规则（拿不准就留着报冲突）**：区分 `must_update`（本次 `old_main..new_main` 真正要更新的路径）与 `rebase_only`（`current..old_main` 历史已由 `aigit sync` 并入上层的路径）：
  - `must_update` 上层存在非目录副本：有活跃上层写句柄时拒换（不 `unlink` 正写打开的文件）；否则比对类型、权限位（保住用户的 `chmod`）与 64 KiB 流式内容（写锁外预比对、写锁内按 stat 指纹复用）——与旧或新下层一致则扔掉并一并清理同路径残留白名单（解决 `aigit sync` 底层 `unlink+create` 卡死），不一致则报冲突。
  - `must_update` 上层不存在且命中精准白名单：新下层已无（僵尸白名单）或旧无新有则清白名单；两边都有报冲突。
  - 祖先阻塞检查：祖先在上层是非目录文件（且不在本次 `dropped`）或有效目录白名单时拒换；旧下层已无对应项的僵尸目录白名单顺手清理。
  - `rebase_only`：只扔掉与新下层一致且无活跃写的冗余副本和僵尸白名单，不因用户续改报冲突；若上层未盖住且现下层与新下层不同，报冲突不静默替换。
  - 扔掉上层副本后自底向上清理变空、非 opaque 且目录权限未改的上层父目录（允许主干后续将目录换成同名文件）。
  - 换前 `check-ignore` 拦截：新主干新增了命中 `.gitignore` 的 `git add -f` 文件（当前内核 `settle` 会拒收致 HEAD/下层脱节）或上层已有被忽略文件挡在主干新增位置上时，换前直接拒换，交由 `aigit sync` 处理。
- **两阶段落盘与崩溃自愈**：无副本/白名单删减时直接原子写 `lower`（落盘文件与父目录）；有删减时先准备 `lower`/`whiteouts` 临时文件并将待删副本暂存到 `work/stage-*`（记 `work/restore`，任一步遇 `EACCES` 等错立即原位回滚，活进程内存与磁盘 `lower` 绝不分叉），再原子写 `<layer>/swap.pending` 作为唯一提交点；提交点后幂等生效、清变空父目录并删 `swap.pending`。重挂时 `recover_on_load` 见 `swap.pending` 自动前滚完剩余清理，否则按 `work/restore` 回滚；重跑 `cow follow` 亦并入 `old_main..new_main` 兜底。
- **FUSE 解绑与失效**：在 `cow.op` 写锁内切内存下层并同步解绑变动路径（及消失/变类型目录子树）的 `Nodes` 旧 inode，旧打开文件/目录句柄留在旧 inode 上并读自身句柄元数据，新 `lookup` 获得全新 inode（隔离正反向页缓存、`fstat` 与文件↔目录切换 `EIO`）。放开锁后对去重祖先（含根 `ROOT` 属性）发 `inval_entry` / `inval_inode`，未变祖先目录不丢名字缓存。
- **换完到内核 `settle` 之间的窗口**：后台脱离清理将同步阻塞从 ~826 毫秒压至 ~31 毫秒；若极窄窗口内仍有外部进程改写 `paths` 内文件，内核 `settle` 会判未并上并记 `catch_up_error`（根治需扩展内核 `followCommand` 契约，见“没做的”）。

**建下层。** `git ls-tree` 列出提交里的文件，没变的持 `from` 共享锁硬链接（未变文件修改时间不变，构建工具不白重编），变了的用流式 `git cat-file --batch` 按头部长度分块写出（避免大仓冷建峰值内存翻倍）。可执行位照 `100755`，符号链接照 `120000`，子模块是空目录。

## 设计上的取舍

- **判断在内核，写在外面。** 什么时候并、能不能并只在内核一处（`../../core/workdir.md`）；`swap` 的检查是内核看不见的东西（多余副本、活跃写句柄、权限、白名单）的保险，不是第二套判断。
- **做没做完看文件，不看程序说的。** 程序结束后 aigit 只重读主干改到的路径；中途被杀靠 `following` 核对恢复，只有这一条路。
- **只有自动跟主干叫它。** `sync`、`merge`、`abandon` 仍由 aigit 写文件，副本落在上层；下次跟主干时自动扔掉与新下层一致的冗余副本和残留白名单，上层恢复只留自己的改动。
- **超时与持锁时机。** `aigit.followTimeout` 默认 120 秒；前台工具调用（如 `cargo test`）如需防并发跟主干，用 `aigit hold --key <名字> --for <秒>`。
- **缓存放久一点。** 写时复制名字和属性缓存 60 秒（照穿 1 秒），换下层时精准解绑与失效。

## 量到的

2026-12-08 晚 release 构建实测（WSL2 32 核 / ext4，2 KB 文件分 40 目录，系统负载 8.9–9.7；单次 `fsync` 中位 13.2 ms，文件+目录双 `fsync` 18.6 ms，5 次 `fsync` 50.3 ms；原始数据和脚本在工作目录外）。

**清理与工作树扫描（`cow prune` & `cow follow` 顺带清理）：**

| 场景 | 改前 | 改后 | 变化 |
|---|---:|---:|---|
| 10×200 dry-run，W=0 / 1 / 10 / 30 工作树 | 10.4 / 10.7 / 35.9 / 92.7 ms | **3.4 / 3.7 / 4.4 / 5.6 ms** | W=30 快 **16.4×**（零子进程扫描） |
| 50×3000 dry-run / 宽限期保留 | 11.9 / 6.0 ms | **4.8 / 5.0 ms** | 不进子目录，稳在 4–8 ms |
| 50×3000 `--expire 0` 实删 49 份 | 528–699 ms | **694–706 ms** | ext4 删 14.7 万项占主导，锁内复检开销可忽略 |
| 51×3000 触发 `cow follow` 自动清理 | 826.5 ms（同步阻塞） | **30.8 ms**（wall 32.0 ms，后台 ~905 ms 删完） | 前台快 **26.9×**，`settle` 不被阻塞 |

**纯 `cow swap` 与 `cow follow`（每格 3 次中位数）：**

| M | 变更 C | 上层 | 纯 swap 锁内 | 纯 swap+inval (inval 数) | 纯 swap wall | `follow` 命中 (内/wall) | `follow` 冷增量 (内/wall) |
|---:|---:|---|---:|---:|---:|---:|---:|
| 500 | 1 | clean / dirty | 25.1 / 44.8 ms | 25.1 / 44.9 ms (3) | 26.8 / 47.8 ms | 35.0/36.5 / 66.0/67.4 ms | 48.4/50.1 / 99.7/101.2 ms |
| 500 | 500 | clean / dirty | 20.3 / 58.2 ms | 24.6 / 64.7 ms (740) | 27.3 / 67.1 ms | 36.2/37.5 / 67.5/68.8 ms | 70.8/72.4 / 112.1/114.1 ms |
| 3000 | 1 | clean / dirty | 23.0 / 52.1 ms | 23.0 / 52.1 ms (3) | 24.6 / 53.7 ms | 30.9/32.2 / 56.4/57.7 ms | 68.7/70.0 / 100.1/101.3 ms |
| 3000 | 1000 | clean / dirty | 32.6 / 53.4 ms | **37.6 / 58.0 ms (1240)** | 45.3 / 61.3 ms | 47.4/48.9 / 86.3/87.9 ms | **136.3/137.9** / 152.2/154.1 ms |

- 祖先去重后，`C=1000` 的内核失效通知从 2040 次降到 1240 次，失效耗时从 **39.1 ms 降至 5.0 ms**（约 **8×**）；冷增量 `follow` 复用 `diff-tree` 后从 176.2 ms 降至 **137.9 ms**。
- 干净 `swap_ms`（15–33 ms，改前 6.7–15.4 ms）与脏 `swap_ms`（45–70 ms）增加的部分来自补齐父目录 `sync_all`（M20）与两阶段崩溃事务 `swap.pending`（S9）在 WSL2 虚拟盘上的 `fsync` 成本（单次 ~13 ms）。

**建目录（`cow connect` 对比 `aigit connect`，早前 release 实测，负载 12–13，各 5 次）：**

| 仓库规模 | `aigit connect` | `cow connect` 首次（含建下层） | `cow connect` 复用下层 | 其中建索引 / 挂上 / `sync` |
|---|---|---|---|---|
| 450 文件 | 67–100 ms | 377 ms（建下层 47 ms） | 333–372 ms | 144–179 / 40–72 / 55–76 ms |
| 2000 文件 | 137–161 ms | 996 ms（建下层 164 ms） | 683–899 ms | 479–702 / 40–71 / 63–87 ms |

## 没做的

- 没挂着的时候挂载点是空的，`.git` 文件在上层里：git 和 aigit 都不认它是工作树，自动跟主干也跳过它，挂上以后再跟。
- 普通 `aigit connect <路径>` 仍建普通目录；写时复制目录用 `aigit-readfs cow connect <路径>`。
- **留待内核协作**：① `settle` 对主干中 `git add -f` 被忽略文件的直接入索引支持（目前插件侧换前拦截转交 `aigit sync`）；② 扩展 `followCommand` 契约以彻底消除换完到 `settle` 之间外部并发写 `paths` 的脱节窗口；③ `follow_by` 路径补齐内核级 `ignored_in_the_way` 检查；④ 补齐不自动合并主干的工作目录认领接口（`enlist`），以支持 `cow connect --commit <非主干>`。
- **多仓共用同一 `aigit-readfs.store`**：当前引用根集按单仓扫描，不要让多个仓库共用同一个下层库。
