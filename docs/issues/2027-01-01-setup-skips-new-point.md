---
status: open
area: aigit-setup
seen: 2027-01-01 claude-code-dev 9d0b74d3
---

# 插件升级后多了登记点，setup 仍说已装好，不去补

**现象：** aigit-test 新增 aigit-run.before.test 登记点。升级程序后运行 aigit setup --dry-run，plugin:test 显示“已装好，跳过”，但仓库里没有这个登记。手动 aigit test install 才补上。

**重现：** 用没有这个登记点的旧版接入仓库，装 0.4.1-dev.617，运行 aigit setup --dry-run，再看 git config aigit-run.before.test。

**影响：** 不补的话，aigit run 不会自动缩小测试范围，也没有提示。2027-01-01 在 claude-code-dev 装新版时见到，已手动补上。
