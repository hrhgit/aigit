# 冲突检测怎么算：照 git 合，结构上能证明的才跳过

`merge.md` 讲冲突检测要什么结果；这篇讲内核怎么算出它、为什么这样算，以及每条省事的路什么时候能走。代码在 `crates/aigit-core/src/conflict/`、`merges/`、`git/merge.rs`、`git/policy.rs`。

## 一句话

一次重算要问的合并（各改动并到主干上、两个改动先后落地），都交给 `git merge-tree`。同一轮的合并按“看哪棵树的 `.gitattributes`”分组，每组交给几个并排跑的 `git merge-tree --stdin`。内核不在进程里猜文本合并的结果，只在路径和树条目上能证明结果的时候才不问 git。证明不了的，就交给 git 合。

## 为什么不在进程里猜文本

以前有两条文本快路径：#11 用“改到哪几行”的区间判断两边是否相交，#27 判断某个落地的内容是否还在。它们省下了 `git merge-tree`，代价是要自己重做 git 的一半合并。审查（`kfixcf2` 修的 S1–S3）找到的漏报都出在这里：

- **diff 会滑动。** 重复的行（空行、`}`、相同的 import）让 git 的 diff 把一段改动对齐到别处，“改的是第 3 行”还是“第 4 行”取决于 xdiff 的算法和 `diff.algorithm`。区间判定说不相交，git 却说冲突（S1：`a x x b` 上一边改末行、一边在前面插行）。
- **两两不冲突，三方会冲突。** x 和主干、y 和主干、x 和 y 各自都能合，x 落地后 y 却并不上（S2）。这需要真的把 x 合到主干上再合 y。
- **合并规则不止文本。** 自定义合并驱动、`merge=union`、`-merge`、`binary`、换行转换、`merge.renormalize`，都会让同样的行区间得出不同结果（S3：两边不对称的驱动）。
- **git 版本之间也有差别。** 照着某一版 git 重写一遍，等于再维护一份 merge-ort。

所以文本合并一律交给 git。省时间靠的是少起进程（批量、并排）和记住结果（`merges` 表），不靠猜。

## 一次重算问几次 git

1. **各改动并到主干上**（`shape.rs` 的 `settle`）：路径和主干的改动不相交的，结果就是“主干加上它自己的改动”，不用合（见下面“结构快路径”）。其余的一批交给 git。
2. **两个改动先后落地**（`pairs.rs`）：候选对来自路径索引（`filter.rs`），只有改到同一路径、同一目录树（目录和文件互换）、或受对方 `.gitattributes` 管的才成对。第二轮问“x 落地后 y 还并得上吗”，一批交给 git。
3. **反过来再问一次**：先后顺序可能有影响时才问，即两边基线不同、有一边碰到了主干、改了 `.gitattributes`、配了自己的合并驱动，或者合并规则读不清。同基线、不碰主干、规则对称的一对，两个方向的结果一样，问一次就够。

每一轮里，同一个 `--attr-source` 的合并是一组。一组拆成几份，每份至少 16 个合并，最多 16 份（不超过机器的逻辑核数，git 的 `grep.threads`、`pack.threads` 默认也按核数）。每份交给一个 `git merge-tree --write-tree --name-only --no-messages --stdin -z`，几个进程并排跑（`Git::exec_many`）。一份里有一个合并出错，git 会整批停下，这一份就逐个重问，只有出错的那个算失败。每算出 1024 个合并就写进 `merges`：等 `refresh.lock` 超过 2 秒、自己动手算的那个进程，能直接用上已经写进去的结果。

git 说冲突、却没列出冲突的文件时（目录改名分到了几处，S9），照样算冲突：带 `--messages` 再问一次，路径取 `CONFLICT` 消息里提到的；一条也没有，就记在整个树（`.`）上。

## 结构快路径：什么时候可以不合

下面几条只看路径和树条目（模式、对象号），不看文件内容。条件不满足就交给 git，不会因为“证明不了”而当成没冲突。

**和主干不相交（`MainDiff::is_independent`）。** 一个改动相对它的基线，和主干相对同一基线，满足下面全部条件时，并到主干上一定干净，结果就是两边改动各取一份：

