# 数据怎么存

尽量用 git 自己的东西存，SQLite 只存 git 存不了的。

**版本是一个普通的 git 提交。** 它的树是工作目录当时的完整内容，唯一的父提交是基线。标题是提交说明的第一行。名字的主人一段是提交的作者；机器、agent 两段和改动号、标签写在提交说明末尾（名字见 `names.md`）：

```
修登录超时

Aigit-Change: 3f9a…
Aigit-Previous: 81c0…
Aigit-Machine: 7f3c9a… laptop
Aigit-Agent: codex/…
Aigit-Label: task=login
```

所以用任何 git 工具看一个版本，看到的就是这个改动相对主干的全部差别。版本存在引用 `refs/aigit/v/<改动号>/<提交号>` 下。工作目录发的版本还写着 `Aigit-Previous`：这个目录上一次发的是哪一版（第一版没有这一行）。中心丢了版本时，靠它往回找这个目录发过、中心还有的那一版，见 `merge.md` 的“断电之后”。

**主干是中心自己的一个引用：`refs/aigit/main`。** 它不是分支，git 没法把它当分支检出，所以没有哪个目录的文件挂在它上面：处理程序推进主干只移动这一个引用，不用管任何目录里的文件。在 git 命令里可以写成 `aigit/main`（`git log aigit/main`、`git diff aigit/main`）。git 不给它记 reflog（仓库设了 `core.logAllRefUpdates=always` 时除外）；它到过哪些提交，落地记录里有。aigit 按确切的名字读它：同名的标签、`main~1` 这样的写法不会被当成主干；它要是个符号引用（指向另一个引用），命令拒绝（错误码 `bad_ref`），因为移动它就是移动它指着的那个引用。

**`main` 分支是主干给 git 用的另一份。** 落地之后它跟上主干，在它上面用 git 做的提交进主干，见 `main-branch.md`。

建中心时主干从 `main` 分支现在的提交开始。`aigit init` 默认用运行它的那个目录所在的分支；HEAD 不在分支上，要用 `--main <分支>` 说明（否则报 `no_branch`）；说的分支不存在，不凭空建（`no_branch`），只有全新的空仓库才替它建第一个空提交；仓库里已经有一个叫 `aigit/main` 的分支时拒绝（`name`），它和主干在 git 里的简写重名。中心建好之后再跑 `init` 不换起点，`--main` 说了另一个分支就拒绝（`exists`）。

中心里没有主干引用时（是主干还放在分支上的旧版本建的，或者被人删了），第一条命令照同样的办法建；只在没有时才建，两个程序同时建，后一个不会把主干挪回分支那里。引用和 `main` 分支都没有、或者 git 没建成，命令报错（错误码 `no_main`，`data.detail` 里是 git 的原话）。

每次落地在主干上加一个提交。只有 aigit 在落地时，历史是一条直线；`main` 分支上用 git 做的提交也会到主干上，两边都有新提交时主干上还有一个把它们接起来的合并提交。落地提交的说明是请求落地时给的那段话，没给就用改动的标题。一次落地带进来的这个目录自己的提交（这个版本有、主干和这个改动上次还算数的落地都没有、排除 `Aigit-Catch-Up` 并入提交）多于一个时，第一行照旧，正文按提交先后列出每个提交的标题（`- <标题>`）；只有一个或没有时不变。撤回、退回的落地说明不变。末尾写着它来自哪个版本：

```
Aigit-Change: 3f9a…
Aigit-Version: <版本的提交号>
```

撤回一次落地也是主干上新加的一个提交，末尾写的是 `Aigit-Revert: <那次落地的提交>`，见 `merge.md` 的“撤回一次落地”；把主干退回到某个提交的撤回提交末尾写 `Aigit-Rollback: <目标提交>`、`Aigit-Rollback-Upto: <upto>`，以及这段里每次生效落地的 `Aigit-Revert: <落地提交>`，见 `merge.md` 的“退回到某个提交”。

**落地记录只认主干的第一父提交这条线。** 从主干现在的提交起，沿每个提交的第一个父提交往回走，路上的 aigit 落地提交才算落地，先后就是它们在这条线上的先后。别人用 git 合并进主干的分支里就算有 aigit 落地提交（在第二个父提交那一侧），也不算。**只有中心里有的版本才算落地。** 这条线上的提交写着某个改动某个版本，而这个中心里确实有这个改动的这一版，它才是落地；手写的、从别处抄来的说明行说的版本不在中心里，这个提交算外来提交（`main_advanced` 的 `external`），不说 `landed`，不碰队列。版本可能比它的落地后到（多机同步先跟上服务器的主干、后拿版本）：这样的提交先记成“说是落地”（库里的 `claims`），那一版记进中心时，它就成了落地、这时说 `landed`；若在那一版到来之前主干上已经出现撤回该提交的记录，核对主干时会同时消掉 `claims` 并记入 `reverted`，版本后到时不再补成落地也不发 `landed`；主干重读时它和落地记录一起重算（`crates/aigit-core/src/landing.rs`）。所以“已落地”只由推进主干的那个中心产生，在别处手写说明行骗不到。

算落地的提交，不管是谁放上去的，这个版本在队列里还没落地的请求（排着、正在问、在等插件放行）都记成已落地，不再落一次。同一次读到的提交里又有撤回这次落地的，不这样记：内容已经不在主干里，排着的请求照常落。

