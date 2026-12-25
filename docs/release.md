# 稳定版：版本号、打包、安装与退回

新机器上不用装 Rust，一条命令装好 `aigit` 和 `aigit-plus` 默认插件；升级和退回各一条命令，重启不丢，正在运行的旧进程不受影响。

## 什么主干能定为稳定版

一个主干提交要同时满足以下两条，才能定为稳定版：

1. **检查与四种测试组合全绿**：
   - `cargo fmt --all -- --check`
   - `cargo clippy --all-targets -- -D warnings`
   - `cargo test`（默认级，开内置 git 库）
   - `AIGIT_TEST_LONG=1 cargo test`（全量级，开内置 git 库）
   - `AIGIT_NO_LIB=1 cargo test`（默认级，纯 `git` 进程）
   - `AIGIT_NO_LIB=1 AIGIT_TEST_LONG=1 cargo test`（全量级，纯 `git` 进程）
2. **实际跑过一阵**：把这个提交编成最新版日常使用（dogfood）一段时间，没有冒出新问题。

定下来之后按三步落盘：

1. 在根 `Cargo.toml` 的 `[workspace.package].version` 填好目标版本号并提交到主干（若已是该版本则跳过）。
2. 在那个主干提交上打带说明的 tag：`git tag -a vX.Y.Z -m "<版本说明>"`。
3. 用 `release/package.sh` 打各平台压缩包和 `.sha256`（默认输出到 `~/aigit-releases/<版本>/`）。稳定版当前只放在本机，不发 GitHub Release，不公开下载地址。

## 版本号与 `--version`

版本号遵循 SemVer（`MAJOR.MINOR.PATCH`，tag 为 `vMAJOR.MINOR.PATCH`）。内核与所有插件统一继承根 `Cargo.toml` 的 workspace `version`。

- **0.x 阶段（当前）**：
  - `0.MINOR.0`（次版本 +1、修订号归 0）：不兼容改动（命令参数、JSON 既有字段或含义、存储或协议不兼容变更），或一轮较大的阶段性更新。
  - `0.MINOR.PATCH`（修订号 +1）：向后兼容的新功能、新插件、JSON 只加字段、缺陷修复和性能优化。
- **1.0 之后**：严格遵循 SemVer（`MAJOR` 不兼容、`MINOR` 兼容新增、`PATCH` 兼容修复）。

`aigit`、各 `aigit-plus/` 和 `aigit-pro/` 插件，以及 `aigit-integrations/` 下的程序，其 `--version`（及 `-V`）使用同一格式：

- 文本：`<程序名> <版本> (<提交号前 8 位>[, dirty])`，例如 `aigit 0.1.0 (b69ff26b)` 或 `aigit-agent 0.1.0 (b69ff26b, dirty)`。
- JSON（`--version --json` 或 `--json --version`）：`{"name","version","commit","dirty"}`。

