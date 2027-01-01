---
status: open
area: docs/plan-native/trials
seen: 2027-01-01 macOS-arm64 35763ba98
---

# 两个历史版本共用编译目录时 Cargo 会把另一版的程序当作最新

**现象：** Mac APFS，Cargo 1.100.1。先编 35763ba98，切到 5b23263a5 导出的源码，aigit_disk 和 aigit-disk 都报 fresh=true。生成程序的 SHA-256 仍为 065a823c42db，单独从空目录编 5b23263a5 得到 9d775fc2ccfe。两版 measure.rs 有实际差异。

**重现：** 在独立映像中用 git archive 分别导出 35763ba98 和 5b23263a5，保留提交时间。对新版、旧版依次运行 AIGIT_WARM_BUILD=0 aigit run -- cargo build --release --offline --locked -p aigit-disk --manifest-path <该版>/Cargo.toml --target-dir <同一输出目录> --message-format=json。再用独立空输出目录编旧版对照。

**影响：** 对照实验可能测到两份相同程序。清理实验改用独立编译目录并逐份核对程序，已剔除本次重用的产物。

**已知原因：** 两份归档的源码修改时间都早于首次编译。第二次 Cargo 直接复用输出。复现时共享编译加速已关闭。
