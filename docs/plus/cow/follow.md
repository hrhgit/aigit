# 写时复制的目录跟主干

换掉下层就是跟主干。下层按主干的提交一份一份地建，只读，几个目录共用；覆盖层目录是仓库的一个 git 工作树，配成 `aigit.followCommand = "aigit readfs cow follow"`（`../../plugins/follow.md`）以后，主干一动，aigit 照它对别的目录的规则判断，判断能并就叫 `aigit readfs cow follow` 换下层，HEAD、索引和 `caught_up_from` 还是 aigit 做。

## 怎么用

不写任何配置，一条命令建好、挂好并让 aigit 认领一个写时复制工作目录（也可以经 `aigit readfs cow connect` 转发）：

```sh
aigit-readfs cow connect /path/to/w2 [--name <名字>]    # 建好即挂在 /path/to/w2，status/publish/跟主干立即可用
aigit-readfs cow unmount /path/to/w2 [--lazy]           # 停下后台挂载并严格卸载（遇忙报 busy；--lazy 懒卸载）
aigit-readfs cow mount   /path/to/w2 &                  # 之后要重挂时只传工作目录路径即可
aigit-readfs cow prune   [--expire 7d] [--dry-run]      # 清理不再使用且过宽限期的旧下层
```

- `connect`：照 `aigit connect` 校验名字（第一段不能是 `main`、`v`、`cand`、`abandoned`，分支 `aigit/<名字>`），先核对中心已初始化；未传 `--commit` 取当前主干，传入 `--commit` 时直接解析该提交（支持非主干基线）。默认下层库在 `<数据目录>/cow/lowers`（git 配置 `aigit-readfs.store` 可改，支持 `~` 与 bare 仓内相对路径），默认层目录 `<gitdir>/aigit-cow`。与 `init` 共用同一条建目录路径与回滚机制（见 `lifecycle.md`）：持下层共享锁直至挂载接手、`git worktree add --lock` 一步加锁、原子写 `config.worktree`（`aigit.followCommand = "aigit readfs cow follow"`、`aigit-readfs.layer`、`aigit-readfs.layerId`；仅显式传 `--store` 时写入 `aigit-readfs.store`）、独立会话起后台 `cow mount`、`git reset` 建索引，最后直接调 `aigit connect <目录>` 登记（不快进、不开改动，发出 `dir_connected`，后续 `aigit sync` 照常追平）。输出兼容 `aigit connect --json`（`ok`、`path`、`workdir`、`branch`、`base`、`commit`），另带 `layer`、`layer_id`、`lower`、`store`、`pid` 和各步耗时（含 `connect_ms` 与向后兼容的 `sync_ms`）。
- `unmount`：按 `--layer` 或工作目录路径找到层并核对层身份，走统一 `teardown` 发 `stop` 默认严格卸载（遇占用报 `busy` 并列出占用进程，保持挂载存活；加 `--lazy` 才懒卸载，无 `--force` 别名）；控制端不可达但挂载或层锁仍活时明确报错；守护已死则清理属于本层的残留挂载与活记录（见 `lifecycle.md`）。
- `init`：底层分步入口，与 `connect` 共用同一建目录函数与回滚（`SetupMode::Init`），只在进程内挂上建完索引即卸载，输出统一包含 `workdir`/`path`、`commit`/`base`、`layer_id`、`store`。
- `lower`：在下层库里建一个提交的那一份，`<库>/<提交号>`（可省 `--store`）。给了 `--from <提交>` 而库里有那一份时，持 `from` 共享锁把没变的文件硬链接过来，只流式写变了的；不支持硬链接时退化为全量复制并在 stderr 告警、JSON 带 `link_warning`。已存在直接复用（`reused`）。输出 `{"ok":true,"lower":…,"commit":…,"reused":…,"linked":…,"written":…,"ms":…}`。
- `swap`：把层的下层换成另一个。`--path` 是两个下层不一样的路径；显式 `--old` 校验存在并持共享锁；通过统一规划函数执行，与 `cow follow` 走同一套 `check-ignore` 与权限/写句柄检查。挂着时经 `<layer>/control` 核对 6 字段身份后交给守护换（`"mounted":true`，非 UTF-8 路径附十六进制字节编码无损传递），没挂着时直接改 `<layer>/lower`（`"mounted":false`）。输出里 `dropped` 是扔掉的多余副本，`unwhited` 是去掉的白名单。
- `follow`：给 `aigit.followCommand` 用（`--layer` 与 `--store` 均可省，运行时统一从工作树配置读取）。标准输入是 aigit 给的 JSON。建 `new_main`（及必要的 `old_main`）下层并全程持共享锁直至在线换下层完成（复用 `build` 的 `diff-tree`；层未挂着时报 `unmounted`，绝不离线改写 `<layer>/lower`）。换完后若**存在孤儿 `.tmp-*`/`.trash-*` 目录或已过宽限期的下层数超过 `aigit-readfs.autoPrune`**（默认 32，0 关闭，读取尊重 `config.worktree`）且过冷却期，脱离到后台跑 `cow prune --auto`（输出带 `"prune_started":true`），不阻塞内核 `settle`。成了退出码 0、打一行 JSON（`swap` 输出加 `built`、`paths`、`follow_ms`）；没成按插件出错格式打一行、退出码非 0。
- `prune`：清理下层库里不再被引用、已过宽限期、且无活进程锁着的旧下层以及孤儿 `.tmp-*`/`.trash-*`。宽限期支持 `never`、`now`、`0`、秒数或 `s`/`m`/`h`/`d`/`w`，默认读 `aigit-readfs.pruneExpire`（默认 `7d`）与 `aigit-readfs.store`（统一走 `git --git-dir config --includes`，尊重 `config.worktree`）；`--dry-run` 只看不删；`--layer` 额外保护独立层（不存在报错）；`--auto` 供后台顺带清理用，在冷却期、未达阈值或锁忙跳过时返回 `{"ok":true,"skipped":true}`，实际执行时在常规字段上附加 `"skipped":false`。默认必须在仓库内或传 `--repo`，仓外仅传 `--store` 报 `not_a_repo`，仅独立库显式传 `--no-repo` 跳过仓库引用收集。常规输出 `{"ok":true,"store":…,"dry_run":…,"expire_secs":…,"pruned":[…],"pruned_tmp":[…],"kept":{"main":…,"referenced":…,"mounted":…,"recent":…},"ms":…}`（`never` 时 `expire_secs` 为 `null`）。

