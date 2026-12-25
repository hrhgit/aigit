# `aigit-disk`：清理规则、执行流程与边界

本文记录 `aigit-disk` 的判定规则、一圈执行循环、后台脱开方式、删除与恢复机制、`prune` 回收整个工作目录的六条条件，以及尚未实现项、规则在猜的地方与不做的项。总览见 `README.md`。

## 清什么

工作目录从 `git worktree list --porcelain -z` 取得（含主检出），跳过裸仓库和盘上已不存在的目录。每个工作目录：

- **候选**：`git ls-files --others --ignored --exclude-standard --directory -z` 列出的叶项（去掉 git 因“子项全被忽略”顺带折叠出的父目录）里，真实目录或指向目录的软链接。
- **带标记的**：候选目录顶上有 `CACHEDIR.TAG`，开头 43 字节正好是 `Signature: 8a477f597d28d172789f06886806bc55`（规范 <https://bford.info/cachedir/>）。只看候选这一层，不往候选里面再找标记。带标记但没被 git 忽略的目录不算缓存，留在它本来的那一块里。
- **配置的**：`aigit-disk.cache` 有值时，再运行一次 `git ls-files --others --ignored --directory -z -x <写法> …`（不带 `--exclude-standard`，每个值一个 `-x`）；其叶目录里等于某个候选、或者在某个候选下面的，算缓存。模式匹配交给 git，“被 git 忽略”由候选保证。没配就不起这次进程。
- **嵌套去重**：一块缓存在另一块里面的，只留外面那块。
- **根是软链接**：不动，在报告里列出并标明原因 `link`。
- **里面有工作目录**：拿 `git worktree list` 的全部路径规范化后比对，若有工作目录路径等于缓存根或在其下方，不动并标明原因 `worktree`（中心数据目录里的缓存同样查）。

中心的数据目录（`<git 公共目录>/aigit`）：向下遍历，找到带标记的目录记一块后不再往里走；`disk/` 自己跳过。每块记下它在数据目录下的第一层目录名（`owner`，即所属插件）。

量一块缓存时遍历目录且不跟软链接：大小按实际磁盘占用算（Unix 为 `st_blocks × 512`，硬链接数大于 1 的按 `(st_dev, st_ino)` 只算一次；Windows 为文件长度，不去重）；“最后一次被写”取块内所有文件与目录（含根）修改时间的最大值；记录文件数。遍历中碰到文件系统标识（Unix `st_dev`）与根不同的子目录时，标记为“里面挂着别的文件系统”（`mount`），不进入该子树、不动并说明。

## 什么算有人在用

下面任何一条成立，这块缓存就算在用，不清（统一由一个判断函数得出 `verdict` 和 `reason`）：

1. 设置了正数 `aigit-disk.idle` 且块内刚被写过（`recent`）；默认值为 `0`，不按 mtime 延迟；
2. 所在工作目录被 `aigit hold` 占着（`aigit -C <目录> hold --list --json` 的 `held`，`held`）；
3. 有进程开着它里面的文件（`fd/*`、`maps`），或进程的程序文件（`exe`）就在它里面（`open`，附 pid）；

缓存清理不因终端当前目录在工作目录里而保留整块缓存。进程当前目录只用于判断能否删除整个工作目录。

第 3 条排除当前插件进程自己及其全部各级父进程。数据目录里的缓存没有工作目录，第 2 条不适用。

进程占用检查只看当前账号的进程。Linux 从 `/proc` 读取，macOS 从系统进程接口读取；Windows 当前尚未实现。其它账号的系统进程不纳入本机单用户工作目录的占用判断。进程表有少量条目读不全时，缓存判断仍使用可见进程，并保留跳过数量供 `du -v` 诊断；`clean --now` 与删除整个工作目录仍要求完整进程表。

**当前平台完全无法读取进程表时**：

