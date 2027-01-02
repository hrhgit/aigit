# aigit review 查找分散在多处的逻辑

修改一个判断时，先找出还有哪些入口在做相似的决定。比如状态列表和提醒发送都排除过期项，
发送还要检查收件人。可以考虑共用过期判断，收件人检查仍然留在发送处。

`aigit-review` 是独立命令。按需运行，只读当前 Git 工作目录和版本记录。
不需要运行 `aigit setup`，不注册检查，不发提醒，不阻止落地，也不启动智能体或改代码。

它分成两层。语言层读取源码，把函数、条件、调用、连续语句和字段更新转成统一事实；
查找层只处理这些事实，所以同一套查找规则可以用于多种语言。以前先做 Rust，是因为最初的
语法读取和字段更新规则只写了 Rust 版本，和查找规则混在一起。这是实现范围的限制，不是
这些查找方法只能用于 Rust。

## 使用

```sh
aigit review
aigit review --json
aigit review --base HEAD^
aigit review --all --json
aigit review --language go --all
aigit review --language python --all
aigit review --language typescript
aigit -C /path/to/repo review
```

- 默认以当前工作目录的 `HEAD` 和 `refs/aigit/main` 的共同祖先为起点。
  没有 AIGit 主干时用 `HEAD`。还没有第一次提交时，当前文件都算新增。
- 比较的是现在磁盘上的内容。包含本分支相对起点的提交、已暂存和未暂存的最终结果，
  以及没被 Git 忽略的新文件。对照范围是当前整个仓库，包括同一文件里的其他函数。
- `--base <提交>` 直接指定起点。比如已提交后可以用 `--base HEAD^` 检查上次提交及之后的改动。
- `--all` 直接扫描当前整个工作目录，包含旧线索，不与历史比较。它和 `--base` 只能选一个。
- 默认扫描 Go、Rust、Python、TypeScript 和 JavaScript。`--language` 可以只选一个语言组：
  `go`、`rust`、`python` 或 `typescript`。JavaScript、JSX 和 TSX 归入 `typescript` 组。
- 混合扫描时只在同一语言组内比较。不会把 Python 的条件和 Rust 的条件直接当成同一条规则。

在源码目录可单独构建并试用。运行时无需另装 Go、Python、Node.js 或 `aigit-graph` 程序。

```sh
cargo build --locked --release -p aigit-review
PATH="$PWD/target/release:$PATH" aigit review --json
```

## 如何读结果

| JSON 中的 `kind` | 看到的证据 | 需要核对的事 |
|---|---|---|
| `diverged` | 两个函数曾共同检查至少两个条件，一侧改后只剩一部分相同，另一侧还保留原判断 | 是否漏改一个入口，或两处确实需要不同规则 |
| `condition` | 至少两个条件共同出现，可包含简单局部变量、提前返回和否定写法 | 是否在同一时点检查同一对象，各自的附加条件能否保留 |
| `updates` | 同一对象上至少两个字段的写法重复，可以不相邻、顺序不同 | 哪些状态必须一起更新，顺序是否影响结果 |
| `statements` | 连续至少两句写法相似，允许局部变量改名 | 是否共用同一业务步骤，或只是常见的初始化、出错处理 |

建议智能体先看改变了哪些条件，再读两边的调用处和相关测试。只有能说清以后为什么要一起改时，
才考虑复用现成函数或提取共同部分。不同入口需要的例外留在调用处。报告有线索时命令仍正常退出。

`--json` 输出一个对象。成功时有 `ok`、`mode`（`changes` 或 `all`）、`language`、
`base`、`stats`、`skipped` 和 `findings`。找不到指定提交等运行错误返回非零退出码和 `error`。

- `language` 表示本次结果的语言组。单组扫描时是 `go`、`rust`、`python` 或 `typescript`，混合扫描时是
  `mixed`，没有可读文件时是 `none`。`languages` 列出实际参与扫描的组。
- `stats` 中的 `files` 和 `functions` 是实际解析数。没有相关改动时可以直接返回零。
  `changed_functions` 统计新增或源码有变的函数，`groups` 统计最后展示的线索组数。
- 每组有 `shared`、`shared_calls` 和 `sites`。`shared` 列出共同条件或字段。连续语句直接看原文。
  条件经过规整，例如 `a || b` 可以按两项都不成立的路径比较，不能照抄为替换代码。
- 每处有 `path`、`function`、`function_line` 和 `evidence`。片段的 `line`、`end_line` 从 1 开始，
  包括最后一行。`code` 保留原文。`extra` 列出本处附加条件，另占的行见 `extra_evidence`。
  `previous` 在单边变化时给出比较起点的原文和旧行号。
- `changed` 指这处匹配的判断或片段有变。只改函数旁边的日志、平移行号通常不会触发。
  全仓模式下 `changed`、`changed_functions` 和 `base` 都是 `null`。
- `shared_calls` 给出可能的共同调用。已有返回 `bool` 的判断函数还会在 `callers` 里列出可能调用它的函数，
  方便找可复用的实现。Go 从源码语法树提取调用，其他语言复用 [graph](graph.md) 的分析，按名字和调用方式寻找唯一目标，
  排除常用容器操作等容易混淆的调用。重名、外部库和方法所属类型仍可能造成错连或漏连。

## 范围和限制

支持的文件和测试文件过滤如下：

| 语言组 | 文件 | 跳过的常见测试文件 |
|---|---|---|
| `go` | `.go` | `tests/`、`testing/`、`testdata/`、`vendor/`、`*_test.go` |
| `rust` | `.rs` | `tests/`、`testing/`、`tests.rs`、`*_tests.rs`、`test_*.rs`、能识别的测试属性 |
| `python` | `.py` | `tests/`、`testing/`、`tests.py`、`test_*.py`、`*_test.py`、`conftest.py`、`.pyi` |
| `typescript` | `.ts`、`.mts`、`.cts`、`.tsx`、`.js`、`.mjs`、`.cjs`、`.jsx` | `tests/`、`testing/`、`*.test.*`、`*.spec.*`、`__tests__/`、`test/`、`types.d.ts` |

Go 检查具名函数和方法，方法名带接收者类型。支持短变量声明、提前返回、逐条字段赋值和递增递减。匿名函数不单独分析，包名和方法接收者的类型可能无法区分。

解析失败或二进制内容在 `skipped` 里列出路径、版本和原因。不同语言的语法差异仍由各自的
读取器处理，新增语言只需要增加一个读取器并把结果接到统一事实上，不需要重写查找层。
不会展开宏、完整推断类型或证明业务等价。改名或移文件可能被当作新增。
同一函数内的两处重复、只共同检查一项、整段删除或彻底改写的判断也可能漏掉。

默认模式和全仓模式都可能需要遍历全仓源码。结果按证据种类和匹配范围排序，全部输出。
不同方法可指向同一个问题。历史样本、误报和复核步骤见[实验记录](../../bench/dispersion/README.md)。