库：`aigit_readfs::swap`、`swap_online`、`stop_mount`、`wait_unmounted`、`read_lower`、`read_mountpoint`、`cow_mountpoint`、`clean_mountpoint`、`teardown::teardown`、`lower::build`、`lower::prune`、`lower::auto_prune_if_needed`、`lower::parse_expire`。

## 怎么做的

### 1. 下层的锁协议（一套）

所有下层锁经 `aigit-plugin-kit::fsutil::FileLock` 实现（拒绝符号链接、`Drop` 时显式 `unlock()`），锁文件集中在 `<库>/.locks/`；建锁或拿锁无权限时保留原 `Error` 直接报错，绝不静默放行，也不按中文文案二次改写。非提交号普通目录不在 `.locks/` 建锁（通过统一 `lower::commit_in_store` 判定）。

- **建下层**：先持 `.locks/.tmp-<提交>-<pid>-<序号>.lock` 排他锁再建临时目录，一直持到 `rename(&tmp, &target)` 后才删锁放锁；硬链接读 `from` 持 `.locks/<from>.lock` 共享锁；发布前持目标 `.locks/<提交>.lock` 共享锁（`build_held`）并交由 `connect`/`init`/`follow` 一路护到挂载或 `swap` 接手。
- **用下层**：挂载、换下层的新旧两个下层、硬链接读 `from`，均持 `.locks/<提交>.lock` 共享锁（拿锁后核对 `dev`/`ino` 防删锁分裂）。
- **挂载期间保活**：挂载、换入、换走和卸载都刷新锁文件修改时间；挂载期间控制线程按距上次刷新的墙钟每 30 分钟刷新一次 `last_used`（与控制套接字是否收到事件无关），避免长跑挂载被强杀后宽限期失效。
- **清理**：先拿 `.prune.lock` 串行化；对单个下层非阻塞抢 `.locks/<提交>.lock` 排他锁（历史无锁旧下层不因建锁续命，用 RAII 守卫在跳过时删掉临时锁），**拿排他锁后复核引用和宽限期**；确认可删后先持 `.locks/.trash-*.lock` 排他锁再改名、删提交锁、放提交锁，全程持垃圾锁 `remove_dir_all` 后再删垃圾锁。孤儿 `.tmp-*`/`.trash-*` 同样持排他锁并复检存在后再删。

