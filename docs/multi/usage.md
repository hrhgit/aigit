# 上手、命令、配置、状态和警报

这一篇里命令和配置的名字都是暂定的，动手时照 git 的习惯再过一遍。

## 上手：每件事一条命令

| 要做的事 | 命令 |
|---|---|
| 把一个已经在用 aigit 的仓库接上远端 | `aigit multi install <远端>` |
| 一台新机器加入 | `aigit setup --remote <地址>`：空目录里先克隆，再做 `aigit setup` 平常做的事，最后做上面那一条 |
| 放远端的地方 | 没有命令：GitHub 上建一个私有仓库，或者服务器上 `git init --bare`。上面不装 aigit |
| 一台常开的机器 | 和“一台新机器加入”一样，加 `--service` |
| 给自己的服务器加通知 | 在服务器上装通知程序这一个（“服务器上的小件”，`plugins.md`），别的不用配 |
| 只共用主干，在做的内容不上远端 | `aigit multi install <远端> --main-only`（`plugins.md`） |
| 退出 | `aigit multi uninstall` |

`aigit setup` 原来的 `--role client`、`--role server` 不回来：没有角色了，每台机器都一样（`../plus/setup.md`）。

`aigit multi install` 按下面的次序做。哪一步不成就停在哪一步，说清卡在哪、怎么办，不悄悄换成别的做法；重跑从没做完的那一步接着做；`--dry-run` 只说要做什么。

1. 核对本机：这里是一个 aigit 中心，git 够新，插件程序找得到。
2. 核对远端：连得上，有权限推。连不上就停，不变成“只在本机用”。
3. 核对历史。远端上没有 `main`：这是第一台，把本机主干推上去。远端上有，和本机是同一条历史：照平常的一轮合上。远端上有，和本机没有共同的提交：停，报 `unrelated`，要人决定留哪一边。
4. 试着写自己的现状单。远端不收这种名字的引用：停，报 `refs_refused`。带 `--main-only` 时没有这一步。
5. 记配置。远端是 github.com 时把 `aigit-multi.pushInterval` 记成 30，并说明原因（`remote.md`）。
6. 登记插件（听事件、给 `status` 回话），走第一轮，报告：远端上有几台机器，拿到几个改动，本机推了什么。

`install` 开始前明说两件事，`--dry-run` 里也写：这个仓库里每个工作目录正在做的内容（包括没提交的）会推到这个远端；现状单里有主机名和目录的路径。带 `--main-only` 时这两样都不上远端，不用说。

## 命令

| 命令 | 做什么 |
|---|---|
| `aigit multi install <远端> [--dry-run] [--service] [--moved] [--main-only]` | 接上，见上。`--service` 把同步程序装成系统服务；`--main-only` 只共用主干，把 `aigit-multi.versions` 写成 `false`（`plugins.md`）；`--moved` 用在仓库搬了位置以后（`remote.md` 的“机器号重了”） |
| `aigit multi uninstall` | 把远端上自己的现状单换成“已注销”，删掉远端上自己的版本引用，撤掉登记和配置。别的机器把本机的改动关掉。本机的中心、主干、改动都不动 |
| `aigit multi run [--once]` | 同步程序。`--once` 走一轮就退出 |
| `aigit multi status [--json]` | 全的状态，见下 |
| `aigit multi forget <机器>` | 注销一台不再来的机器（`remote.md`） |
| `aigit-multi wait <仓库>` | 服务器上被 ssh 叫起的通知程序（`server.md`）。分包以后归“服务器上的小件”（`plugins.md`） |

## 同步程序什么时候在跑

- **拉起。** 本机一有事件（记了版本、落了地、关了改动），插件的 `on-event` 被叫到；同步程序没在跑就拉起它。
- **跑着的时候。** 本机来了事件马上走一轮（两次推送之间至少隔 `pushInterval`）；远端来了通知，或者到了该问的时间，走一轮。
- **闲了自己退。** `aigit-multi.idleExit` 这么久本机没有事件就退出。本机没人干活时，别的机器的新东西晚点到没关系；下一个本机事件又把它拉起来，先走一轮。
- **要一直开着的机器**（常开的那台、想随时在网页上看全部的）：`install --service`，或者把 `idleExit` 设成 0。
- **一个仓库只跑一个。** 靠一把锁；第二个看到有人在跑就退出。