提交号与脏状态在编译期取得（`crates/aigit/build.rs` 与 `aigit-plus/aigit-plugin-kit/build.rs`，只看已跟踪文件的未提交改动，口径同 `git describe --dirty`）。没有 git 的构建环境（如从源码压缩包编译）下提交号退回 `unknown`、`dirty` 为 `false`，不阻断编译。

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
- **动态程序清单、`--with-multi` 与 `--with-readfs`**：从 `cargo metadata` 读取 workspace 成员里的全部可执行目标，不手写清单；后续加入 workspace 的插件（如 `aigit-setup`）自动进入发行包。已停用的 `aigit-upstream` 不在 workspace 里（见 `docs/plan.md`），不编译、不打包、不安装。通过工作区路径识别 `aigit-pro/` 和 `aigit-integrations/` 下的可执行程序。传 `--with-multi` 时一并带上多机工具、`aigit-board`、`aigit-message` 与独立集成目录中的 `aigit-github`，见 [多机插件](multi/plugins.md)（Linux、Windows、macOS 目标均支持）。已冻结的 `aigit-readfs` 仍在 workspace 里照常编译与测试，但所有目标默认都不打进发行包；仅 Linux 目标支持传 `--with-readfs` 一并带入，非 Linux 目标传 `--with-readfs` 时明确报错拒绝，不悄悄忽略。
- **产物**：输出 `aigit-<版本>-<目标>.tar.gz`（Windows 为 `.zip`）及同目录的 `<压缩包>.sha256`。
- **包内结构**：顶层目录 `aigit-<版本>-<目标>/` 下包含：
  - `bin/`：当前平台适用的全部可执行程序；
  - `hosts/`：照 `aigit-plus/aigit-agent/hosts/` 原样带上的各家宿主插件包（`agy/`、`claude/`、`codex/`、`dsh/`，含隐藏配置目录）；
  - `skills/`：照 `skills/` 带上的全局 AI 技能（`aigit/SKILL.md`）；
  - `RELEASE.txt`：版本号、提交号、目标平台、Linux 最低 glibc 要求、包含与排除的程序清单（含未带原因及 `--with-readfs` / `--with-multi` 说明）、安装命令（含指定安装目录参数）及装完后的下一步提示。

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
- 包内 `plugin.json` 带发行版本、构建提交和目标平台。入口路径相对于包根，Windows 路径带 `.exe`。包内还有 `bin/`、清单指定的资源目录和 `RELEASE.txt`。聚合包提供 `aigit plugins`，用来[安装和管理独立插件包](plugins/packages.md)。

## 安装、升级与退回（`release/install.sh`、`release/install.ps1`）

**安装目录**：

- 每个版本装在 `~/.local/aigit/<版本>/`（可通过 `--install-dir` 或 `AIGIT_INSTALL_ROOT` 改位置）。
- `~/.local/aigit/current` 指向当前生效的版本：Linux/macOS 用临时符号链接原子替换；Windows 用目录联接（Junction），不需要管理员权限。正在跑的旧进程不受影响；升级后 `aigit-multi` 常驻同步程序会在下一轮自动发现程序已换并退出，下一次事件拉起新版本，不用手工停。
- 各家宿主插件包在 `~/.local/aigit/current/hosts/`。在目标仓库里跑 `aigit setup` 会自动找到并装好（见 `docs/plus/setup.md`），也可照各目录里的 `README.md` 手动安装。

**默认从本机找包**：

- 不给来源时，安装脚本在 `~/aigit-releases/`（可用 `AIGIT_RELEASE_DIR` 改）里按 SemVer 比较找出本机平台的最新版本（不看目录修改时间）；给 `--version <X.Y.Z>` 时，已装过则直接切换，没装过就从该目录找对应版本装。
- 找不到包时立即停下，说清查了哪个目录以及如何运行 `release/package.sh` 打包。
- 没有内置默认网址；只有显式传入 `--base-url <下载基地址>` 或设置 `AIGIT_RELEASE_URL`（并配合 `--version`）时才走网络。

**常见用法（Linux / macOS）**：

