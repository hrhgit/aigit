# 稳定版：版本号、打包、安装与退回

新机器上不用装 Rust，一条命令装好 `aigit` 和 `aigit-plus` 默认插件；升级和退回各一条命令，重启不丢，正在运行的旧进程不受影响。装好以后的插件安装、升级、源码热装与整批退回统一由内置命令 [`aigit plugins`](plugins/base.md) 管理。

## 什么主干能定为稳定版

一个主干提交要同时满足以下两条，才能定为稳定版：

1. **检查与四种测试组合全绿**：
   - `cargo fmt --all -- --check`
   - `go vet ./... && go tool errcheck ./... && go tool exhaustive ./... && go test ./...`
   - `cargo clippy --all-targets -- -D warnings`
   - `cargo test`（默认级，开内置 git 库）
   - `AIGIT_TEST_LONG=1 cargo test`（全量级，开内置 git 库）
   - `AIGIT_NO_LIB=1 cargo test`（默认级，纯 `git` 进程）
   - `AIGIT_NO_LIB=1 AIGIT_TEST_LONG=1 cargo test`（全量级，纯 `git` 进程）
2. **实际跑过一阵**：把这个提交编成最新版日常使用（dogfood）一段时间，没有冒出新问题。

定下来之后按三步落盘：

1. 在根 `Cargo.toml` 的 `[workspace.package].version` 填好目标版本号并提交到主干（若已是该版本则跳过）。
2. 在那个主干提交上打带说明的 tag：`git tag -a vX.Y.Z -m "<版本说明>"`。
3. 推送主干与标签：`git push origin main && git push origin vX.Y.Z`。[`.github/workflows/release.yml`](../.github/workflows/release.yml) 会自动核对版本号、为 5 个平台编译并打包（含 `--with-multi`）后发布到 GitHub Releases；本机离线打包仍可直接运行 `release/package.sh`（默认输出到 `~/aigit-releases/<版本>/`）。

## 版本号与 `--version`

版本号遵循 SemVer（`MAJOR.MINOR.PATCH`，tag 为 `vMAJOR.MINOR.PATCH`）。内核与所有插件统一继承根 `Cargo.toml` 的 workspace `version`。

- **0.x 阶段（当前）**：
  - `0.MINOR.0`（次版本 +1、修订号归 0）：不兼容改动（命令参数、JSON 既有字段或含义、存储或协议不兼容变更），或一轮较大的阶段性更新。
  - `0.MINOR.PATCH`（修订号 +1）：向后兼容的新功能、新插件、JSON 只加字段、缺陷修复和性能优化。
- **1.0 之后**：严格遵循 SemVer（`MAJOR` 不兼容、`MINOR` 兼容新增、`PATCH` 兼容修复）。

`aigit`、各 `aigit-plus/` 和 `aigit-pro/` 插件，以及 `aigit-integrations/` 下的程序，其 `--version`（及 `-V`）使用同一格式：

- 文本：`<程序名> <版本> (<提交号前 8 位>[, dirty])`，例如 `aigit 0.1.0 (b69ff26b)` 或 `aigit-agent 0.1.0 (b69ff26b, dirty)`。
- JSON（`--version --json` 或 `--json --version`）：`{"name","version","commit","dirty"}`。

提交号与脏状态由 `release/package.sh` 和 `aigit plugins dev` 在编译时经 `AIGIT_BUILD_COMMIT`、`AIGIT_BUILD_DIRTY` 传入，只看已跟踪文件的未提交改动，口径同 `git describe --dirty`。平时直接 `cargo build` 出来的程序，提交号写 `unknown`、`dirty` 为 `false`，这样提交、落地和查看状态都不会引起重编。

### 自用版

`release/package.sh --dev` 给没发版的提交算一个版本号，如 `0.4.1-dev.122+46127e97`：

- `0.4.1` 是上个稳定版 `0.4.0` 的下一个修订号。`Cargo.toml` 已改成更新的版本时用那一个。
- `122` 是上个稳定版标签之后的提交数，没有稳定标签时取 HEAD 可达的提交总数。
- `46127e97` 是提交号，不参与比较。

按 SemVer，它比 `0.4.0` 新，比 `0.4.1` 旧，所以升级时新旧排得对。程序自己的 `--version` 仍答 `Cargo.toml` 的版本和提交号。

自用版编得勤，不做 LTO（链接时的整体优化），要做就设 `CARGO_PROFILE_RELEASE_LTO=thin`。正式版照 `Cargo.toml` 做 thin LTO。

不要写成 `0.4.0-46127e97`，按 SemVer 那比 `0.4.0` 还旧，重跑安装会换回 `0.4.0`。