### 2. 清理（一条路）

手动 `cow prune` 与后台 `cow prune --auto` 走同一个 `run_prune`、同一把执行锁 `.prune.lock`（手动阻塞、自动非阻塞）、同一把极短临界区协调锁 `.prune-schedule.lock`（配合 `.prune-schedule.json` 协调探锁、唯一 runner 启动占位、Backoff 更新、runner 接管复核与冷却提交，不依赖 `/proc/locks` 或 PID namespace 可见性）、同一个 `.last-prune` 冷却退避文件与同一套 `git --git-dir config --includes` 配置读取（非法统一报 `config`）。

- **引用根集采不全就报错中止**：主干（直读松散 `refs/aigit/main` 与 `packed-refs`，按文件邮戳缓存，只在重检变化时重读，不再为每个候选起 `git rev-parse`）、主工作树及全部链接工作树（共用 `list_worktrees` 与 `layer_of`）、显式 `--layer`。除 `NotFound` 与键不存在外，任一错都中止清理。
- **触发与删除同一口径**：自动清理先做无锁冷却快检，再短暂持 `.prune-schedule.lock` 采样调度代数/冷却并核对无活跃 `.prune.lock` 或待启动占位（与 runner 非阻塞抢 `.prune.lock` 互斥，避免探锁引起假忙跳过），放锁后单次 `read_dir` 统计总份数、已过宽限期份数与孤儿目录数：有孤儿目录（`orphans > 0`）或已过宽限期份数超过 `aigit-readfs.autoPrune` 时再持 `.prune-schedule.lock` 写入带 30 秒启动租约的 `pending_runner` 占位并唯一拉起后台 `cow prune --auto`（若扫描窗口内仅有并发 `Backoff` 写冷却而无真实清理，标记 `bypass_backoff` 避免旧 `Backoff` 挡住新 `Run`）；高频主干下份数超阈值但无孤儿且未过期时，持 `.prune-schedule.lock` 复核调度代数、`.last-prune` 仍未变化且无活跃/待启动清理才延长（避免并发翻倍或覆盖清理重置），冷却从 5 分钟起指数退避至 6 小时（实际删 0 份同规则，且越过并发 Backoff 的 runner 不二次翻倍）。手动与自动真实清理完成时在持 `.prune.lock` 期间短暂取 `.prune-schedule.lock` 提交冷却与真实清理代数（持 `.prune-schedule.lock` 期间绝不阻塞等 `.prune.lock`，无死锁）。

### 3. 换下层（一个规划函数、一个事务）

- **统一规划函数**：`cow follow` 与 `cow swap` 共用 `cli::swap::swap_to_commit`，对称执行两次 `git check-ignore`（拦截主干 `git add -f` 被忽略文件与挡路的上层被忽略文件；两次调用非 0/1 错误均向上报错）。规划区分 `must_update`（`old_main..new_main`）与 `rebase_only`（`current..old_main`）：
  - `must_update` 上层非目录副本：有活跃上层写句柄时先放开 `cow.op` 写锁并在收尾时间（`RELEASE_SETTLE = 2s`，与严格卸载共用翻倍退避）内等异步 `FUSE_RELEASE` 释放，到时仍开着才拒换；否则比对类型、权限位与 64 KiB 流式内容，与旧或新下层一致则扔掉并清残留白名单，不一致报冲突。
  - `must_update` 精准白名单：新下层已无或旧无新有则清白名单，两边都有报冲突。祖先为非目录或有效目录白名单时拒换，僵尸目录白名单顺手清掉。
  - `rebase_only`：只扔掉与新下层一致且无活跃写的冗余副本和僵尸白名单；上层未盖住且现下层与新下层不同时报冲突。
  - 扔掉上层副本后自底向上清理变空、非 opaque 且目录权限未改（与旧下层一致）的上层父目录。
