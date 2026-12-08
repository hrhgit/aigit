# 写一个 aigit 插件

这份说明给写插件的人看。为什么这样设计见 `docs/core/plugins.md`；这里只讲怎么写。

## 插件是什么

一个叫 `aigit-<名字>` 的程序，放在 PATH 里的某个目录下。用什么语言写都行。名字是一个普通的词：字母、数字和 `-`、`_`、`.`，以字母或数字开头。

它和 aigit 之间有四种来往，哪一种都不用改 aigit：

| 来往 | 怎么接上 | aigit 怎么叫它 |
|---|---|---|
| 落地前被问放不放行 | `aigit plugin add <名字> --pre-land` | `aigit-<名字> pre-land`，标准输入是候选的 JSON |
| 有事件时被告诉 | `aigit plugin add <名字> --on-event` | `aigit-<名字> on-event`，标准输入一行一个事件 |
| 当命令用 | 不用登记 | 有人运行 `aigit <名字> 参数…`，参数原样转给它 |
| 自己去查、去做 | 不用登记 | 它自己运行 aigit 的命令，加 `--json` |

一个插件可以只用其中一种，也可以几种都用：aigit 叫它的时候第一个参数说明是哪一种，程序按第一个参数分开处理就行。

最小的例子，三种都接上了（`aigit-log`）：

```sh
#!/bin/sh
case "$1" in
pre-land) cat >> /tmp/aigit-log.txt; exit 0 ;;   # 放行
on-event) cat >> /tmp/aigit-log.txt ;;           # 退出码 0：接住了
*) echo "aigit-log 被当成命令运行，参数：$*" ;;
esac
```

```sh
git config --add aigit.preLand log
git config --add aigit.onEvent log
aigit log hello        # 输出：aigit-log 被当成命令运行，参数：hello
```

## 落地前被问：`pre-land`

一个改动要落地时，aigit 先在暂存的地方把它和当前主干合好（这叫候选），再问每个登记的程序放不放行。标准输入是一个 JSON：

```json
{"attempt":1,
 "base":"0f9cb57da70f7b56123afc09e82dda823b030c0d",
 "candidate":"113b64b76efd8b16b8f84c085110b4eada71c68e",
 "change":{"id":"479a3c5554d02e64ac5660cee5803b83","labels":{},"name":"demo","title":"a 的改动"},
 "entry":1,
 "main":"0f9cb57da70f7b56123afc09e82dda823b030c0d",
 "paths":["f.txt"],
 "stage":"land",
 "tree":"51b5483e430ff3cab50f89f10d48319345fcfbfb",
 "version":"37f919acbc33bea1c8e4b2a6189502e44e26b890"}
```

| 字段 | 意思 |
|---|---|
| `candidate` | 候选提交：放行之后主干就指向它。要跑测试，把它检出来跑 |
| `main` | 当前主干的提交 |
| `version`、`base` | 作者发的那一版，和它的基线 |
| `paths` | 这个改动涉及的文件 |
| `change` | 改动号、作者的名字、三段名字 `who`、标题、标签 |
| `who` | 这次候选的三段名字（`name`、`email`、`machine`、`machine_id`、`agent`，见 `docs/core/names.md`）；落地时同 `change.who`，撤回时是发起撤回的一方 |
| `entry` | 这次落地请求在队列里的号 |
| `attempt` | 第几次试（主干被别人抢先动了会重做候选再问） |
| `reverts` | 平常是 `null`。这次是撤回一次落地时，是被撤回的那次落地在主干上的提交；`change`、`version` 是那次落地的改动和版本，`candidate` 是把它拿走之后的主干 |

回答三种之一：

- **放行**：退出码 0。
- **不放行**：退出码非 0，输出的文字作为原因退回作者，前面带上你的程序名。也可以在标准输出写 `{"decision":"deny","reason":"…"}`，原因就是 `reason`。
- **还要等**：在标准输出写 `{"decision":"pending","reason":"…"}`，退出码 0。这个请求停在一边，不挡后面的。等的那件事办完了，运行 `aigit queue retry <号>` 让它重问。

要知道的：

