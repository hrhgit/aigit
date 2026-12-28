# 统一设置（设计稿）

2026-12-28。还没有写代码。

**负责人已定：** 本该整个仓库一致的设置由仓库统一管理。设置集中在一处管理，能做成开关的做成开关。设置页做进现有的 `aigit-web`，不另做网页。先出设计。

- 影响范围只在一台机器上的设置，才允许各机不同。其他一律以仓库为准，没有例外。
- 自动跟主干、叫醒 agent 归仓库。

**下文其余内容是提议。**

## 现在的问题

| 问题 | 依据 |
|---|---|
| 仓库设置改了，各机不会自己采用 | `.aigit/setup.json` 只在运行 `aigit setup` 时读。`aigit-setup` 只听 `dir_connected`，不听主干变化 |
| 重跑 `setup` 也可能不生效 | 本机设过 `aigit-test.cmd`，就跳过仓库的 `test_command`（`aigit-setup/src/project_policy.rs`） |
| 能统一的太少 | `setup.json` 只有落地前检查和测试命令两项 |
| 一项设置混着两边的内容 | WSL 上的 `aigit-test.cmd` 是 `CARGO_TARGET_DIR=<本机路径> cargo test`，命令该归仓库，路径该归机器 |
| 不知道有哪些设置 | 设置分散在各插件的文档里，没有一处能列全，也看不出各机差在哪 |

## 仓库设置放哪

主干上的 `.aigit/config`，git 配置格式，键名和现在一样。这照着 git 的 `.gitmodules` 做：一份随仓库提交、能用 `git config -f` 读写的文件。

```ini
[aigit-test]
    cmd = cargo test
[aigit-bigfile]
    maxLines = 1000
    exclude = Cargo.lock
[aigit-crosscheck]
    tell = true
```

- 只认主干提交里的内容，不看某个目录里还没落地的修改。
- 它取代 `.aigit/setup.json`，旧文件的读取代码一并删掉。检查脚本仍放在 `.aigit/checks/`。
- 只收声明为“归仓库”的设置。出现归机器的设置，或 `core.*` 这类与 aigit 无关的键，整份不采用并报警。
- 本机没装的插件的设置照样保留，标成“本机不认识”，不算错。

## 归仓库还是归机器

判断只有一句：**两台机器的值不一样时，同一个改动会不会得到不同的结果。** 会，就归仓库。不会，影响就只在那一台，归机器。

各机只能改归机器的设置，不另设“某台例外”的办法。插件的启用开关也按这句话分：磁盘清理和网页只影响本机，归机器。任务卡、派工、测试、交叉检查、文件大小提醒和合并工具归仓库。

| 内容 | 归仓库 | 归机器 |
|---|---|---|
| 主干 | `aigit.main`（只看，不给开关） | |
| 检查 | `aigit.preLand`、`aigit-multi.check`、`aigit-agent.check` | |
| 合并 | `merge.default` | 驱动程序的命令 |
| 测试 | `cmd`、`fastCmd`、`block.*`、`global`、`ignore`、`report`、`mode`、`timeout`、`autoBlocks`、`graphCheck`、`runner`、`environment` | `jobs`、`dir`，新增 `env` |
| 提醒 | `aigit-bigfile.*`、`aigit-crosscheck.*` | |
| 共享 | `aigit-multi.versions`、`drafts`、`fact.*` | `remote`、`also`、`paused`、`pollInterval`、`remoteTimeout` |
| 插件 | 启用哪些（只影响本机的除外） | 磁盘清理、网页的启用，程序路径（`*.program`、`*.registered`、`aigit.pluginPath`） |
| 自动跟主干、叫醒 | `aigit.follow`、`aigit-agent.wake` | |
| 机器自身 | | `aigit.machineName`、`aigit-disk.*` 的限额、`aigit-web.listen`、宿主路径 |

- `aigit-test.env` 是要新增的机器设置，可写多条 `名字=值`，测试命令运行时带上。WSL 的构建目录就写在这里，`cmd` 只留 `cargo test`。
- `aigit-test.runner` 归仓库后写运行机的完整机器号。运行机看到是自己，就按现在的 `self` 办。
- `aigit.onEvent`、`aigit.status` 这类登记是安装的结果，由程序写，不当成设置，也不出现在设置页。

## 各机怎么自动采用

1. 主干变了，内核照常发 `main_advanced`，其中包括从别的机器同步来的变化。设置程序订阅它，再由[后台底座](../plugins/daemon.md)每分钟核对一次作兜底。
2. 从主干提交读 `.aigit/config`。内容没变就结束，只花一次 git 查询。
3. 变了就整份校验，写成 `.git/aigit/settings/<内容号>.gitconfig`，再把 `.git/config` 里的 `include.path` 换成新文件名。

**每版用新文件名。** 一次换名就整份生效。`.git/config` 也跟着变，命令行和 `aigit-agent` 现有的配置缓存会自己重读。命令行的缓存只看 `.git/config`，不看被引用的文件，文件名不变时长时间运行的进程会继续用旧值。

**以仓库为准。** 同一个设置名，仓库文件里写了一份，本机 `.git/config` 里也写了一份，就是同名设置。来源有三个：

- 以前只能写在本机，旧值还留着。WSL 的 `aigit-test.cmd` 就是这样。
- 安装命令写进去的，见下一段。
- 有人在某台机器上手动跑了 `git config`。

git 里后写的值盖过先写的，多值项还会累加，留着本机那份就会和仓库不一致。采用时把它移到 `.git/aigit/settings/replaced.gitconfig`，并在 `status` 里列出移了什么。用户全局配置（`~/.gitconfig`）里的不动，影响结果时报警。