## 打包（`release/package.sh`）

直接运行 `release/package.sh` 即可按目标平台自动执行 release 编译并打包，**不需要事先运行 `cargo build --release`**（`cargo build --release` 输出在 `target/release/`，而带 `--target` 的构建输出在 `target/<triple>/release/`，提前手编会白编一遍）。

```sh
# 打包本机 Linux 版（默认走 cargo zigbuild，要求 glibc 2.28 以上；默认不含 aigit-readfs、多机和外部集成程序）
release/package.sh --target x86_64-unknown-linux-gnu

# 带上多机工具（含 aigit-board、aigit-message 与独立目录中的 aigit-github；Linux、Windows、macOS 目标均支持）
release/package.sh --target x86_64-unknown-linux-gnu --with-multi
release/package.sh --target x86_64-pc-windows-gnu --with-multi

# 如需在 Linux 包里一并带上已冻结的 aigit-readfs
release/package.sh --target x86_64-unknown-linux-gnu --with-readfs

# 显式改用本机 cargo build（不走 zigbuild；会在 RELEASE.txt 写明实测最低 glibc）
release/package.sh --target x86_64-unknown-linux-gnu --native-glibc

# 交叉打包 Windows 版（默认不含多机和外部集成程序），同样落到 ~/aigit-releases/<版本>/
release/package.sh --target x86_64-pc-windows-gnu

# 预演打包计划，不编译、不写文件
release/package.sh --dry-run

# 打一个独立插件包
release/package.sh --plugin disk --target x86_64-unknown-linux-gnu
release/package.sh --plugin agent --target x86_64-pc-windows-gnu
```

- **Linux 构建前提与 glibc 2.28 基线**：新构建机（如 Ubuntu 24.04，glibc 2.39）直接 `cargo build` 编出的程序在较旧服务器（如 Ubuntu 22.04，glibc 2.35）上会因缺少新版 `GLIBC_x.y` 符号无法启动。打 Linux GNU 目标（`x86_64-unknown-linux-gnu`、`aarch64-unknown-linux-gnu`）时，`release/package.sh` 默认改用 `cargo zigbuild --target <triple>.2.28`（产物目录名和包名仍为 `<triple>`），把最低要求钉在 **glibc 2.28**——刚好覆盖 Debian 10、RHEL/Rocky/Alma 8、Ubuntu 20.04/22.04 及之后的常见 Linux 发行版，同时与 Rust 及 `rusqlite`/`gix` 依赖链兼容。平时开发和跑测试照常用 `cargo build` / `cargo test`，只在打包时用 `cargo zigbuild`。
  - 安装前提（任选一种装好 `zig` 并放入 `PATH`）：
    ```sh
    cargo install cargo-zigbuild
    # 安装 zig（示例：经独立 Python venv 装 ziglang 并链接到 ~/.local/bin/zig，或直接放入官方 zig 发行包）
    python3 -m venv ~/.local/zigvenv && ~/.local/zigvenv/bin/pip install ziglang
    mkdir -p ~/.local/bin && ln -sf ~/.local/zigvenv/bin/python-zig ~/.local/bin/zig
    # 核对可用：zig version && cargo zigbuild --help
    ```
  - 缺少 `cargo-zigbuild` 或 `zig` 时，脚本立即停下报错，不悄悄退回成要求新版 glibc 的本机构建；确需按本机 glibc 打包时须显式传 `--native-glibc`。
  - 编译完成后，脚本自动用 `objdump -T`（或 `readelf`）检查包内每个 ELF 程序所需的最高 `GLIBC_x.y`：默认模式下超过 `2.28`（或含 `GLIBC_PRIVATE`）直接失败；通过后在 `RELEASE.txt` 写明 `Linux 需要 glibc 2.28 以上`（`--native-glibc` 模式下写明实测最低 glibc 版本）。

