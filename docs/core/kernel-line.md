# 命令行和内核之间的线

线画在内核库 `aigit-core` 的边上。外面是命令行这一层（`crates/aigit/src`）和各插件，来往的接口是请求（见 `../plugins/kernel-interface/README.md`）。命令行层通过唯一把手 `Center`（`crates/aigit/src/center/handle.rs`）打开中心并发请求（各模块直接调用 `Center::ask`/`Center::request`，命令与流式会话生命周期在 `crates/aigit/src/session.rs`）；全部直接调用内核库的地方（包括打开中心和 `request::handle` 本身）都记在下面这张清单里，由测试 `crates/aigit/tests/kernel_line/` 守住：只许保留这几条固定边界（加一条格式升级过渡项），再多一条测试就红。

不数五样：`git`（含 `store.git` 和 `Git` 等类型）、`platform`、`error`（`Error`、`Result`、`err`）、`trailers`、`names`。它们是命令行借来用的库，不碰内核的状态。

关于 git 引用有两条界限：

- **读 git 引用不算绕过内核**：主干（`refs/aigit/main`）和版本引用本来就是真的 git 提交，命令行、插件和用户都可以直接用 git 读；**写**（推进主干、收版本、改队列状态）才必须经请求交给内核。
- **`refs/aigit/abandoned/*` 归工作目录这一边自己管**：这是 `aigit abandon` 留下的备份提交，由命令行自己建、自己读，内核不读也不写。

## 怎么数

- 扫 `crates/aigit/src` 下全部 `.rs`，先去掉注释、字符串和 `#[cfg(test)]` 条目。
- 核对唯一把手：内核 `Store`、`aigit_core::store` 以及全部 `store.<名字>` 只许出现在 `crates/aigit/src/center/handle.rs` 里，命令行其它文件一律拿 `&Center`，不得引入或提及 `Store`。
- 数 `store.<名字>`：`<名字>` 从内核 `Store` 的 `pub` 字段与所有 `impl Store` 的 `pub fn` 自动提取（不含 `store.git`）；允许前缀与 `.` 两侧空白换行；把手文件里的 `Store` 参数与 `let` 绑定（含 `Store::open`/`open_with`/`discover`/`init`）只许叫 `store`。
- 数按路径用内核模块里的东西：写全的 `aigit_core::<模块>::<名字>`、经 `use`（含花括号、嵌套、`as`、`self`、根重导出及命令行模块 `pub use` 转导出）引入的模块和条目，统一记成 `<模块>::<名字>`（只到类型、函数、常量层）。`use` 行本身和被局部变量遮住的名字不数，签名里的类型算一处，上面五样不数。
- 扫直接拼内核数据文件路径：扫生产代码里指向内核 `state.db`、`queue.lock`、`refresh.lock` 的路径字面量（排除命令行自己的 `cli/state.db` 及注释、文案与 `#[cfg(test)]`），按下方“内核数据文件路径”表的已知上限单调把关（只许少不许多，不得出现在新文件）。
- 测试逐行核对清单和代码处数完全相等，且只允许下面这几条固定边界（以及带删除条件的过渡项 `upgrade::run`）。

## 清单

| 用到的 | 几处 | 哪一类 | 为什么还在 |
|---|---|---|---|
| `store::Store` | 4 | 步骤 | 打开中心并在把手 `center/handle.rs` 中持有私有内核句柄（结构体字段、`build` 参数、`Store::init`、`Store::open_with`） |
| `request::handle` | 1 | 步骤 | 命令行向内核发 JSON 请求的唯一入口（仅在把手 `center/handle.rs` 里调用） |
| `store.done` | 1 | 步骤 | 长开着的把手及启动外部子进程前的路径（`aigit request --stream`、`wait` 等待循环、`queue run`、`pre_land`、`plugin run` 与 `status` 调外部插件前）经 `Center::done` 通知内核上一阶段已结束，一并清掉核对缓存 `reconciled_main`、已检合并规则 `rules_checked` 并调 `git.rest()` |
| `upgrade::run` | 1 | 步骤 | 过渡：将格式 1 或 2 的中心升级到格式 3（请求接口须先打开格式 3 中心，无法做成请求）；删除条件：`/srv/aigit` 换上格式 3、之后出过一个稳定包，连同升级代码、测试和样本一起删 |
| `request::PROTOCOL` | 2 | 借 | `aigit request` 在正常应答和拒绝报错里声明中心支持的协议号 |
| `request::check` | 1 | 借 | `aigit request` 在打开中心之前先统一校验 `protocol`（只认 `2`）、`op`、全部顶层与嵌套对象（`expect`/`with`/`changes.events`/`publish.dir`/`who`）的允许键与参数类型 |

## 内核数据文件路径

除直接调用内核库外，测试还按单调上限守住 `crates/aigit/src` 生产代码里直接拼内核数据文件路径（`state.db`、`queue.lock`、`refresh.lock`）的 4 项 5 处（只许少不许多，不得出现在新文件）：

| 哪一类 | 文件 | 路径 | 几处 | 为什么还在 |
|---|---|---|---|---|
| 借 | `crates/aigit/src/center/mod.rs` | `state.db` | 1 | 常量 `KERNEL_DB`，供 `center::is_initialized`（`plugin run` 拿锁前与 `plugin add` 探测中心是否已建）及 `center::kernel_db_identity`（供 `session::CenterSession` 检测中心重建后重开会话）共用 |
| 步骤 | `crates/aigit/src/upgrade/mod.rs` | `state.db` | 2 | 过渡：格式 1/2→3 升级（`open_readonly` 只读打开、`run` 检查是否存在）；删除条件同 `upgrade::run` |
| 步骤 | `crates/aigit/src/upgrade/mod.rs` | `queue.lock` | 1 | 过渡：格式 1/2→3 升级停锁清单（`CENTER_LOCKS`）；删除条件同 `upgrade::run` |
| 步骤 | `crates/aigit/src/upgrade/mod.rs` | `refresh.lock` | 1 | 过渡：格式 1/2→3 升级停锁清单（`CENTER_LOCKS`）；删除条件同 `upgrade::run` |

命令行自己的 `cli/state.db` 不在限制之列（已由扫描器排除）；`crates/aigit/src/upgrade/mod.rs` 另含升级过渡用的 `state.db-wal`、`state.db.format<N>` 引用，随 `upgrade/` 一并删除。

## 四类的定义

- **记号**：命令行把自己的进度存在内核的库里。已全部搬进 `<数据目录>/cli/state.db`，当前为 0 处。
- **读**：直接读内核的数据。已全部改走请求，当前为 0 处。
- **步骤**：直接推内核里面的步骤。仅剩打开中心、`request::handle`、长开把手与外调前的 `store.done` 共 6 处固定边界，外加 1 处带删除条件的格式升级过渡项 `upgrade::run`。
- **借**：借内核里跟着 `request` 走的协议号常量与请求预检函数（3 处固定边界）。

## 固定边界

- 以上 `store::Store`、`request::handle`、`store.done`、`request::PROTOCOL`、`request::check`（共 9 处）是命令行和内核之间的固定边界，`upgrade::run`（1 处）为过渡项、满足删除条件即删；测试已写死这份边界，后续新增能力一律经请求接口，不得再添直接调用。

先后见 `../plan.md` 第 3 步。
