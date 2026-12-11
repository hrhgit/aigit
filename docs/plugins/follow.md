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

程序退出非 0 或超时，这次跟随失败，`catch_up_error` 记录原因（记当前主干而非中间步提交）。程序退出 0 后，aigit 对照 `tree` 核对交给程序的路径和目录自己改过的路径；两组都空时核对 `from..to`、`main..to` 和 `base..main` 三组路径的并集，三组并集仍为空时核对整棵树。核对可发现程序写好了主干的新文件，却覆盖了独立的本地修改。

- 都是：这一步完成。aigit 把 HEAD 挪到这一步的目标（自己提交过的接一个合并提交）、对齐 git 的索引（没变的文件留着原来的文件信息，不用重读）、记下 `caught_up_from` 与 `caught_up_steps`/`caught_up_step_list`，和自己写完文件以后一样。
- 不都是：算没并成，把原因记进这个目录自己的 `catch_up_error`（在那个目录里 `aigit status` 看得到，不漏到当前命令的 stderr），别的都不动，等主干下一次动再叫。写了一半的那些路径，在 aigit 看来就是这个目录自己的修改，恰好和主干改得一样，不挡路（`../core/workdir.md`），下次只叫它写剩下的。
- 核对时工作树不在（目录没了、已卸载或缺少 `.git`）：不下结论，报错记进 `catch_up_error` 并保留 `following`，等工作树回来再接着核对。

**中途被杀。** aigit 在叫程序之前，先在目录的 `aigit-work.json` 里记下这次叫了它（`following`）。叫它的那条命令在程序结束之后、看文件之前死了，记录还在：这期间 `aigit status` 说 `following`（要并进来的主干提交）；下一条在这个目录里干活的命令（`sync`、`publish`、`abandon`，或者下一次自动跟主干）先照上面一样看一次文件，接着做完或者扔掉记录。恢复只有这一条路：对着主干看文件。程序自己被杀到一半也一样。

## 写的时候要注意

- 要快：aigit 一个一个目录地走，慢的程序拖着后面的目录。
- 可以再叫一次：同一份输入可能来第二次（上次被杀了）。已经是 `tree` 样子的路径再写一遍也得对。
- 只写 `paths` 列出的文件。其余文件里的本地修改应当保留。
- `aigit-readfs cow follow` 是一个现成的例子（`../plus/cow/follow.md`）。
