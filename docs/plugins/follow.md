# 替 aigit 写文件：`aigit.followCommand`

主干的新内容自动并进一个工作目录时（`../core/workdir.md` 的“工作目录跟上主干”），平时是 aigit 自己写文件。有的目录 aigit 不该自己写：写时复制的目录（写进去的每个文件都会被复制到上层，见 `../plus/cow/README.md`）、文件在别的机器上或容器里的目录。给这样的目录配一个程序，写文件这一步交给它；什么时候并、能不能并，还是 aigit 判断。

```sh
git config extensions.worktreeConfig true            # 一个仓库开一次（git 的 worktree 配置）
git -C <目录> config --worktree aigit.followCommand 'aigit-readfs cow follow --layer /srv/layers/w2'
```

- 配在这个工作树自己的配置里（`git config --worktree`），别的目录不受影响。不配时什么都不变。
- 值是一行命令，照 git 跑 `core.editor` 的样子交给 `sh -c`（Windows 上是 git 带的 sh）。
- `aigit.followTimeout`：最多等多少秒，默认 120，读仓库的配置。到时连同它起的进程一起杀掉。

## 什么时候被叫

和 aigit 自己写文件是同一个时机、同一套判断，一条都不少：这个目录没人在用（没有 aigit 命令在跑、没有 `land` 在等、没有 `aigit hold` 占着、没有做到一半的 git 操作或并入），主干改到的文件里没有一个是这个目录自己改了的，也没有冲突。不满足就不叫，等主干下一次动。

运行的目录是这个工作目录，环境照 `environment.md` 的规则准备（有 `AIGIT_EXE`、`AIGIT_DIR`、`AIGIT_LOCKS`，没有 `GIT_DIR` 这些指路的 git 变量）。被叫时持有哪些锁、回调里再调 `aigit` 的规则见 `../core/main-branch.md` 的“锁顺序”。

自动跟主干时调用，包括 `publish --catch-up` 补跟自身落地的每一步。目录里自己运行 `aigit sync`、`aigit merge`、`aigit abandon` 时，文件照旧由 aigit 写（要合并、要写冲突标记，这些程序做不了）。

## 标准输入

一个 JSON 对象，一行。字段只加不改：

```json
{"dir":"/home/a/w2","git_dir":"/home/a/repo/.git/worktrees/w2",
 "head":"3f1c…","old_main":"3f1c…","new_main":"9a07…",
 "tree":"5be2…","paths":["src/a.rs","src/new.rs"]}
```

| 字段 | 意思 |
|---|---|
| `dir` | 工作目录 |
| `git_dir` | 它的 git 目录 |
| `head` | 这时的 HEAD |
| `old_main` | 文件现在基于主干的哪个提交 |
| `new_main` | 要并进来的主干提交 |
| `tree` | 写完以后整个目录该是的树（新主干加上这个目录自己的修改） |
| `paths` | 要写的路径：从现在的文件到 `tree` 变了的那些（增、改、删都在里面），都是主干改到的 |

程序按 `paths` 写文件，内容取自 `tree`。如果两边已经做了同一项修改，`paths` 可以为空。程序仍会收到 `old_main` 和 `new_main`，例如用来更新写时复制的下层、清掉已落地主干的删除记录。撤回落地也按这条规则推进。

## 做没做完，看文件

aigit 叫程序之前，先在目录的 `aigit-work.json` 里记下这次跟随（`following`）：分支、HEAD、要并进来的主干、写前和写后的树（`from`、`to`），以及要核对的路径 `paths`（交给程序写的路径，加上目录自己改过、程序必须保留的路径；两组都空时不记，核对 `from..to`、`main..to` 和 `base..main` 三组路径的并集，三组并集仍为空时核对整棵树）。核对可发现程序写好了主干的新文件，却覆盖了独立的本地修改。

程序退出非 0 或超时，这次跟随失败，`catch_up_error` 记录原因（记当前主干而非中间步提交）。不管成败，记录留到文件给出结论为止：

| 文件显示 | 怎么办 |
|---|---|
| 程序退出 0，核对的路径都和 `tree` 一样，分支和 HEAD 没动 | 这一步完成：aigit 把 HEAD 挪到这一步的目标（自己提交过的接一个合并提交）、对齐 git 的索引（没变的文件留着原来的文件信息，不用重读）、记下 `caught_up_from` 与 `caught_up_steps`/`caught_up_step_list`，和自己写完文件以后一样，清掉记录 |
| 交给程序的路径都还是写前的内容（确实什么也没写） | 清掉记录，别的都不动，等主干下一次动再叫 |
| 写了一部分；或者程序失败了，文件看着却写完了（它的其他活，比如换下层，没法从文件核实） | 保留记录（失败时记 `failed`），别的都不动。等主干下一次动时，分支和 HEAD 没动、交给它的路径每个都还是写前或写后的内容，就用同一份输入再叫一次，做完再接着走后面的步 |
| 某个路径既不是写前也不是写后的内容（之后又被改过，或写到一半被截断），或者核对的本地修改被盖掉了 | 保留记录，不再叫程序写（再写会盖掉后来的内容） |
| 分支切换了，或 HEAD 被改动 | 不自动快进。目录的基线已经包含这次的主干（比如 `sync`、`git merge` 并进来了），或者交给它的路径都还是写前的内容，才清掉记录；否则保留 |

记录留着的时候，写进来的那部分是主干的内容，不算这个目录的修改：

- `publish` 不发布，报 `stale_follow`，说出要并的主干、当时的分支和 HEAD、现在的分支和 HEAD、涉及的路径（`--json` 的 `data` 带 `following`、`branch`、`head`、`now_branch`、`now_head`、`paths`）。
- 出路是在这个目录里运行 `aigit sync`：aigit 自己三方合并把主干并进来（不叫程序），之后的编辑和无关的暂存项照常保留，基线包含这次的主干后清掉记录，再发布；有冲突时照 `sync` 的规则停下。重复运行没有副作用。`abandon` 放弃改动时也清掉记录。
- 这期间 `aigit status` 说 `following`（要并进来的主干提交）；除了上表里用同一份输入再叫一次，自动跟主干在这个目录停下，`catch_up_error` 说明原因。
- 核对时工作树不在（目录没了、已卸载或缺少 `.git`）：不下结论，报错记进 `catch_up_error` 并保留 `following`，等工作树回来再接着核对。

**中途被杀。** 叫它的那条命令在程序结束之后、看文件之前死了，记录还在：下一条在这个目录里干活的命令（`sync`、`publish`、`abandon`，或者下一次自动跟主干）先照上表看一次文件。恢复只有这一条路：对着记录看文件。程序自己被杀到一半也一样。旧版本写下的记录没有 `paths` 和 `failed`，照两组都空的办法核对，按没失败处理。

## 写的时候要注意

- 要快：aigit 一个一个目录地走，慢的程序拖着后面的目录。
- 可以再叫一次：同一份输入可能来第二次（上次被杀了，或者只写了一部分）。已经是 `tree` 样子的路径再写一遍也得对。
- 只写 `paths` 列出的文件。其余文件里的本地修改应当保留。
- `aigit-readfs cow follow` 是一个现成的例子（`../plus/cow/follow.md`）。
