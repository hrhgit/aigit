# 命令行和内核之间的线

线画在内核库 `aigit-core` 的边上。外面是命令行这一层（`crates/aigit/src`）和各插件，来往的接口是请求（见 `../plugins/kernel-interface.md`）。命令行层通过唯一把手 `Center`（`crates/aigit/src/center/handle.rs`）打开中心并经 `request::handle` 发请求；其余所有直接调用内核库的地方都记在下面这张清单里，由测试 `crates/aigit/tests/kernel_line/` 守住：只许少，不许多。

不数五样：`git`（含 `store.git` 和 `Git` 等类型）、`platform`、`error`（`Error`、`Result`、`err`）、`trailers`、`names`。它们是命令行借来用的库，不碰内核的状态。

## 怎么数

- 扫 `crates/aigit/src` 下全部 `.rs`，先去掉注释、字符串和 `#[cfg(test)]` 条目。
- 核对唯一把手：内核 `Store`、`aigit_core::store` 以及全部 `store.<名字>` 只许出现在 `crates/aigit/src/center/handle.rs` 里，命令行其它文件一律拿 `&Center`，不得引入或提及 `Store`。
- 数 `store.<名字>`：`<名字>` 从内核 `Store` 的 `pub` 字段与所有 `impl Store` 的 `pub fn` 自动提取（不含 `store.git`）；允许前缀与 `.` 两侧空白换行；把手文件里的 `Store` 参数与 `let` 绑定只许叫 `store`。
- 数按路径用内核模块里的东西：写全的 `aigit_core::<模块>::<名字>`、经 `use`（含花括号、嵌套、`as`、`self`、根重导出及命令行模块 `pub use` 转导出）引入的模块和条目，统一记成 `<模块>::<名字>`（只到类型、函数、常量层）。`use` 行本身和被局部变量遮住的名字不数，签名里的类型算一处，上面五样不数。
- 测试逐行核对清单和代码处数完全相等，且每行“为什么还在”非空：多了或少了都会失败，并给出对应改法。

## 清单

| 用到的 | 几处 | 哪一类 | 为什么还在 |
|---|---|---|---|
| `store.attached_on` | 1 | 读 | `changes`（`with: ["dir"]`）不返回 `attached` 标志，撤回后重开的改动仍为 `attached=0`，无法在请求外区分 |
| `store.attached_to` | 1 | 读 | 同上，按本机 `dir_id` 查仍附着的进行中改动，现有 `changes` 请求缺 `attached` 过滤 |
| `store.live_landed_heads` | 1 | 读 | `status` 批量查历史提交是否匹配生效落地的 `versions.head`；拉全量 `changes(all:true, with:["landings"])` 随历史线性变慢 |
| `store.take_refresh_errors` | 1 | 读 | 内核冲突重算的附注错误不随请求 JSON 返回，命令结束时由把手取出打印到标准错误 |
| `store::Store` | 4 | 步骤 | 打开中心并在把手 `center/handle.rs` 中持有私有内核句柄（结构体字段、`build` 参数、`Store::init`、`Store::open_with`） |
| `request::handle` | 1 | 步骤 | 命令行向内核发 JSON 请求的唯一入口（仅在把手 `center/handle.rs` 里调用） |
| `store.merge3` | 1 | 步骤 | `merge` 请求固定以 `refs/aigit/main` 为 `theirs`，不能合并任意三棵树（供 `adopt`、`finalize`、`post-commit` 使用） |
| `store.record_dir_connected` | 1 | 步骤 | 现有请求没有写 `dir_connected` 事件（`change: null`）的入口，供 `aigit connect` 调用 |
| `store.clear_reconcile_cache` | 1 | 步骤 | `aigit request --stream` 在每条请求之间清掉内核句柄的核对缓存，现有请求无对应参数 |
| `upgrade::run` | 1 | 步骤 | 过渡：将格式 1 中心升级到格式 2（请求接口须先打开格式 2 中心，无法做成请求）；删除条件：`/srv/aigit` 换上格式 2、之后出过一个稳定包，连同升级代码、测试和样本一起删 |
| `request::PROTOCOL` | 2 | 借 | `aigit request` 在正常应答和拒绝报错里声明中心支持的协议号 |
| `request::check` | 1 | 借 | `aigit request` 在打开中心之前先校验请求协议号与合法性 |

## 四类的定义

- **记号**：命令行把自己的进度存在内核的库里。已全部搬进 `<数据目录>/cli/state.db`，当前为 0 处。
- **读**：直接读内核的数据。剩余 4 处均集中在把手里，因现有请求缺少对应字段或过滤。
- **步骤**：直接推内核里面的步骤。除打开中心与 `request::handle` 外，剩余 3 处因现有请求缺少对应入口或参数。
- **借**：借内核里跟着 `request` 走的协议号常量与请求预检函数。

## 怎么让它变少

- 读的和步骤里标明缺口的 7 处，后续内核接口评审过 `AGENTS.md` 三问后补进请求，再把把手里的包装和内核对应的 `pub` 函数一起删掉。
- 打开中心、`request::handle`、`request::PROTOCOL`、`request::check` 是命令行和内核之间的固定边界。

先后见 `../plan.md` 第 3 步。
