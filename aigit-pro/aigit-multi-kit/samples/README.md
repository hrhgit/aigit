# 多机现状单共用样例

`aigit-multi-kit`（Rust，`src/samples.rs`）和 `aigit-site`（TypeScript，`src/samples_test.ts`）读同一批文件，
各自解析一遍，结果必须与这里写的一致。改了现状单或分块格式就改这里，只改一边时另一边的测试会失败。

- `cases.json`：引用名解析、分块提交头 `aigit-part` 解码、正常/已注销/未知格式/损坏现状单样例。
