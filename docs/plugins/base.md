# 插件管理底座（`crates/aigit`）

2026-12-29 · 负责人确认采用**方案 B（底座收进 `crates/aigit`）+ 统一包模型（清单与安装包合一）+ 升级时全机仓库同步对齐与热切换**。

目标：把分散在 `aigit-plugins`、`aigit-upgrade`、`aigit-setup` 与 `aigit plugin` 的插件安装、依赖解析、版本切换、登记对齐和常驻服务交接核对收拢为一层统一底座，彻底消除“聚合包 vs 独立包”双轨漂移。

## 1. 架构边界

| 层 | 职责 | 本次改动 |
|---|---|---|
| `crates/aigit-core` | 只管四件事：收版本记基线、算冲突、排队原子落地、落地前看结论 | 仅平台层提供入口文件操作 |
| `crates/aigit`（底座） | 统一包与清单解析、依赖图求解、原子安装/升级/回退、唯一稳定入口、全机仓库登记对齐、常驻插件热切换 | **新增底座模块**，收编包管理与统一程序定位 |
| 各插件进程 | 维持独立可执行程序 + JSON 协议，按各自接口工作 | 声明 `requires` 与 `daemon`，实现幂等 `install` |

坚持独立进程与原子入口切换，不做 `.so`/`.dylib`/WASM 进程内加载：短命插件（CLI / hook）切完入口即刻热生效，常驻插件自行交接，底座核对运行结果。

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

安装、回退和检查都按目标核心声明的 `kernel_request` 核对整套插件，包括保留的插件。没有已装或待装核心时，以当前运行的 `aigit` 为准。读包时只校验清单本身。

### 四种来源走同一套安装引擎