- **默认输出位置**：不给 `--out` 时默认输出到 `~/aigit-releases/<版本>/`（可用 `AIGIT_RELEASE_DIR` 改根目录，或用 `--out <目录>` 直接指定目录），压缩包和 `.sha256` 并排放。
- **动态程序清单、`--with-multi` 与 `--with-readfs`**：从 `cargo metadata` 读取 workspace 成员里的全部可执行目标，不手写清单；插件通过 release/plugins/ 下的定义列出入口与资源。用 Go 写的程序由定义里的 `go` 指明目录，改用 `go build` 静态编译，不走 zigbuild，也不核对 glibc（见 [用 Go 写插件](plugins/go.md)）。已停用的 `aigit-upstream` 不在 workspace 里（见 `docs/plan.md`），不编译、不打包、不安装。通过工作区路径识别 `aigit-pro/` 和 `aigit-integrations/` 下的可执行程序。传 `--with-multi` 时一并带上多机工具、`aigit-board`、`aigit-message` 与独立集成目录中的 `aigit-github`，见 [多机插件](multi/plugins.md)（Linux、Windows、macOS 目标均支持）。已冻结的 `aigit-readfs` 仍在 workspace 里照常编译与测试，但所有目标默认都不打进发行包；仅 Linux 目标支持传 `--with-readfs` 一并带入，非 Linux 目标传 `--with-readfs` 时明确报错拒绝，不悄悄忽略。
- **产物**：输出 `aigit-<版本>-<目标>.tar.gz`（Windows 为 `.zip`）及同目录的 `<压缩包>.sha256`。
- **包内结构**：顶层目录 `aigit-<版本>-<目标>/` 采用统一底座格式（见 [插件管理底座](plugins/base.md)）：
  - `release.json`（`schema: 1`）：大包总清单、内容校验和与组合定义（`default`、`multi`、`all`）；
  - `core/`：`plugin.json`（`schema: 2`）、`bin/aigit` 与随包全局 AI 技能 `skills/`；
  - `plugins/<id>/`：各插件的 `plugin.json`（`schema: 2`）、`bin/aigit-<id>…` 与各自资源（如 `plugins/agent/hosts/`）；
  - `install.sh`（Windows 包是 `install.ps1`）：薄引导脚本，解包后调用 `core/bin/aigit plugins apply` 完成安装与全仓库对齐；
  - `RELEASE.txt`：版本号、提交号、目标平台、Linux 最低 glibc 要求、包含与排除的程序清单及使用说明。

各目标平台情况：

| 目标平台 | 包格式 | 排除的程序与说明 |
|---|---|---|
| `x86_64-unknown-linux-gnu` / `aarch64-unknown-linux-gnu` | `.tar.gz` | 默认排除 `aigit-pro/` 下的程序（传 `--with-multi` 可带入）与 `aigit-readfs`（已冻结，传 `--with-readfs` 可带入）；默认走 `cargo zigbuild --target <triple>.2.28`（需 `cargo-zigbuild` 与 `zig`，要求 glibc 2.28 以上），传 `--native-glibc` 可改用本机 `cargo build` |
| `x86_64-pc-windows-gnu` | `.zip` | 默认排除 `aigit-pro/` 下的程序（传 `--with-multi` 可带入）与 `aigit-readfs`（依赖 Linux FUSE，传 `--with-readfs` 报错拒绝）；Linux/WSL 下经 mingw-w64 交叉编译 |
| `aarch64-apple-darwin` / `x86_64-apple-darwin` | `.tar.gz` | 默认排除 `aigit-pro/` 下的程序（传 `--with-multi` 可带入）与 `aigit-readfs`（依赖 Linux FUSE，传 `--with-readfs` 报错拒绝）；脚本保留目标参数，Linux/WSL 机器无法编译，需在 macOS 上或配好交叉 SDK 的环境构建 |

### 独立插件包

`--plugin <名字>` 从 `release/plugins/<名字>.json` 读发行单元。版本取该单元入口的 Cargo 版本，所有入口须同版。`--dry-run` 可预览选中的程序、资源和产物位置。`--with-multi`、`--with-readfs` 用于聚合包。

- 源清单的 `entrypoints` 列 Cargo 可执行目标名，`interfaces` 记录使用的版本化协议，`capabilities` 列公开命令和 aigit 登记点。`platforms` 可限制系统，例如 `readfs` 只支持 Linux。`assets` 把包内目录名映射到仓库内的资源目录。`agent` 的发行单元含 `aigit-who`、四家适配程序和 `hosts/`。
- 产物为 `aigit-<名字>-<版本>-<目标平台>.<后缀>` 和对应的 `.sha256`，默认放在 `~/aigit-releases/plugins/<名字>/<版本>/`。`AIGIT_RELEASE_DIR` 可换根目录，`--out` 可指定最终输出目录。
- 包内 `plugin.json` 带发行版本、构建提交和目标平台。入口路径相对于包根，Windows 路径带 `.exe`。包内还有 `bin/`、清单指定的资源目录和 `RELEASE.txt`。主程序内置 `aigit plugins`，用来[安装和管理独立插件包](plugins/packages.md)。

## 安装、升级与退回（`release/install.sh`、`release/install.ps1`）

**安装目录**：

