# 插件的约定

不同插件对同一件事用同样的命令和字段名，调用方不用按插件分情况：

- **在哪个目录跑**：用 `aigit -C <工作目录> <插件> …`，内核会先切到那个目录再运行插件，插件不用自己再收 `--dir`。
- **`install` / `uninstall`**：调用 `aigit plugin add|remove <名字> --on-event`（或 `--pre-land`；有 `status` 的再加 `--status`，`aigit status` 才问它），加 `--json` 都输出 `{"ok":true,"installed":<bool>,"changed":<bool>}`。
- **`status --json`**：输出一个 JSON 对象，顶层给出 `alarms` 数组；有 `held` 这个概念的再给 `held` 数组（没给时 `aigit status` 当成空的）。没装（还没 `install`，或者这个仓库里用不上）时给 `"installed": false`，别的照常；只读，问一次不建库、不建锁。有警报时放进 `alarms`，每项至少有 `kind`、`text`、`since`（Unix 秒）；有还没交到 agent 手里的话时放进 `held`，每项至少有 `dir`、`key`、`todo`、`paths`、`text`、`reason`、`since`（没有这个概念的给空数组）；`reason` 是 `waiting`（等时机），`aigit-agent` 还会给 `unconfirmed`（话看的版本或主干旧了、或者说话的插件在重新核对，等它确认）。插件可以再加自己的字段。`aigit status` 会并行调用登记在 `aigit.status` 里的插件的 `status --json`（时限 `aigit.pluginStatusTimeout`，默认 2 秒）并汇总到 `plugins` 字段。
- **把话交给 agent**：统一运行 `aigit -C <工作目录> agent tell …`，不各自去接宿主（用法见 `../plus/agent/README.md`）。话是看了某样东西的某一版才得出的，就写明前提：看的是目录的某一版（比如查的是改动最新的一版）带 `--version <版本提交>`，看的是主干的某个提交（比如测的那个主干）带 `--main <主干提交>`。那样东西有了新的一版时先不说，等你确认：同一个键带着新的前提再说一次，或者不带 `--text`、只给新的 `--version` / `--main`；不成立了就 `--clear` 撤掉。重新核对要很久（比如跑测试）时先说 `--checking`，话一直等到你确认或撤掉，最多等 `aigit-agent.checkWait`。一直不来确认，过一会儿照常说并注明可能过时。说的事和这两样都无关，不带。规则见 `../plus/agent/premise.md`。
