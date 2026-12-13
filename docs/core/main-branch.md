# `main` 分支和主干自动对齐

主干（`refs/aigit/main`）和 `main` 分支是同一样东西的两份：aigit 落地推进的是主干，用 git 的人和工具看到、提交、推送的是 `main` 分支。两边自动对齐，平时不用管哪一份。

一条总的规则：**git 做什么 aigit 不盯着；每条 aigit 命令开始时看一次两边对不对得上，对不上就对齐。** 命令进行中 git 又动了，留给下一条命令。

这一部分不在内核里（内核只移动主干，不知道有哪个分支）。它在命令行程序里（`mirror/` 负责分支对齐，`workdir/spread.rs` 负责把主干带进各工作目录），记号存在命令行自己的库 `.git/aigit/cli/state.db` 里。

## 谁动了，怎么办

aigit 记着上次对齐时 `main` 分支在哪个提交，所以看得出这之后是哪一边动了：

| 谁动了 | 怎么办 |
|---|---|
| 只有主干（有落地） | `main` 分支跟上主干。git 不让它前进时先不动，说明原因，下次再试 |
| 只有 `main` 分支往前走了（用 git 提交、`pull`、`merge`） | 主干直接到分支现在的位置 |
| `main` 分支被退回或改写（`reset`、`commit --amend`、`rebase`） | 主干只往前加、不跟着退：落到主干旧提交上的分支被带回主干，和主干分叉的按“两边都动了”处理，并在标准错误里提示一次 |
| 两边都动了，合得起来 | 主干上加一个合并提交把两边接起来，然后 `main` 分支跟上 |
| 两边都动了，有冲突 | 不自动处理，两边都不动。说明冲突在哪些文件，由人在检出 `main` 的目录里用 git 解决 |

这个位置按分支的名字分开记。把 `aigit.main` 改成另一个分支之后，给原来那个分支记的不算数：主干不动，新指定的分支按下面“没记过”的办法看。

没记过这个位置时（旧版本建的中心，或者刚把 `aigit.main` 改成另一个分支）：第一次按两边的历史判断。一边包含另一边，就是另一边该跟上；各有各的提交，按“两边都动了”处理。

一条命令先读记下的位置，再读主干，最后读分支，顺序不能换。记下的位置只在分支被带到主干之后才写，而 aigit 从不把分支往回带；先读记下的位置能保证并发带动分支时不会把后读到的分支误判成被退回而多报一次提示。

## git 这一边怎么进主干

打开中心的每条普通命令开始时做，排队的后台程序每处理完一批也做。

- **`main` 上多了提交**（提交、`pull`、`merge`）或**两边都有新提交**：走和内核 `op:"advance"` 同一份逻辑，且在 `branch.lock` 外执行与核对。手写 `Aigit-Change`、`Aigit-Version`、`Aigit-Revert`、`Aigit-Rollback`、`Aigit-Rollback-Upto` 说明行的提交一律拒收（`apart`，`landing_outside`）：落地只经队列。
- **`main` 被退回或改写**（`reset`、`commit --amend`、`rebase`）：不管主干这期间动没动，都按主干只往前加处理。分支落到主干的旧提交上，照常被带回主干；分支和主干分叉，照“两边都动了”调 `advance`（`merge: true`），合得上就在主干上加合并提交，合不上记成 `conflict`（记入 `cli/state.db` 的 `branch_note`），带落地说明行的照旧拒收（`landing_outside`）。发现分支相对上次对齐位置被挪到了非后代位置时，先在标准错误里提示一次再写 `branch_note`/`branch_seen`（中间死掉只会多说一遍，不会再也不说），见“退回主干”。
- **两边都有新提交**且无冲突：在主干上加一个合并提交（第一父提交是原来的主干，第二个是分支，说明是“aigit: 并入分支 main 上的提交”）；**有人把主干并进了分支**（如解冲突时 `git merge aigit/main`）时同样加合并提交保留第一父提交线。

主干只从读到的位置移动（“还是刚才那个提交才更新”），冲突重试上限与 `advance` 统一。

## 主干这一边怎么到 `main` 分支