- 登记了几个程序时按配置里写的顺序一个一个问，前一个放行才问下一个。重问时从第一个重新问起，所以放行过的程序会被再问一次。
- 运行超过 `aigit.hookTimeout` 秒（默认 3600）算不放行。输出最多收 4 MB。
- 被问的时候 aigit 拿着队列的锁在等你。这时运行等结果的 `aigit land` 会被直接拒绝（错误码 `nested`）；`aigit land --no-wait` 可以。
- 运行的目录是数据目录；环境变量里有 `GIT_DIR`，所以 `git` 命令直接能用。
- 登记了名字却找不到程序：一律不放行。拿掉插件时记得把配置也拿掉。

## 有事件时被告诉：`on-event`

aigit 把发生的每件事记成一个事件，按序号排好。登记之后，新的事件会交给你。标准输入一行一个事件：

```json
{"change":"3c8a137cdc99d2845caafb79e62e3d2f","data":{"name":"demo","title":"b 的改动"},"kind":"opened","seq":3,"time":1796558845}
{"change":"3c8a137cdc99d2845caafb79e62e3d2f","data":{"base":"0f9cb57d…","seq":1,"tree":"c3434a30…","version":"e28fa2de…"},"kind":"version","seq":4,"time":1796558845}
{"change":"3c8a137cdc99d2845caafb79e62e3d2f","data":{"paths":["f.txt"],"with":"479a3c5554d02e64ac5660cee5803b83"},"kind":"conflict_found","seq":5,"time":1796558845}
{"change":"479a3c5554d02e64ac5660cee5803b83","data":{"paths":["f.txt"],"with":"3c8a137cdc99d2845caafb79e62e3d2f"},"kind":"conflict_found","seq":6,"time":1796558845}
```

（例子里的提交号截短了，实际是完整的。）每个事件有序号 `seq`、时间 `time`、种类 `kind`、是哪个改动的 `change`（和改动无关的是 `null`），其余在 `data` 里。凡是带改动号的地方都带有 `who`（三段名字，见 `docs/core/names.md`）；两个改动冲突的事件另带对方的 `with_who`。`aigit status --json` 的冲突（`status.conflicts`）里对方的名字原来叫 `who`，现在也叫 `with_who`，两个是同一个，用哪个都行。

| `kind` | 什么时候 | `data` 里有什么 |
|---|---|---|
| `opened` | 开始了一个新改动 | `name` 作者，`title` 标题 |
| `version` | 改动发了新的一版 | `version` 这一版的提交，`base` 基线，`tree` 版本的树，`seq` 第几版 |
| `conflict_found` | 改动和主干或另一个改动撞上了，或撞上的文件变了 | `with` 另一个改动（`null` 表示和主干），`paths` 撞上的文件 |
| `conflict_cleared` | 撞上的地方没有了 | `with` 同上，`paths` 是空数组 |
| `branch_apart` | 对齐时发现分支和主干有冲突或没有共同祖先。同一分支在同一提交上遇到同一种问题时只通知一次 | `name` 分支名，`at` 分支的提交，`main` 主干的提交，`kind` 是 `conflict` 或 `unrelated`，`paths` 是冲突文件（`unrelated` 时为空数组） |
| `enqueued` | 请求新入队、替换旧版本，或重试停在一边的请求 | `entry` 队列里的号。新入队和替换时有 `version`，替换时另有 `replaces`（旧版本的提交）。重试时有 `retry: true`；内核自己兜底重问时（`aigit.reaskAfter`）另有 `reask: true`。请求撤回时另有 `reverts`，被撤回的落地提交。请求把主干退回到某个提交时 `change` 是 `null`，`version` 是空的，另有 `to`（退回到哪个提交）和 `upto`（请求时的主干） |
| `candidate` | 候选做好了 | `entry`，`version`，`candidate`，`main` |
| `waiting` | 有程序说还要等 | `entry`，`version`，`message`。由登记的插件回答时有 `by`（插件名） |
| `queue_alarm` | 一个请求排上队超过 `aigit.queueAlarm` 还没离开队列，每个请求只记一次 | `entry`，`version`，`state`（现在卡在哪），`enqueued`，`waited`（排了几秒），`ahead`（前面几个），停在一边等时有 `by`、`message`；把主干退回的请求 `change` 是 `null` |
| `landed` | 落地了 | `version`，`main` 新的主干 |
| `reverted` | 一次落地被撤回了 | `landing` 被撤回的落地提交，`version` 它落的那一版，`main` 撤回它的提交，`reopened` 改动是不是因此重新打开 |
| `rejected` | 被退回 | `entry`，`version`，`reason`，`detail` 处理结果的详细信息 |
| `noop` | 内容已经在主干里 | `entry`，`version`，`reason`，`detail` |
| `canceled` | 请求被取消 | `entry` |
| `closed` | 改动结束 | `reason` |
| `landings_dropped` | 主干被人用 git 退回或改写，有还算数的落地不在主干里了（重读第一父提交这条线时发现）。和改动无关，`change` 是 `null` | `from` 原来的主干，`main` 现在的主干，`landings` 丢下的每次落地（`landing` 落地提交，`change`，`version`，`paths` 它改了的文件），`carriers` 已经并过这些内容的进行中的改动（`change`，`landings` 它带着的落地提交，`paths` 这些落地改了的文件）：它们的目录下次落地会把这些内容带回主干 |
| `main_advanced` | 主干动了 | `from`，`to`，`rewritten` 表示第一父提交线是否被改写。`external` 是第一父提交线上新增的非落地提交数（缺少 `Aigit-Change` 或 `Aigit-Version`；头一回撤回某次落地的撤回提交、把主干退回到某个提交的撤回提交不算），改写时为 `null` |

