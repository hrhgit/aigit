# `aigit-mergedriver`：解掉“两边在同一处各插了几行”的假冲突

真 agent 跑的三圈（14 个任务，5 个并行）冲突共 10 次，全是两边在同一处各插几行（`aigit bigfile status` 的 `inserts`），都在一张命令登记表上：几个 agent 各往同一个位置加一条命令和一个函数。撞上的两个 agent 把 27%–52% 的 token 花在合主干、对齐上。这类冲突是机械的，交给确定的程序解，不另起 AI（`../ideas.md` 的“想过、不做的”）。

这个插件是一个 git 的合并驱动：git 合并一个两边都改了的文件时叫它。默认的内置规则只解“同一处两边都是纯插入”；配了懂语法的外部工具（比如 Mergiraf）时，有冲突先交给工具。

**名字。** 原来暂定叫 `aigit-syntaxmerge`。默认的规则只看行、不懂语法，懂语法的部分是可选的外部工具，所以叫它是什么：一个合并驱动，`aigit-mergedriver`。不叫 `aigit-merge`：`aigit merge` 是内核的命令，不会转给插件。

## 怎么接上

照 git 的做法：合并驱动是 git 配置里的一条命令（`merge.<驱动>.driver`），哪些文件用它看属性（`merge=<驱动>`）；属性里没写 `merge` 的文件用 `merge.default` 指的驱动。`aigit mergedriver install` 只写仓库的 git 配置并登记到 `aigit.status`（让 `aigit status` 汇总它的警报），不往主干提交任何东西：

```
merge.aigit-mergedriver.name   = aigit-mergedriver：两边在同一处各插了几行时两边都留
merge.aigit-mergedriver.driver = aigit-mergedriver driver %O %A %B %L %P %S %X %Y
merge.default                  = aigit-mergedriver
aigit.status                   = mergedriver
```

`install` 不管 git 版本统一写全 `%S %X %Y`（避免 git 2.43 与 2.44+ 机器算出的 `merge_rules` 指纹不一致）；旧版 git（< 2.44）原样传进来的 `%S`/`%X`/`%Y` 驱动当成未提供标签，改用平常的默认标签（`base`/`ours`/`theirs`）。已装过旧命令的仓库重跑 `aigit mergedriver install` 即可换成新命令。驱动按名字在 PATH 上找，和别的插件一样。`install` 一律写本仓库（`--local`）配置，并经 `aigit plugin add mergedriver --status` 登记到 `aigit.status`；`merge.default` 已经是别的驱动时不动它，按来源（本地或全局/外部）给出提示并报 `taken`。`install --no-default` 只写驱动定义并登记 `aigit.status`、不动 `merge.default`，供在 `.gitattributes` 或 `info/attributes` 里按文件启用。`uninstall` 撤掉本仓库里的 `merge.default`（只在指着它时）、`name`/`driver` 与 `aigit.status` 登记（保留 `merge.aigit-mergedriver.tool` 和已记下的日志），返回当前实际生效的 `installed` / `as_default`（若全局配置仍启用会在文字里说明）。注意：`aigit plugin remove mergedriver` 只撤内核里的 `aigit.status` 登记、不撤 `merge.*` 配置，此时合并驱动仍在生效，`aigit mergedriver status` 会报“登记不全（缺少 `aigit.status`）”；要整个卸掉请用 `aigit mergedriver uninstall`。

主干上有 `.aigit/config` 时，`merge.default` 由仓库定，默认用这个驱动，`install` 不写它。要全仓库不用，运行 `aigit settings off merge.default`，见[统一设置](settings.md)。

在 git 2.56 上核实过：

- 内核的合并（`git --attr-source=<主干的树> merge-tree --write-tree`）照用 `merge.default` 指的驱动，也照用 `$GIT_DIR/info/attributes` 里写的 `merge=<驱动>`：`--attr-source` 只换掉工作目录里的 `.gitattributes`，`info/attributes` 照样管用。
- 主干的 `.gitattributes` 给某个文件写了 `merge`（`merge=union`、`merge=text`、`-merge`、`binary`），驱动碰不到它，照属性办。

**为什么用 `merge.default`，不用 `info/attributes`。** 两样都不用往主干提交。`info/attributes` 里写 `* merge=aigit-mergedriver` 优先级最高，会盖掉主干 `.gitattributes` 里负责人写的 `merge=union`、`binary` 这类；`merge.default` 只管没写 `merge` 的文件，负责人写的照旧算数。

**一个改动改不了自己的合并规则。** 驱动和 `merge.default` 在 git 配置里，不在树里；属性只取自主干（`--attr-source`）。改动里改了 `.gitattributes`，落地之后才影响后面的合并。

**覆盖哪些文件。** 默认所有属性里没写 `merge` 的文件，不用配置。不想让它管的，在主干的 `.gitattributes` 里写 `<路径> merge=text`（照 git 平常的按行合并）；只在本机不想用，写进 `info/attributes`。二进制文件（含 NUL 字节）驱动不合，和 git 一样留着我方、算冲突。只让它管一部分文件：用 `aigit mergedriver install --no-default` 只装驱动、不设 `merge.default`，再在 `.gitattributes` 里给这些文件写 `merge=aigit-mergedriver`。