排队的后台程序把队列处理完一批之后做一次，所以一口气落地很多个，分支只移动一次。别的普通命令开始时也看：队列里没有排着的条目、分支又落后，就由这条命令带（排队的后台程序死了、上次没带成，靠这个补上）；队列里有排着的条目时留给排队的后台程序。前台等待结果的 `land` 和 `revert` 落成后（未关 `aigit.follow` 时）会提前拉起后台程序并最多等 1.5 秒让 `main` 分支与主检出对齐（不把对齐放进前台，免得主检出里的慢钩子卡住后续落地）；超时仍未对齐时在输出里照实说明“主检出还在对齐”。

所有移动 `refs/heads/<main>` 的路径（`align`、工作目录 `finalize`/`abandon`、`post-commit` 与崩溃恢复）都走统一入口 `mirror::branch::advance`，在 `branch.lock` 内按期望旧值一次完成，返回值（`Advanced`/`AlreadyThere`/`Moved`/`Blocked`/`Busy`）在锁内定好，调用方不在锁外重读猜测：

- **没有目录检出 `main`**：只移动分支引用（`git update-ref --no-deref -m "aigit: …" <分支> <新> <旧>`）。有目录正在这个分支上做 `merge`、`rebase`、`cherry-pick`、`revert`、`sequencer`、`bisect` 时不动。`update-ref` 失败后重读引用分辨 `AlreadyThere`（静默收敛）、`Raced` 和 `LockBusy`（不解析英文报错文字，非英文 locale 下同样准确）。
- **有目录检出了 `main`**：先占那个目录的 `aigit-work.lock`，再拿 `branch.lock`，核对 `<gitdir>/HEAD` 仍指向这个分支且在旧提交，再检查被忽略文件并用 `git read-tree -m -u <旧> <新>` 更新索引与文件，随后**再核一次 `<gitdir>/HEAD`**，最后 `update-ref <分支> <新> <旧>`；第二次核对失败或 `update-ref` 竞态失败就用 `read-tree -m -u <新> <旧>` 退回文件（不再使用不带期望值的 `git merge --ff-only`）。两次核对之间若有人执行 `git switch`，剩余的竞态窗口与 git 自己的 `reset`/`merge` 相同。本地修改挡着时若是已接入主检出，放开 `branch.lock` 后走工作目录自动跟上主干（`catch_up`），不留虚假阻塞记号。
- **工作树存活统一判定（`worktree::locate`）**：根是目录且根下 `.git` 指回这个 gitdir 才算在。未锁定的 worktree 被直接删掉（`NotFound`）立即算 `Gone`（当作未检出）；`git worktree lock` 锁住、读不了（`EACCES`/`ENOTCONN`）或路径非 UTF-8 算 `Unreachable`，跳过并提示一句，不动分支也不关改动。
- **只往前带**：主干被人直接挪到了分支没有的位置（`git update-ref refs/aigit/main <提交>`），分支不跟着退，在 `status` 说明；要让分支过去，在检出它的目录里 `git reset --keep aigit/main`。
- **`branch_seen` 与断电恢复**：`branch_seen:<main>` 在移动引用后用普通 SQLite 写入（不比 git 引用更“牢”）。若断电丢了分支引用导致分支落在主干后面，主干不动，下一条命令按分支落后把它带回主干。
- **忙就留到下次**：自动路径（`Who::Follow`）遇 `branch.lock`、目录锁、ref 锁或 `index.lock` 忙时一律立刻返回 `Busy`，不空等也不写 `catch_up_error`，留给下一条命令或下一轮排队的后台程序。

## 锁顺序

全仓统一按以下顺序拿锁（`B`=阻塞、`T`=非阻塞、`E`=排他），绝不反向嵌套。内核和命令行各管各的锁：命令行不碰内核锁文件路径，内核不碰命令行锁也不启动外部程序。工作目录占位统一用 `<gitdir>/aigit-hold/<键>`（到期时间或 `pid:<进程号>`），不另设锁文件。

**内核里的锁**（仅 `aigit-core` 持有）：

| 路径 | 锁获取序列 |
|---|---|
| 队列写、`advance`、`close`、`pass` | `queue.lock(E,B)` → 内核 `state.db` 写 → 放 `queue.lock` → `refresh.lock(E,T)` → 内核 `state.db` 写 |
| 冲突重算与追平（`publish`/核对主干） | `refresh.lock(E,T)` → 内核 `state.db` 写 |
| 普通内核请求写（`publish` 等） | 内核 `state.db` 写（不拿 `queue.lock`） |

**命令行的锁**（仅 `crates/aigit` 持有）：

