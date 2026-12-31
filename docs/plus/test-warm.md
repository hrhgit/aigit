# Mac 上复用测试程序

2027-01-01，负责人确认启用，卡 `18ad1496`。在本仓库根目录执行 `aigit test exec -- cargo test -p aigit-disk --test all version::plugin_version_text_and_json_match_spec`，仍在当前工作目录运行指定测试。`aigit run -- cargo test …` 和仓库里配置的 nextest 运行与重试也用同一个[入口](../../.aigit/warm)。前两个命令需要含这次改动的插件。仓库配置随主干生效，更新源码不会替换本机安装的程序。

- Mac 上有 Python 3.11 以上时默认启用。已有自定义 Rust 编译包装程序、设置 `AIGIT_WARM_BUILD=0` 或缺少支持时直接执行原命令。`AIGIT_WARM_TRACE=1` 可以看到编译阶段的保存、取用与跳过原因。Cargo 认为已是最新时无需调用包装程序。带 `--compare` 的 exec 直接运行原命令。
- Rust 交给 Cargo 决定编译范围，只有编译测试可执行文件时才查询缓存。核对编译器版本、参数、绝对位置、工具环境、上次 rustc 记录的文件及环境输入、链接库内容、已存程序摘要。换目录后调试信息中的路径会变，故当前只在同一编译位置取回程序。库、构建脚本和普通二进制仍由 Cargo 编译。对未登记的外部输入或自定义工具链，使用上面的关闭方式。
- Rust 和 Go 测试工具为测试准备 Go 插件时，共用 Go 的包缓存，额外按 Go 报出的链接标识取用最终程序。采用 `-trimpath -buildvcs=false`，保留显式版本参数。程序可以在同一 Git 仓库的不同工作目录间复用。普通 `go test` 由 Go 自行安排。`AIGIT_TEST_REBUILD=1` 强制准备程序时绕开这份 Go 缓存。
- [保存和读取](../../.aigit/warm.py)用 Git 公共目录下的 `aigit-build-cache/v1`。先在独立目录完成再改名发布，取用时优先用 APFS 克隆到调用方目录。没有自动清理，历史程序会占用空间。损坏或无法核对时回到编译器。不会据此跳过测试。

## 本地验证

在 32 GiB 限额 APFS 映像中编译两个执行插件，用同一条版本测试核对。首次保存时 Cargo 报 2.59 秒，改坏断言后重新编译并返回 101，恢复后命中并通过，Cargo 报 0.42 秒。换到 `aigit run` 再次命中，运行一项通过。Go 带版本参数编译 `aigit-logs` 两次，第二次复用，程序摘要相同。此次只运行定向测试，未安装 nextest 的机器只检查配置。这里的计时对应单次定向测试，整仓固定目录、从多份目录补齐编译成果的数字见[原试验](../plan-native/warm-units.md)。
