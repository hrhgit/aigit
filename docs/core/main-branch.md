# `main` 分支和主干自动对齐

主干（`refs/aigit/main`）和 `main` 分支是同一样东西的两份：aigit 落地推进的是主干，用 git 的人和工具看到、提交、推送的是 `main` 分支。两边自动对齐，平时不用管哪一份。

一条总的规则：**git 做什么 aigit 不盯着；每条 aigit 命令开始时看一次两边对不对得上，对不上就对齐。** 命令进行中 git 又动了，留给下一条命令。

这一部分不在内核里（内核只移动主干，不知道有哪个分支）。它在命令行程序里（`mirror/` 负责分支对齐，`workdir/spread.rs` 负责把主干带进各工作目录），内核只多了一处：队列处理完一批之后叫一下外面。

## 谁动了，怎么办

aigit 记着上次对齐时 `main` 分支在哪个提交，所以看得出这之后是哪一边动了：

| 谁动了 | 怎么办 |
|---|---|
| 只有主干（有落地） | `main` 分支跟上主干。git 不让它前进时先不动，说明原因，下次再试 |
| 只有 `main` 分支（用 git 提交、`pull`、`reset`、改写） | 主干直接到分支现在的位置 |
| 两边都动了，合得起来 | 主干上加一个合并提交把两边接起来，然后 `main` 分支跟上 |
| 两边都动了，有冲突 | 不自动处理，两边都不动。说明冲突在哪些文件，由人在检出 `main` 的目录里用 git 解决 |

这个位置按分支的名字分开记。把 `aigit.main` 改成另一个分支之后，给原来那个分支记的不算数：主干不动，新指定的分支按下面“没记过”的办法看。

没记过这个位置时（旧版本建的中心，或者刚把 `aigit.main` 改成另一个分支）：第一次按两边的历史判断。一边包含另一边，就是另一边该跟上；各有各的提交，按“两边都动了”处理。

一条命令先读记下的位置，再读主干，最后读分支，顺序不能换。记下的位置只在分支被带到主干之后才写，而 aigit 从不把分支往回带；所以后读到的分支要是不在记下的那个位置上、也不在它之后，就一定是 git 挪的。反过来先读分支：另一条命令这时正好把分支带到了新主干并记了下来，先读到的旧分支就会被当成“有人用 git 把分支退回去了”，主干跟着退，刚落地的内容被撤掉。这个毛病在最初的实现里有，git 库关掉时（每次读要起一个 git，空当有几毫秒）测试里十几轮能撞上一次。

## git 这一边怎么进主干

打开中心的每条命令开始时做，处理程序每处理完一批也做。

- **`main` 上多了提交**（提交、`pull`、`merge`）或**两边都有新提交**：走和内核 `op:"advance"`（`landings: false`）同一份逻辑，且在 `branch.lock` 外执行与核对。手写 `Aigit-Change`、`Aigit-Version`、`Aigit-Revert`、`Aigit-Rollback`、`Aigit-Rollback-Upto` 说明行的提交拒收（`apart`，`landing_outside`）：落地只经队列。
- **`main` 被退回或改写**（`reset`、`commit --amend`、`rebase`），主干这期间没有落地：主干也到那里。内核按“主干被改写”处理（见 `merge.md` 的“排队和落地”），不在新主干上的落地不再算落地。要退回主干不要这样做，用 `aigit revert --to`，见下面的“退回主干”。
- **两边都有新提交**且无冲突：在主干上加一个合并提交（第一父提交是原来的主干，第二个是分支，说明是“aigit: 并入分支 main 上的提交”）；**有人把主干并进了分支**（如解冲突时 `git merge aigit/main`）时同样加合并提交保留第一父提交线。

主干只从读到的位置移动（“还是刚才那个提交才更新”），冲突重试上限与 `advance` 统一。

## 主干这一边怎么到 `main` 分支

处理程序把队列处理完一批之后做一次，所以一口气落地很多个，分支只移动一次。别的命令开始时也看：队列里没有请求在等、分支又落后，就由这条命令带（处理程序死了、上次没带成，靠这个补上）；队列里有请求在等时留给处理程序。

所有移动 `refs/heads/<main>` 的路径（`align`、工作目录 `finalize`/`abandon`、`post-commit` 与崩溃恢复）都走统一入口 `mirror::branch::advance`，在 `branch.lock` 内按期望旧值一次完成，返回值（`Advanced`/`AlreadyThere`/`Moved`/`Blocked`/`Busy`）在锁内定好，调用方不在锁外重读猜测：