| 路径 | 锁获取序列与占位 |
|---|---|
| `queue run` 问检查 | `runner.lock(E,T)`（只在问 `pre-land`、重问和写回结论时持有，持有期间经 `AIGIT_LOCKS` 导出；拿不到就留给持有者，它放锁后复查）→ 经请求调内核。`session.prepare()` 时不拿，准备阶段的分支对齐叫 `followCommand` 也挡不住问检查 |
| `mirror::align`（未检出分支） | `branch.lock(E,T)` → `cli/state.db` 写（`take_in` 在 `branch.lock` 外发 `advance` 请求） |
| `mirror::align`（已检出分支） | `branch.lock(E,T)`（看）→ 放锁 → `aigit-work.lock(E,T)` → 查 `aigit-hold/*` 占位 → `branch::advance` 短持 `branch.lock(E,T)` → 放锁后 `catch_up` / `reached_main` |
| `queue run` 走访：分支对齐、`spread` 与 `followCommand` | 先放开 `runner.lock`，再 `spread.lock(E,T)`（走访权；拿不到就留给持有者，它放锁后复查）→ `mirror::align` → `aigit-work.lock(E,T)` → 查 `aigit-hold/*` 占位 → `branch.lock(E,T)`（仅主检出移动分支时）→ `cli/state.db` 写；调 `aigit.followCommand` 时叠持 `spread.lock` + 该目录 `aigit-work.lock`，不持 `runner.lock`（从命令准备阶段的 `align` 调入时也不持 `spread.lock`）。Git 维护在两把锁之外跑 |
| `sync` / `merge` / `publish` / `land` / `new` / `close` / `abandon` | `aigit-work.lock(E,B)` → `branch.lock(E,B)`（仅主检出移动分支或补齐 intake 时）→ 经请求调内核 / 写 `cli/state.db`；`land` 等落地前先写进程号占位 `aigit-hold/<前缀>-<pid>-<序号>` 再放开 `aigit-work.lock`，等完重新拿锁并核对 |
| `aigit hold` | 写/放占位时短持 `aigit-work.lock(E,B)`，不连中心；不带参数查看不拿锁 |
| `status` | 准备阶段按需对齐 `main` 分支（`mirror::align`，主检出存在中断写盘、`merging`/`following` 或损坏 `aigit-work.json` 时跳过）；`aigit-work.lock(E,B)`（不恢复中断写盘、不收尾 `merging`/`following`、不改名坏掉的 `aigit-work.json`，内存现算状态不写盘）→ 放锁 → 问 `status` 插件 |
| `main-hook`（`post-commit`） | `aigit-work.lock(E,T)`（不看 `aigit-hold/*` 占位）→ `branch.lock(E,T)` → 读状态并落盘 `mainhook.json` |
| `plugin run` 送事件 | `event.lock(S,T)`（新版之间共享、不进 `AIGIT_LOCKS`，仅与旧版 `plugin run` 和格式升级的 `event.lock(E,T)` 互斥；旧锁被排他占用或全部已登记订阅者都在忙时，在 `session.prepare()` 之前直接返回）→ 各订阅者独立 `event-locks/<编码>.event.lock(E,T)`（仅把该订阅者自己的锁经 `AIGIT_LOCKS` 导出给其回调，跨越该订阅者的 `on-event` 调用，放锁后复查）→ `cli/state.db` 条件写 |

**嵌套调用防自锁（`AIGIT_LOCKS`）。** 调任何外部程序（`pre-land`、`followCommand`、`on-event`、`status`）前，aigit 把调用方（及上游）正拿着的排他锁路径和进程号写进环境变量 `AIGIT_LOCKS`（JSON 数组 `[{"pid":…,"path":"…"}]`）。排队的后台程序调检查程序时不拿内核锁，但经 `AIGIT_LOCKS` 导出自己的 `runner.lock`：外部程序里再运行 `aigit` 时，只要碰到 `AIGIT_LOCKS` 中仍存活进程持有的同一把锁（包括等队列的 `queue wait`、等结果的 `land`/`revert` 撞上 `runner.lock`），立刻失败并报错误码 `nested`（写明锁名、路径与持有者 PID），不再等到超时；拿别的锁（如另一个工作目录）、带 `--no-wait` 的 `land`/`revert`、写 `verdict` 或只读命令照常运行。只导出真正拿着的锁：`followCommand` 被叫时 `runner.lock` 已经放开，不在其中，回调里等一条要检查的落地由另一个排队的后台程序去问，等得到结果；在它自己的目录里运行要拿目录锁的命令仍报 `nested`。脱离回调活在后台的程序应清掉 `AIGIT_LOCKS`。

