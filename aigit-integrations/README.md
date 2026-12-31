# aigit-integrations

这里放依赖特定外部服务、可以单独维护的插件。它们沿用 aigit 的命令与 JSON 接口，不进入内核。

- `aigit-github/` 是用 Go 写的 GitHub 连接插件。原有 Rust 黑盒测试由 `aigit-test-kit` 按发行清单编出 Go 程序后运行。这一轮暂缓 GitHub 专属功能的扩展。

插件是否进入发行包由 `release/package.sh` 的选项控制。默认把它和多机工具一起打包，`--without-multi` 一起去掉。