- **没有目录检出 `main`**：只移动分支引用（`git update-ref --no-deref -m "aigit: …" <分支> <新> <旧>`）。有目录正在这个分支上做 `merge`、`rebase`、`cherry-pick`、`revert`、`sequencer`、`bisect` 时不动。`update-ref` 失败后重读引用分辨 `AlreadyThere`（静默收敛）、`Raced` 和 `LockBusy`（不解析英文报错文字，非英文 locale 下同样准确）。
- **有目录检出了 `main`**：先占那个目录的 `aigit-work.lock`，再拿 `branch.lock`，核对 `<gitdir>/HEAD` 仍指向这个分支且在旧提交，再检查被忽略文件并用 `git read-tree -m -u <旧> <新>` 更新索引与文件，随后**再核一次 `<gitdir>/HEAD`**，最后 `update-ref <分支> <新> <旧>`；第二次核对失败或 `update-ref` 竞态失败就用 `read-tree -m -u <新> <旧>` 退回文件（不再使用不带期望值的 `git merge --ff-only`）。两次核对之间若有人执行 `git switch`，剩余的竞态窗口与 git 自己的 `reset`/`merge` 相同。本地修改挡着时若是已接入主检出，放开 `branch.lock` 后走工作目录自动跟上主干（`catch_up`），不发虚假 `branch_apart`。
- **工作树存活统一判定（`worktree::locate`）**：根是目录且根下 `.git` 指回这个 gitdir 才算在。未锁定的 worktree 被直接删掉（`NotFound`）立即算 `Gone`（当作未检出）；`git worktree lock` 锁住或读不了（`EACCES`/`ENOTCONN`）算 `Unreachable`，跳过并提示一句，不动分支也不关改动。
- **只往前带**：主干被人直接挪到了分支没有的位置（`git update-ref refs/aigit/main <提交>`），分支不跟着退，在 `status` 说明；要让分支过去，在检出它的目录里 `git reset --keep aigit/main`。
- **`branch_seen` 与断电恢复**：`branch_seen:<main>` 在移动引用后用普通 SQLite 写入（不比 git 引用更“牢”）。若断电丢了分支引用导致分支落在 `branch_seen` 之后，先看该分支 reflog 的最后一条：是 aigit 写的（`-m "aigit: …"`）就重新推进，不把主干退回；不是（或关了 `core.logAllRefUpdates` 没有 reflog）才算人退回。
- **忙就留到下次**：自动路径（`Who::Follow`）遇 `branch.lock`、目录锁、ref 锁或 `index.lock` 忙时一律立刻返回 `Busy`，不空等也不写 `catch_up_error`，留给下一条命令或下一轮处理程序。

## 锁顺序

全仓统一按以下顺序拿锁（`B`=阻塞、`T`=非阻塞、`S`=共享、`E`=排他），绝不反向嵌套；工作目录占位统一用 `<gitdir>/aigit-hold/<键>`（到期时间或 `pid:<进程号>`），不另设锁文件：