主检出有未提交的修改挡住 `main` 跟上时属于正常状态，不是警报：状态记在 `cli/state.db` 的 `branch_note` 里，每个目录的 `aigit status` 正文给一行说明（`主检出 <目录> 有没提交的修改，main 落后主干 N 次落地；在那里运行 aigit sync 跟上`）。只有真的卡住（`conflict`/`unrelated`/`bad_ref`/`apart`、一次 `sync` 或自动追平失败、`catch_up_error`、或落后满一天）才进 `警报：` 段（`alarm: true`）。mirror 状态只在一处格式化（`mirror_line`），每条命令（含 `status`/`sync`/`publish`/`land`）只输出一次，`sync`/`publish` 不出空的 `警报：` 块。

## 冲突

两边都有新提交、又改了同一处：主干和分支都不动，aigit 的落地照常进行。冲突状态和冲突文件列表记在 `cli/state.db` 的 `branch_note` 里，`status` 一直显示到解决。解决的办法：在检出 `main` 的目录里运行 `git merge aigit/main`，解决后提交。下一条 aigit 命令看到分支里已经有主干的全部内容，两边就对齐了。

两边的历史没有共同的提交时也一样：不动，说明。这种情况要人决定留哪一边。

## 在 `main` 分支上提交

`main` 分支上用 git 做的提交不绕过主干：提交一完成，就拿它和主干比一次。

- **怎么接上。** `aigit init` 在仓库共用的 git hooks 目录（`<git-common-dir>/hooks`）里装主检出钩子（`post-commit`），所有工作目录共用这一份；对已经建好的中心再跑 `aigit init` 会补装并补写 `aigit.mainHookChained`，装过的不重复装。钩子调用 `aigit main-hook`，先看当前在不在 `aigit.main` 指的那个分支上，不在就什么都不做。仓库原来有 `post-commit` 钩子的，改名保留为同目录下的 `post-commit.aigit-orig`（已存在则依次加数字后缀），先照常运行原来的，再做这一步；是否串联原钩子记在本地 git 配置 `aigit.mainHookChained` 里。设了 `core.hooksPath` 的仓库（钩子目录在别处，可能跟着仓库内容走，或者管着别的仓库）不装，`aigit init` 和 `status` 均说明原因。关掉见“开关和报告”。
- **合得上：接到主干后面。** 主干在上次对齐之后且在这个提交的父提交之后又往前走了：按 `FollowSteps` 依次跨过本目录错过的自身落地再到主干，把提交链做三方合并做成新提交（父提交是目标，作者、提交者、时间含时区和说明照旧）；提交链首步按文件分基线——本次提交没碰过的文件以提交树为准（取主干内容，不把未提交的自身落地误判成撤回），碰过的文件用内核按目录带着的那一版算出的有效基线，后面几步照旧对父提交和目标树做三方合并；先把目录、起点、目标、暂存区条目和要移动的引用写入 `mainhook.json`，移动分支前再记下确切的目标提交，再更新工作树、索引和分支。中断后按 `workdir.md` “并入主干”的三种办法恢复：分支已到目标（或从它往前接着提交）只做收尾再删记录；确实没动成（没记下目标，或分支回到了原处）才在该目录回退这一步写的且之后没人动过的文件与暂存区条目，删记录后由下一条命令照常对齐；证据不够就保留现场和记录、说明卡在哪。于是 `main` 分支只比主干多这一个提交，主干直接走到它（“git 这一边怎么进主干”的第一种），两边不分叉，也不多出合并提交。效果和 `git pull --rebase` 一样：提交的号会变，git 打印的是原来的号。主干自上次对齐后没动过时（包括 `commit --amend` 和 `reset` 后提交）钩子不动这个提交，留给下一条 aigit 命令对齐。
- **和主干冲突：不动，告诉提交的人。** 这个提交和主干改了同一处：钩子不动这个提交，在提交人的终端里说哪些文件和主干冲突，请运行 `git merge aigit/main` 解决后提交。这期间按“冲突”一节办：主干不收它，`main` 分支停在这个提交上，别人的落地照常进行；他解完提交之后，下一条 aigit 命令按“有人把主干并进了分支”收进主干。aigit 不替他撤销提交。
- **被没提交的修改挡住：不算冲突。** 主干改到的文件，正是这个目录里没提交、正在改的文件，或有未跟踪文件、被 git 忽略的文件挡在主干新增文件的位置上：文件没法更新（也不盖掉被忽略的文件），钩子不动这个提交。它照“两边都动了”进主干（合得起来就加一个合并提交）；这个目录的文件等那些修改提交了再跟上，`status` 里说明，和现在一样。
- **不做的时候。** 提交要签名的仓库（`commit.gpgsign`）或这个提交本身带签名头（如 `git commit -S`）：重做一遍就没有签名了，不动。合并提交或根提交（不是恰好一个父提交）、正在 `rebase`、`cherry-pick`、`merge`、`revert`、`sequencer`、`bisect`（或并入主干做到一半）的时候不动（注：单提交 `cherry-pick` 冲突后解决再提交时，git 会在调用 `post-commit` 前清掉 `CHERRY_PICK_HEAD`，此时已与普通提交无异）。aigit 自己启动的 git 叫起它时（带着 `AIGIT_NESTED`）不动（见 `workdir.md` 里“在 git 的 hook 里运行 aigit”）。`branch.lock` 或目录锁被别处占着时照现有规则跳过，留给下一条命令。钩子出错只在标准错误里说一句，不让 `git commit` 失败。
- **管不到的。** 不是在本机提交的、`git pull` 拉进来的提交不经过这个钩子，照“谁动了，怎么办”处理。
- **不走队列。** 这样进主干的提交和以前一样，不问落地前的检查程序，不记成落地。要让它们也过检查程序，见 `not-doing.md`。
- **为什么不在提交前做。** 提交前的钩子（`pre-commit`）里不能把主干并进来：git 开始提交时就定了父提交，钩子里 HEAD 一变，这次提交就失败（`cannot lock ref 'HEAD': is at … but expected …`，实测）。提交之后再改接，三种情况（主干改的是别的文件、同一处冲突、挡着没提交的修改）都实测过。