- **两阶段落盘与崩溃自愈**：行文件转义、原子写与落盘复用统一 `src/linefile.rs`。有删减时先把待删副本暂存到 `work/stage-*` 并落盘 `work/restore`（含父目录同步），再原子写 `<layer>/swap.pending`（记 `O <old_lower>` 供崩溃前滚保留 `chmod` 过的空上层目录）作为唯一提交点；重挂时 `recover_on_load` 见 `swap.pending` 自动前滚，否则按 `work/restore` 原位回滚。
- **FUSE 锁边界、解绑与失效**：`lookup`（`locate` 至 `nodes.lookup`）与 `do_setattr`（`copy_up` 至改属性）整段持 `cow.op` 读锁，换下层拿写锁不插进中间；写锁内切下层并解绑变动路径旧 inode，旧打开句柄保读旧内容且按 inode 保留目录元数据与 `dirty_dir_sync` 标记；放锁后对去重祖先发 `inval_entry` / `inval_inode`。
- **挂载就绪前预刷根属性**：挂载后、开放控制套接字接受并发换下层之前，先同步读一次挂载点根目录属性（`symlink_metadata` 触发 `FUSE_GETATTR(ROOT)`），把真实权限与属主写入内核缓存；因为 `fusermount3` 挂上时只传占位态 `rootmode=040000`（权限位 `0000`、`uid/gid 0`），不先刷一次时首次访问若与并发换下层的失效通知交错（推进根 inode 的 `attr_version`），内核会丢弃属性回复并按占位权限报 `EACCES`。

**建下层。** `git ls-tree` 列出提交里的文件，没变的持 `from` 共享锁硬链接，变了的用流式 `git cat-file --batch` 按长度分块写出。可执行位照 `100755`，符号链接照 `120000`，子模块是空目录。

## 设计上的取舍

- **判断在内核，写在外面。** 什么时候并、能不能并只在内核一处（`../../core/workdir.md`）；`swap` 的检查是内核看不见的东西（多余副本、活跃写句柄、权限、白名单）的保险，不是第二套判断。
- **做没做完看文件，不看程序说的。** 程序结束后 aigit 只重读主干改到的路径；中途被杀靠 `following` 核对恢复，只有这一条路。
- **只有自动跟主干叫它。** `sync`、`merge`、`abandon` 仍由 aigit 写文件，副本落在上层；下次跟主干时自动扔掉与新下层一致的冗余副本和残留白名单。
- **超时与持锁时机。** `aigit.followTimeout` 默认 120 秒；前台工具调用（如 `cargo test`）如需防并发跟主干，用 `aigit hold <名字> --for <秒>`。
- **缓存放久一点。** 写时复制名字和属性缓存 60 秒（照穿 1 秒），换下层时精准解绑与失效。

## 开销与实测

子进程数与延迟的最新改前/改后对比（`cow connect`、`cow follow`、`cow prune` 50 候选 `packed-refs`）统一见 `lifecycle.md` 第 6 节：本轮重构后，`cow connect` 复用下层总子进程 22→11（`-50%`，`git` 15→4），`cow follow` 冷/暖子进程 8→4 / 5→2（耗时 41.7→30.0 ms / 22.4→18.6 ms），`packed-refs` 下 50 候选实删子进程 54→5（耗时 312.7→42.9 ms，快 7.3×）。大规模仓库（3000 文件 / 1000 变更）与 `cow follow` 后台脱离清理的基准历史：祖先去重使 1000 变更失效耗时压至 ~5 ms，后台脱离清理将前台阻塞从 ~826 ms 压至 ~31 ms。

## 已知限制

- 下层里某个目录的权限从不可进放宽成可进，紧接着连续换两次下层时，系统内核可能因失效通知推进 `attr_version` 丢弃中间属性回复、拿旧权限判一次“没有权限”（`EACCES`）；git 检出的目录恒为 `0755`，碰不到。

## 没做的

- 没挂着的时候挂载点是空的，`.git` 文件在上层里：git 和 aigit 都不认它是工作树，自动跟主干也跳过它，挂上以后再跟。
- 普通 `aigit connect <路径>` 可建普通目录或接上已有工作树；写时复制目录用 `aigit-readfs cow connect <路径>`（内部建好挂好后再调 `aigit connect <路径>` 登记）。
- **留待内核协作**：① `settle` 对主干中 `git add -f` 被忽略文件的直接入索引支持（目前插件侧换前拦截转交 `aigit sync`）；② 扩展 `followCommand` 契约以彻底消除换完到 `settle` 之间外部并发写 `paths` 的脱节窗口；③ `follow_by` 路径已具备内核级 `ignored_in_the_way` 检查。
- **多仓共用同一 `aigit-readfs.store`**：当前引用根集按单仓扫描，不要让多个仓库共用同一个下层库。