| 路径 | 锁获取序列与占位 |
|---|---|
| `queue run` 批落地 | `runner.lock(S,B)` → `queue.lock(T)`（调 `pre-land` 时仍持）→ `SQLite write` → 放 `queue.lock` → `refresh.lock(T)` / `dropped.lock(B)` → `SQLite write` |
| `op:"advance"`（`rewind: true`） | `queue.lock(B)` → `branch.lock(B)` → `SQLite write` → 放两把锁 → `refresh.lock(T)` / `dropped.lock(B)` → `SQLite write` |
| `mirror::align`（未检出分支） | `branch.lock(T)` → `SQLite write`（`take_in` 在 `branch.lock` 外调 `advance` / `reconcile`） |
| `mirror::align`（已检出分支） | `branch.lock(T)`（看）→ 放锁 → `aigit-work.lock(T)` → 查 `aigit-hold/*` 占位 → `branch::advance` 短持 `branch.lock(T)` → 放锁后 `catch_up` / `reached_main` |
| `spread` 与 `followCommand` | `runner.lock(S,B)` → `spread.lock(B)` → `aigit-work.lock(T)` → 查 `aigit-hold/*` 占位 → `branch.lock(T)`（仅主检出移动分支时）→ `SQLite write`；调 `aigit.followCommand` 时叠持 `runner.lock(S)` + `spread.lock(E)` + 该目录 `aigit-work.lock(E)`（从 `align` 调入时不持 `spread.lock`） |
| `sync` / `merge` / `publish` / `land` / `new` / `close` / `abandon` | `aigit-work.lock(B)` → `branch.lock(B)`（仅主检出移动分支或补齐 intake 时）→ `SQLite write`；`land`（换版与等落地）和 `new`/`close`/`abandon`（问 `stage: "cancel"` 前）先写进程号占位 `aigit-hold/<前缀>-<pid>-<序号>` 再放开 `aigit-work.lock`，问完重新拿锁并核对 |
| `aigit hold` | 写/放占位时短持 `aigit-work.lock(B)`，不连中心；不带参数查看不拿锁 |
| `status` | `aigit-work.lock(B)`（读状态、核对主干，不写本地文件）→ 放锁 → 问 `status` 插件 |
| `main-hook`（`post-commit`） | `aigit-work.lock(T)`（不看 `aigit-hold/*` 占位）→ `branch.lock(T)` → 读库并落盘 `mainhook.json` |
| `reconcile_for_write` 补清丢弃 | `dropped.lock(B)` → `SQLite write` |
| `plugin run` 送事件 | `event.lock(T)`（跨越整个 `on-event` 调用）→ `SQLite write` |

**嵌套调用防自锁（`AIGIT_LOCKS`）。** 调任何外部程序（`pre-land` 含 `stage: "cancel"`、`followCommand`、`on-event`、`status`）前，aigit 把调用方（及上游）正拿着的排他锁路径和进程号写进环境变量 `AIGIT_LOCKS`（JSON 数组 `[{"pid":…,"path":"…"}]`）。外部程序里再运行 `aigit` 时，只要碰到 `AIGIT_LOCKS` 中仍存活进程持有的同一把锁（包括等队列的 `queue wait`、等结果的 `land`/`revert` 撞上 `queue.lock`），立刻失败并报错误码 `nested`（写明锁名、路径与持有者 PID），不再等到超时；拿别的锁（如另一个工作目录）或不拿锁的命令照常运行。脱离回调活在后台的程序应清掉 `AIGIT_LOCKS`。

主检出有未提交的修改挡住 `main` 跟上时属于正常状态，不是警报：每个目录的 `aigit status` 正文给一行说明（`主检出 <目录> 有没提交的修改，main 落后主干 N 次落地；在那里运行 aigit sync 跟上`），同一提交上仍按去重记一次 `branch_apart` 事件。只有真的卡住（`conflict`/`unrelated`/`bad_ref`/`apart`、一次 `sync` 或自动追平失败、`catch_up_error`、或落后满一天）才进 `警报：` 段（`alarm: true`）。mirror 状态只在一处格式化（`mirror_line`），每条命令（含 `status`/`sync`/`publish`/`land`）只输出一次，`sync`/`publish` 不出空的 `警报：` 块。

## 冲突

两边都有新提交、又改了同一处：主干和分支都不动，aigit 的落地照常进行。同一处冲突只通知一次（事件 `branch_apart`，带着冲突的文件），`status` 一直显示到解决。解决的办法：在检出 `main` 的目录里运行 `git merge aigit/main`，解决后提交。下一条 aigit 命令看到分支里已经有主干的全部内容，两边就对齐了。

两边的历史没有共同的提交时也一样：不动，说明。这种情况要人决定留哪一边。

## 在 `main` 分支上提交

`main` 分支上用 git 做的提交不绕过主干：提交一完成，就拿它和主干比一次。

