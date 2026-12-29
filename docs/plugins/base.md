# 插件管理底座（`crates/aigit`）

2026-12-29 · 负责人确认采用**方案 B（底座收进 `crates/aigit`）+ 统一包模型（清单与安装包合一）+ 升级时全机仓库同步对齐与热切换**。

目标：把分散在 `aigit-plugins`、`aigit-upgrade`、`aigit-setup` 与 `aigit plugin` 的插件安装、依赖解析、版本切换、登记对齐和常驻服务热重启收拢为一层统一底座，彻底消除“聚合包 vs 独立包”双轨漂移。

## 1. 架构边界

| 层 | 职责 | 本次改动 |
|---|---|---|
| `crates/aigit-core` | 只管四件事：收版本记基线、算冲突、排队原子落地、落地前看结论 | 仅平台层提供入口文件操作 |
| `crates/aigit`（底座） | 统一包与清单解析、依赖图求解、原子安装/升级/回退、唯一稳定入口、全机仓库登记对齐、常驻插件热切换 | **新增底座模块**，收编包管理与统一程序定位 |
| 各插件进程 | 维持独立可执行程序 + JSON 协议，按各自接口工作 | 声明 `requires` 与 `daemon`，实现幂等 `install` |

坚持独立进程与原子入口切换，不做 `.so`/`.dylib`/WASM 进程内加载：短命插件（CLI / hook）切完入口即刻热生效，常驻插件由底座触发平滑交接。

## 2. 统一包模型：清单 + 安装包

不再区分聚合包与独立包两套格式。**一切都是插件包**（`core` 本体与每个插件结构同构）；大安装包只是“一份总清单 + 一组插件目录”的捆绑归档。

### 单元清单 `plugin.json`（`schema: 2`）

```json
{
  "schema": 2,
  "id": "web",
  "version": "0.4.0-dev.388+ea0b6683",
  "build": {"target": "aarch64-apple-darwin", "cargo_version": "0.4.0", "commit": "ea0b6683", "dirty": false},
  "entrypoints": [{"name": "aigit-web", "path": "bin/aigit-web"}],
  "requires": {"card": "^0.4.0"},
  "interfaces": {"kernel_request": 2},
  "capabilities": {"commands": ["web"], "points": ["status"]},
  "daemon": true,
  "assets": []
}
```

### 总清单 `release.json`（`schema: 1`）

```json
{
  "schema": 1,
  "version": "0.4.0-dev.388+ea0b6683",
  "target": "aarch64-apple-darwin",
  "core": {"version": "0.4.0-dev.388+ea0b6683", "path": "core/", "sha256": "..."},
  "plugins": {
    "agent": {"version": "...", "requires": {}, "path": "plugins/agent/", "sha256": "..."},
    "card":  {"version": "...", "requires": {}, "path": "plugins/card/", "sha256": "..."},
    "web":   {"version": "...", "requires": {"card": "^0.4.0"}, "daemon": true, "path": "plugins/web/", "sha256": "..."}
  },
  "sets": {
    "default": ["agent", "card", "web"],
    "all": ["agent", "card", "web"]
  }
}
```

### 四种来源走同一套安装引擎

1. **离线大包（替代旧聚合包）**：单个 `.tar.gz`/`.zip` 或解压目录，顶层含 `release.json` + `core/` + `plugins/<id>/`（不二次套娃压缩）。
2. **在线 / 局域网增量源（规划）**：同一份 `release.json` 放远端，底座按版本差异只拉取新增或变更的插件包。
3. **单插件包**：只含 1 个 `plugin.json` 的独立归档（等价于 1 条记录的清单）。
4. **本机源码直装（`dev`）**：在源码仓自动计算递增开发版本号（`X.Y.Z-dev.<N>+<sha>`），按需编译并走同一事务安装，消除同版本开发重装的摘要冲突。

## 3. 统一本机布局与查找顺序

```text
~/.local/aigit/
├── bin/               # 全机唯一稳定入口（PATH 只需配这一处）
│   ├── aigit          # 指向 core 当前版本
│   └── aigit-<name>   # 指向 plugins/<id> 当前版本
├── core/
│   ├── <version>/
│   └── current.json   # 激活版本与回退历史栈
├── plugins/<id>/
│   ├── <version>/
│   └── current.json   # 激活版本与回退历史栈
├── repos.json         # 本机已接入仓库列表（公共 git 目录）
└── tx.json            # 最近一次批量事务快照（支持整批回退）
```

- Unix 原子切换软链；Windows 沿用跨平台稳定入口并持锁更新，不依赖管理员权限。
- `crates/aigit/src/plugin/locate.rs` 简化查找顺序：`aigit.<name>.program`（显式调试覆盖）→ `aigit.<name>.registered`（统一指向 `~/.local/aigit/bin/aigit-<name>`）→ 底座 `bin/` → `aigit.pluginPath` → `PATH`。

## 4. 核心规则