```sh
# 预演安装计划，不改动任何文件
sh release/install.sh --dry-run

# 从 ~/aigit-releases/ 装本机平台的最新版本（打包出新版后重跑即升级）
sh release/install.sh

# 切换到已装过的某一版（不重解压），或从 ~/aigit-releases/ 安装指定版本
sh release/install.sh --version 0.3.0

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

Windows PowerShell 对应使用 `release\install.ps1`（默认从 `~\aigit-releases\` 找本机 `.zip` 最新版，支持 `AIGIT_RELEASE_DIR` 及参数 `-From`、`-Version`、`-Rollback`、`-BaseUrl`、`-Keep`、`-NoModifyPath`、`-NoInstallSkill`、`-DryRun`）。

**行为约定**：

- **强制校验**：读取或下载压缩包后必须核对 SHA256；校验文件缺失或摘要不对时立即停下，不改动现有安装。
- **全局技能安装**：包内含 `skills/` 时，安装、升级、切换版本与退回默认把技能同步到 `~/.agents/skills/`，以及已存在的 `${CLAUDE_CONFIG_DIR:-~/.claude}/skills/`、`${CODEX_HOME:-~/.codex}/skills/`（设 `AIGIT_SKILLS_DIR` 时只装到该目录；传 `--no-install-skill` / `-NoInstallSkill` 跳过）。目标目录写入 `.aigit-managed` 摘要记录：未手改的受管技能自动随版本更新，已被手改、含额外文件、符号链接或同名外来技能一律保留并提示，不静默覆盖。
- **PATH 配置与下一步提示**：Linux/macOS 首次安装把 `~/.local/aigit/current/bin` 同时写进交互 shell 启动文件（`~/.bashrc`、`~/.zshrc` 或 fish 配置）和 `~/.profile`（登录 shell 与多数桌面会话读它；默认 shell 本身就是 `sh` 时只写 `~/.profile` 一处）；Windows 写用户 PATH。写入前明说改了哪个文件、加哪一行；重跑不重复加；传 `--no-modify-path` 两处都不改。装完结尾统一提示下一步（在目标仓库运行 `aigit setup` 自动完成中心、插件和 `hosts/` 宿主 hook 配置；若当前终端尚未把安装目录加进 `PATH`，一并给出立即可执行与持久化加入 `PATH` 的命令）。
- **图形界面与 IDE 宿主**通常要重新登录或重启后才看得到新的 PATH。同协议版本的补丁升级经 `current` 软链尽量无感续跑，四家随包宿主的托管全局包（Claude Code、Codex、Antigravity、`dsh`）在 `aigit setup` 时支持原地自升级；仅当挪动安装目录或协议不兼容时，再运行 `aigit setup` / `aigit setup --host <id> --check` 核对登记与缓存并重开会话。详见[Claude Code 安装说明](../aigit-plus/aigit-agent/hosts/claude/README.md)与[配置说明](plus/setup.md)。
- **幂等与保留**：重跑同一版本不覆盖已有文件、不重复改 PATH；默认保留最近 3 个版本（`--keep N` 可调），多余的旧版本在新安装时自动清理。
- **旧包删减程序的处理**：每个版本装在独立目录、`current` 整份原子切换（`--force` 整目录替换），从带 `aigit-readfs`、`aigit-multi` 等程序的旧包升级到不再包含它们的新包时，旧程序随旧版本目录一起换下，不会留在 `current/bin` 混充新版，安装脚本也会在输出里列出已换下的程序名；若旧版本尚未清理，`--rollback` 仍可整份退回。
- **升级与退回**都通过安装脚本切换程序。新版本打包进 `~/aigit-releases/<版本>/` 后重跑安装脚本即可升级，`--rollback` 切回上一版。两种操作都不转换仓库数据。
- **只支持当前中心格式。** 遇到 `format` 错误时，`aigit init`、普通 `aigit setup`、预演、`--check` 与不带 `--purge` 的 `--remove` 均明确拒绝并保留原中心和用户文件。需要切到新版时，运行 `aigit setup --remove --purge` 直接删除旧中心、内部引用、钩子与插件登记，再运行新版 `aigit setup` 重建。该操作保留 Git 工作树和用户文件，旧中心里的队列、事件、冲突与插件状态不迁移。
- **失败说清**：任一步失败立即中止，输出卡在哪一步以及处理建议，不悄悄降级。

## 以后要放到网上时改哪几处

将来决定把稳定版放到内网文件服务器或 Release 托管时，只需要改三处：

1. **上传产物**：按 `<下载基地址>/v<版本>/aigit-<版本>-<目标>.<后缀>` 与同名 `.sha256` 放好各平台包；此时用户已经可以用 `--base-url <下载基地址> --version <版本>`（或设 `AIGIT_RELEASE_URL`）安装，脚本不用改。
2. **如需默认走网络**：在 `release/install.sh` 和 `release/install.ps1` 补上默认下载基地址，并为省略 `--version` 时增加最新版本号查询（例如发布一份记录最新版本号的小文本或读托管接口）。
3. **更新文档**：在本篇补充推 tag、上传产物以及面向终端用户的在线安装命令。
