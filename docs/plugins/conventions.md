# 插件的约定

不同插件对同一件事用同样的命令和字段名，调用方不用按插件分情况：

- **在哪个目录跑**：用 `aigit -C <工作目录> <插件> …`，内核会先切到那个目录再运行插件，插件不用自己再收 `--dir`。
- **`install` / `uninstall`**：调用 `aigit plugin add|remove <名字> --on-event`（或 `--pre-land`；有 `status` 的再加 `--status`，`aigit status` 才问它），加 `--json` 都输出 `{"ok":true,"installed":<bool>,"changed":<bool>}`。
- **`status --json`**：输出一个 JSON 对象，顶层给出 `alarms` 数组；有 `held` 这个概念的再给 `held` 数组（没给时 `aigit status` 当成空的）。没装（还没 `install`，或者这个仓库里用不上）时给 `"installed": false`，别的照常；只读，问一次不建库、不建锁。有警报时放进 `alarms`，每项至少有 `kind`、`text`、`since`（Unix 秒）：`aigit status` 转述每条警报时会自动冠上插件名（`aigit-<名字>：`），`text` 里不要再写插件自己的名字；说的是**本机中心的一个工作目录**时再给 `dir`（它的路径），`aigit status` 会 `canonicalize` 它并标出“本目录”或“目录 <名>”，本目录的排在前面，`text` 里不用再写是哪个目录；说的是**别的机器上的目录**时不要给 `dir`，改给 `machine`（机器号）和 `path`（那台机器上的目录），正文写成“机器 `<短号>` 的目录 `<path>`”。有还没交到 agent 手里的话时放进 `held`，每项至少有 `dir`、`key`、`todo`、`paths`、`text`、`reason`、`since`（没有这个概念的给空数组）。插件可以再加自己的字段。`aigit status` 会并行调用登记在 `aigit.status` 里的插件的 `status --json`（时限 `aigit.pluginStatusTimeout`，默认 10 秒）并汇总到 `plugins` 字段。
- **`held[].reason` 统一词表**：
  - `waiting`：已交给 `aigit-agent`，等合适时机送出；
  - `unconfirmed`：话看的版本或主干旧了，或说话的插件在重新核对，等确认；
  - `no_agent`：本机未装 `aigit-agent`（内核报 `plugin_not_found`）；
  - `no_paths`：非 `--todo` 附注未挂文件路径，被拒绝；
  - `dir_gone`：改动对应的工作目录已删除；
  - `dir_remote`：改动在别的机器上（`dir.gone` 为 `null`），本机无法直接送达；
  - `dir_unknown`：改动未记录工作目录或查询不到；
  - `tell_failed`：调 `aigit agent tell` 发生其他失败；
  - `external_commit`：回归来自主干上非 aigit 落地的外部提交，没有对应工作目录。
- **把话交给 agent**：统一走 `aigit-plugin-kit::aigit::send_tell`（`TellReq`），不各自扫 `PATH` 或接宿主（用法见 `../plus/agent/README.md`）。本机目录运行 `aigit -C <工作目录> agent tell --key <键> … --json`，路径统一经 `--paths-from -` 从标准输入传入。话是看了某样东西的某一版才得出的，就写明前提：看的是目录的某一版（比如查的是改动最新的一版）带 `--version <版本提交>`，看的是主干的某个提交（比如测的那个主干）带 `--main <主干提交>`。那样东西有了新的一版时先不说，等你确认：同一个键带着新的前提再说一次，或者不带 `--text`、只给新的 `--version` / `--main`；不成立了就 `--clear` 撤掉。重新核对要很久（比如跑测试）时先说 `--checking`，话一直等到你确认或撤掉，最多等 `aigit-agent.checkWait`。一直不来确认，过一会儿照常说并注明可能过时。说的事和这两样都无关，不带。规则见 `../plus/agent/premise.md`。
- **文件类别声明（`.aigit/files/private`、`.aigit/files/cache`）**：两份可选普通文件，随仓库提交，格式和 `.gitignore` 一样，路径相对于工作目录根。前者声明绝不能删、绝不该进版本的文件，后者声明没人用时可删、能重新生成的缓存。同时命中时以私密为准。两份文件只提供类别，Git 是否忽略仍由原有规则决定。匹配接口在 `aigit-plugin-kit::fileclass`，用法见 [aigit-files](../plus/files.md)。
- **生成物声明（`aigit.generated`）与目录生成物清单（`aigit-generated.json`）**：`aigit.generated` 是多值 git 配置，每条写法和 `.gitignore` 的一行一样，相对于工作目录根。意思是“被 git 忽略、由程序生成、删了能重新生成的路径”。这是插件之间的公共约定，**不是内核接口**，内核不读它。
  - **谁写**：用户或其它脚本可自行登记非混写的纯生成路径进 `aigit.generated`。可能和用户配置混写的宿主文件（如 `.claude/settings.json`、`.agents/plugins/aigit-agent/`）不由 `aigit setup` 自动写入 `aigit.generated`，而是按工作目录记进该目录 git 目录里的 `aigit-generated.json`（`aigit-plugin-kit::owned`）；旧版遗留的本地键 `aigit-setup.generated` 在 `aigit setup` 与 `--remove` 期间自动清除（`--check` 仅提示不阻塞，绝不删改 `aigit.generated`，普通用户的 `aigit.generated` 不误删也不当作旧状态）。
  - **谁读**：`aigit disk prune` 同时从各工作目录绑定的 `aigit-generated.json` 与 `aigit.generated` 汇集被忽略的生成物候选，在证据根内必须有清单作证才随目录删（见 `../plus/disk/rules.md`）；`aigit disk du` 同样把这两处单列成“生成物”一块报出来。
  - **和 `aigit-disk.cache` 的区别**：缓存（`CACHEDIR.TAG` 或 `aigit-disk.cache`）在目录没人用时随时可以清，工作目录还留着；生成物只在整个工作目录被删时才跟着删，平时绝不清（工作目录还在用时删掉宿主 hook 配置会坏事）。
- **日志**：报错、警告和关键决定按统一格式记进数据目录的 `log/`，用 `aigit logs` 查看。日志不能拿来做判断。格式和写法见[插件日志](logs.md)。
- **报出自己的设置（`settings --json`）**：有配置项的插件实现 `aigit-<名字> settings --json`，说明每一项归仓库还是归机器、什么类型、默认值是什么，就能出现在 `aigit settings` 里。读多值配置时要认空值，它表示前面写的都不算。格式见[统一设置](../plus/settings.md#插件怎么报出自己的设置)。