- 没有同一路径，也没有一边是目录、另一边是目录里的文件；
- 没有一边的 `.gitattributes` 管着另一边改的路径；
- 不会触发目录改名：这个改动不在主干清空了的目录里加文件，也不在主干新加文件的目录里删文件。只有被清空、整个不见了的目录才算（merge-ort 只在目录在一边整个消失时才推断改名，M4），这需要知道主干树里还有没有这个目录：gix 能答就问它，答不了（`AIGIT_NO_LIB=1`）就保守地算上所有祖先目录。

**放到共同基线上合（`can_project`）。** 两个改动基线相同、都和主干不相交、主干没有删着一边加的东西也没有加着一边删的东西，并且合并规则读得清时，“x 落地后合 y”和“在基线上合 x 和 y”结果一样，第二轮就在基线上合，省掉第一轮的合并。类型冲突（文件对符号链接）时，git 给冲突路径加的 `~<树号>` 后缀会和不投影时不同，冲突与否、干净时合出的树都一样（L4）。

**看得见别人改名的改动（`MainDiff::exposes`，S8）。** 基线比主干旧的改动，如果碰了主干删掉的路径，或者在主干清空的目录里加了文件，那么别的改动落地后可能把它看成改名的一部分（文件改名被另一个改动“抢走”，或整个目录改名）。这种改动和所有改动都成对检查，不走路径索引。

**不是 UTF-8 的路径名（S4）。** 主干上有这种名字时，路径比较用有损的文字，名字只会撞得更多、不会更少，所以只会多交给 git，不会漏。主干的差异读不出来时，把这个改动当成“碰到了主干”，交给 git。

## 合并规则：一处读完，读不清就不省

`git/policy.rs` 的 `MergePolicy` 是唯一读“除了三棵树还有什么会改变合并结果”的地方。读的有：

- git 配置里 `merge.*`、`diff.*`、`filter.*`，以及 `core.autocrlf`、`core.eol`、`core.ignoreCase`、`core.attributesFile`；
- 仓库的 `info/attributes`；
- 全局属性文件：`core.attributesFile`（`~`、`~/`、`~//` 按家目录展开；`~user/` 请 git 展开；相对路径相对 git 公共目录，因为合并在那里跑），没设就是 `$XDG_CONFIG_HOME/git/attributes` 或 `$HOME/.config/git/attributes`；
- 系统属性文件：git 安装目录的 `etc/gitattributes`，`GIT_ATTR_NOSYSTEM` 为真时不读；
- git 程序本身：路径、大小和修改时间（不起进程），以及测试用的 `AIGIT_TEST_GIT_VERSION`。

`.gitattributes` 取自树，已经包含在三棵树里。这些内容拼成一段规范文字，每段带长度，进程内的 git 库和 `git config` 读出的结果完全一样（L1）。由它得到两个值：

- **指纹**（`merge_rules`，16 位十六进制）：`status` 里显示，几台机器之间比较用，所以只取会改变合并结果、又不是装 git 或磁盘自带的那部分：`merge.*`，两段的 `diff.*`（`diff.renames`、`diff.renameLimit`、`diff.algorithm` 这类），属性文件里管合并的行（`merge`、`binary`、`conflict-marker-size` 和设了它们的宏）；`merge.renormalize` 为真时再加 `filter.*`、`core.autocrlf`、`core.eol` 和属性里的 `text`、`eol`、`crlf`、`filter`、`ident`、`working-tree-encoding`。不取 `core.ignoreCase`（不分大小写的盘自动写）、`core.attributesFile` 的路径本身、diff 驱动和 textconv：Git for Windows 自带 `core.autocrlf`、LFS 过滤和 `diff=astextplain`，算进去的话一台 Windows 和一台 Linux 永远报不一致。
- **缓存键**：再加上 git 程序和模拟版本。`merges` 表按它存取；每个请求开头和库里记的比，不同（或库里缺 `meta.merge_rules` 键）就清掉旧合并，留一条“全部重算”的记号（全部标为 `stale`）。重算写结果时在写事务里再核对一次键没变（S5），规则中途变了就不写。

有一项读不清时（布尔值写成 git 不认的样子、`merge.directoryRenames` 或 `core.attributesFile` 没有值、属性文件读不出来、找不到 git 程序），这份规则就算“读不清”：合并结果不记，上面的结构快路径和投影也都不走，每个合并都问 git，两个方向都问。

