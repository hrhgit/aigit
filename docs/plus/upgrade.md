# aigit upgrade：升级 aigit 自己

```sh
aigit upgrade              # 换到最新稳定版
aigit upgrade --main       # 在 aigit 源码仓库里，用主干现编一版换上（自用）
aigit upgrade --check      # 只看有没有新版，可与 --main 一起用
aigit upgrade --rollback   # 退回上一版
```

第一次安装仍用[安装脚本](../release.md)。从 0.4.0 或更早的版本过来也要先用它装一次，那些包里没有这条命令。

## 做了什么

1. **找新版。** 稳定版看 GitHub 发布页 `releases/latest` 跳转到哪个标签，不用 GitHub API。`--main` 看本仓库主干的提交。
2. **比较。** 稳定版只往新的换，装着的更新就不动。`--main` 只看装着的是不是同一个提交。
3. **换上。** 调发行包里带的 `install.sh`（Windows 是 `install.ps1`），下载、校验、切换、清理旧版和退回都由它做，这里不另写一份。
4. **核对。** 运行换好的程序，看版本和提交对不对。
5. **等底座换过来。** 底座和它管的常驻程序发现换版会[自己交接](../plugins/daemon.md)，这里最多等 60 秒，看到新起的底座进程为止。底座没在跑就不等。

它不改仓库里的登记，也不修旧状态。换好后在各仓库运行 `aigit setup --check`，需要时再 `aigit setup --repair`，见[升级后恢复自动记录](setup.md#升级后恢复自动记录)。

## 用主干现编

源码从仓库克隆到 `~/.cache/aigit/upgrade/<仓库>/src`（设了 `XDG_CACHE_HOME` 就在那里），只编主干上已提交的内容，工作目录里没落地的改动不进去。编译缓存也留在那里，要空间时整个目录可以删。

包里的程序种类跟着装着的走：装着 `aigit-multi` 就带多机，装着 `aigit-readfs` 就带它。Linux 上按本机的 glibc 编，不需要 zig，包不适合拷到更旧的系统。要给别的机器用，运行 `release/package.sh --dev`。Windows 上不能现编。

版本号写成 `0.4.1-dev.122+46127e97`，含义见[自用版](../release.md#自用版)。

## 选项

- `--keep <N>`：换好后保留最近几个版本，省略时照安装脚本默认留 3 个。
- git 配置 `aigit-upgrade.url`：发布地址，默认 `https://github.com/hrhgit/aigit/releases`。换成自己的地址时，`<地址>/latest` 要跳转到 `<地址>/tag/v<版本>`，文件放在 `<地址>/download/v<版本>/`。
- 安装目录依次看 `AIGIT_INSTALL_ROOT`、本程序所在的安装目录和 `~/.local/aigit`。

## JSON

- 升级和退回答 `changed`、`from`、`to`（各有 `version`、`commit`）和 `daemon`。底座没在跑时 `daemon` 是 `null`，否则是 `{"switched": true|false}`。
- `--check` 答 `current`、`available` 和 `newer`。`available` 里稳定版只有 `version`，主干只有 `commit`，另一项是 `null`。

测试在 `aigit-plus/aigit-upgrade/tests/upgrade.rs`，用假的发行包和真的安装脚本。