## 工作目录这一边

配置在 git 的公共目录里，各个工作目录共用，所以用得上同一个驱动：

- `aigit sync`、`aigit merge`、自动跟上主干、`main` 分支和主干对齐，用的都是内核那一个合并，驱动照用。
- agent 自己在工作目录里跑 `git merge aigit/main`：git 读同一份配置，驱动照用（测试里核实过）。我方是它的 HEAD、对方是主干，和落地时同一个方向，合出来的顺序和落地时一样。不同的只有属性：git 自己的合并读工作目录里的 `.gitattributes`，不是主干的，这个改动改过 `.gitattributes` 时两边可能不一样。
- `git merge -X ours` / `-X theirs`：git 不把 `-X` 传给外部驱动。装上之后，驱动管的文件上这两个选项不起作用，有冲突照样留标记。

## 解什么、不解什么

git 对两边都改了的文件都叫驱动，不管合不合得上。驱动先照 git 平常那样按行合（`git merge-file --diff3`）：合得上就是它，什么都不记，和没装一样。有冲突块时：

1. 配了外部工具，先交给它。合好了就用它的结果。
2. 工具没合好、找不到，或没配，用内置规则。工具在 `%A` 里留下的半截结果先放回原样。
3. 还剩冲突块就返回 1，结果写回 `%A`（解掉的块已经合上，剩下的照 `merge.conflictStyle` 留标记，标记长 `%L`），交回作者，和 git 平常报冲突一样。

**内置规则**只看一种冲突块：基础那一段为空，两边各插了几行。不分语言。基础文件本身为空（比如两边各自新建同名文件的 add/add 冲突），或整个合并结果只有一个没有上下文正文的冲突块时，不适用内置规则：可先试已配置的外部工具，没配或失败就保留冲突标记、返回 1。

- 两边插的一样：只留一份。git 自己的按行合并已经这样做，这种不会成为冲突。
- 一边插的正好是另一边插的开头或结尾的整几行（两边都加了同一行 import，一边又多加一行）：留长的那份，不重复。
- 别的：两边都留，**对方（`%B`，合进来的那一边）在前，我方（`%A`）在后。** 落地时我方是这一版、对方是主干；并主干、`git merge aigit/main` 时对方也是主干。主干上已有的行不动，后来的接在后面，合出来的顺序就是落地的先后，和“一个 agent 按落地顺序一件件做完”一样；同一份冲突每次合都得同样的结果。

基础那一段不为空的冲突块（改了同一行、一边改了一行另一边紧挨着插、一边删一边改）原样留着。

**为什么不直接用 git 的 `merge=union`。** union 把所有冲突块都合成“两边都留”，包括两边把同一行改成不同内容的：旧行的两个新版本都留下，不报冲突，悄悄合错。这里只解两边都是纯插入的块，别的照常报冲突、交回作者。union 适合只往末尾加的清单文件（`bigfile.md` 的建议），不能当默认。

## 外部工具

```
git config merge.aigit-mergedriver.tool 'mergiraf merge --git %O %A %B -p %P -l %L -s %S -x %X -y %Y'
```

一行命令，按空白分成参数（带空格的路径或参数可用单引号、双引号或 `\ ` 括起/转义），不经过 shell（各个系统一样）；`%O %A %B %L %P %S %X %Y` 照 git 的合并驱动换掉，`%%` 是一个 `%`。工具照 git 合并驱动的约定做：结果写进 `%A`，退出码 0 是合好了。它的标准输出和标准错误驱动收下不往外传：内核的合并把 `git merge-tree` 的标准输出当结果读，驱动多说一行就读错了（工具失败时说的话记进记录）。工具没有时间限制，和 git 叫驱动一样；Mergiraf 自己有超时（`-t`，到时间退回按行合并）。

只有按行合有冲突的文件才交给工具，按行合得上的文件不交，结果和没装一样。

用真的 Mergiraf 0.20 试过（测试里有，PATH 上没有 `mergiraf` 时跳过）：

| 冲突 | 内置规则 | Mergiraf |
|---|---|---|
| Python 字典同一处各加一项、文件末尾各加一个顶层函数（三圈撞上的那种） | 解 | 不解（它把 Python 只有 import 当成可交换的） |
| Rust 文件末尾各加一个函数 | 解，对方在前 | 解，我方在前 |
| 各加一行 import | 解 | 解 |
| 一边改了一项，另一边紧挨着加一项 | 不解 | 解 |
| 同一个调用各加一个参数（同一行） | 不解 | 解 |
| 把同一行改成不同内容；一边删、一边改 | 不解 | 不解 |

所以配了 Mergiraf 也要留着内置规则：三圈撞上的那种它解不了。一个文件里同时有“只有工具解得了的块”和“只有内置规则解得了的块”时，工具整体失败、内置规则也剩下块，整个文件交回作者，不拼两边的结果。Mergiraf 会在自己的缓存目录里留每次合并的记录（给 `mergiraf review` 用）。

## 风险和兜底

