# 命令

## 当命令用

有人运行 `aigit <名字> 参数…`，而 aigit 自己没有这条命令时，就运行 `aigit-<名字> 参数…`：在那个人所在的目录里，标准输入输出原样接上，你的退出码就是这条命令的退出码。

常见的用法是给插件带一条安装命令：`aigit <名字> install` 把上面两行配置写好，`aigit <名字> uninstall` 拿掉。aigit 自己不管插件的下载、版本和卸载。

注意第一个参数：`pre-land` 和 `on-event` 是 aigit 叫你时用的，自己的子命令不要取这两个名字。

`aigit --json <名字> 参数…` 也交给你 `--json`，放在最前面：你收到的是 `--json 参数…`，和别人写 `aigit <名字> --json 参数…` 一样。

## 自己去查、去做

插件要知道什么、要做什么，都是运行 aigit 的命令。所有命令加 `--json` 之后输出一个 JSON：

- 成功：`{"ok":true, …}`，内容直接在最外面一层。
- 失败：`{"ok":false,"error":"<错误码>","message":"<给人看的话>","data":{…}}`，退出码非 0。

常用的：

| 命令 | 给什么 |
|---|---|
| `aigit dirs --json` | 每个工作目录和它正在做的改动 |
| `aigit -C <目录> publish --json` | 记下这个目录现在的版本，不动任何文件。知道改了哪些文件时加 `--path <文件>`（可以写多个）：aigit 只看这些，不读整个目录。agent 的“改完文件”hook、监视文件的程序用这个；没说到的改动留到下一次不带 `--path` 的 `publish` 或者 `sync`、`land` |
| `aigit -C <目录> status --json` | 这个目录的改动、它现在和谁撞上了（`status.conflicts`）、排队的情况。和 `publish` 一样带着这个目录的 HEAD 在哪个提交（`head`）、文件基于主干的哪个提交（`base`），用不着再起一个 git 去问 |
| `aigit ls --json`、`aigit show <改动> --json` | 所有改动；一个改动的细节，包括它是从哪个目录交上来的（`dir`） |
| `aigit events --since <序号> --wait <秒> --json` | 自己按序号读事件，没有新事件时最多等这么久 |
| `aigit queue ls --json` | 队列 |
| `aigit plugin ls --json` | 登记了哪些插件，各自的情况 |
| `aigit request`，`{"op":"latest","ids":[…]}` | 一批改动各自最新的一版，按问的次序一个号一项，找不到的那项单独说（见 `docs/core/commands.md`）。要看很多改动时用它，不用一个一个 `show` |
| `aigit request`，`{"op":"enqueue",…,"files":3}` | 请求落地，落地提交第一行列出这次落地让主干变了的文件，最多 3 个 |
| `aigit request` | 从标准输入读一个 JSON 请求，做内核的一个操作。请求可以写 `"protocol":1`，说它按第几版的格式写；中心不认的版本报 `protocol`，什么也不做。回答里的 `protocol` 是中心认到的最新一版 |

运行 aigit 时用环境变量 `AIGIT_EXE` 里的那个程序：它就是叫起你的那个 aigit，不依赖 PATH 上有没有、是不是同一个版本。