- 自动清理不跑（`status` 的 `auto.on` 为 `false`，`auto.why` 说明原因）；
- 手动 `clean` 只有显式设了正数 `aigit-disk.idle` 才按写入时间和占位判断；默认 `idle=0` 时保留缓存并报 `no_procs`；
- 手动 `clean --now` 只有在系统完全不支持进程查询时才报 `unsupported`。查询不完整时，它会尝试请求只读进程快照授权；用户拒绝或仍不完整时明确报错并保留目标；
- 缓存删除与 `disk/` 状态目录操作在各平台走同一套不跟软链接、不跨挂载点的路径实现（不依赖 Linux 专有目录句柄），在本机单用户信任边界下兼顾热路径效率与跨平台一致。

## 清的先后：一圈一个循环

不分“平时”和“紧”两套，自动和手动走同一循环：

1. 拿排他锁 `<数据目录>/disk/lock`（`try_lock_exclusive`），拿不到立刻退出，退出码 0（JSON 给 `{"ok": true, "busy": true}`，文字说“另一圈正在清”）。
2. 清空 `<数据目录>/disk/trash/`，顺手清掉上一圈中途被杀留下的残留。
3. 找出全部缓存并量一遍。
4. 按“最后一次被写”从旧到新排，逐块判断：
   - 结构不可清（`link`、`mount`、`worktree`）→ 留；
   - `held` 或进程正打开/执行缓存内容（`open`）→ 留；
   - 有可用进程表且没有占用信号时，不等缓存变旧，直接清；显式设了正数 `idle` 时，空间不紧且尚在宽限期内的块留作 `recent`；
   - 平台没有进程表时，只在手动清理且 `idle` 已过期后清；否则以 `no_procs` 或 `recent` 留下。
   真实动手删除前**当场重新取一次占位和进程表**复核，使判断与动手之间不隔着前面缓存的删除时间。每清掉一块，重新向操作系统问剩余空间、缓存合计减掉这块；空间紧时自然最久没写的先清、回到线以内就停。
5. 原子写入 `<数据目录>/disk/state.json`，放锁。

`clean --now` 忽略 `idle`，但要求完整进程表。`clean -n` 走同一循环，但不拿锁、不清空 `trash/`、不动手、不写状态，按“假如清掉了”模拟剩余空间和合计往下算线。`clean <工作目录>…` 只在第 4 步动指定目录里的缓存，别的照量、照报。

空间紧有两条兜底线：缓存所在文件系统剩余空间低于 `aigit-disk.minFree`（默认 2%）；全仓缓存合计超过固定上限 `aigit-disk.maxSize`（默认不设）。正常清理由进程占用和完成事件触发，不依赖这两条线。WSL 里的 `df` 看不到宿主机 C 盘的实际余量，`maxSize` 用于限制虚拟机里缓存总量；启用 sparse VHD 后，trim 过的空闲块可回收到宿主机。

Ubuntu WSL2 上要同时确认 VHDX 已启用 sparse，并且 `fstrim.timer` 真正在运行。Ubuntu 自带的 `fstrim.service` 与 `fstrim.timer` 有 `ConditionVirtualization=!container`，systemd 把 WSL 识别成 container 时会跳过它们。此时可在 `/etc/systemd/system/fstrim.service.d/wsl.conf` 和 `/etc/systemd/system/fstrim.timer.d/wsl.conf` 中写入 `[Unit]` 与空值 `ConditionVirtualization=`，再运行 `systemctl daemon-reload` 和 `systemctl enable --now fstrim.timer`。

## 什么时候清（`on-event` 与脱开后台跑）

`install` 登记 `--on-event --events version --events landed --events closed --events dir_connected --status`。`on-event` 先读完标准输入，只做门槛判断，**不扫目录、不调 aigit**：