两段插入并在一起，语义上可能不对：顺序有要求的地方（一串按先后判断的条件、中间件的注册顺序），两个同名定义，并在一起的代码互相不认识。这和 git 平常把不同位置的修改合在一起是同一类风险，只是挨得更近。兜底照 `README.md` 的“不做的”：落地后 `aigit-test` 在主干上测，坏了往前修，不自动撤回。驱动解掉的每一份冲突都有记录，能查到是哪次合并、哪个文件。

## 记录和 `status`

驱动在有冲突块时记一行，放在数据目录下的 `mergedriver/log.jsonl`：`time`、`path`、`key`、`by`（`tool`、`inserts`，没解掉是 `null`）、`solved`、`left`（内置规则解掉、留着的块数）、`binary`、`tool`（`name`，`result` 是 `merged`、`failed` 或 `missing`，`said` 它说的话）。写入在 `log.lock` 排他锁下完成大小检查、原子改名轮转（单文件超过 1 MiB 时直接改名覆盖 `log.jsonl.1`，只保留最近两份）与单行追加，`status` 读取在共享锁下依次读 `log.jsonl.1` 和 `log.jsonl`，拿不到锁或写失败只往 stderr 发警告、不影响合并结果。没 `aigit init` 过的仓库不记。

同一份冲突会被合好几次：内核算两个改动之间的冲突、算和主干的冲突、落地时做候选，各合一次，两个改动之间算时谁当我方还不一定。所以 `key` 按文件名和三边的内容算，两边对调也是同一个；数的时候同一个 `key` 只算一次，按最后一次的结果。

`aigit mergedriver status --json`：

| 字段 | 意思 |
|---|---|
| `installed` | 全部登记到位：`aigit.status` 已登记、驱动命令已配置，且 `merge.default` 指着它或 `.gitattributes` / `info/attributes` 里写了 `merge=aigit-mergedriver` |
| `as_default` | `merge.default` 指着它且驱动已配置好 |
| `default`、`driver`、`tool` | 这三项配置现在的值 |
| `registration` | 经 `aigit-plugin-kit` 核对的逐项登记结果（`complete`、`any`、`present`、`missing`、`fix`）；缺哪处就列哪处 |
| `calls` | 记了几行（驱动被叫、有冲突块的次数） |
| `merges` | 见过几份冲突（按 `key` 去重，不算二进制） |
| `solved`、`by_tool`、`by_inserts` | 解掉了几份，其中工具解的、内置规则解的 |
| `left` | 交回作者的 |
| `binary` | 二进制文件，没合 |
| `files` | 每个文件：`path`、`merges`、`solved`、`by_tool`、`by_inserts`、`left`、`last`（最近一次的时间），解掉多的排前面 |
| `alarms` | 配了工具、最近几次都找不到它且当前仍找不到：`kind` 是 `tool_missing`，`since` 从第一次找不到算；工具装好、改配为可找到的程序或合并跑通后立刻撤掉 |
| `held` | 总是空的：这个插件不给 agent 交话 |

## 配置

| 配置 | 默认 | 管什么 |
|---|---|---|
| `merge.aigit-mergedriver.tool` | 没有 | 外部工具的命令，见上 |
| `merge.conflictStyle` | git 的默认 | 交回作者的冲突块风格：`diff3` 写基础段，`zdiff3` 还将两边共同的前缀/后缀行移出冲突标记 |
| `merge.default`、`merge.aigit-mergedriver.*` | `install` 写 | 见“怎么接上” |
| `aigit.status` | `install` 登记 | `aigit status` 问情况，汇总 `tool_missing` 等警报 |

## 性能

驱动只在两边都改了同一个文件时被 git 叫起，一个文件起一个 `git merge-file`；有冲突块时再起两个 git（找仓库、读配置），配了工具再起工具。`install`、`uninstall` 只读写本仓库的几项配置，不扫仓库。`status` 读最近两份记录文件（每份上限 1 MiB），耗时有上界。

## 要内核知道的

**内核记着合过的结果，按三棵树和合并规则认**（`../core/merge.md`）。`install`、`uninstall` 写的驱动配置以及外部工具 `merge.aigit-mergedriver.tool` 都在 `merge.*` 里，改了之后下一条命令就会因 `merge_rules` 指纹变化扔掉记下的合并、重算冲突，多机同步的规则核对也能查出工具差异。内核合并要求 git 2.45 以上并用 `git --attr-source` 读对方树的 `.gitattributes`，主干 `.gitattributes` 里写的 `merge` 属性与 `info/attributes` 都算数。

## 以后

- lockfile、生成的代码、格式化这类，不在合并时解：在合并后的树上重新生成，经“别人替作者发了新版本”（`../core/workdir.md`）交回去。
- 和 `aigit-crosscheck` 分开：一个改合并结果、管假冲突，一个只提示、管漏掉的冲突，要能单独关掉（`../ideas.md` 的“想过、不做的”）。以后都用上语法树时可以共用一个解析的库。
- 再跑几圈，看 `status` 里 `by_inserts`、`left` 的数和落地后测试坏了几次，再定要不要默认配一个外部工具。
