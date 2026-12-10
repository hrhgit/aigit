# 命令行和内核之间的线

线画在内核库 `aigit-core` 的边上。外面是命令行这一层（`crates/aigit/src`）和各插件，来往的接口是请求（见 `../plugins/kernel-interface.md`）。命令行这一层和内核编在一个程序里，现在有不少地方不走请求、直接用内核库里的东西；这份清单把它们记齐，由测试 `crates/aigit/tests/kernel_line/` 守住：只许少，不许多。

不数五样：`git`（含 `store.git` 和 `Git` 等类型）、`platform`、`error`（`Error`、`Result`、`err`）、`trailers`、`names`。它们是命令行借来用的库，不碰内核的状态。

## 怎么数

- 扫 `crates/aigit/src` 下全部 `.rs`，先去掉注释、字符串和 `#[cfg(test)]` 条目。
- 数 `store.<名字>`：`<名字>` 从内核 `Store` 的 `pub` 字段与所有 `impl Store` 的 `pub fn` 自动提取（不含 `store.git`）；允许前缀与 `.` 两侧空白换行；命令行里 `Store` 参数和 `let` 绑定只许叫 `store`。
- 数按路径用内核模块里的东西：写全的 `aigit_core::<模块>::<名字>`、经 `use`（含花括号、嵌套、`as`、`self`、根重导出及命令行模块 `pub use` 转导出）引入的模块和条目，统一记成 `<模块>::<名字>`（只到类型、函数、常量层）。`use` 行本身和被局部变量遮住的名字不数，签名里的类型算一处，上面五样不数。
- 测试逐行核对清单和代码处数完全相等：多了或少了都会失败，并给出对应改法。

## 清单

| 用到的 | 几处 | 哪一类 |
|---|---|---|
| `store.meta` | 17 | 记号 |
| `store.set_meta` | 4 | 记号 |
| `store.cas_meta` | 3 | 记号 |
| `store.delete_metas` | 3 | 记号 |
| `store.dir_meta_migrated` | 1 | 记号 |
| `store.init_meta_to_last_event` | 1 | 记号 |
| `store.legacy_dir_metas` | 1 | 记号 |
| `store.set_metas` | 1 | 记号 |
| `store.dir` | 28 | 读 |
| `store.main_branch` | 21 | 读 |
| `store.machine_id` | 7 | 读 |
| `store.changed_paths` | 6 | 读 |
| `publish::VersionMeta` | 4 | 读 |
| `store.change_versions` | 4 | 读 |
| `events::last_event` | 3 | 读 |
| `store.policy` | 3 | 读 |
| `store.resolve_change` | 3 | 读 |
| `advance::configured_landings_from` | 2 | 读 |
| `dropped::carried` | 2 | 读 |
| `events::scan_kinds` | 2 | 读 |
| `dropped::carrier_count` | 1 | 读 |
| `dropped::lost_between` | 1 | 读 |
| `events::Ask` | 1 | 读 |
| `events::events` | 1 | 读 |
| `store.attached_on` | 1 | 读 |
| `store.attached_to` | 1 | 读 |
| `store.change_meta` | 1 | 读 |
| `store.change_state` | 1 | 读 |
| `store.has_landing` | 1 | 读 |
| `store.has_queue_work` | 1 | 读 |
| `store.live_landed_heads` | 1 | 读 |
| `store.take_dropped` | 1 | 读 |
| `store.take_refresh_errors` | 1 | 读 |
| `store::LocalOrigin` | 1 | 读 |
| `store::Store` | 182 | 步骤 |
| `locks::LockGuard` | 12 | 步骤 |
| `store.reconcile_for_write` | 6 | 步骤 |
| `store.reconcile` | 4 | 步骤 |
| `store::lock_at` | 4 | 步骤 |
| `locks::check_not_held` | 3 | 步骤 |
| `store.durable_to` | 3 | 步骤 |
| `store.merge3` | 3 | 步骤 |
| `store::try_take` | 3 | 步骤 |
| `overdue::Limits` | 2 | 步骤 |
| `request::handle` | 2 | 步骤 |
| `store.apply_legacy_dir_origins` | 2 | 步骤 |
| `store.record_dir_connected` | 2 | 步骤 |
| `store::LegacyOrigin` | 2 | 步骤 |
| `advance::Ask` | 1 | 步骤 |
| `advance::advance` | 1 | 步骤 |
| `overdue::Look` | 1 | 步骤 |
| `overdue::alarms` | 1 | 步骤 |
| `overdue::look` | 1 | 步骤 |
| `overdue::raise` | 1 | 步骤 |
| `queue::run` | 1 | 步骤 |
| `store.clear_reconcile_cache` | 1 | 步骤 |
| `store.record_branch_apart` | 1 | 步骤 |
| `store::MAIN` | 18 | 借 |
| `store::test_pause` | 17 | 借 |
| `store::now` | 12 | 借 |
| `store::failpoint` | 9 | 借 |
| `hook::Program` | 7 | 借 |
| `hook::check_plain` | 6 | 借 |
| `hook::Places` | 4 | 借 |
| `hook::plain` | 4 | 借 |
| `hook::programs` | 4 | 借 |
| `store.config_secs` | 4 | 借 |
| `hook::Called` | 3 | 借 |
| `hook::events_key` | 3 | 借 |
| `hook::run` | 3 | 借 |
| `hook::scratch` | 3 | 借 |
| `hook::sweep` | 3 | 借 |
| `store::usable_dir` | 3 | 借 |
| `hook::names` | 2 | 借 |
| `hook::program_key` | 2 | 借 |
| `hook::tail` | 2 | 借 |
| `publish::parse_label` | 2 | 借 |
| `queue::KEY` | 2 | 借 |
| `queue::POINT` | 2 | 借 |
| `request::PROTOCOL` | 2 | 借 |
| `store.new_id` | 2 | 借 |
| `hook::IN_PLUGIN_STATUS` | 1 | 借 |
| `hook::Ran` | 1 | 借 |
| `hook::as_command` | 1 | 借 |
| `hook::find_plugin` | 1 | 借 |
| `hook::locate` | 1 | 借 |
| `hook::plugin_paths` | 1 | 借 |
| `queue::IN_LINE` | 1 | 借 |
| `queue::WORKED_ON` | 1 | 借 |
| `queue::is_in_line` | 1 | 借 |
| `queue::is_worked_on` | 1 | 借 |
| `request::check` | 1 | 借 |

## 四类的定义

- **记号**：命令行把自己的进度存在内核的库里。`store.meta`、`set_meta`、`set_metas`、`cas_meta`、`delete_metas` 这一组读写杂项记录的都算（`main` 分支对到哪、每个插件的事件送到第几个、主干铺到哪）。
- **读**：直接读内核的数据。机器号、合并规则、改动的版本和标题、数据目录在哪、`main` 分支叫什么、有没有在排的请求。
- **步骤**：直接推内核里面的步骤。核对主干（`reconcile`、`reconcile_for_write`）、拿内核的锁（`locks::`）、叫队列跑（`queue::run`）、到点的事（`overdue::`）、把提交并进主干（`advance::`）、等落盘（`durable_to`）。
- **借**：借内核里的小工具，不读也不改内核的状态。找插件和跑插件的 `hook::`、取号、取时间、解析标签。

## 怎么让它变少

- 读的，改成发请求；请求里没有要的东西，先过 `AGENTS.md` 里往内核加接口的三问。
- 记号，搬到命令行自己的地方。
- 步骤，是接口缺的地方，收拾接口时补成请求。

先后见 `../plan.md` 第 3 步。
