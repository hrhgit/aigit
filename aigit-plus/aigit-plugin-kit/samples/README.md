# 两种语言的共用库都要对上的样例

`aigit-plugin-kit`（Rust，`src/samples.rs`）和 `aigit-go-kit`（Go，`samples_test.go`）读同一批文件，
各自算一遍，结果必须和这里写的一样。改了共同的格式就改这里，只改一边时另一边的测试会失败。

- `cases.json`：输入和预期写在一起。
- `points.json`：插件点、登记状态、设置声明和事件输入。
- `log/`：一个仓库数据目录里的日志，合起来应当是 `log.expected.json`。
- `operations.json`：仓库相对路径、候选号用的散列、提交末段的说明行。
- `local-config.json`：本地多值配置、生效值和重复清除的结果。
- `wake.json`：命令行与后台共用的就绪登记、待办与启动后的进程号。
- `background.json`：后台登记、插件程序路径、启动时清掉的环境变量和程序替换判断。
- `agent.json`：宿主名、会话号和组合后的地址。
- `file-stamp.json`：文件身份、长度和修改时间，供两版插件核对同一份缓存。