- **怎么接上。** `aigit init` 在仓库共用的 git hooks 目录（`<git-common-dir>/hooks`）里装主检出钩子（`post-commit` 与 `reference-transaction`，见“退回主干”），所有工作目录共用这一份；对已经建好的中心再跑 `aigit init` 会补装并补写 `aigit.mainHookChained`，装过的不重复装。钩子调用 `aigit main-hook`，先看当前在不在 `aigit.main` 指的那个分支上，不在就什么都不做。仓库原来有钩子的，改名保留为同目录下的 `<名>.aigit-orig`（已存在则依次加数字后缀），先照常运行原来的，再做这一步；是否串联原钩子记在本地 git 配置 `aigit.mainHookChained` 里，内核据此决定写 `refs/aigit/*` 时要不要跳过 `reference-transaction`，不再扫描钩子脚本正文（未补写配置的老安装暂按旧规则兼容，集中在 `compat.rs`）。设了 `core.hooksPath` 的仓库（钩子目录在别处，可能跟着仓库内容走，或者管着别的仓库）不装，`aigit init` 和 `status` 均列全两个钩子并说明原因。关掉见“开关和报告”。
- **合得上：接到主干后面。** 主干在上次对齐之后且在这个提交的父提交之后又往前走了：把这个提交按它原来的父提交和主干做三方合并，得到的内容做成一个新提交，父提交是主干，作者、提交者、时间（含时区）和说明照旧；再把这个目录的索引和文件从原来的提交更新到新提交（没提交的修改，包括已暂存和未暂存的，原样留着），将崩溃恢复日志 `mainhook.json` 落盘（fsync）后，再把分支移过去（带着原来的位置，这中间被人动过就不移并把索引和文件退回原提交）。崩溃恢复时除核对分支仍在原提交外，还会核对工作树和索引仍与重放结果一致；对不上（如用户已 `git reset --hard HEAD`）就不动分支、报警告并清掉恢复日志。于是 `main` 分支只比主干多这一个提交，主干直接走到它（“git 这一边怎么进主干”的第一种），两边不分叉，也不多出合并提交。效果和 `git pull --rebase` 一样：提交的号会变，git 打印的是原来的号。主干自上次对齐后没动过时（包括 `commit --amend` 和 `reset` 后提交）什么都不做。
- **和主干冲突：不动，告诉提交的人。** 这个提交和主干改了同一处：钩子不动这个提交，在提交人的终端里说哪些文件和主干冲突，请运行 `git merge aigit/main` 解决后提交。这期间按“冲突”一节办：主干不收它，`main` 分支停在这个提交上，别人的落地照常进行；他解完提交之后，下一条 aigit 命令按“有人把主干并进了分支”收进主干。aigit 不替他撤销提交。
- **被没提交的修改挡住：不算冲突。** 主干改到的文件，正是这个目录里没提交、正在改的文件，或有未跟踪文件、被 git 忽略的文件挡在主干新增文件的位置上：文件没法更新（也不盖掉被忽略的文件），钩子不动这个提交。它照“两边都动了”进主干（合得起来就加一个合并提交）；这个目录的文件等那些修改提交了再跟上，`status` 里说明，和现在一样。
- **不做的时候。** 提交要签名的仓库（`commit.gpgsign`）或这个提交本身带签名头（如 `git commit -S`）：重做一遍就没有签名了，不动。合并提交或根提交（不是恰好一个父提交）、正在 `rebase`、`cherry-pick`、`merge`、`revert`、`sequencer`、`bisect`（或并入主干做到一半）的时候不动（注：单提交 `cherry-pick` 冲突后解决再提交时，git 会在调用 `post-commit` 前清掉 `CHERRY_PICK_HEAD`，此时已与普通提交无异）。aigit 自己启动的 git 叫起它时（带着 `AIGIT_NESTED`）不动（见 `workdir.md` 里“在 git 的 hook 里运行 aigit”）。`branch.lock` 或目录锁被别处占着时照现有规则跳过，留给下一条命令。钩子出错只在标准错误里说一句，不让 `git commit` 失败。
- **管不到的。** 不是在本机提交的、`git pull` 拉进来的提交不经过这个钩子，照“谁动了，怎么办”处理。
- **不走队列。** 这样进主干的提交和以前一样，不问落地前的 hook，不记成落地。要让它们也过 hook，见 `not-doing.md`。
- **为什么不在提交前做。** 提交前的钩子（`pre-commit`）里不能把主干并进来：git 开始提交时就定了父提交，钩子里 HEAD 一变，这次提交就失败（`cannot lock ref 'HEAD': is at … but expected …`，实测）。提交之后再改接，三种情况（主干改的是别的文件、同一处冲突、挡着没提交的修改）都实测过。

## 开关和报告