1. **离线大包（替代旧聚合包）**：单个 `.tar.gz`/`.zip` 或解压目录，顶层含 `release.json` + `core/` + `plugins/<id>/`（不二次套娃压缩）。
2. **在线 / 局域网增量源（规划）**：同一份 `release.json` 放远端，底座按版本差异只拉取新增或变更的插件包。
3. **单插件包**：只含 1 个 `plugin.json` 的独立归档（等价于 1 条记录的清单）。
4. **本机源码直装（`dev`）**：在源码仓自动计算递增开发版本号（`X.Y.Z-dev.<N>+<sha>`），预演显示源码版本，实际编译后在提交号后追加这一批程序和资源的内容摘要。相同内容重装沿用版号，内容有变时可退回上一次构建。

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
├── .switch/           # 未提交的切换步骤和原件，持安装锁恢复
├── handoff.json       # 切换前在跑、等待核对的仓库和插件
├── repos.json         # 本机已接入仓库列表（公共 git 目录）
└── tx.json            # 最近一次批量事务快照（支持整批回退）
```

- Unix 原子切换软链；Windows 持锁更新稳定入口。直接替换因程序占用被拒时，先把旧程序改名，再发布新入口。两次改名之间入口会短暂缺失，中断后按切换记录恢复。下次安装清理已退出的旧程序。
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
   - 每步改动前把原状写进安装目录的 `.switch/`，涵盖版本目录、入口、`current.json`、待核对的服务和 `tx.json` 的写入与删除。整笔完成后把目录改名为 `.switch-done` 再清掉。出错时逆序恢复，进程退出后由下一条取得安装锁的命令先恢复，恢复本身可以重跑。
   - 同版重跑也核对入口。缺失或指向同一单元其他已装版本的入口会重新发布，外来文件保留并报错。安装时先把每个目标的历史截到当前版和前两版，提交后才回收历史外且与安装收据一致的版本。手改目录保留，清理失败列在 `cleanup_warnings`。取得安装锁时一并清掉遗留的 `.stage-*`。
3. **仓库登记与常驻服务交接**
   - `aigit init`、`aigit setup` 和仓库级启用会记下仓库公共目录。切换前按 `repos.json` 查本地登记，用已装常驻插件的 `status --json` 记下哪些服务在跑。切换后清理失效仓库记录。
   - `apply`、`install` 和 `dev` 共用依赖求解、切换和对齐流程。同版重跑也对目标和依赖中已启用的插件重做登记。带必填参数的安装由用户提供参数，底座不会替多机同步选择远端。全机服务 `aigit-daemon` 自行交接，只有用户执行 `aigit daemon install` 才增加受管仓库。
   - 运行中的仓库服务按[常驻接口](daemon.md)自行换版。底座并行核对，所有服务共用 5 秒。仍在跑旧程序时报“交接中”（`handoff_pending: true`），命令可成功。连续停机 500 毫秒后只补叫一次 `_tick`。到期仍停机或无法确认身份时报告失败。切版过程保留暂停设置。
   - 切换后登记或核对失败，退出码为 3，JSON 返回 `ok: false`、`installed: true`、`error: "repo_alignment"` 和 `repos` 明细。修好原因后重跑同一条 `apply` 即可补齐，已切换的版本继续使用。
4. **移除前核对使用者**
   - 卸载和整批回退中会移除的插件遵循同一规则。有仓库在用时返回 `plugin_in_use`，在 `data.repos` 列出仓库。`--cascade` 仅扩展依赖范围，`--no-repos` 也保留使用检查。
   - 显式传 `--uninstall-repos` 才逐仓库调用插件自己的 `uninstall`，核对服务已停并清理剩余登记。**多机卸载可能清理远端引用**。任一仓库失败立即停下，保留程序。先前成功的仓库卸载已生效。

## 5. 命令面

本机插件底座作为内置一级命令收口在 `aigit plugins`（与仓库级钩子点 `aigit plugin add/remove/ls/run` 单复数区分，不冲突、可在任意目录运行）：

| 命令 | 做什么 |
|---|---|
| `aigit plugins apply --from <大包\|目录> [--set default\|multi\|all] [--only <id>…] [--dry-run] [--force]` | 按清单一次性安装与升级底座、插件及资源，并同步对齐全部仓库 |
| `aigit plugins install <id…> [--from <来源>] [--force]` | 安装/升级指定插件及其传递依赖 |
| `aigit plugins remove <id…> [--cascade] [--uninstall-repos]` | 反向依赖检查后卸载插件 |
| `aigit plugins rollback [<id>] [--uninstall-repos]` | 无参按 `tx.json` 整批回退；带 `<id>` 回退单个插件，并核对受影响的常驻服务 |
| `aigit plugins dev [<id…> \| --all]` | 源码仓自动生成递增开发号、编译并热装到全部仓库 |
| `aigit plugins list` / `aigit plugins check` | 列出已装版本、依赖图、已记录的仓库与版本一致性 |
| `aigit plugins exec <id> [--bin <程序>] -- <参数…>` | 直接运行指定插件的当前激活版本 |

## 6. 实施步骤与旧模块退役

1. **清单与打包统一**：改造 `release/package.sh` 与 `release/plugin_package.py` 输出 `plugin.json (schema 2)` 与 `release.json (schema 1)` 离线大包；补齐各 `release/plugins/*.json` 的 `requires` 和 `daemon`。
2. **底座核心进 `crates/aigit`**：实现本地库布局、`current.json` / `tx.json` 事务、依赖图拓扑求解与反向依赖拦截，更新 `locate.rs` 统一走 `~/.local/aigit/bin/`。
3. **全机仓库升级与热切换**：接入 `repos.json` 自动记录、切版后全仓库幂等对齐登记、常驻服务交接核对、全局资源同步及 `aigit plugins dev`。
4. **薄引导与旧模块退役**：`release/install.sh` / `install.ps1` 缩减为首次只装 `core/aigit` 再调 `aigit plugins apply`；`aigit-setup` 专注仓库业务初始化与宿主接入；全套验收通过后删除被取代的 `aigit-plus/aigit-plugins` 与 `aigit-plus/aigit-upgrade`，不留双轨。

## 7. 验收要点

1. 离线大包按清单一次装齐 `default` 与依赖；单装 `web` 自动拉齐满足 `^0.4.0` 的 `card`；单独把 `card` 升到不兼容版本或卸 `card` 均被依赖检查拦住；`-dev` 开发版满足对应 `^` 范围但不跨不兼容次版本；错 SHA256、错平台或循环依赖明确拒绝且无残留。
2. 已有更高版本时不降级；批量事务中途出错自动回滚；`rollback` 一键退回旧版并恢复旧版常驻服务。
3. 两座临时仓库（其中一座运行 `aigit-web`）同时存在时，升级新版 `card`（带新登记点）与 `web`：两座仓库登记自动补齐、`aigit-web` 自行切到新程序，进程号可以相同；删除其中一座仓库目录后再升级，安全清理失效记录不阻塞另一座。
4. macOS/Linux 原子切软链与 Windows 无管理员权限稳定入口均通过；`aigit plugins check` 与 `aigit setup --check` 全绿。
