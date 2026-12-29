---
status: open
area: aigit-park
seen: 2026-12-29 ruihuas-MacBook-Air.local ea0b6683
---

# 稳定测试失败时把测试文件的维护者列为接口适配方

**现象：** 审查卡 1ab0736a 复现，作者修好后仍须由另一目录修改测试文件。

**重现：** 在声明 alters 的卡上落下能编译但稳定触发测试失败的提交，让 JUnit 报告带上 file。停放后由作者修好并发布，查看 waiting。

**影响：** 无关目录收到适配待办，作者的修复无法放回。

**已知原因：** stop.rs 对这组检查调用 upgrade::declared，后者从所有检查取 path，把报告中的测试文件也当成编译报错文件。