- `git config aigit.follow false`：落地不再带动 `main` 分支，检出它的目录不会自己变，别的工作目录也不会（见 `workdir.md` 的“工作目录跟上主干”）；要跟上时在那里跑 `aigit sync`。git 这一边进主干不受这个开关影响。
- `git config aigit.mainHook false`：`main` 分支上的主检出钩子（`post-commit`、`reference-transaction`）不再做事（钩子还在），提交照“谁动了，怎么办”处理。
- 对齐是每条命令开始时做的，只看不改的命令（`status`、`ls`、`show`）也做。所以这些命令也可能移动主干、移动 `main` 分支、更新检出它的目录里的文件。
- 对齐这一步出了错（比如引用被别的程序锁着）：命令在标准错误里说一句，然后按主干现在的样子接着做，不因此失败。
- `status`、`sync`、`merge`、`publish`、`land` 以及 `{"op":"main"}` 的 JSON 输出里有一项 `mirror`：`branch`（分支名）、`at`（分支在哪个提交）、`follow`（开关）、`state`、`reason`（结构化原因码，如被拒收时的 `landing_outside`）、`alarm`（是否真正卡住报警）、`behind_count`（落后主干几次落地）、`dir`（检出目录，受阻时给出）、`dirty`/`failed`、`paths`（冲突或被忽略的文件）、`why`（原因）、`since`（起始时间戳）。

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

- **在 `main` 上用 git 提交的内容直接进主干，不问 hook。** hook 只管 aigit 的落地。要让进主干的内容都过 hook，就不在 `main` 上直接提交（在工作目录里改、走 `land`），或者在 git 那边拦（git 的 `pre-commit`、托管平台的分支保护）。本机在 `main` 上的提交会先被接到主干后面，见“在 `main` 分支上提交”。
- **主干不再是一次落地一个提交的一条直线。** `main` 上用 git 做的提交、把两边接起来的合并提交也在主干上。落地记录仍然只认第一父提交这条线上的 aigit 落地提交。
- **检出 `main` 的目录和没有命令在用的工作目录，文件会在别处落地之后自己更新**（那里自己的修改不动；主干改到了那里也改了的文件时，整个目录不动）。agent 两条命令之间读到的文件可能已经是并入之后的。不想这样就关掉 `aigit.follow`。
- **被 git 忽略的文件不会被盖掉。** 落地的内容在某个位置新增了文件，而某个目录里那个位置上有个被忽略的文件（比如本机的配置）：那个目录不更新，`sync` 和 `status` 里说明是哪个文件。git 自己遇到这种情况是直接盖掉。
- **那个目录里的 git hook 照常被叫到。** 带动分支调用 `git read-tree -m -u` 与 `git update-ref`，因此 git 会叫 `reference-transaction`（不会叫 `post-merge`，也不启动 `gc --auto`）。叫起它的是处理队列的那个程序：放开了队列的锁才去带分支，所以慢钩子不耽误后面的落地；钩子跑完后处理程序再看一次主干并补带到最新提交。hook 里不能直接运行 aigit，见 `workdir.md`。aigit 自己的 `pre-land` hook 里运行 `aigit land` 的规则见 `merge.md` 的“落地前问 hook”。
- **在 `main` 上 `commit --amend`、`reset`、`rebase` 会改写主干**（主干这期间没有落地时）。别的目录之前并进去的、被退掉的内容，会随它们的下一次落地回到主干，见“退回主干”。
- **推到托管平台**就是把 `aigit.main` 指定的那个分支推上去（默认是 `git push origin main`）；`git pull` 拉下来的提交和本地提交一样进主干。两边没对齐时（`aigit status` 会说），先解决再推。
- **命令的回答没人读**（比如管道那头早早关了）：命令照样做完，该叫起的处理程序照样叫起。
- **把 `aigit.main` 改成另一个分支**：主干不动。新指定的分支落后于主干就被带上来；它有主干没有的提交，这些提交按“git 这一边动了”进主干。原来那个分支从此是个普通分支，aigit 不再管它。

## 退回主干

要让主干回到某个提交的内容，用 `aigit revert --to <提交>`（见 `merge.md` 的“退回到某个提交”）。它在主干上加一个撤回提交，历史不改；这中间的每次落地记成已撤回，各目录下次并主干时，被退掉的内容跟着从它们的文件里去掉。

用 git 退回（在 `main` 上 `reset`、`commit --amend` 丢下了落地）也能退，但别的目录已经并进去的内容还在它们的文件里：它们的基线是两边共有的那个提交，这些内容看起来像是它们自己改的，下次落地就带回主干。和 git 里“分支合并过一个后来被撤掉的提交”是同一回事。aigit 不拦，只提醒：