以后会有新的种类。不认识的种类跳过，不要当成出错。

规则：

- **从哪里开始。** 登记之后第一条 aigit 命令起的事件交给你（这条命令一开头做的事留下的也算），之前的不补。要看之前的，自己运行 `aigit events --since 0 --json`。
- **接没接住。** 退出码 0 表示这一批接住了，下次从后面的给。别的结果（退出码不是 0、崩溃、超过 `aigit.eventTimeout` 秒没结束，默认 60）都算没接住：这一批下次原样再给。
- **会重复。** 所以同一个事件可能给你不止一次。要么按 `seq` 记住处理到哪了，要么把处理写成做几遍都一样（见下面的建议）。交给你的序号已经落盘，断电后也不会被拿去给别的事件，所以按序号记位置是可靠的。还没交给任何人的最后几个事件，断电时可能丢掉，后来的事件会用上它们的序号；你没见过它们，所以不受影响。
- **会晚到。** 没有常驻服务：事件是留下它的那条命令结束后，由后台拉起的一个程序送的，一次最多 1000 个。没接住之后先放 `aigit.eventRetry` 秒（默认 60）再试，连着没接住就每次加倍，最长一小时；重试也要等后面有命令运行才发生。要按时重试，在外面定时运行 `aigit plugin run`。
- **你能做什么。** 这时 aigit 不拿着任何锁在等你，所以任何 aigit 命令都能运行，等结果的 `aigit land` 也行。
- **在哪里运行。** 仓库的 git 公共目录（一般是主仓库的 `.git`）。在这里直接运行 aigit 的命令找得到仓库。要在某个工作目录里做事，用 `aigit -C <目录> …`。

**建议：事件只当成“该去看看了”，真实情况去查。** 收到一批事件时，有的可能已经过时（比如撞上的那个改动刚刚落地了）。稳妥的写法是：事件里有自己关心的种类，就用 `aigit status --json` 之类的命令查现在的情况，按现在的情况做事。这样重复给、晚到都不会出错。下面的完整例子就是这样写的。

**从事件找到工作目录。** 事件里只有改动号。`aigit dirs --json` 列出这个仓库里每个用着 aigit 的工作目录和它正在做的改动：

```json
{"dirs":[
  {"branch":"aigit/a","change":null,"dir":"/work/demo/a","labels":{},"title":null},
  {"branch":"aigit/b","change":"3c8a137cdc99d2845caafb79e62e3d2f","dir":"/work/demo/b","labels":{},"title":"b 的改动"}],
 "ok":true}
```

`change` 是 `null` 表示这个目录现在没有进行中的改动。改动落地后很快就关了，`dirs` 里就对不上了；要找某个改动（包括关掉的）是从哪个目录交上来的，用 `aigit show <改动> --json` 的 `dir`：

