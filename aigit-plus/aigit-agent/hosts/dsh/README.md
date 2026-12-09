# `aigit-agent` 插件包（DeepSeek Harness / `dsh`）

本包按 `dsh` 原生 **Profile 组合包（bundle，`dsh.bundle.patch`）** 封装（npm 包名已统一为
`aigit-agent`），把 `dsh` 进程内的生命周期事件转交给 `PATH` 上的 `aigit-agent`：

- `agent/created` / `compaction/end` → `aigit-agent hook dsh session-start`
- `session/disposed` → `aigit-agent hook dsh session-end`
- `agent/pre-step`（`step == 1`）→ `aigit-agent hook dsh turn-start`
- `agent/pre-step`（`step > 1`）→ `aigit-agent hook dsh before-model`
- `tools/pre-execute` → `aigit-agent hook dsh before-tool`（先等下游决策，仅后台或与
  `aigit-agent hosts --emit-matchers` 对齐的前台占位工具起子进程；同会话串行）
- `tools/post-execute` → `aigit-agent hook dsh after-tool`
- `agent/turn-stopping` / 异常 `turn/end` / 未去重 `subagent/end` → `aigit-agent hook dsh turn-end`

此外，桥接在本机 `127.0.0.1` 随机端口开一个带随机口令的叫醒入口，供 `aigit-agent`
在会话闲着时主动开新一轮（装上即可，无需额外配置；仅常驻会话可用）。

## 前置要求

- `aigit` 和 `aigit-agent` 在 `PATH` 上（图形界面启动时需重新登录或重启宿主，也可在 profile
  的 `cordis.patch.yml` 中为 `id: aigit-agent` 配置 `executable`）。
- 仓库侧按需完成 `aigit setup`（或手动运行 `aigit init` 与 `aigit agent install`）。
- `dsh`（`>= 0.2.0`，已在 `0.2.2-rc.1` 验证）和 `pnpm` 在 `PATH` 上。

## 推荐：用 `aigit setup` 自动安装

在目标仓库根目录运行，`aigit setup --global` 会自动找到 `hosts/dsh/` 并装入
`aigit-setup.dshProfiles` 指定的 profile（默认 `headless,web`；旧版曾按 `aigit-dsh` 装过
的 profile 重跑 `aigit setup --global` 会自动卸载旧名并换到 `aigit-agent`；
详情见 `docs/plus/setup.md`）：

```sh
aigit setup --global
```

## 手动安装

`dsh` 按 profile 管理插件（默认在 `~/.dsh/profiles/<profile>`）。使用稳定版安装包里的
`~/.local/aigit/current/hosts/dsh`，对需要接入的 profile 分别运行：

```sh
dsh plugin --profile headless add ~/.local/aigit/current/hosts/dsh
dsh plugin --profile web add ~/.local/aigit/current/hosts/dsh
# 如使用 ACP 或 SDK 模式，按需装入
dsh plugin --profile acp add ~/.local/aigit/current/hosts/dsh
dsh plugin --profile sdk add ~/.local/aigit/current/hosts/dsh
```

`dsh plugin ... add` 会把 `aigit-agent` 装入对应 profile 并写入 `dsh.profile.bundles`。
开发者从源码仓库安装时，把路径换成 `./aigit-plus/aigit-agent/hosts/dsh`。

## 确认已装上

```sh
dsh plugin --profile headless why aigit-agent
dsh --profile headless --dump-config
dsh --profile headless --dump-config-schema
```

## 卸载

```sh
dsh plugin --profile headless remove aigit-agent
dsh plugin --profile web remove aigit-agent
```

（装过 `acp`、`sdk` 等 profile 时同理执行 `remove aigit-agent`。）

## 开发、构建与测试

`lib/` 由 `src/*.ts` 经 `tsc` 编译生成并入库（属于生成文件）。修改 `src/*.ts` 后必须
重新编译同步 `lib/` 并跑桥接单测：

```sh
npm run build
npm test
```

## 各前端是否生效

`headless`、`web`、Desktop、ACP 与 SDK profile 的完整支持与安装限制统一见
`docs/plus/agent/hosts/README.md`。