- **退回的人。** `aigit init` 在钩子目录里一并安装主检出钩子的另一半 `reference-transaction`，和 `post-commit` 同样处理原来就有的钩子（改名成 `reference-transaction.aigit-orig`，每次都先交给它，它的退出码就是钩子的退出码，串联情况记在 `aigit.mainHookChained`），同一个开关（`aigit.mainHook`），设了 `core.hooksPath` 时同样不装。git 移动完 `main` 分支后，钩子看它是不是从包含主干的位置往回走、丢下了还算数的落地；是的话在这个人的终端里说一句：丢下了几次落地、改了哪些文件，有几个进行中的改动并过这些内容（与内核事件 `landings_dropped.carriers` 用同一个定义）、下次落地会带回来，要让大家一起退，先 `git reset --keep <原来的提交>` 放回去，再用 `aigit revert --to <提交>`。别的移动（往前走、只丢下 git 直接做的提交、别的分支、aigit 自己启动的 git）什么都不说。钩子没装、关了，或者主干是用别的办法挪回去的（比如 `git update-ref`），由下一条发现这件事的 aigit 命令在标准错误里按事件序号去重（`told_dropped` 记事件序号而非目标提交号）说同样的话；钩子说过的不再说，再次退回到同一个提交仍会说。
- **插件。** 内核重读第一父提交这条线、发现有落地不在主干里了（内容也不在，只是挪到第二个父提交那一侧的不算）时，发事件 `landings_dropped`：丢了哪几次落地、各改了哪些文件，哪些还开着的改动已经并过这些内容（最新一版的基线里有这些落地）。字段见 `docs/plugins/on-event.md`。
- **带着这些内容的目录。** `status` 里一行：这个目录带着已经被退掉的几次落地的内容、是哪些文件，下次落地会带回主干；不要的话，在这里 `git revert --no-edit <落地提交>` 把它们去掉再落地。只要 HEAD 里有这些落地、它们的内容还在 HEAD 里、而主干没有又拿回这些内容，就一直说；JSON 里是 `carried`（`landing`、`change`、`paths`）。主干没被退回过时，这一步只查一次库。这里的判断采取保守口径：例如原落地改过某文件、携带目录随后删除该文件时，逆向合并触发 modify/delete 冲突，仍保守提示 `carried`（避免把大改后重命名、关闭重命名检测时的重命名，或搬移内容后删原文件误判为未携带）；若删除是有意为之，直接落地即可。高竞争持写锁记下主干时跳过的 `dropped` 清理，会留一枚待清记号，只在下一次写路径（`reconcile_for_write` 或队列处理程序）的无竞争核对时于写锁外补清；只读命令（`status`、`ls`、`op:"main"` 等）不触发该清理、不写库。

## 为什么是两份

为什么不直接把 `main` 分支当主干：最早就是那样做的。git 不会更新被检出的分支对应的文件：分支在检出它的目录底下被移动之后，那里的 `git status` 把落地的内容显示成反方向的已暂存修改，提交一次就把落地的内容撤掉了（实测）。为了不出这种事，处理程序每次推进主干前要先把那个目录从分支上取下来，推进后再把新内容并进它的文件、挂回分支。这一套有约 390 行代码、2 条已知的空当，每次落地多起 7 个 git，处理程序还要在落地的半路上改别人目录里的文件和 HEAD。

为什么不让 `main` 分支归检出它的目录自己管（上一版的做法：在那里跑 `aigit sync` 才跟上）：用 git 的人和工具看到的 `main` 落后于主干，`git push`、`git clone` 拿到的不是落地后的内容；在 `main` 上的提交还要另走一次 `land`。

现在的做法：主干是自己的引用，处理程序落地时只动它，不等任何目录。带动 `main` 分支放在落地之后，在 `branch.lock` 内经 `read-tree -m -u`、双核 `<gitdir>/HEAD` 与带期望旧值的 `update-ref` 推进（竞态时回滚），带不成也不影响落地。

## 把用 git 做的提交并进主干：`advance`

`main` 分支上的提交由对齐带进主干（上面）。别处来的提交（另一个中心的主干、服务器收到的某台机器 `main` 分支上的提交）用请求 `{"op":"advance","commit":<提交>,…}`，不再各自 `git merge-tree`、`git update-ref`：