```json
"dir":{"machine":"9f1c…","path":"/work/demo/b","git_dir":"worktrees/b","id":"52ad…","gone":false}
```

`gone` 是 `true` 时目录已经没了；是 `null` 时目录在别的机器上，这里看不出。

## 写给 `status` 看的话

查主干的插件（比如落地之后跑慢测试的）把结果写成主干提交上的 git notes，大家共用一个 notes 引用 `refs/notes/aigit`：

```
git notes --ref=aigit append -m "tests: pass" <主干上的提交>
```

用 `append` 而不是 `add`，几个插件写同一个提交时不会互相盖掉。`aigit status` 沿主干的第一父提交往回最多看 50 个，显示最新的一条有说明的（`main_note`：`commit` 哪个提交，`behind` 主干比它多走了几个提交，`text` 说明全文，`latest` 每个来源最后说的那一段；没有时是 `null`）。内核不读这些说明，它们只给人和 agent 看。

同一个提交上的说明是往后追加的：重测了、结果变了，就再 `append` 一段，前面的不改。`append` 在段和段之间空一行；每段第一行冒号前面的是来源（`tests: pass` 的来源是 `tests`）。`latest` 按来源各取最后一段（`source`、`text`），按说的先后排；给人看的 `status` 只说这些段的第一行，旧的不再显示。所以每段第一行用 `来源: 结果` 开头，同一个插件每次用同一个来源。

## 当命令用

有人运行 `aigit <名字> 参数…`，而 aigit 自己没有这条命令时，就运行 `aigit-<名字> 参数…`：在那个人所在的目录里，标准输入输出原样接上，你的退出码就是这条命令的退出码。

常见的用法是给插件带一条安装命令：`aigit <名字> install` 把上面两行配置写好，`aigit <名字> uninstall` 拿掉。aigit 自己不管插件的下载、版本和卸载。

注意第一个参数：`pre-land` 和 `on-event` 是 aigit 叫你时用的，自己的子命令不要取这两个名字。

`aigit --json <名字> 参数…` 也交给你 `--json`，放在最前面：你收到的是 `--json 参数…`，和别人写 `aigit <名字> --json 参数…` 一样。

## 插件的约定

不同插件对同一件事用同样的命令和字段名，调用方不用按插件分情况：

- **在哪个目录跑**：用 `aigit -C <工作目录> <插件> …`，内核会先切到那个目录再运行插件，插件不用自己再收 `--dir`。
- **`install` / `uninstall`**：调用 `aigit plugin add|remove <名字> --on-event`（或 `--pre-land`），加 `--json` 都输出 `{"ok":true,"installed":<bool>,"changed":<bool>}`。
- **`status --json`**：顶层固定给出 `alarms` 和 `held` 数组。有警报时放进 `alarms`，每项至少有 `kind`、`text`、`since`（Unix 秒）；有还没交到 agent 手里的话时放进 `held`，每项至少有 `dir`、`key`、`todo`、`paths`、`text`、`reason`、`since`（没有这个概念的给空数组）；`reason` 是 `waiting`（等时机），`aigit-agent` 还会给 `unconfirmed`（话看的版本或主干旧了、或者说话的插件在重新核对，等它确认）。插件可以再加自己的字段。`aigit status` 会并行调用已登记插件的 `status --json`（时限 `aigit.pluginStatusTimeout`，默认 2 秒）并汇总到 `plugins` 字段。
- **把话交给 agent**：统一运行 `aigit -C <工作目录> agent tell …`，不各自去接宿主（用法见 `../plus/agent/README.md`）。话是看了某样东西的某一版才得出的，就写明前提：看的是目录的某一版（比如查的是改动最新的一版）带 `--version <版本提交>`，看的是主干的某个提交（比如测的那个主干）带 `--main <主干提交>`。那样东西有了新的一版时先不说，等你确认：同一个键带着新的前提再说一次，或者不带 `--text`、只给新的 `--version` / `--main`；不成立了就 `--clear` 撤掉。重新核对要很久（比如跑测试）时先说 `--checking`，话一直等到你确认或撤掉，最多等 `aigit-agent.checkWait`。一直不来确认，过一会儿照常说并注明可能过时。说的事和这两样都无关，不带。规则见 `../plus/agent/premise.md`。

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

