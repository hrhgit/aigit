# 命令行和内核之间的线

线画在内核库 `aigit-core` 的边上。外面是命令行这一层（`crates/aigit/src`）和各插件，来往的接口是请求（见 `../plugins/kernel-interface/README.md`）。命令行层通过唯一把手 `Center`（`crates/aigit/src/center/handle.rs`）打开中心并发请求；全部直接调用内核库的地方（包括打开中心和 `request::handle` 本身）都记在下面这张清单里，由测试 `crates/aigit/tests/kernel_line/` 守住：只许保留这几条固定边界（加一条格式升级过渡项），再多一条测试就红。

不数五样：`git`（含 `store.git` 和 `Git` 等类型）、`platform`、`error`（`Error`、`Result`、`err`）、`trailers`、`names`。它们是命令行借来用的库，不碰内核的状态。

## 怎么数

- 扫 `crates/aigit/src` 下全部 `.rs`，先去掉注释、字符串和 `#[cfg(test)]` 条目。
- 核对唯一把手：内核 `Store`、`aigit_core::store` 以及全部 `store.<名字>` 只许出现在 `crates/aigit/src/center/handle.rs` 里，命令行其它文件一律拿 `&Center`，不得引入或提及 `Store`。
- 数 `store.<名字>`：`<名字>` 从内核 `Store` 的 `pub` 字段与所有 `impl Store` 的 `pub fn` 自动提取（不含 `store.git`）；允许前缀与 `.` 两侧空白换行；把手文件里的 `Store` 参数与 `let` 绑定只许叫 `store`。
- 数按路径用内核模块里的东西：写全的 `aigit_core::<模块>::<名字>`、经 `use`（含花括号、嵌套、`as`、`self`、根重导出及命令行模块 `pub use` 转导出）引入的模块和条目，统一记成 `<模块>::<名字>`（只到类型、函数、常量层）。`use` 行本身和被局部变量遮住的名字不数，签名里的类型算一处，上面五样不数。
- 测试逐行核对清单和代码处数完全相等，且只允许下面这几条固定边界（以及带删除条件的过渡项 `upgrade::run`）。

## 清单

| 用到的 | 几处 | 哪一类 | 为什么还在 |
|---|---|---|---|
| `store::Store` | 4 | 步骤 | 打开中心并在把手 `center/handle.rs` 中持有私有内核句柄（结构体字段、`build` 参数、`Store::init`、`Store::open_with`） |
| `request::handle` | 1 | 步骤 | 命令行向内核发 JSON 请求的唯一入口（仅在把手 `center/handle.rs` 里调用） |
| `store.done` | 1 | 步骤 | 长开着的把手（仅 `aigit request --stream`）在两条请求之间通知内核上一条已结束、清掉核对缓存；一次性的命令不调 |
| `upgrade::run` | 1 | 步骤 | 过渡：将格式 1 中心升级到格式 2（请求接口须先打开格式 2 中心，无法做成请求）；删除条件：`/srv/aigit` 换上格式 2、之后出过一个稳定包，连同升级代码、测试和样本一起删 |
| `request::PROTOCOL` | 2 | 借 | `aigit request` 在正常应答和拒绝报错里声明中心支持的协议号 |
| `request::check` | 1 | 借 | `aigit request` 在打开中心之前先校验协议号（只认 `2`）并拒绝已去掉的 `request_id` |

## 四类的定义

- **记号**：命令行把自己的进度存在内核的库里。已全部搬进 `<数据目录>/cli/state.db`，当前为 0 处。
- **读**：直接读内核的数据。已全部改走请求，当前为 0 处。
- **步骤**：直接推内核里面的步骤。仅剩打开中心、`request::handle`、长把手每条结束时的 `store.done` 共 6 处固定边界，外加 1 处带删除条件的格式升级过渡项 `upgrade::run`。
- **借**：借内核里跟着 `request` 走的协议号常量与请求预检函数（3 处固定边界）。

## 固定边界

- 以上 `store::Store`、`request::handle`、`store.done`、`request::PROTOCOL`、`request::check`（共 9 处）是命令行和内核之间的固定边界，`upgrade::run`（1 处）为过渡项、满足删除条件即删；测试已写死这份边界，后续新增能力一律经请求接口，不得再添直接调用。

先后见 `../plan.md` 第 3 步。