## 开关和报告

- `git config aigit.follow false`：落地不再带动 `main` 分支，检出它的目录不会自己变，别的工作目录也不会（见 `workdir.md` 的“工作目录跟上主干”）；要跟上时在那里跑 `aigit sync`。git 这一边进主干不受这个开关影响。
- `git config aigit.mainHook false`：`main` 分支上的主检出钩子（`post-commit`）不再做事（钩子还在），提交照“谁动了，怎么办”处理。
- 对齐是每条普通命令开始时做的，只看不改的普通命令（`status`、`ls`、`show`）也做（`aigit request` 原样转发，发请求前不顺手对齐；在主检出里运行 `aigit abandon` 时同样跳过对齐，避免顺手把未收编的普通提交收进主干）。所以这些命令也可能移动主干、移动 `main` 分支、更新检出它的目录里的文件；其中 `status` 遇到主检出存在中断写盘、`merging`/`following` 或损坏的 `aigit-work.json` 时跳过主检出对齐，不恢复、不收尾、不改名状态文件。
- 对齐这一步出了错（比如引用被别的程序锁着）：命令在标准错误里说一句，然后按主干现在的样子接着做，不因此失败。
- `status`、`sync`、`merge`、`publish`、`land`、`revert`（等待结果时）以及经 `aigit request` 发的 `{"protocol":2,"op":"main"}`（命令行层补上）的 JSON 输出里有一项 `mirror`：`branch`（分支名）、`at`（分支在哪个提交）、`follow`（开关）、`state`、`reason`（结构化原因码，如被拒收时的 `landing_outside`）、`alarm`（是否真正卡住报警）、`behind_count`（落后主干几次落地）、`dir`（检出目录，受阻时给出）、`dirty`/`failed`、`paths`（冲突或被忽略的文件）、`why`（原因）、`since`（起始时间戳）。