**aigit 不看 `git replace`。** 它启动的每个 git 都带着 `GIT_NO_REPLACE_OBJECTS=1`，编在程序里的 git 库也关掉了替换。一个提交号对应的内容就是那个对象本身，不会因为仓库里设了替换而变成别的；所以“这个提交的树是什么、两个提交的共同祖先是谁”这类答案可以只问一次、可以存进库里。

**标签**是一组“键=值”，内核只存、只展示，不解释。主人、机器、agent 三段名字不放这里，见 `names.md`。一个标签写成一行 `键=值`，键不能空，写法不对就拒绝。

标签、标题和落地说明都按写的原样记，不改写。内核只认提交说明最后一段里的 `Aigit-` 行，所以正文里出现长得像的行，只是文字。

**SQLite**（`.git/aigit/state.db`）存：改动和版本的索引、当前的冲突、“冲突要重算”的记号、队列、落地记录、每个改动最近一次是从哪个工作目录交上来的（`origins` 拆列存 `machine`、`path`、`dir_id`、`git_dir`，旧 `dir` 列不再写，`attached` 记那个目录是不是还在做它，改动关了也留着来源列，见 `workdir.md` 的“目录没了”）、事件、`main` 分支上次和主干对齐时在哪个提交、每个被告诉事件的程序送到了哪个序号，以及请求号的摘要和回答。超过 7 天的请求记录在写入时用一条删除语句清掉；排队的请求拿到哪一条（`asked`：请求号、条目、版本、摘要）不清。事件有一个全局递增的序号，外面的程序按序号读，不丢也不重；按改动读事件走 `(change_id, seq, kind)` 一个索引，跳过的种类不回表（旧的 `events_change` 索引在迁移时删掉）。`merges`（主键含合并规则的键）和 `diffs` 缓存表丢了可重算，超过 2 天或 5 万条时裁剪：先删过期的，再删最旧的（`merges` 按最近用过的时间：命中时离上次记时间超过一小时就刷新；`diffs` 按写入时间），每次最多删 2000 行，在冲突重算写完之后用自己的短事务做，不在记主干的写锁里；旧版 aigit 建的库少几列（三段名字、请求的摘要、落地请求的 `files` 和 `alarmed`、`origins` 的列和 `attached`）或少 `asked` 里的记录（从排队记录里的请求号补）或旧版 `merges`/`diffs` 表缺列时，打开时补列或重建缓存表，这些过渡兼容代码全部集中在内核 `crates/aigit-core/src/store/compat.rs`（含旧库回填 `origins` 拆列、`attached=1` 统一规则、`landings` 作者列补齐与按中心标记 `dir_meta_migrated`）和命令行 `crates/aigit/src/compat.rs`，下次提高数据目录的格式号（`FORMAT`，旧的数据目录一律不认）时删掉。

库用 SQLite 的日志方式（WAL）打开。每条命令是一个单独的进程，最后一个关库的进程不把日志并进库、不删日志（并一次、下一个再建日志要等磁盘五次）；日志攒到 64 页时由写的那个进程并进去。日志留短：每个进程第一次打开时要把它整个读一遍。库的表结构记一个号（`PRAGMA user_version`，由建表语句和 `store/compat.rs` 里的迁移步骤一起算出来），号对得上就不再执行建表和迁移；换了程序版本、建表语句或迁移步骤变了，第一次打开时补上新表和新列。

**配置**用 git 的配置，全部有默认值，一项不写也能用：`aigit.main`（`main` 分支是哪一个）、`aigit.follow`（自动跟上主干的总开关：落地之后带不带动 `main` 分支以及对空闲工作目录铺主干，默认开）、`aigit.followCommand`（把主干新内容写入工作目录时改由外部程序执行，见 `../plugins/follow.md`）、`aigit.followTimeout`（`aigit.followCommand` 单次超时秒数，默认 120）、`aigit.landHere` 与 `aigit.landingsFrom`（这个中心跟着别的中心时的两项开关，默认 `true` 与不设，见 `main-branch.md` 的“这个中心跟着别的中心”）、`aigit.mainHook`（主检出钩子 `post-commit`/`reference-transaction` 是否生效，默认开，见 `main-branch.md`）、`aigit.mainHookChained`（`aigit init` 写入，记录哪些主检出钩子串联了原有钩子，供内核决定写 `refs/aigit/*` 时是否跳过钩子）、`aigit.name`、`aigit.email`（版本的作者名和邮箱，默认取 git 的 `user.name`/`user.email` 或登录名）、`aigit.machineName`（这台机器给人看的名字，默认主机名，见 `names.md`）、`aigit.hookTimeout`、`aigit.reaskAfter`（hook 答还要等之后过多少秒内核自己重问，默认 600，0 不重问）、`aigit.queueAlarm`（请求排上队过多少秒报警，默认 1800，0 不报，见 `merge.md` 第 4 节）、`aigit.preLand`、`aigit.onEvent` 与 `aigit.status`（三个点上登记的插件，各自可以写多行）、`aigit.<名字>.program`（`aigit plugin add` 记下的插件程序完整路径，见 `plugins.md`）、`aigit.eventTimeout`、`aigit.eventRetry`、`aigit.pluginStatusTimeout`（`aigit status` 查单个插件状态的时限，默认 2 秒）。

**hook** 是数据目录里的程序：`.git/aigit/hooks/pre-land`（落地前问它）和 `.git/aigit/hooks/on-event`（有事件时告诉它）。它们不在工作目录里，改动碰不到。**插件**是 PATH 上叫 `aigit-<名字>` 的程序，在配置里登记，见 `plugins.md`。