内核不常驻，这一条不变。常驻的是插件自己的程序，`AGENTS.md` 允许。它被杀掉不丢东西：它不存别处没有的状态，再起来从头走一轮。

## 配置

都存在 git 的配置里，都有默认值，不写也能用。

| 配置 | 意思 | 默认 |
|---|---|---|
| `aigit-multi.remote` | 定先后的远端（git 远端的名字） | `install` 时写 |
| `aigit-multi.also` | 只拉的来源，可以写几个 | 没有 |
| `aigit-multi.versions` | 要不要让在做的版本互相看见：写现状单、推版本、收别的机器的（`versions.md`）。`false` 时远端上只有 `main` | `true`；`install --main-only` 写成 `false` |
| `aigit-multi.pollInterval` | 没有通知时隔几秒问一次远端 | 5 |
| `aigit-multi.pushInterval` | 两次推送之间至少隔几秒 | 2；远端是 github.com 时 `install` 写成 30 |
| `aigit-multi.idleExit` | 本机多少秒没有事件，同步程序自己退出；0 是不退 | 600 |
| `aigit-multi.alarmAfter` | 远端连得上，本机的落地多少秒还没进共有主干就报警；0 是不报 | 600 |
| `aigit-multi.keepDays` | 落过地的版本在远端上再留几天；0 是一直留 | 14 |
| `aigit-multi.staleDays` | 一台机器多少天没来，在状态里提出来 | 30 |

## 状态

`aigit status` 里平时只有一行（插件经 `status` 这个点给的）：

```text
多机：origin，3 台机器，2 秒前同步过；本机有 1 次落地还没进共有主干
```

只共用主干时（`aigit-multi.versions` 是 `false`）没有现状单，这一行不写几台机器。

`aigit multi status` 给全的：每台机器的名字、多久没来、开着几个改动；在等主干的改动；有没有通知；上一轮花了多久；离线了多久。`--json` 的字段固定，只加不改。

## 警报

原则：自己会好的不报警，只在状态里写；要人动手的才报警，每条只给一种办法。

| 警报 | 什么时候 | 办法 |
|---|---|---|
| `auth` | 远端拒绝：没权限、钥匙不对 | 修好权限 |
| `refs_refused` | 远端不收 `refs/aigit/…` 这种名字的引用 | 换一个远端 |
| `unrelated` | 本机主干和共有主干没有共同的提交 | 人决定留哪一边 |
| `main_conflict` | 在 `main` 上用 git 做的提交和共有主干冲突 | `git revert` 那个提交（`trunk.md`） |
| `not_shared` | 远端连得上，本机的落地过了 `alarmAfter` 还没进共有主干 | 警报里带着原因：门口不放行就往前修或者撤回；撤回被本机的检查挡住就看那个检查 |
| `duplicate_machine` | 另一个地方在用同一个机器号 | 见 `remote.md` |
| `forgotten` | 本机被别人注销了 | 要接回来就重跑 `install` |
| `format` | 别的机器的现状单比本机认得的新 | 升级本机的 aigit-multi |
| `merge_rules` | 合并规则的指纹和别的机器不一样 | 把合并驱动和有关的配置装成一样 |

`refs_refused`、`duplicate_machine`、`forgotten`、`format`、`merge_rules` 都靠现状单，只共用主干时没有。

不报警的：

- 断网。状态里写“离线 N 分钟”，本机照常。
- 推送被拒，因为别人先到了。重来就是。
- 抢输。自动处理；撤回和被退回的请求照平常出现在事件和 `status` 里。
- 别的机器的改动在等主干。
- 别的机器很久没来。状态里提一句。