## 环境

| | 落地前被问 | 有事件时被告诉 | 当命令用 |
|---|---|---|---|
| 第一个参数 | `pre-land` | `on-event` | 用户给的 |
| 标准输入 | 候选的 JSON | 一行一个事件 | 用户的 |
| 运行的目录 | 数据目录 | git 公共目录 | 用户所在的目录 |
| `AIGIT_EXE` | 有 | 有 | 有 |
| `AIGIT_DIR`（数据目录） | 有 | 有 | 没有 |
| `GIT_DIR` | 有 | 没有 | 用户的 |
| `AIGIT_HOOK` | `pre-land` | 没有 | 用户的 |
| 时间限制 | `aigit.hookTimeout`，默认 3600 秒 | `aigit.eventTimeout`，默认 60 秒 | 没有 |
| aigit 在等你吗 | 在等，拿着队列的锁 | 不等 | 在等，不拿锁 |

数据目录里也可以直接放程序：`hooks/pre-land` 和 `hooks/on-event`。它们和登记的插件一样被问、被告诉，排在插件前面，但没有第一个参数。这是给只在一个仓库里用的小脚本准备的；要给别人用的东西做成插件。

## Windows

程序可以是 `aigit-<名字>.exe`、`.cmd`、`.bat`，或者没有扩展名的脚本。没有扩展名的脚本用 git 自带的 sh 运行，所以它得是 sh 脚本。用 Python 这类语言写的插件，在 Windows 上旁边放一个 `.cmd` 把参数转过去：

```bat
@python "%~dp0aigit-tell" %*
```

## 看插件的情况

```
$ aigit plugin ls
落地前问 aigit-log
有事件时告诉 aigit-log
有事件时告诉 aigit-tell
```

加 `--json` 能看到每个程序找到的位置（`path`），找不到的原因（`problem`），被告诉事件的程序还有多少个事件没送到（`behind`），上次为什么没接住（`failed`：从哪个序号起、什么时候、连着几次、它说了什么）。

`aigit plugin run` 现在就把欠着的事件送一遍。后台送事件的程序说的话在数据目录的 `plugin.log` 里。

拿掉一个插件：

```sh
aigit plugin remove <名字>
```

## 一个完整的例子：`aigit-tell`

`docs/plugins/examples/aigit-tell` 是一个能用的小插件（Python，只用标准库，一百多行）。它做一件事：一个工作目录里的改动和别的改动撞上时，在这个目录里留一张便条 `AIGIT-CONFLICT.txt`，写明和谁、在哪些文件上撞了；撞上的地方没有了，便条拿走。在这个目录里干活的 agent 不用问 aigit，看到便条就知道。

```
$ cp docs/plugins/examples/aigit-tell ~/bin/          # 放到 PATH 上
$ aigit tell install
aigit-tell：已登记。目录里的改动撞上别的改动时，会在那个目录里留下 AIGIT-CONFLICT.txt

$ cat /work/demo/b/AIGIT-CONFLICT.txt         # 两个目录都改了 f.txt 的同一行之后
这个目录里的改动和别的改动撞上了。这个文件是 aigit-tell 写的，撞上的地方没有了它会被删掉。

- 和改动 11236e76「a 的改动」（目录 /work/demo/a）：f.txt
```

它用到了上面讲的每一样：

- **第一个参数分开处理**：`on-event` 是 aigit 叫的，`install`、`uninstall` 是人运行 `aigit tell …` 时给的，不带参数是“现在就把便条写一遍”。
- **事件只当成“该去看看了”**：收到的事件里有撞上、不撞了、落地、结束这几种，就对每个工作目录运行 `aigit -C <目录> status --json`，按现在的情况写便条或者删便条。所以同一批事件给两遍、晚到，结果都一样。
- **从改动号找到目录**：`aigit dirs --json`。
- **用 `AIGIT_EXE` 运行 aigit**。
- **安装时写配置**：`install` 把自己登记到 `aigit.onEvent`，并把便条的文件名写进 git 的 `info/exclude`，这样便条不会被算进任何人的改动。`uninstall` 把这些都拿回去。

这个例子有测试看着（验收项 78）：它坏了，aigit 的测试会不过。
