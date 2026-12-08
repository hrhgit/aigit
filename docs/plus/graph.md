# 代码里谁引用谁（`aigit-graph`）

第一步（共用库 `aigit-plus/aigit-graph` 和外部命令 `aigit graph`）已实现。第二步是接进各插件，负责人 2026-12-07 定的：`aigit-crosscheck` 已接上（签名版交叉检查、先扩后收的发现）；`aigit-test` 已接上自动分块的第一步（只核对，见 `test.md`）。

好几个插件都要知道代码里谁引用谁：交叉检查要看签名改没改，先扩后收要找还在用旧接口的在途改动，测试分块要知道一块测试牵涉哪些文件，一次验证多个候选要看几个改动的影响范围相不相交，热点榜要看一个文件被多少地方引用。各算各的，同一份代码要解析好几遍，结果还可能对不上，所以做成几个插件共用的一层。

## 抽什么

- 每个文件定义了哪些名字（函数、方法、结构体、枚举、trait、类、接口、类型别名、常量、变量、模块、宏），带种类 `kind`、行号 `line`、签名 `signature`（定义那一行，去掉函数/类体并把空白规整成单空格）和所属容器 `container`（如 `impl Foo`、`trait Bar`、`class Baz`，顶层定义省略）。
- 每个文件引用了哪些名字（`call` 调用、`type` 用到的类型、`import` 导入、`value` 表达式里的值引用），带行号列表 `lines`、可选调用形态 `form`（`free` 自由/模块路径调用、`method` 实例方法调用、`member` 成员调用、`assoc` 类型关联调用）与源码直接可见的限定路径前缀 `qualifier`（如 `crate::slots`、`std::fs::File`）；注释、字符串和局部绑定不计入引用。
- 引用按名字对上定义，只匹配同一语言家族（`Lang::family`，TS/TSX 与 JS/JSX 互通，其余语言互不相连），不做类型推断：同家族内同名的定义都算上。有误差，所以只拿来提示和挑范围，不挡落地。
- 语言先做 Rust（`.rs`）、Python（`.py`、`.pyi`）、TypeScript / JavaScript / TSX / JSX（`.ts`、`.mts`、`.cts`、`.tsx`、`.js`、`.mjs`、`.cjs`、`.jsx`），用 tree-sitter。别的语言退回 `aigit-crosscheck` 按文本切名字的做法。
- 解析不了的文件（不认识的语言 `unsupported_language`、二进制或非 UTF-8 `binary`、语法错太多 `parse_error`）记成“不知道”（`status: "unknown"`，带 `reason`），不记成“没有引用”。用到它的地方退回保守的做法：测试整套跑，交叉检查按文本查。

## 怎么算、存在哪

- 缓存按解析器版本号（`PARSER_VERSION`）隔离在 `<AIGIT_DIR>/graph/v<解析器版本>/`，分两层互补：
  - **整树快照**（`v<N>/trees/<树对象号>.snap`）：紧凑二进制格式（字符串表、差分行号、20/32 字节二进制 blob 号与 IEEE CRC32 校验）。`Graph::build` 一次 `git cat-file --batch-check` 同时拿完整提交号和树号，命中快照时一次顺序读返回（跳过 `ls-tree` 与散落小文件读）；未命中时挑最近的有效快照按 `git diff-tree` 增量更新（顺带在内存里复用重命名/复制的同内容 blob）再落新快照；冷建图只落这一份整树快照，不再把全仓库几万个文件散写为每文件 JSON。
  - **增量单文件缓存**（`v<N>/<blob前2位>/<blob其余>.<语言>.json`）：只缓存 `Graph::update` 与小规模增量建图（≤ 256 个变动文件）碰到的少量变动 blob，让 `aigit-crosscheck` 等插件反复检查在途改动时复用解析结果，而不必为每个临时提交重写整树快照。
