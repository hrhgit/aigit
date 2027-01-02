# aigit-plus：内核外面的插件

内置的 [插件管理底座 `aigit plugins`](../plugins/base.md) 统一管理核心与全部插件包的安装、升级、依赖解析、回退与跨仓库同步。仓库登记通过各插件、`aigit setup` 或 `aigit plugin` 管理。`review` 等直接调用的程序无需登记插件点。

内核只做四件事（见 `docs/core/README.md`）。让多个 agent 真正自动协作起来，还要有人把
agent 的改动记成版本、把撞上的事告诉它、替它请求落地、落地之后检查主干。这些都做成插件，
放在这一层。

**这一层不另起 AI。** 只把话交给已经在跑的 agent；要另派一个 AI 去做的事（比如替作者解冲突）
不在这里。

**一个安装包，几个插件。** aigit-plus 是安装包的名字，做好的插件一次都装上、功能都打开。例外只有已冻结的 `aigit-readfs` 和 `aigit-board`，已停用的 `aigit-upstream`（见下表），以及[这几个默认关着的开关](settings.md#默认关着的开关)。
用的时候没有 `aigit plus` 这条命令：每个插件是自己的程序 `aigit-<名字>`，有自己的命令
（`aigit <名字> …`）、自己的 `install` 和 `uninstall`，单装、单拿掉都行。有接口依赖的插件在各自的说明里列出启用条件。
它们只经 `docs/plugins/README.md` 的接口和 aigit 来往，不改内核。

**卸载与登记核对的区分**：
- `aigit plugin remove <名字>` 只撤内核里的插件点登记（`aigit.preLand`、`aigit.onEvent`、`aigit.status`），不动插件自己写的 git 配置或后台服务（例如 `aigit-mergedriver` 的 `merge.*` 配置仍在生效）。
- `aigit <插件> uninstall` 才把该插件整个卸掉（连同自己的 git 配置、后台服务与插件点登记一并撤掉），但不改 `aigit-setup.*`。在用 `aigit setup` 管着插件清单的仓库里，要去掉某个插件改用 `aigit setup --skip <插件>`（装回用 `aigit setup --no-skip`，见 `setup.md`）。
- 各插件的 `status` 经 `aigit-plugin-kit` 统一核对它应有的每一处登记（插件点、git 配置、属性文件），全部到位才报 `installed: true`，缺哪处就报哪处并给一条补齐命令（`status --json` 另给 `registration` 对象：`complete`、`any`、`present`、`missing`、`fix`）。

公用的仓库发现、读 git 配置、调 aigit、经 `aigit plugin add|remove` 登记并核对各插件点、
跨平台进程/套接字原语、命令行选项和出错格式放在库 `aigit-plugin-kit` 里，编进各插件，
插件仍各自运行、互不依赖。

## 插件清单

“`aigit setup` 装不装”说的是不带参数的 `aigit setup`（`local` 角色，见 `setup.md`）会不会把它登记到仓库上；稳定包里带着哪些程序是另一回事，见 `../release.md`。

| 插件 | 做什么 | `aigit setup` 装不装 | 文档 |
|---|---|---|---|
| `aigit-agent` | 接各家宿主，管理会话和送话 | 装 | [会话](agent/README.md) |
| `aigit-autoland` | 记版本、占目录、选择落地时机 | 装 | [自动落地](../plan-local/aigit-autoland.md) |
| `aigit-notice` | 对照文件、版本和冲突，说明改动来源 | 装 | [通知](../plan-local/notice-rules.md) |
| `aigit-delivery` | 保存自动送话前后的 AI 文字，供诊断送话时机和收益 | 装 | [送话采样](delivery.md) |
| `aigit-who` | 按文件查写入记录 | 装 | [写入记录](agent/who.md) |
| `aigit-test` | 本地[定向选块](test-local.md)、主干[快速编译](test-fast.md)与测试，失败时二分归因 | 装 | `test.md` |
| `aigit-run` | 机器忙时决定哪条耗资源的命令先跑，占好目录、分好 CPU、收拾干净 | 装，自动排队 | [run.md](run.md) |
| `aigit-fix` | 主干检查失败后找人修，跟进到解决，维护停放交接和待办 | 装 | [fix.md](fix.md) |
| `aigit-park` | 主干编译失败时按整次落地停下，修好后自动放回 | 装，和后台底座一起 | [park.md](park.md) |
| `aigit-bigfile` | 大文件和热点文件：给规范、提醒、列热点、出拆分任务 | 装 | `bigfile.md` |
| `aigit-crosscheck` | 提前发现不碰同一个文件的冲突 | 装 | `crosscheck.md` |
| `aigit-platform` | 查看本机系统与 Git 文件设置 | 不用装：发行包里带着，没有要登记的东西 | `platform.md` |
| `aigit-graph` | 共用代码依赖图 | 不用装：包里带着，没有要登记的东西，库编进用它的插件，命令 `aigit graph` 直接能用 | `graph.md` |
| `aigit-review` | 从本次改动找全仓相似的 Go、Rust、Python、TypeScript 和 JavaScript 判断、语句及字段更新 | 无需登记，直接运行 `aigit review` | [review.md](review.md) |
| `aigit-mergedriver` | 合并驱动，解掉两边在同一处各插几行的假冲突 | 装 | `mergedriver.md` |
| `aigit-setup` | 一键初始化中心、安装各插件并接入宿主 hook | 包里带着，就是 `aigit setup` 这条命令 | `setup.md` |
| `aigit-settings` | 看和改设置，归仓库的改一次各机都采用 | 和 `aigit-setup` 同一个包，就是 `aigit settings` 这条命令 | `settings.md` |
| `aigit-daemon` | 后台底座：常驻一个进程，登录时启动，叫各插件把中断的工作接着做 | 装，没有 systemd 用户服务的环境跳过 | [后台底座](../plugins/daemon.md) |
| `aigit-web` | 网页：工作记录、仓库状况与操作入口 | 装，只登记。要看时 `aigit web start` | `work.md`、`web.md` |
| `aigit-readfs` | 透明读记录层与写时复制工作目录（仅 Linux，已冻结、不再投入；需 `--with-readfs` 打包或自己编） | 不装，包里默认也不带 | `readfs.md`、`cow/README.md` |
| `aigit-upstream` | 多机同步（已停用，重做前不编、不测、不打包；重做方案见 `../multi/README.md`） | 已停用 | `upstream/README.md` |
| `aigit-files` | 分类被忽略的文件，报告可能进版本的私密文件 | 装 | [files.md](files.md) |
| `aigit-keep` | 为本机声明的目录保存独立历史，可选私有同步 | 装 | [keep.md](keep.md) |
| `aigit-sample` | 记录采集目标和原始读数，按仓库同步，跨项目查历史 | 装 | [sample.md](sample.md) |
| `aigit-issue` | 记下发现但当次不修的问题，攒反复出现的候选 | 装 | [issue.md](issue.md) |
| `aigit-card` | 任务卡、相关改动和请求记录 | 装 | [card.md](card.md) |
| `aigit-dispatch` | 任务卡写明派给谁，就自动启动那个 agent | 装 | [dispatch.md](dispatch.md) |
| `aigit-line` | 目录线、按目录撤回和实验 | 装 | [line.md](line.md) |
| `aigit-logs` | 按时间合起来看各插件的报错、警告和决定 | 不用装：命令直接能用 | [插件日志](../plugins/logs.md) |
| `aigit-disk` | 把工作目录里能还的空间还回去：看占用、清没人用的缓存、回收整目录（`du`/`clean`/`prune` 已做，`dedup` 未做） | 装 | `disk/README.md` |

## 一圈怎么转

记 → 知 → 交 → 落 → 验 → 回：

| 步 | 做什么 | 谁做 |
|---|---|---|
| 记 | agent 改完文件，记一个版本（`publish --path`） | `aigit-autoland` |
| 知 | 版本和主干、和别的改动撞上了，告诉正在做这个改动的 agent | `aigit-agent` |
| 交 | 到了落地时机，请求落地（`land`） | `aigit-autoland` |
| 落 | 排队，候选进主干 | 内核 |
| 验 | 落地之后在主干上跑测试，坏了找出是哪次落地 | `aigit-test` |
| 回 | 冲突、没落成、弄坏了主干，这些话交回给那个 agent，它接着改 | `aigit-agent` |

处理不了的事变成警报挂着，不停在等谁的地方。旧多机同步插件 `aigit-upstream` 已停用
（不编、不测、不打包，见 `upstream/README.md`）；新的多机同步归 `aigit-pro/aigit-multi`，
可选 [共享草稿、共用测试、登录启动和远端检查](../multi/README.md)。一键初始化
中心、安装各插件并接入 agent 宿主 hook 由 `aigit-setup`（`aigit setup`）完成，见 `setup.md`。

**警报。** 每个插件自己记警报：出现时记下，解决了自己撤掉，并在各自的 `status --json`
顶层统一给出 `alarms`（每项至少有 `kind`、`text`、`since`）和 `held`（还没交给 agent
的话，没有这个概念的插件给空数组）。

`aigit status` 并行调用 `hooks/status` 和登记在 `aigit.status` 里的每个插件的
`status --json`（单个时限 `aigit.pluginStatusTimeout`，默认 10 秒；没配 `aigit.status` 且无 `hooks/status` 时不问谁）：`--json` 汇总在
`plugins` 里，默认文字分别展示本目录、主干和中心消息，其他目录警报合计一行。`--all` 展开全部警报（见[状态与查看](../plugins/status.md)）。插件找不到、超时或输出非 JSON 时显式报错。落地后测试结果写成主干上的 git notes，
在 `aigit status` 的 `main_note` 里看得到。

主干编译失败时，`aigit-test` 按条目查找来源，[`aigit-fix`](fix.md) 等作者做完这一轮再交待办。有 `aigit-park` 时，本机上由整次落地引入的编译错误若能通过停放解决，插件先让主干恢复编译，作者修好后自动放回。[失败归因](test-failures.md) · [停下和放回](park.md)

## 不做的

| 项 | 为什么 |
|---|---|
| 审批插件、保护文件 | 不做。落地规则在 git 配置里，落地改不到；被改了事后能看到、能修 |
| 落地前跑测试、版本一出来就先测 | 不做。先落地再测，测试量放在落地后这一侧减 |
| 另派 AI 去解冲突（旁路适配） | 不在这一层，这一层不另起 AI |
| 自动拆文件 | 不做。`aigit-bigfile` 只挑时机、出拆分任务，见 `bigfile.md` |
| 先行档（大改动先落） | 先不做。先看 `aigit agent status` 里的次数，真有改动被拖住再由检查程序做 |

## 先后

1. `aigit-agent`：四家宿主统一架构并完成接入（见 `agent/README.md`）。
2. `aigit-test` 最简的一版（已完成）。
3. 用真的 agent 跑几圈（已完成，量出来的数见 `../ideas.md`）。
4. 按跑出来的情况加厚：`aigit-crosscheck`、`aigit-mergedriver`（见 `mergedriver.md`）、
   热点文件榜（见 `bigfile.md`）、共用依赖图（见 `graph.md`）。
5. 多机同步：旧 `aigit-upstream` 已停用（见 `upstream/README.md`），现行方案见 [aigit-pro 的插件分工](../multi/plugins.md)。
6. 网页总览：`aigit-web`，见 `web.md`（第一版只看不动手、第二版能动手都已完成）。
7. 给以后派活留的接口：`aigit agent files` 输出读过、改过的路径（见 `../plan-agent/interface.md`）。

以后的构想（先测后落、闲时叫醒优化等）和跑出来的数，见 `../ideas.md`。

**眼下的顺序**（第 4 步，照三圈量出来的数）：

1. `aigit-crosscheck` 的提示默认打开（已完成）。
2. 合并驱动 `aigit-mergedriver`（已完成，见 `mergedriver.md`）。
3. 由发送者在交付前核对消息是否仍然成立，见 [送话](../plan-agent/messages.md)。
4. 改名先落地与回合结束移交验证（已完成，量出来的数见 `../ideas.md`）。
5. 主干检查结论更新时由检查方重新核对或撤回旧消息。