- `aigit-disk.auto` 为 `false`，或平台不支持进程表 → 退出 0；
- 没有状态文件或状态文件已损坏 → 该跑（跑成后重写）；
- 收到 `closed` 或 `landed` 且上一圈不是失败 → 立即该跑；
- 离上一圈开始不到 `interval`（上一圈取 `last.time` 与 `round_failure.time` 中较晚者）：上一圈不是失败、此刻空间紧（对状态文件里记着的各文件系统现问剩余空间；缓存合计用记着的数和 `maxSize` 比）且上一圈清出过东西（`cleaned > 0`）→ 该跑；否则退出 0；
- 离上一圈超过 `interval` → 该跑。

该跑时**不在 `on-event` 里直接扫和删**：事件读者超过 `aigit.eventTimeout`（60 秒）会被当成没接住，而删十几 GB 的缓存可能超限。门槛通过后先探测 `disk/lock` 是否已忙，不忙则用 `spawn_detached` 拉起脱开的 `aigit-disk sweep`（按 `docs/plugins/environment.md` 清理全部 7 个 git 定位变量和 5 个 hook 上下文变量，日志写 `<数据目录>/disk/sweep.log`），自己立刻退出 0。这和 `git gc --auto` 脱到后台是同一个路子：跑完就退，不是常驻。要按点清，在外面定时运行 `aigit disk clean`。

## 怎么删与不说话

先把整块缓存核实非软链接、父目录链与工作目录身份后再改名进 `<数据目录>/disk/trash/`，随后不跟软链接、不跨挂载点自底向上删除；跨文件系统（`EXDEV`）无法改名进 `trash/` 时，原地安全不跟软链接自底向上删除。同文件系统上改名是原子的，之后开始的构建看到的是“没有缓存”而不是删到一半的缓存，也不在工作目录里留改名残留；关键状态路径（`disk/`、`lock`、`state.json`、`trash/`、`prune-stage/`、`preserved/`）为软链接时直接报 `unsafe_path` 中止。其它错误记一次连续失败（写入 `state.json`）并继续处理下一块；本圈没再被认成缓存或删成了的路径从失败记录里去掉。连着 3 圈失败出 `clean_failed` 警报。

脱开运行的 `aigit-disk sweep` 若整圈中途失败（如配置非法、`git ls-files` 或 `aigit hold` 失败），先把连续失败次数、最近一次出错文字、首次与本次开始时间记入 `state.json` 的 `round_failure`，再退出非 0（文字照旧进 `sweep.log`；锁忙不算失败，手动 `clean` 出错直接报给人不记）。失败后 `on-event` 照常等够 `interval` 再试，不因每个事件重起；连着 3 圈失败在 `status` 里出不带 `dir` 的 `clean_failed` 警报，下一圈正常跑完（含手动 `clean`）自动清除。

清了什么不告诉 agent：没有要它办的事，只有空间紧且没得清、或连着 3 圈删不掉或整圈失败时在 `status` 里挂警报。

## 删整个工作目录（`aigit disk prune`）

只手动运行，不进 `on-event` 自动清理。命令为 `aigit disk prune [-n] [--expire <时间>] [<目录>…]`，不给目录看全部存在且非裸的工作目录，不给 `--expire` 读 `aigit-disk.pruneExpire`（默认 `7d`，支持 `now` 及 `s`/`m`/`h`/`d`/`w`）。

必须同时满足下面六条才删，任一条不满足就留下并在 JSON/文字里给出原因码和一句话：

