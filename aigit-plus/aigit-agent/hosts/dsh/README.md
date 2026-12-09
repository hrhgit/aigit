# `aigit-dsh`：DeepSeek Harness (`dsh`) 的 `aigit-agent` 插件包

本包按 `dsh` 原生 **Profile 组合包（bundle，`dsh.bundle.patch`）** 格式封装，把 `dsh` 进程内的生命周期事件转交给 `PATH` 上的 `aigit-agent`：

- `agent/created` / `compaction/end` → `aigit-agent hook dsh session-start`
- `session/disposed` → `aigit-agent hook dsh session-end`
- `agent/pre-step`（`step == 1`）→ `aigit-agent hook dsh turn-start`
- `agent/pre-step`（`step > 1`）→ `aigit-agent hook dsh before-model`
- `tools/pre-execute` → `aigit-agent hook dsh before-tool`（先等下游中间件决策，被 `deny`/`block` 时跳过；进程内过滤与 `aigit-agent hosts --emit-matchers` 一致，仅 `run_in_background: true`、前台占位工具 `bash`/`pwsh`/`terminal_send`/`run_code`/`apply_patch` 或测试覆盖环境变量时起子进程；与 `tools/post-execute`、`agent/pre-step` 及 `session/disposed` 按会话串行）
- `tools/post-execute` → `aigit-agent hook dsh after-tool`
- `agent/turn-stopping` / 未经前者上报的 `turn/end` / 外部或未去重的 `subagent/end` → `aigit-agent hook dsh turn-end`（事后补报不会返回续行；停止原因由 `aigit-agent` 侧统一判断）

此外，桥接会在本机 `127.0.0.1` 随机端口开一个带随机口令的叫醒入口，供 `aigit-agent` 在会话闲着时主动开新一轮（装上本包即可，无需额外配置；`headless` 一轮结束即退出，仅常驻会话可用）。

## 前置要求

- `aigit` 和 `aigit-agent` 在 `PATH` 上（从桌面端或 IDE 启动时，装完稳定版需重新登录或重启宿主才看得到新的 `PATH`；也可在 profile 的 `cordis.patch.yml` 中为 `id: aigit-agent` 配置 `executable` 指定路径）。
- 仓库侧按需完成 `aigit setup`（或手动运行 `aigit init` 与 `aigit agent install`，登记 `aigit.onEvent` 与 `aigit.status`）。
- `dsh`（`>= 0.2.0`，已在 `0.2.2-rc.1` 验证）和 `pnpm` 在 `PATH` 上。

## 推荐：用 `aigit setup` 自动安装

在目标仓库根目录运行，`aigit setup --global` 会自动找到安装包里的 `hosts/dsh/` 并装入 `aigit-setup.dshProfiles` 指定的 profile（默认 `headless,web`，详情见 `docs/plus/setup.md`）：

```sh
aigit setup --global
```

## 手动安装

`dsh` 按 profile 管理插件（默认存放在 `$DSH_HOME/profiles/<profile>`，未设置 `DSH_HOME` 时为 `~/.dsh/profiles/<profile>`）。使用稳定版安装包里的 `~/.local/aigit/current/hosts/dsh`，对需要接入的 profile 分别运行：

```sh
# 装到命令行 headless 模式
dsh plugin --profile headless add ~/.local/aigit/current/hosts/dsh

# 装到 Web 界面模式
dsh plugin --profile web add ~/.local/aigit/current/hosts/dsh

# 如使用 ACP 或 SDK 模式，也可按需装入
dsh plugin --profile acp add ~/.local/aigit/current/hosts/dsh
dsh plugin --profile sdk add ~/.local/aigit/current/hosts/dsh
```

`dsh plugin ... add` 会把 `aigit-dsh` 装入对应 profile，并自动把 `"aigit-dsh"` 追加进该 profile `package.json` 的 `dsh.profile.bundles`。开发者直接从源码仓库安装时，把上述路径换成 `./aigit-plus/aigit-agent/hosts/dsh`。

## 确认已装上

无需登录或调用模型，可用 `dsh` 自带的离线检查命令确认：

```sh
# 1. 查看该 profile 中已安装的依赖
dsh plugin --profile headless why aigit-dsh

# 2. 导出组合后的配置树（应出现 `# == aigit-dsh ==` 层和 `id: aigit-agent` 条目）
dsh --profile headless --dump-config

# 3. 离线加载模块并校验配置 schema（退出码应为 0，输出 JSON 中 x-cordis.complete 为 true）
dsh --profile headless --dump-config-schema
```

## 卸载

```sh
dsh plugin --profile headless remove aigit-dsh
dsh plugin --profile web remove aigit-dsh
```

（若还装到了 `acp`、`sdk` 等 profile，同样执行对应的 `remove aigit-dsh`。）

## 开发、构建与测试

`lib/` 由 `src/*.ts` 经 `tsc` 编译生成，供 Cordis 直接加载 JS 而入库（属于 `AGENTS.md` 中的“生成的文件”，不计入手写源码大小上限）。修改 `src/*.ts` 后必须重新编译同步 `lib/`（`cargo test` 中的一致性测试在机器有 `tsc` 时会核对两者一致）并跑桥接单测：

```sh
npm run build
npm test
```

## 各前端是否生效

在 `dsh` 中，不同前端是挂在同一套 Cordis / `dsh-agent-loop` / `dsh-tools` 内核上的不同 **profile**；插件按 profile 安装，装进哪个 profile 就在哪个前端生效：

| 前端 | 是否生效 | 说明 |
|---|---|---|
| **命令行（`dsh headless`）** | **生效** | 装入 `headless` profile 后立即生效。 |
| **Web 界面（`dsh web`）** | **生效** | 装入 `web` profile 后对所有会话和 preset（`standard`、`ptc`、`minimal`、`cordis`）均生效；`web` 默认开启 `dsh-hmr`，支持在线热重载。 |
| **TUI** | **未提供该前端** | `dsh 0.2.2-rc.1` 没有内置 TUI（随附模板只有 `web`、`headless`、`acp`、`sdk`、`sdk-minimal`；`dsh --help` 中的 `dsh tui` 只是自定义 profile 示例，内部包文档称其为“未来的 TUI”）。 |
| **桌面端（Electron Desktop）** | **生效（安装入口不同）** | 桌面端复用同一套 `profile-boot` 与 Cordis 引擎，装上后 hook 同样生效；但外部 `dsh` CLI 会拒绝直接操作保留的 `desktop` profile，需在桌面端应用内的“插件”页、桌面端内置命令运行时，或通过全局 `$DSH_HOME/cordis.patch.yml` 启用。 |
| **IDE** | **ACP / SDK 接入生效；独立扩展没查到** | 通过标准 ACP（`dsh --profile acp`）或 SDK（`dsh --profile sdk`）接入编辑器 / IDE 时，装入对应 profile 即生效（插件不写宿主 `stdout`，不会污染 stdio JSON-RPC）。是否有单独分发的官方 VS Code / JetBrains 扩展包及其是否自带独立 `DSH_HOME`：**没查到**。 |
