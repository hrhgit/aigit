# 独立安装插件包

带 `aigit-plugins` 的聚合包可通过 `aigit plugins` 管理单个插件发行包。聚合包仍由 `release/install.sh` 或 `release/install.ps1` 安装。独立包的打包命令见[发行说明](../release.md#独立插件包)。

```sh
aigit plugins install disk
aigit plugins list
aigit plugins exec disk -- --version --json
aigit plugins update disk
aigit plugins rollback disk
aigit plugins remove disk
```

默认在 `~/aigit-releases/plugins/<插件>/<版本>/` 查找本机目标平台的包，按 SemVer 选版本。可用 `AIGIT_RELEASE_DIR` 换发行根目录，或者在 `install`、`update` 上用 `--from <本地归档>` 指定包、用 `--version <版本>` 精确选择。归档旁须有 `.sha256`，例如用 `release/package.sh --plugin disk` 同时生成的文件。安装器核对包摘要、插件 ID、版本、目标平台和入口路径。相同版本的不同归档需换发行版本号。

独立包位于 `~/.local/aigit/plugins/<插件>/<版本>/`，各插件的 `current.json` 记录当前选择和回退顺序。安装器同时维护 `plugins/<插件>/current/bin/` 下的稳定入口，已启用仓库登记这个入口后，升级和回退会跟随当前选择，不再指向旧版本目录。用 `--install-dir <根目录>` 或 `AIGIT_INSTALL_ROOT` 可换安装根目录。新包完整写入之后才切换版本，退回会选回上一次启用的版本。旧版本留在磁盘，直到卸载。卸载会检查安装时记录的文件，有手改或额外文件时报告目录并保留。它只处理该插件的独立安装。

`aigit plugins exec <插件> -- <参数>` 运行独立包的当前版本，可用 `--bin <程序名>` 选择包内其他入口。普通 `aigit <插件>` 仍按仓库登记和 `PATH` 查找程序。安装后可运行 `aigit setup --only <插件>`，setup 会从当前独立包的 `plugin.json` 发现入口并把插件登记到稳定入口，之后普通 `aigit <插件>` 直接可用。当前仓库已经登记该独立包且没有显式 `.program` 覆盖时，`install`、`update`、`rollback` 会自动刷新 `aigit.<插件>.registered`，不会新启用插件或改动插件点。`aigit setup --remove --only <插件>` 只撤登记，包文件仍由 `aigit plugins remove` 管理。

### 仓库选择与版本检查

`aigit setup` 优先使用显式的 `aigit.<插件>.program` 和 `aigit.pluginPath`。有同名独立包时使用其当前版本，否则从聚合包和 `PATH` 查找。默认仍启用 `agent`、`crosscheck`、`bigfile`、`mergedriver` 和 `test`。清单未声明插件点的工具（例如 `platform`、`review`）通过 `setup --only` 登记命令入口。`multi` 仍通过 `setup --remote` 接上同步。

`aigit setup --check` 对照独立包清单核对实际运行程序的版本和构建提交。聚合程序仍与 `aigit` 对齐。包管理器拒绝不支持的内核请求版本，setup 在启用时也核对宿主协议。宿主适配器从 `agent` 独立包登记到稳定入口后，包的升级和回退会切换它们的程序和随包资源。
