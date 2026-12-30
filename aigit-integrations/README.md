# aigit-integrations

这里放依赖特定外部服务、可以单独维护的插件。它们沿用 aigit 的命令与 JSON 接口，不进入内核。

- `aigit-github/` 是 GitHub 连接插件。现有代码和测试保留在工作区中，这一轮暂缓 GitHub 专属功能的扩展。

插件是否进入发行包由 `release/package.sh` 的选项控制。默认把它和多机工具一起打包，`--without-multi` 一起去掉。
