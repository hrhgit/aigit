---
status: open
area: bench
seen: 2026-12-31 ruihuas-MacBook-Air.local 978684e8
---

# store.py 清理落地临时仓库时偶发目录非空

**现象：** Mac 八目录落地第二轮结束，TemporaryDirectory 清理 native/repo/.git/aigit 时抛出 OSError 66 Directory not empty。

**重现：** aigit test exec -- python3 bench/store.py <旧版> <新版> --counts 1,8 --ops publish,land --rounds 8 --out /tmp/store.json

**影响：** 整组数据不完整，需重新测。

**已知原因：** 计时后的核对已通过，异常出在临时仓库清理。bench/store.md 的插桩测量也记过后台写入和清理重叠。