1. **不是主检出、未被锁住、身份核实有效、不含嵌套工作目录**：`git worktree list` 第一段（非裸主检出，原因 `main`）、被 `git worktree lock` 锁住（`locked`），或目录下包含本仓库另一个工作目录（`worktree`），一律不动。同时核验目录根不是软链接（`link`；显式传参也不把软链接解析成别的工作目录），且 `<目录>/.git` 为普通文件并与 `<git 公共目录>/worktrees/<名字>/gitdir` 双向互指（否则 `worktree`），防止已移走或被替换的目录伤及主检出、锁住目录或别的仓库。
2. **没人用**：没有开着的改动（`aigit dirs --json`，`open_change`），没被 `aigit hold` 占着（`held`），没有进程打开或执行里面的文件（`open`），也没有进程当前目录在里面（含当前命令自己所在的工作目录，与清缓存共用进程判定逻辑，但对整个工作目录不按 `idle` 放过老进程，`cwd`）。
3. **工作区干净且无进行中的 git 操作**：先查该工作目录 git 管理目录里没有进行中的 `rebase`/`merge`/`cherry-pick`/`revert`/`sequencer`/`bisect`；再跑 `git --no-optional-locks status --porcelain --untracked-files=normal --ignore-submodules=none` 为空（不受仓库 `status.showUntrackedFiles=no` 或 `diff.ignoreSubmodules=all` 弱化，暂存后工作区还原同样挡下）；再扫 `git --no-optional-locks ls-files -v -s -z` 核对被标了 `--skip-worktree`（盘上存在时）或 `--assume-unchanged` 的已跟踪文件是否和索引对象一致（真正的稀疏检出缺文件放行；任一不一致均为 `dirty`）。
4. **内容全在主干里**：与 `du` 的 `in_trunk` 共用同一判定，不要求 `HEAD` 是 `refs/aigit/main` 的祖先（目录跟主干留下的“并入主干”合并提交永远不在主干历史上）：
   - `HEAD` 是主干祖先，或相对 `base = merge-base(HEAD, main)` 改过的路径集合为空 → 是；
   - 否则目录改过的每个路径，在当前主干上 `(mode, oid)`（或同为删除）完全一致 → 是；
   - 否则 `git merge-tree --write-tree --merge-base base main HEAD` 无冲突且结果树等于 `main^{tree}` → 是；
   - 否则余下不一致的每个路径，都在主干可达历史 `base..main`（含合并提交侧边）上出现过与 `HEAD` 完全一致的 `(mode, oid)`（说明已进主干、主干后来又改过）→ 是；
   - 其余一律留下（`not_in_trunk`），不误删未进主干的本地提交。
5. **被忽略文件只能是缓存或有依据的生成物**：缓存（`CACHEDIR.TAG` 或 `aigit-disk.cache`，且不得是软链接 `link`、跨挂载点 `mount` 或含工作目录 `worktree`）允许跟着删；来自工作目录绑定清单（`aigit-generated.json`）或匹配 `aigit.generated`（见 `../../plugins/conventions.md`）的被忽略路径按下面“生成物的依据”分别放行。还有任何其它被忽略文件（如 `.env`，或未进清单且未写进 `aigit.generated` 的文件）就留下并列出这些路径（`other_ignored`）；挡住的全是缺依据的生成物时原因为 `generated_unproven`，`unproven` 逐个给出路径和原因。
6. **超过 `--expire` 没人碰**：目录里非缓存、非生成物文件（不含目录自身 mtime，避免清缓存抬高父目录时间）与该工作目录 git 管理目录里 `index`、`HEAD`、`logs/HEAD` 最近一次写入时间早于 `--expire`（`--expire now` 或 `0` 跳过此项；否则 `recent`）。