**现有安装命令要跟着改。** `aigit card install`、`aigit test install --runner`、`aigit multi install --main-only` 现在把共享范围和运行机写进本机配置。这几项归仓库后，安装命令只做登记，不再写它们，否则每次重装都会和仓库打架。

**坏了不换。** 解析不了或校验不过，继续用上一份，报出键、值和原因。

**插件清单变了。** 采用后按清单装上或撤掉登记，沿用 `aigit setup` 现有的步骤。关掉插件只撤登记，数据留着。程序没装时报“这台没有这个程序”，别的设置照常采用。

## 怎么改

```sh
aigit settings                          # 列出全部：值、归谁、默认值、哪台还没采用
aigit settings set aigit-bigfile.maxLines 800
aigit settings on crosscheck            # 开关的简写，off 相反
aigit settings unset aigit-bigfile.maxLines
```

- 改归机器的，直接写本机 git 配置。
- 改归仓库的，以当前主干为基线做一个只改 `.aigit/config` 的版本，经现有的 `publish` 和 `enqueue` 排队落地。不碰任何工作目录，别人没写完的文件不会被带进去。
- 带上自己看到的那一版。期间别人改了同一项就停下，给出现在的值。
- 先校验，再落地。也可以像普通文件一样手工编辑，落地后各机再校验。

现有接口够用，内核不用改。

## 插件怎么报出自己的设置

设置程序声明接口，各插件实现 `aigit-<名字> settings --json`：

```json
{"ok": true, "protocol": 1, "settings": [
  {"key": "aigit-crosscheck.tell", "scope": "repo", "type": "switch", "default": "true",
   "group": "提醒", "title": "会撞时提醒 agent"},
  {"key": "aigit-multi.fact.card", "scope": "repo", "type": "switch",
   "on": "v1:both", "off": null, "group": "共享", "title": "任务卡"}
]}
```

- `type` 有 `switch`、`number`、`choice`、`text`、`list`。`on`、`off` 写开和关各对应什么值，`null` 表示不设，不写就是 `true`、`false`。原来的键不用为了做开关另起一个。
- `block.<名字>.cmd` 这类成组的键，名字处写 `*`。
- 新插件报出设置就会出现在命令和网页里，设置程序和网页都不用改。内核自己的几项由设置程序列出，测试核对它和[内核配置表](../plugins/kernel-interface/README.md)一致。
- 没实现这个命令的插件，只显示启用开关。

程序放在 `aigit-setup` 这个包里，多出一个入口 `aigit-settings`。读主干上的设置、装卸插件、听事件和报警，这个包已经都有。

## 网页

在现有的 `aigit-web` 里加第三页 `/settings`，导航变成“工作记录 · 仓库状况 · **设置**”。服务、端口、口令、样式和推送都共用。

| 区 | 放什么 |
|---|---|
| **整个仓库** | 归仓库的插件、共享、提醒、检查与测试、自动化，每组一排开关，要填值的放在开关下面 |
| **这台机器** | 磁盘清理和网页的开关、并行数、磁盘限额、构建目录、端口 |
| **各机情况** | 每台机器采用到哪一版。落后、被本机设置影响、缺程序的写明原因，都一致就只写一行 |

- 两个区分开放，“整个仓库”标题旁写明“改了对所有机器生效”。
- 点开关后先显示“正在落地”，落地成功才变过去。失败就弹回原位并写原因。
- 关掉落地前检查、共享或自动跟主干时要再点一次确认，说清会少什么。普通开关不确认。
- 只列和默认值不同的项，其余收在“全部设置”里。每项可以恢复默认，也能看到是哪次落地改的。
- 别的机器的本机设置只能看，不能改。机器之间[只搬事实，不带请求](../multi/facts.md)。

接口加 `GET /api/settings`，动手仍走 `POST /api/do`，新增一种 `setting`，运行的就是 `aigit settings set`。[aigit-site](../multi/site.md) 只看不动手，第一版不显示设置入口。

各机采用情况经现有的多机事实交换，名字是 `settings`，内容是本机采用的内容号、没采用的原因和缺的程序。没接多机时只显示本机。

## 分几步

| 步 | 做什么 | 做完能看到什么 |
|---|---|---|
| 1 | `.aigit/config`、自动采用、本机同名设置移走、`aigit settings` 的查看和修改。先接检查、测试、文件大小、编号规则 | 改一次上限，两台机器不用重跑 `setup` 就都按新值提醒 |
| 2 | 合并规则、插件清单、共享范围，各机采用情况 | 在一台关掉一个插件，其他机器跟着关 |
| 3 | `aigit-web` 的设置页 | 网页和命令改出来的主干内容一样 |

本仓库切换时，先把各机升到新版，再落地 `.aigit/config` 并删掉 `setup.json`。反过来，旧版机器会当成仓库撤销了设置。

## 要测的

1. 两台机器，一台改设置，另一台自动采用。断网时改的，连上后补上。
2. 本机有同名的单值和多值设置，采用后生效值和仓库完全一样，移走的能找回来。
3. 设置文件写坏，各机继续用旧的并报警，修好后自动恢复。
4. 长时间运行的后台程序不重启就用上新值。
5. 两边同时改同一项，后到的停下。改不同的项都成功。
6. 改设置时，主检出里没提交的修改一个字节都不动。
7. 主干变了而设置没变，量每次落地多花多少时间。

## 记下的风险

开发时不顺手加防护，收尾时一起定。

- 仓库设置里有命令，落地后各机都会执行。这符合“协作的人和机器完全互信”，但克隆外来仓库后运行 `aigit setup`，等于同意执行它的命令。
- 落地前检查配错了会挡住所有落地，包括修正它自己的那一次。
- 新设置用到旧版插件不认识的值，旧版机器会停在上一份。
