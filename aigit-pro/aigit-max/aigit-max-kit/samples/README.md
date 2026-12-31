# 消息与目录共用样例

`aigit-max-kit`（Rust，`src/samples.rs`）和 `aigit-site`（TypeScript，`src/samples_test.ts`）读同一批文件，
各自校验并解析目录，结果必须与这里写的一致。改了 `fact-message` 格式就改这里，只改一边时另一边的测试会失败。

- `cases.json`：合法消息与目录（含部分损坏目录隔离）、反序列化失败、校验失败样例。
