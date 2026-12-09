# 稳定版：版本号、打包、安装与退回

新机器上不用装 Rust，一条命令装好 `aigit` 和 `aigit-plus` 全部插件；升级和退回各一条命令，重启不丢，正在运行的旧进程不受影响。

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
3. 用 `release/package.sh` 打各平台压缩包和 `.sha256`；推不推到远端、Release 放哪里及公不公开由负责人决定。

## 版本号与 `--version`

版本号遵循 SemVer（`MAJOR.MINOR.PATCH`，tag 为 `vMAJOR.MINOR.PATCH`）。内核与所有插件统一继承根 `Cargo.toml` 的 workspace `version`。

- **0.x 阶段（当前）**：
  - `0.MINOR.0`（次版本 +1、修订号归 0）：不兼容改动（命令参数、JSON 既有字段或含义、存储/协议不兼容变更、需要手工迁移的改动），或一轮较大的阶段性更新。
  - `0.MINOR.PATCH`（修订号 +1）：向后兼容的新功能、新插件、JSON 只加字段、缺陷修复和性能优化。
- **1.0 之后**：严格遵循 SemVer（`MAJOR` 不兼容、`MINOR` 兼容新增、`PATCH` 兼容修复）。

`aigit` 和 `aigit-plus/` 下每个插件的 `--version`（及 `-V`）使用同一格式：

- 文本：`<程序名> <版本> (<提交号前 8 位>[, dirty])`，例如 `aigit 0.1.0 (b69ff26b)` 或 `aigit-agent 0.1.0 (b69ff26b, dirty)`。
- JSON（`--version --json` 或 `--json --version`）：`{"name","version","commit","dirty"}`。

提交号与脏状态在编译期取得（`crates/aigit/build.rs` 与 `aigit-plus/aigit-plugin-kit/build.rs`，只看已跟踪文件的未提交改动，口径同 `git describe --dirty`）。没有 git 的构建环境（如从源码压缩包编译）下提交号退回 `unknown`、`dirty` 为 `false`，不阻断编译。

## 打包（`release/package.sh`）

```sh
release/package.sh --target x86_64-unknown-linux-gnu --out /path/to/out
release/package.sh --target x86_64-pc-windows-gnu --out /path/to/out
release/package.sh --dry-run
```

- **动态程序清单**：从 `cargo metadata` 读取 workspace 成员里的全部可执行目标，不手写清单；后续加入 workspace 的插件（如 `aigit-setup`）自动进入发行包。
- **产物**：输出 `aigit-<版本>-<目标>.tar.gz`（Windows 为 `.zip`）及同目录的 `<压缩包>.sha256`。
- **包内结构**：顶层目录 `aigit-<版本>-<目标>/` 下包含：
  - `bin/`：当前平台适用的全部可执行程序；
  - `hosts/`：照 `aigit-plus/aigit-agent/hosts/` 原样带上的各家宿主插件包（`agy/`、`claude/`、`codex/`、`dsh/`，含隐藏配置目录）；
  - `RELEASE.txt`：版本号、提交号、目标平台、包含与排除的程序清单及安装提示。

各目标平台情况：

| 目标平台 | 包格式 | 排除的程序与说明 |
|---|---|---|
| `x86_64-unknown-linux-gnu` | `.tar.gz` | 无排除，包含全部 workspace 程序；本机 Linux/WSL 直接编译 |
| `x86_64-pc-windows-gnu` | `.zip` | 排除 `aigit-readfs`（依赖 Linux FUSE，在 Windows 上只报 `unsupported`）；Linux/WSL 下经 mingw-w64 交叉编译 |
| `aarch64-apple-darwin` / `x86_64-apple-darwin` | `.tar.gz` | 排除 `aigit-readfs`；脚本保留目标参数，Linux/WSL 机器无法编译，需在 macOS 上或配好交叉 SDK 的环境构建 |

## 安装、升级与退回（`release/install.sh`、`release/install.ps1`）

**安装目录**：

- 每个版本装在 `~/.local/aigit/<版本>/`（可通过 `--install-dir` 或 `AIGIT_INSTALL_ROOT` 改位置）。
- `~/.local/aigit/current` 指向当前生效的版本：Linux/macOS 用临时符号链接原子替换；Windows 用目录联接（Junction），不需要管理员权限。正在跑的旧进程不受影响。
- 各家宿主插件包在 `~/.local/aigit/current/hosts/`，照各目录里的 `README.md` 装进对应宿主即可。

**常见用法（Linux / macOS）**：

```sh
# 预演安装计划，不改动任何文件
sh release/install.sh --dry-run --from /path/to/aigit-0.1.0-x86_64-unknown-linux-gnu.tar.gz

# 从本地压缩包安装（同目录须有 .sha256，或用 --sha256 / --sha256-file 指定）
sh release/install.sh --from /path/to/aigit-0.1.0-x86_64-unknown-linux-gnu.tar.gz

# 从 URL 安装指定版本（--base-url 或 AIGIT_RELEASE_URL；内置默认地址为占位值，待定）
sh release/install.sh --version 0.1.0 --base-url https://example.com/aigit/releases

# 切换到已装过的某一版（不重下）或安装新版本
sh release/install.sh --version 0.2.0

# 退回上一版（不删当前版本）
sh release/install.sh --rollback

# 不改 shell 启动文件
sh release/install.sh --no-modify-path --from /path/to/pkg.tar.gz
```

Windows PowerShell 对应使用 `release/install.ps1`（参数为 `-From`、`-Version`、`-Rollback`、`-BaseUrl`、`-Keep`、`-NoModifyPath`、`-DryRun`）。

**行为约定**：

- **强制校验**：下载或读取本地压缩包后必须核对 SHA256；校验文件缺失或摘要不对时立即停下，不改动现有安装。
- **PATH 配置**：首次安装把 `~/.local/aigit/current/bin` 加进 shell 启动文件（`~/.bashrc`、`~/.zshrc`、`~/.profile` 或 fish 配置；Windows 写用户 PATH）。写入前明说改哪个文件、加哪一行；重跑不重复加；传 `--no-modify-path` 跳过。
- **幂等与保留**：重跑同一版本不覆盖已有文件、不重复改 PATH；默认保留最近 3 个版本（`--keep N` 可调），多余的旧版本在新安装时自动清理。
- **升级与退回方式**：升级与退回都是重跑这个安装脚本，这一轮不做 `aigit self-update` 命令。
- **失败说清**：任一步失败立即中止，输出卡在哪一步以及处理建议，不悄悄降级。
