---
status: open
area: aigit-agent
seen: 2027-01-02 ruihuas-MacBook-Air.local 17c6c032
---

# 旧底座按提示文字改写作者离开后的撤回通知

**现象：** 在拆分前 9144cff95 和汇合后的源码上用同一检查程序运行 no_prose_match，均只有 production_code_never_matches_human_prose 失败。两版报出的都是 aigit-plus/aigit-agent/src/core/texts.rs 第 258、262 行。

**重现：** aigit run -- cargo test --locked -p aigit --test no_prose_match

**影响：** 全仓文字检查报错。第 7 步换掉旧底座时，需核对其他人碰到有关文件时只收到一次中性提示，原作者回来时仍能收到自己的通知。

**已知原因：** neutral_revert 匹配给原作者的通知的开头和结尾，再改成给别人的提示。文案一改就可能漏掉替换。