- 底座根目录默认为 `~/.local/aigit/`（可通过 `--install-dir` 或 `AIGIT_INSTALL_ROOT` 改位置），统一维护 `core/<版本>/`、`plugins/<id>/<版本>/`、`repos.json`、`tx.json` 与唯一稳定入口目录 `~/.local/aigit/bin/`。
- Linux/macOS 原子切软链；Windows 更新稳定入口无需管理员权限，[运行中替换入口](issues/2026-12-29-plugins-windows-running-entry.md)待验证。升级或退回时底座遍历 `repos.json` 对齐各仓库登记，核对 web 和 multi 等常驻插件的自行交接结果。
- 各家宿主插件包随 `agent` 插件保存在 `~/.local/aigit/plugins/agent/<版本>/hosts/`；在目标仓库里跑 `aigit setup` 会自动找到并装好（见 `docs/plus/setup.md`）。

**默认从本机找包**：

- 不给来源时，安装脚本在 `~/aigit-releases/`（可用 `AIGIT_RELEASE_DIR` 改）里按 SemVer 比较找出本机平台的最新版本（不看目录修改时间），已装的版本比它们都新时不动；给 `--version <X.Y.Z>` 时，从该目录找对应版本安装，可显式降级。
- 找不到包时立即停下，说清查了哪个目录以及如何运行 `release/package.sh` 打包。
- 没有内置默认网址；只有显式传入 `--base-url <下载基地址>` 或设置 `AIGIT_RELEASE_URL`（并配合 `--version`）时才走网络。

**常见用法（Linux / macOS）**：

```sh
# 预演安装计划，不改动任何文件
sh release/install.sh --dry-run

# 从 ~/aigit-releases/ 装本机平台的最新版本（打包出新版后重跑即升级）
sh release/install.sh

# 从 ~/aigit-releases/ 安装指定版本
sh release/install.sh --version 0.4.0

# 退回上一版（不删当前版本）
sh release/install.sh --rollback

# 从指定路径的压缩包安装（同目录须有 .sha256，或用 --sha256 / --sha256-file 指定）
sh release/install.sh --from /path/to/aigit-0.1.0-x86_64-unknown-linux-gnu.tar.gz

# 仅在显式指定下载基地址时才从网络拉取
sh release/install.sh --version 0.1.0 --base-url <下载基地址>

# 不改 shell 启动文件（交互 shell 配置与 ~/.profile 都不改）
sh release/install.sh --no-modify-path

# 不安装/更新全局 AI 技能（SKILL.md）
sh release/install.sh --no-install-skill
```