| 字段 | 意思 |
|---|---|
| `commit` | 要并进来的提交，要已经在这个仓库里 |
| `base` | 可选（`rewind: true` 时必填）。调用方以为的主干。普通前进时若主干已经不在它后面（中间被 git 退回过）报 `rewound`（`data` 里有 `base`、`main`），什么也不动；`rewind: true` 时要求当前主干正好等于它，不等报 `stale`（`data` 里有 `base`、`main`） |
| `merge` | 可选，默认 `false`（不能与 `rewind: true` 同时写）。主干不是 `commit` 的第一父提交时，`true` 做一个合并提交（第一个父提交是主干，按合并只有一条规则合），`false` 报 `not_fast_forward`。冲突报 `conflict`（`data.paths`），没有共同历史报 `unrelated` |
| `landings` | 可选，默认 `false`。`false` 时新来的提交里有带落地说明行（`Aigit-Change`、`Aigit-Version`、`Aigit-Revert`、`Aigit-Rollback`、`Aigit-Rollback-Upto`）的就报 `landing_outside`（`data.commits`）：落地只经队列（配置 `aigit.landingsFrom` 担保的引用见下节）。跟着一个会落地的中心走时写 `true`：它的主干原样接过来，主干只要是 `commit` 的祖先就前进（那边的第一父提交线才算数）；就算这样，也只有中心里有的版本才算落地（`storage.md`） |
| `rewind` | 可选，默认 `false`。为 `true` 时允许非快进地把主干直接设到 `commit`（如 `aigit upstream reset`），在 `queue.lock` → `branch.lock` 下核对 `base == main` 后移动主干，复用 `reconcile` 路径发 `main_advanced` 与 `landings_dropped`（带 `why`）并重算冲突；跳过 `landing_outside` 检查，不能与 `merge: true` 同时写。`aigit request` 在该请求前跳过自动对齐，若 `main` 分支已在目标提交上则在请求后补齐 `branch_seen` 并清掉 `branch_note` |
| `why` | 可选，`rewind: true` 时附记在 `main_advanced` 和 `landings_dropped` 事件里的原因 |
| `message`、`who` | 可选。合并提交的说明和作者（三段名字对象），不写用“并入 <提交>”和本机身份 |

回答：`main`（现在的主干）、`from`（并之前的）、`advanced`（动没动）、`merged`（做没做合并提交）；`rewind: true` 时另带 `dropped`（丢下的落地列表）。普通前进时主干已经包含 `commit`（或 `rewind: true` 时 `commit == main`）什么也不做，`advanced` 是 `false`。普通前进时主干只从读到的那个提交移走，中间被别人动了就重读重做，几次都不成报 `main_moved`。事件照常是 `main_advanced`，回答交出去之前事件已落盘。可以带 `request_id`，重发取回同一个回答。不要直接 `git update-ref refs/aigit/main`。

## 这个中心跟着别的中心

一个中心不亲自推进主干、而是跟着另一个会落地的中心走时，由成对的两项配置管：

- **本机不落地（`aigit.landHere = false`，默认 `true`）**：严格按 git 布尔值解析（非法值报 `config` 拒绝落地）。设成 `false` 时，这个中心的队列从不把主干移到候选上：hook 都放行了的请求也停在一边等（`by: "aigit.landHere"`，说明“本机设了不落地，要别处来落”，不带 `auto` 也不带 `ask_cancel`，不记进 `queue_holders` 也不记进 hook 故障统计）。`{"op":"main"}` 的回答带 `lands`。挂着上游的本机中心这样设，不管插件装没装好、排在哪，本机都不会自己落地。
- **主干上的落地从哪来（`aigit.landingsFrom`，默认不设）**：设为上游主干对应的引用名（如 `refs/aigit/upstream/main`）。调用 `advance`（含镜像收 `main` 分支）且未写 `landings: true` 时，只要该引用存在，从它能到的带落地说明行的提交由内核认作真落地（仍只认本中心有的版本，跳过 `landing_outside` 检查；引用不存在当没设），其余新提交里带说明行的照报 `landing_outside`；和 `landings: true` 不同，主干仍须在 `commit` 的第一父提交线上（不然需 `merge: true`）。

落地由推进主干的那个中心产生，本机用 `advance`（`landings: true`）跟上它的主干时，按“算落地的提交”把排着的请求记成已落地；本地解冲突把上游主干并进 `main` 分支时，靠 `aigit.landingsFrom` 认下上游的真落地、继续拦住手写的假说明行。