| `state` | 意思 |
|---|---|
| `level` | 两边对齐 |
| `behind` | 主干有新内容，分支还没跟上（尚未记录阻塞） |
| `blocked` | 分支因未提交修改（`dirty: true`，正常状态 `alarm: false`，满一天才报警）、被忽略文件、进行中 git 操作或追平失败（`failed: true`, `alarm: true`）暂时没跟上 |
| `apart` | 分支有主干没有的提交：还没有命令处理过，主干被人挪到了别处，或分支提交含非法 `Aigit-*` trailer 被拒收 |
| `conflict` | 两边都有新提交，有冲突，见 `paths` |
| `unrelated` | 两边的历史没有共同的提交 |
| `none` | 没有这个分支 |
| `bad_ref` | 这个分支是指向别的引用的符号引用。aigit 不动它（动它就是动它指着的那个分支），两边不对齐；每条命令在标准错误里说一句，`why` 里是原因 |

## 用的人要知道的

- **在 `main` 上用 git 提交的内容直接进主干，不问检查程序。** 检查程序只管 aigit 的落地。要让进主干的内容都过检查程序，就不在 `main` 上直接提交（在工作目录里改、走 `land`），或者在 git 那边拦（git 的 `pre-commit`、托管平台的分支保护）。本机在 `main` 上的提交会先被接到主干后面，见“在 `main` 分支上提交”。
- **主干不再是一次落地一个提交的一条直线。** `main` 上用 git 做的提交、把两边接起来的合并提交以及多机共有主干并进来的侧边分支都在主干历史里。主干往前走指“到了任意后代”（不要求留在旧的第一父提交线上）；落地记录认主干历史里所有够得着的落地提交（第一父提交线仍用来定按批先后）。
- **检出 `main` 的目录和没有命令在用的工作目录，文件会在别处落地之后自己更新**（那里自己的修改不动；主干改到了那里也改了的文件时，整个目录不动）。agent 两条命令之间读到的文件可能已经是并入之后的。不想这样就关掉 `aigit.follow`。
- **被 git 忽略的文件不会被盖掉。** 落地的内容在某个位置新增了文件，而某个目录里那个位置上有个被忽略的文件（比如本机的配置）：那个目录不更新，`sync` 和 `status` 里说明是哪个文件。git 自己遇到这种情况是直接盖掉。
- **那个目录里的 git hook 照常被叫到。** 带动分支调用 `git read-tree -m -u` 与 `git update-ref`，因此 git 会叫 `reference-transaction`（不会叫 `post-merge`，也不启动 `gc --auto`）。叫起它的是排队的后台程序：放开了队列的锁才去带分支，所以慢钩子不耽误后面的落地；钩子跑完后排队的后台程序再看一次主干并补带到最新提交。git 钩子里不能直接运行 aigit，见 `workdir.md`。aigit 检查程序里运行 `aigit land` 的规则见 `merge.md` 的“落地前看结论与排队的后台程序”。
- **在 `main` 上 `reset`、`commit --amend`、`rebase` 不会带着主干退回。** 退回的分支会被带回主干，改写分叉的照“两边都动了”合并或报冲突；要撤回或退回到某个提交见“退回主干”。
- **推到托管平台**就是把 `aigit.main` 指定的那个分支推上去（默认是 `git push origin main`）；`git pull` 拉下来的提交和本地提交一样进主干。两边没对齐时（`aigit status` 会说），先解决再推。
- **命令的回答没人读**（比如管道那头早早关了）：命令照样做完，该叫起的排队的后台程序照样叫起。
- **把 `aigit.main` 改成另一个分支**：主干不动。新指定的分支落后于主干就被带上来；它有主干没有的提交，这些提交按“git 这一边动了”进主干。原来那个分支从此是个普通分支，aigit 不再管它。

## 退回主干

主干只往前加，内核不改写主干的历史。要撤回一次落地用 `aigit revert <落地提交>`，要让主干回到某个提交的内容用 `aigit revert --to <提交>`（见 `merge.md` 的“撤回一次落地”“退回到某个提交”）。它们都在主干上加一个撤回提交，历史不改；被撤回的落地记成已撤回，各目录下次并主干时，被退掉的内容跟着从它们的文件里去掉。

在 `main` 分支上用 git 做 `reset`、`commit --amend`、`rebase` 时，主干不跟着退回或改写：落到主干旧提交上的分支会被带回主干，和主干分叉的照“两边都动了”并成合并提交或记成 `conflict`（带落地说明行的拒收为 `landing_outside`）。下一条普通 aigit 命令对齐发现分支相对上次对齐位置被挪到了非后代位置时，在标准错误里说一次，每次挪动只说一次；排队的后台程序不处理这种情形，留给下一条命令说：