## 旧版 git

最低要求是 git 2.43（已包含带基础树的 `merge-tree --stdin` 和可用的 `--attr-source`）。旧版退路只在 `git/merge.rs` 一处按版本号选：

| 能力 | 从哪版起 | 之前怎么做 |
|---|---|---|
| `--merge-base` 和 `--stdin` 接树 | 2.45 | 给三棵树包临时提交（无父提交，按树缓存） |

依据：用 `/home/user/wt/kfixcf2-scripts/bin/build-oldgit.sh` 编出的 2.44.3、2.48.2 实测（2.44 接树报“expected commit type”；批里一行出错时 2.44 退出码 1、2.48 起 128），和 git 发行说明一致。删除条件：最低要求提到 2.45 时删掉临时提交退路（`git/merge.rs` 的 `synthetic` 及相关分支）。

## 测试

- `crates/aigit/tests/conflict_review.rs`：S1–S9 各一个最小反例，两种模式都跑，结论和 `git merge-tree` 比。
- `crates/aigit/tests/prop_conflict_oracle.rs`：随机两条基线上的改动（改行、插行、删、搬、加、整目录搬，一半只在小字母表的热点文件上改），内核的冲突和逐对、双向问 git 的结果全量对比。
- `crates/aigit-core/tests/prop_merge_batch.rs`：`Git::merge_many`（分组、拆份、并排）和逐个 `git merge-tree` 比合出的树和冲突路径，含 CRLF、无结尾换行、改名、根目录和子目录的 `.gitattributes`。
- 默认跑少量例子，`AIGIT_TEST_LONG=1` 跑多。旧版 git：`AIGIT_TEST_GIT_VERSION=2.44.0` 等模拟版本号（低于 2.43 时报错拒绝）；真旧版把它放进 `PATH`，同时设 `AIGIT_TEST_ORACLE_GIT=/usr/bin/git` 让测试用新 git 作对照。

## 实测

2026-12-08，Linux WSL2，32 个逻辑核，release 版，`AIGIT_NO_RUNNER=1`。“之前”是 `e8f169c4`（有行区间筛查），“之后”是本篇的做法。场景照审查报告 §5.2：冷缓存全量重算（清掉 `merges`、留“全部重算”的记号后跑 `aigit ls`），各 5 次取中位数。`refresh.lock` 在整次重算期间都拿着，持锁时间按“重算的 `ls` 减去没事可算的 `ls`”估。`merge-tree` 是起的进程数。0 冲突。脚本在工作区外：`/home/user/wt/kfixcf2-scripts/bin/bench_refresh.py`。

| 场景 | 之前：持锁 / 进程数 | 之后：持锁 / 进程数 |
|---|---|---|
| 50KB 热点文件，40 个改动，各改 1 处 | 19 ms / 0 | 99 ms / 16 |
| 同上，各改 2 处（顶部 + 中间） | 2,575 ms / 780 | 107 ms / 16 |
| 同上，一半在旧基线、主干也改了这个文件 | 849 ms / 210 | 156 ms / 34 |
| 1.8MB 热点文件，40 个改动，各改 1 处 | 208 ms / 0 | 2.0–2.8 s / 16 |
| 50 个包各加一个文件，主干在别处删一个文件（M4） | 124 ms / 50 | 8 ms / 0 |

不用进程内的库（`AIGIT_NO_LIB=1`）时，之前没有行区间筛查，两两都问 git：上面前三行之前是 4.5–5.8 s / 1,560–1,580 个进程，1.8MB 那行 55 s，M4 那行 115 ms / 50；之后起的进程数和用库时一样，耗时 106–171 ms、1.8MB 那行 2.0–4.3 s、M4 那行 17 ms / 0（这台机器同时有别的负载，大文件那行起伏大）。

只有单处改动的热点文件慢了：以前靠猜省掉了合并，现在 780 次合并都交给 git，一次 1.8MB 的三方合并约 27 ms。并排之前一个 git 算 780 次要 21 s；按核数并排之后约 2 s，仍可能超过 `refresh.lock` 的 2 秒等待。超过时，等不及的进程自己动手，它能用上已经写进 `merges` 的那部分。每个 `merge-tree` 进程约 20 MB，最多 16 个并排。
