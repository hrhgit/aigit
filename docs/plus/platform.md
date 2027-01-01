# aigit-platform

这个只读命令查看当前系统和 Git 文件设置，没有事件登记或后台服务。

- `aigit platform` 显示系统、处理器、是否在 WSL 里，以及 Git 的大小写、可执行位、符号链接等文件设置。
- `aigit platform same-dir <路径> <路径>` 检查两个已存在的目录是不是同一位置，不写文件。

它用 Go 写。Rust 插件自己要用系统能力时用 `aigit-plugin-kit` 的 `platform` 模块，不调用这个命令。

## 不查全机进程

2027-01-01 负责人定：删掉读取全机进程表的代码，连同 `aigit platform check` 和在 macOS 上申请管理员权限的入口。它们只给 `aigit-disk` 判断目录有没有人在用，而有些系统读不全，读不全就什么都清不了。现在谁在用由使用的一方用 `aigit hold` 登记。

只看自己登记的那一个进程还在不在，不受这条限制，比如 `aigit hold` 按进程号占位。以后若要重新列全机进程，先说明登记为什么不够。