全都满足时（非 `-n`）：拿排他锁 `disk/lock`（忙则退出 0 报 `busy: true`）、清空 `trash/`（不动 `prune-stage/` 与 `preserved/`），先恢复上次回收中途被杀遗留在 `prune-stage/` 的暂存记录（原工作目录完好且双向匹配则非覆盖放回原处；目录与管理目录均已删除且全部文件摘要与记录一致才清理残留；其余无法核实的移入持久 `preserved/` 并在 `notes` 说明）。动手前当场复核目录身份/锁定/改动/占位/进程/工作区干净与 `HEAD` 变化；把有清单作证的生成物先写 `meta.json` 再挪进 `<数据目录>/disk/prune-stage/<批次>/files/<相对路径>`，挪前与挪后各核一次目录身份、上层非软链、普通文件类型与摘要（对不上就全部放回、留下目录，原因 `generated_unproven`；跨文件系统挪不动时在原处核对）；随后复核身份/干净度/`HEAD` 并用第 5 条重扫一遍被忽略文件（挪走之后外面又写出的文件会被看见并挡住）；再逐块核实缓存仍是真目录且上层非软链后改名进 `trash/` 删掉，最后跑 `git -c status.showUntrackedFiles=normal -c diff.ignoreSubmodules=none worktree remove -- <目录>`（**不加 `--force`**；git 拒绝就照原话报出并标 `remove_failed`，留下该目录）。任一步没做成都把暂存的生成物经非覆盖方式（先核实原目录身份与上层非软链，优先硬链接加删源）放回原处；原处已有新文件或目录已变更的移入持久 `<数据目录>/disk/preserved/<批次>/<目录名>/<相对路径>`（附 `meta.json`，永不随 `clean`/`sweep`/`prune` 清空）并在说明里写出路径供用户找回。**分支留着不删**，删完提示分支名及 `git worktree add` 找回方式。`-n` 不拿锁、不清空 `trash/`、不动任何文件，判断与实跑相同（若该目录在 `prune-stage/` 有上次中断未恢复的暂存文件，`-n` 报 `generated_unproven` 留下）；预演之后又改过或替换的文件，实跑时重新判断会挡住。普通 git 删除不能和任意外部编辑器原子互斥：重扫到 `git worktree remove` 之间新写出的被忽略文件仍会随目录删掉，这个窗口只缩到最短。平台明确不支持进程表时，普通 `--expire` 照时间条件继续并提示占用无法核实；系统拒绝或未能完整读取进程表时，候选会保留或命令报错，不会按“没人使用”处理。`--expire now` 只有平台明确不支持进程查询时才报 `unsupported`。

### 生成物的依据

安装过、被忽略、删后能复原是三个独立判断。`aigit.generated` 只说明“这些路径可能是生成物”，不证明工作目录里的那个文件就是：

- **候选来源与生成物清单**：装文件的插件在该工作目录自己的 git 目录里（主检出是 `.git/`，其它是 `.git/worktrees/<名字>/`）写 `aigit-generated.json`，逐个记下它在安装当刻从零创建（写之前那个路径不存在，或仍是它记过的那份）的文件，不凭内容像不像自己写的来认领：相对路径、类型（只记普通文件）、内容摘要（`sha256:`）、所属生成物路径和写入者，并记下工作目录路径。每个写入者只改自己名下的条目，不接管别人已记的路径。格式与读写在 `aigit-plugin-kit::owned`。新版 `aigit-disk` 直接读取绑定到本工作目录的清单与 `aigit.generated` 两处汇集被忽略的生成物候选（不展开清单里的通配符、不跟软链接），不要求 `aigit-setup` 再把宿主路径写进 `aigit.generated`。清单随工作目录被删而消失；同一路径重建的工作目录拿不到旧清单，路径对不上（挪过位置、拷来的清单）也不认。
- **证据根**：清单里认领的生成物路径，加上 `.claude/settings.json`、`.agents/plugins/aigit-agent/` 两处内置宿主路径（不论条目是谁写进 `aigit.generated` 的，这两处始终受文件归属保护、必须有清单作证才随目录删，缺依据时保留）。证据根里的每个文件都要有清单作证：清单绑定本目录、是普通文件、摘要一致，才随目录删；否则留下，原因为 `unrecorded`（清单没记，含旧安装和用户自己放的文件）、`changed`（装好后被改过，含混写的配置）或 `not_file`（被软链接等替换，或上层目录是软链接：这种路径不往里走，只按那一条留下）。
- **证据根以外**：用户或别的程序自己写进 `aigit.generated` 的条目照旧按声明放行，不要求清单。
- 清单丢失、解绑（如 `git worktree move` 移动过目录或拷来的清单）、格式号更高或损坏时只会让回收更保守：未绑定的合法清单仍保留其记录的根作为证据根但本身不作证，损坏或未知格式的清单要求全部 `aigit.generated` 条目提供依据（均保留）。`du` 的“生成物”一块仍按 `aigit.generated` 匹配报大小，不代表能删。
- **与 `aigit-setup` 的边界**：`aigit-setup` 不再向 `aigit.generated` 自动添加宿主路径，旧版遗留的本地键 `aigit-setup.generated` 在 `aigit setup` 与 `--remove` 期间自动清除（绝不删改 `aigit.generated`）。即使仓库里仍留有旧版或用户手写的宿主路径 `aigit.generated`，`aigit-disk` 仍按上面的证据根与目录清单核实归属，绝不凭路径误删混写或无清单的宿主配置。