- 写盘一律先写同目录临时文件再原子改名，多进程同时建同一棵树或同一个文件不冲突。快照或单文件缓存截断、断电半写、CRC/魔数/blob/树号/语言/解析器版本对不上时一律丢弃重算（坏快照顺手删除），不当成“没有引用”；缓存目录不可写时降级仅返回内存结果，不令只读查询失败。读命中且文件超过 1 天未更新时刷新 `mtime`，避免活跃缓存满 30 天集体过期。
- 写入新缓存时经 `<AIGIT_DIR>/graph/.gc-stamp` 做跨进程节流（默认 10 分钟），仅抽检低于当前版本的旧目录、快照数、分片大小与少量样本的 `mtime`，在发现旧版本/损坏/过期（`aigit-graph.cacheMaxAgeDays`，默认 30 天，写 0 关闭）/超量（单文件 `aigit-graph.cacheMaxEntries`，默认 50,000 条；整树快照 `aigit-graph.snapshotMaxEntries`，默认 32 份；写 0 关闭）时清理；绝不删除更高版本的 `v<M>` 目录、当前版本的 `trees/` 与分片目录，也提供 `cache::gc` / `aigit graph gc` 供显式回收。
- 不常驻：用的时候算，算过的留着。批量读 blob 走 `git cat-file --batch`，文件多时多线程并行读缓存与解析。
- 倒排索引按需构建并写时复制分层共享（`index.rs`）：原图的按名字倒排表在首次按名字查询时才建并通过 `Arc` 共享，`Graph::update` / `Graph::update_in_place` 不复制整张倒排表，只记改动文件并在被查时按需叠加受影响的少量名字；调用方给规范 40/64 位完整提交号时 `update_in_place_with` 省掉 `git rev-parse`，由 `diff-tree` 的 `<commit>^{commit}` 一并校验。

## 怎么用

- **库（`aigit-plus/aigit-graph`）。** 像 `aigit-plugin-kit` 那样编进要用的插件，插件仍然能单独装、单独拿掉。主要接口：
  - `Repo::discover` / `Repo::from_git`：找仓库和 `<AIGIT_DIR>/graph/`。`discover` 照 git 认 `GIT_DIR` 的做法认环境变量 `AIGIT_DIR`（目标就是当前目录所在的仓库时才用，见 `aigit-plugin-kit` 的 `Git::discover`），正式的命令用它。
  - `Repo::open(起点, 数据目录)` / `Repo::open_default(起点)`：不读 `AIGIT_DIR`，数据目录明确给出或用默认的 `<git 公共目录>/aigit`。在进程里建图的测试用它：上一波测试进程继承了外面的 `AIGIT_DIR`，用了真仓库的缓存，也把它写脏了。
  - `Graph::empty`：什么文件都没有的图，里面的文件都算“不知道”，给测试和不想建图的地方用。
  - `Graph::build` / `Graph::build_with` / `Graph::build_opt`：算一个提交的图（优先命中或增量更新整树快照）；`Graph::update` / `Graph::update_in_place`：基于已有图按 `git diff-tree` 增量更新到新提交（不复制基底倒排表，完整提交号跳过 `rev-parse`）。
  - `Graph::has_def` / `Graph::has_ref` / `Graph::has_symbol`：O(1) 不复制的存在性查询；`Graph::defs_of` / `Graph::refs_of`：查一个名字在哪定义、被谁引用。
  - `Graph::file` / `Graph::unknown_files` / `Graph::query` / `Graph::query_all`：查单个或批量路径、名字和“不知道”的文件。
  - `Graph::dependencies_of` / `Graph::dependents_of` / `Graph::transitive_dependencies` / `Graph::transitive_dependents`：文件级直接和传递依赖。
  - `diff_signatures`：比较两张图之间名字还在但签名变了的定义。
  - `Graph::package_roots` / `Graph::package_of` / `Graph::transitive_dependencies_in_package`：按包清单（`Cargo.toml`、`package.json`、`pyproject.toml`、`setup.py`）分包，只沿同一个包里的引用走（`scoped.rs`）。按名字对引用时跨包误连最多。
- **命令（`aigit graph`）。** 经 aigit 外部命令机制调用 `aigit-graph`，始终输出 JSON（字段只加不改；出错时返回 `{"ok":false,"error":"…","message":"…","data":null}` 且退出码非 0）：

```
aigit graph [-C <目录>] [--commit <提交>] [--name <名字>...] [--path <路径>...] [--all]
aigit graph [-C <目录>] gc
```