Windows PowerShell 对应使用 `release\install.ps1`（默认从 `~\aigit-releases\` 找本机 `.zip` 最新版，支持 `AIGIT_RELEASE_DIR` 及参数 `-From`、`-Version`、`-Rollback`、`-BaseUrl`、`-Set`、`-NoModifyPath`、`-NoInstallSkill`、`-DryRun`）。

**行为约定**：

- **强制校验**：读取或下载压缩包后必须核对 SHA256；校验文件缺失或摘要不对时立即停下，不改动现有安装。
- **全局技能安装**：包内含 `skills/` 时，安装、升级、切换版本与退回默认把技能同步到 `~/.agents/skills/`，以及已存在的 `${CLAUDE_CONFIG_DIR:-~/.claude}/skills/`、`${CODEX_HOME:-~/.codex}/skills/`（设 `AIGIT_SKILLS_DIR` 时只装到该目录；传 `--no-install-skill` / `-NoInstallSkill` 跳过）。目标目录写入 `.aigit-managed` 摘要记录：未手改的受管技能自动随版本更新，已被手改、含额外文件、符号链接或同名外来技能一律保留并提示，不静默覆盖。
- **PATH 配置与下一步提示**：Linux/macOS 首次安装把 `~/.local/aigit/bin` 同时写进交互 shell 启动文件（`~/.bashrc`、`~/.zshrc` 或 fish 配置）和 `~/.profile`（登录 shell 与多数桌面会话读它；默认 shell 本身就是 `sh` 时只写 `~/.profile` 一处）；Windows 写用户 PATH。写入前明说改了哪个文件、加哪一行；重跑不重复加；传 `--no-modify-path` 两处都不改。装完结尾统一提示下一步（在目标仓库运行 `aigit setup` 自动完成中心、插件和 `hosts/` 宿主 hook 配置；若当前终端尚未把安装目录加进 `PATH`，一并给出立即可执行与持久化加入 `PATH` 的命令）。
- **图形界面与 IDE 宿主**通常要重新登录或重启后才看得到新的 PATH。同协议版本的补丁升级经稳定入口尽量无感续跑，四家随包宿主的托管全局包（Claude Code、Codex、Antigravity、`dsh`）在 `aigit setup` 时支持原地自升级；仅当挪动安装目录或协议不兼容时，再运行 `aigit setup` / `aigit setup --host <id> --check` 核对登记与缓存并重开会话。详见[Claude Code 安装说明](../aigit-plus/aigit-agent/hosts/claude/README.md)与[配置说明](plus/setup.md)。
- 每个单元留当前版和前两版，手改目录保留。切换中断后，下一次取得安装锁先恢复，再按真实入口修复缺失或错指。重跑也会补齐仓库登记。
- **升级范围**：默认装 default，带多机程序的包可用 --set all 装齐。清单里已有的本机插件一并升级，清单外的插件保留。卸载或整批退回要移除在用插件时先列出仓库。确认要逐仓库卸载时用 `aigit plugins remove <id> --uninstall-repos` 或 `aigit plugins rollback --uninstall-repos`，多机插件可能清理远端引用。
- **升级与退回**都通过安装脚本切换程序。新版本打包进 `~/aigit-releases/<版本>/` 后重跑安装脚本即可升级，`--rollback` 切回上一版。两种操作都不转换仓库数据。
- **只支持当前中心格式。** 遇到 `format` 错误时，`aigit init`、普通 `aigit setup`、预演、`--check` 与不带 `--purge` 的 `--remove` 均明确拒绝并保留原中心和用户文件。需要切到新版时，运行 `aigit setup --remove --purge` 直接删除旧中心、内部引用、钩子与插件登记，再运行新版 `aigit setup` 重建。该操作保留 Git 工作树和用户文件，旧中心里的队列、事件、冲突与插件状态不迁移。
- **退出码 3** 表示程序已切换，部分仓库登记或服务核对失败（`repo_alignment`）。两个安装脚本都会按所选参数处理完 PATH 再返回 3。按提示修好后重跑原安装命令即可。常驻服务自行换版，仍在运行旧程序时会显示“交接中”。

## GitHub 自动发布与在线安装

推送符合 SemVer 的 `v*` 标签（例如 `git tag -a v0.4.1 -m "<版本说明>" && git push origin v0.4.1`）后，[`.github/workflows/release.yml`](../.github/workflows/release.yml) 会自动执行：

1. **版本校验**：核对标签号符合 SemVer 且与根 `Cargo.toml` 的 `[workspace.package].version` 一致；带 `-` 预发布后缀的标签自动标为 Pre-release。
2. **五平台并行打包与自检**：依次构建 `x86_64-unknown-linux-gnu`、`aarch64-unknown-linux-gnu`（均经 `cargo zigbuild` 锁定 glibc 2.28 基线）、`x86_64-pc-windows-gnu`、`aarch64-apple-darwin` 与 `x86_64-apple-darwin`（默认带 `--with-multi`），核对 `.sha256` 并对原生平台运行 `--version --json` 自检。
3. **发布产物**：创建或更新对应标签的 GitHub Release（已有 Release 时仅覆盖上传产物，不覆写手写说明），附带各平台压缩包、同名 `.sha256`、汇总 `SHA256SUMS.txt` 以及 `install.sh` / `install.ps1`。也可在 GitHub Actions 页面手动触发 `workflow_dispatch`：留空 `tag` 会给所选提交编出[自用版](#自用版)安装包，不发布 Release。`targets` 可只编要用的平台（如 `gh workflow run release.yml -f targets=x86_64-unknown-linux-gnu`），留空编全部，填了 `tag` 时须留空。编好后用 `gh run download <运行号> -n dist-<目标平台>` 下载后以 `aigit plugins apply --from <包>` 正常升级；填入已有 `tag` 可补发或重传产物。

终端用户可直接从 GitHub Releases 在线安装（替换 `<版本>`，例如 `0.4.1`）：

```sh
# Linux / macOS
curl -fsSL https://github.com/hrhgit/aigit/releases/download/v<版本>/install.sh | sh -s -- \
  --base-url https://github.com/hrhgit/aigit/releases/download --version <版本>
```

```powershell
# Windows PowerShell
irm https://github.com/hrhgit/aigit/releases/download/v<版本>/install.ps1 -OutFile install.ps1
powershell -ExecutionPolicy Bypass -File .\install.ps1 -BaseUrl https://github.com/hrhgit/aigit/releases/download -Version <版本>
```

若使用自有对象存储、国内 CDN 或内网镜像托管，按 `<下载基地址>/v<版本>/aigit-<版本>-<目标>.<后缀>` 与同名 `.sha256` 同步即可，只需把 `--base-url`（或 `AIGIT_RELEASE_URL`）换成镜像地址。