## 尚未实现

- **合（`aigit disk dedup [-n]`）**：在支持写时复制的文件系统（APFS、btrfs、XFS、Windows Dev Drive）上让不同目录里相同文件共用数据块；ext4、NTFS 不支持，明说做不了，不退成硬链接。

## 规则在猜的地方

“没人在用”由一次进程快照判断，仍有看不到的地方：

- 普通缓存只由 `hold`、打开/映射文件和执行路径保护；缓存删除前会再取一次进程快照。需要在进程间隙也保护一块缓存的长任务应使用 `aigit hold`。
- 可见进程之外有少量条目读不全时，普通清理继续使用可见部分，避免一个无关进程长期挡住全部缓存；`--now` 与 `prune` 仍拒绝不完整快照。
- 没退干净的进程会一直占着。量的时候有 9 个 26–30 小时前的测试进程没退，程序文件在 `aigit-test` 的构建目录里，按第 3 条那块 17.8 GB 一直算在用。`du` 里写出是哪些进程，人来处理。
- 一直有人回来用的目录（主检出、`aigit-test` 的构建目录）隔了 `idle` 也一样清，回来时头一次构建是冷的。
- WSL 的 guest 磁盘余量不等于宿主机余量；可用固定 `maxSize` 限制缓存总量，并启用 sparse VHD 让虚拟盘回收已释放块。
- 写入时间是量的时候记下的，动手前重取的是占位和进程表；量完到动手之间才开始、又在动手前结束的一次构建看不到，它的输出会被清掉（代价是下一次构建是冷的）。

宁可少清：清错的代价是一次构建白跑，agent 看到一个莫名其妙的失败；少清的代价是多占一阵，空间紧了还有第二道。

## 不做的

| 项 | 为什么 |
|---|---|
| 几个目录共用一份构建输出；给新目录拷一份现成的构建输出 | 构建输出里编进了所在目录的绝对路径。12-07 量过：第二个目录拿第一个目录的构建输出，cargo 认为什么都不用重编，编出来的程序找的还是第一个目录（`../cow/README.md`）。这次量跨目录只有 6% 相同。虚拟环境的启动脚本也写死路径 |
| 硬链接 | 一处原地改写，各处一起变 |
| 按目录名猜缓存（`node_modules`、`build`、`dist`） | 名字说明不了里面的东西能不能重新生成，猜错一次丢的是找不回来的文件。只认自己的标记和配置 |
| 照 git 把被忽略的都删 | 被忽略的里有 `.env`、本机的配置 |
| 自动删整个目录 | 宿主的会话可能还绑着它 |
| 替项目改构建参数 | 有用，是各个项目自己的事；报告里把大头指出来 |
| 把工作目录做成视图（`../cow/`，已冻结） | 省的是检出的文件，这里每个目录只有十几 MB；构建输出照样每个目录一份 |
| 清中心里旧版本的 git 对象 | 另一件事（`../../core/not-doing.md` 的“清理旧版本”）；这个仓库的对象只有 45 MB |
| 管工作目录外面的缓存（构建目录指到别处的） | 第一版只看工作目录和中心的数据目录（这台机器上外面的占一成）；以后可以加一项配置列出别的地方 |