不传 `--commit` 时默认查主干（`refs/aigit/main`），还没有主干时退到 `HEAD`。

| 字段 | 意思 |
|---|---|
| `ok` | `true` |
| `commit` | 查的完整提交号 |
| `parser_version` | 解析器版本号 |
| `stats` | `total_files`、`parsed_files`、`unknown_files`、`cache_hits`、`cache_misses`、`parsed_blobs`、`snapshot_hit`、`snapshot_incremental` |
| `names` | 每个 `--name` 一项：`name`、`defs`（`path`、`kind`、`line`、`signature`、`container`）、`refs`（`path`、`kind`、`lines`、`form`、`qualifier`） |
| `paths` | 每个 `--path`（或 `--all` 时全部路径）一项：`path`、`exists`、`blob`、`lang`、`status`（`ok` / `unknown` / `missing`）、`reason`、`defs`、`refs`、`defined_in`（引用的名字在其他文件里的定义）、`referenced_by`（本文件定义被其他文件的引用） |
| `unknown` | 这棵树里全部标成“不知道”的文件：`path`、`blob`、`lang`、`reason` |

## 谁用（第二步）

| 用处 | 怎么用 |
|---|---|
| 交叉检查的签名版（`crosscheck.md`，已接上） | 名字还在、定义那一行变了，新写的调用还按旧的写：提示。注释、字符串里碰巧同名的不再算 |
| 先扩后收的发现（`crosscheck.md` 的“签名”，已接上） | 一个改动改了签名，主干或别的在途改动里还有按旧签名的调用：给改签名的一方一条警告，说还有几个在途改动在用，先把旧的留着；给用旧签名的一方挂话，写清是哪几处，它改到那些文件时说（改的一方落地后是要它办的事）。只发现、只挂话，不替别人改，不挡落地 |
| 测试分块（`test.md`，第一步已接上） | 一块测试依赖的文件，是改动前后两张图上从这块测试的代码一路引用下去的文件，再加上以前跑出来的运行时读集。第一步只核对：只在同一个包里走（`transitive_dependencies_in_package`），走到的不在手写配置里就报警 |
| 一次验证多个候选（`../core/not-doing.md`） | 几个落地请求碰的文件，在图上的影响范围不相交，就可以合在一起测；相交的分开测 |
| 热点榜（`bigfile.md`） | 一个文件被多少文件引用，算进热点 |
| 合并驱动（`mergedriver.md`，以后） | 要按语法树合并时，用这一层的解析 |

## 不做的

- **按文件级的依赖直接提醒 agent。** 比如“你改的文件被 12 个文件引用”：太吵，见 `crosscheck.md` 的“以后”。
- **自动先扩后收。** 把这次的改法（比如改名）重放到别人在途的版本上、替作者发新版本。agent 多半是手改，拿不到能重放的改法；替别人改他正在改的文件，违背不打扰正在干活的 agent；重放错了比不重放更糟。见 `../ideas.md` 的“想过、不做的”。
- **类型推断、跨语言的引用。**

## 要测的

1. 两个插件同时要同一棵树的结果：只解析一次，缓存只有一份整树快照，多进程并发建同一棵树结果一致且无残留临时文件（`aigit-graph/tests/cache_and_unknown.rs`、`tests/snapshot_cache.rs`）。
2. 快照或单文件缓存截断、损坏、树号/版本对不上、解析器版本变了：认出并重算，不当成“没有引用”；基于最近快照增量更新和从头建结果逐文件逐符号一致（`tests/cache_and_unknown.rs`、`tests/snapshot_cache.rs`）。
3. 解析不了的文件：测试分块整套跑，交叉检查按文本查（交叉检查这一半在 `aigit-crosscheck/tests/graph_names.rs`）。
4. 一个改动改了签名，另一个在途改动按旧签名新写了调用：两边各收到话，挂在对的文件上；改签名的一方先落地、后落地各一遍（`aigit-crosscheck/tests/signature.rs`）。
5. 几万个文件的仓库：第一次建图要多久，之后每个改动增量算要多久，量出来写进 `performance/graph.md`。
6. 测试在进程里建图，外面设了 `AIGIT_DIR` 也不受影响（`aigit-graph/tests/hermetic.rs`）。