1. **带版本约束的依赖是一等公民**：
   - `requires` 使用插件 ID 到 SemVer 范围的映射（如 `{"card": "^0.4.0"}`，可同时声明对 `"core"` 的范围要求）。
   - **开发版匹配规则**：自用递增版（`X.Y.Z-dev.<N>+<sha>`）按其基础版本 `X.Y.Z` 参与无预发布标签的范围判断（如 `0.4.1-dev.388` 满足 `^0.4.0` 与 `<0.5.0`，而 `0.5.0-dev.1` 不满足 `^0.4.0`）；显式写明 `-dev` 下限（如 `>=0.4.1-dev.388, <0.5.0`）时按完整 SemVer 精确比较。
   - 安装/启用按 `requires` 拓扑序自动补齐或升级全部传递依赖；不兼容版本、循环依赖、平台不符、协议不兼容或校验失败直接拒绝，不改磁盘。
   - 单独升级被依赖插件时，同步核对已装依赖方的版本约束；若新版本破坏现有依赖方，拦下并提示一并升级依赖方或显式移除。
   - 卸载/停用检查反向依赖：被其他已装/已启用插件依赖时默认拒绝并列出依赖方，显式 `--cascade` 才级联移除。
   - 运行时保留 `require_plugins` 兜底检查（缺依赖返回 `missing_dependency`）。
2. **按清单一起安装升级**：
   - 给一份安装包和清单时，一次性安装所选组合（默认 `default`）及依赖，并把已装插件一起升级到清单版本。
   - 已装更高版本默认不降级，仅在显式 `plugins rollback` 或 `--force` 时切换。
   - 先全部解包校验落版本目录，最后批量原子切换 `current.json`、`bin/` 并写 `tx.json`；中途失败自动回滚。
3. **所有仓库一起升级与热切换**：
   - `aigit init`、`aigit setup` 与仓库级启用插件时把仓库公共目录记进 `~/.local/aigit/repos.json`。
   - 切版完成后，底座遍历 `repos.json` 中全部有效仓库（已删除/失效路径自动清理并提示，不阻塞其他仓库）：
     - 按依赖拓扑序对仓库中已启用的受影响插件幂等重跑一次登记对齐（自动补齐新版新增配置与钩子点，如 `onWrite`），并同步更新随包 `skills/`、`hosts/`；
     - 短命插件切换即热生效；正在运行的旧进程跑完本次调用退出，下一次调用自动进新版；
     - 声明 `"daemon": true` 的常驻插件（`web`、`multi` 等），对运行中的仓库服务统一触发重启（调用 stop 和 start，以启动命令返回为准）。

## 5. 命令面

本机插件底座作为内置一级命令收口在 `aigit plugins`（与仓库级钩子点 `aigit plugin add/remove/ls/run` 单复数区分，不冲突、可在任意目录运行）：

| 命令 | 做什么 |
|---|---|
| `aigit plugins apply --from <大包\|目录> [--set default\|multi\|all] [--only <id>…] [--dry-run] [--force]` | 按清单一次性安装与升级底座、插件及资源，并同步对齐全部仓库 |
| `aigit plugins install <id…> [--from <来源>] [--force]` | 安装/升级指定插件及其传递依赖 |
| `aigit plugins remove <id…> [--cascade]` | 反向依赖检查后卸载插件 |
| `aigit plugins rollback [<id>]` | 无参按 `tx.json` 整批回退；带 `<id>` 回退单个插件，并重启受影响常驻服务 |
| `aigit plugins dev [<id…> \| --all]` | 源码仓自动生成递增开发号、编译并热装到全部仓库 |
| `aigit plugins list` / `aigit plugins check` | 列出已装版本、依赖图、已记录的仓库与版本一致性 |
| `aigit plugins exec <id> [--bin <程序>] -- <参数…>` | 直接运行指定插件的当前激活版本 |

## 6. 实施步骤与旧模块退役

1. **清单与打包统一**：改造 `release/package.sh` 与 `release/plugin_package.py` 输出 `plugin.json (schema 2)` 与 `release.json (schema 1)` 离线大包；补齐各 `release/plugins/*.json` 的 `requires` 和 `daemon`。
2. **底座核心进 `crates/aigit`**：实现本地库布局、`current.json` / `tx.json` 事务、依赖图拓扑求解与反向依赖拦截，更新 `locate.rs` 统一走 `~/.local/aigit/bin/`。
3. **全机仓库升级与热切换**：接入 `repos.json` 自动记录、切版后全仓库幂等对齐登记、常驻服务重启、全局资源同步及 `aigit plugins dev`。
4. **薄引导与旧模块退役**：`release/install.sh` / `install.ps1` 缩减为首次只装 `core/aigit` 再调 `aigit plugins apply`；`aigit-setup` 专注仓库业务初始化与宿主接入；全套验收通过后删除被取代的 `aigit-plus/aigit-plugins` 与 `aigit-plus/aigit-upgrade`，不留双轨。

## 7. 验收要点

1. 离线大包按清单一次装齐 `default` 与依赖；单装 `web` 自动拉齐满足 `^0.4.0` 的 `card`；单独把 `card` 升到不兼容版本或卸 `card` 均被依赖检查拦住；`-dev` 开发版满足对应 `^` 范围但不跨不兼容次版本；错 SHA256、错平台或循环依赖明确拒绝且无残留。
2. 已有更高版本时不降级；批量事务中途出错自动回滚；`rollback` 一键退回旧版并恢复旧版常驻服务。
3. 两座临时仓库（其中一座运行 `aigit-web`）同时存在时，升级新版 `card`（带新登记点）与 `web`：两座仓库登记自动补齐、`aigit-web` 无需手动重启即切到新版 PID；删除其中一座仓库目录后再升级，安全清理失效记录不阻塞另一座。
4. macOS/Linux 原子切软链与 Windows 无管理员权限稳定入口均通过；`aigit plugins check` 与 `aigit setup --check` 全绿。