```text
aigit: main 分支被退回或改写过（<旧 12 位> → <新 12 位>）。主干只往前加，不跟着退；要撤回落地用 aigit revert <落地提交>，要回到某个提交用 aigit revert --to <提交>。
```

## 为什么是两份

为什么不直接把 `main` 分支当主干：最早就是那样做的。git 不会更新被检出的分支对应的文件：分支在检出它的目录底下被移动之后，那里的 `git status` 把落地的内容显示成反方向的已暂存修改，提交一次就把落地的内容撤掉了（实测）。为了不出这种事，排队的后台程序每次推进主干前要先把那个目录从分支上取下来，推进后再把新内容并进它的文件、挂回分支。这一套有约 390 行代码、2 条已知的空当，每次落地多起 7 个 git，排队的后台程序还要在落地的半路上改别人目录里的文件和 HEAD。

为什么不让 `main` 分支归检出它的目录自己管（上一版的做法：在那里跑 `aigit sync` 才跟上）：用 git 的人和工具看到的 `main` 落后于主干，`git push`、`git clone` 拿到的不是落地后的内容；在 `main` 上的提交还要另走一次 `land`。

现在的做法：主干是自己的引用，推进主干时只动它，不等任何目录。带动 `main` 分支放在落地之后，在 `branch.lock` 内经 `read-tree -m -u`、双核 `<gitdir>/HEAD` 与带期望旧值的 `update-ref` 推进（竞态时退回），带不成也不影响落地。

## 把用 git 做的提交并进主干：`advance`

`main` 分支上的提交由对齐带进主干（上面）。别处用 git 做的提交用请求 `{"op":"advance","commit":<提交>,…}`，不再各自 `git merge-tree`、`git update-ref`：

| 字段 | 意思 |
|---|---|
| `commit` | 要并进来的提交，要已经在这个仓库里 |
| `expect.main` | 可选（放在 `expect` 对象里）。调用方看到的主干；若中心的主干已经不在它后面或提交不存在，报 `changed`（`data.main` 为当前主干），什么也不动 |
| `merge` | 可选，默认 `false`。主干不是 `commit` 的第一父提交时，`true` 做一个合并提交（第一个父提交是主干，按合并只有一条规则合），`false` 报 `not_fast_forward`。冲突报 `conflict`（`data.paths`），没有共同历史报 `unrelated`；与 `shared: true` 互斥（报 `usage`） |
| `shared` | 可选，默认 `false`。共有主干推进：先在本机核对本次新增的提交、树和文件对象，缺对象报 `git` 并保留原主干；不拒收带落地说明行的提交；`commit` 只要是当前主干的后代就直接前进到它，不要求主干在第一父提交线上、不做合并提交（非后代报 `not_fast_forward`）；与 `merge: true` 互斥 |
| `message`、`who` | 可选。合并提交的说明和作者（三段名字对象），不写用“并入 <提交>”和本机身份 |

未带 `shared: true` 时，新来的提交里只要带落地说明行（`Aigit-Change`、`Aigit-Version`、`Aigit-Revert`、`Aigit-Rollback`、`Aigit-Rollback-Upto`）一律报 `landing_outside`（`data.commits`）：单机外来提交仍须经队列落地（`main` 分支对齐那一步不带 `shared`）。写了上述表外或已去掉的参数报 `usage`。

回答：`main`（现在的主干）、`from`（并之前的）、`advanced`（动没动）、`merged`（做没做合并提交）。主干已经包含 `commit` 什么也不做，`advanced` 是 `false`（仍会看一遍队列）。主干只从读到的那个提交移走，中间被别人动了就重读重做，几次都不成报 `main_moved`；前进后同锁看一遍队列，回答的 `main` 可能越过 `commit`。事件照常是 `main_advanced`，回答交出去之前事件已落盘。不要直接 `git update-ref refs/aigit/main`。

`shared: true` 给出完整提交号且中心水位已跟上时，在队列锁外枚举该区间的本地对象。进锁后重新核对主干和目标。主干已动就按新的两端判断；按引用名请求时在锁内解析。500 个新提交依次修改 2,000 文件宽的树，WSL release 五轮交替测量，`queue.lock` 持有时间中位数为 24.23 ms，纯 git 为 28.52 ms。
