---
status: fixed
area: aigit-plugin-kit
seen: 2026-12-29 claude-code-dev 1e7e6abe
---

# git 2.43 上布尔配置对照测试的 -2g 一项失败

**现象：** cargo test -p aigit-plugin-kit --test all 里 parse_bool_matches_git_config_type_bool 失败：git 报 bad boolean config value -2g，共用库的 parse_bool 答 true。

**重现：** 在 git 2.43.0 的机器上跑这条测试，或直接运行 git -c x.y=-2g config --type=bool x.y。-2147483648 同样报错，-1g 正常。

**影响：** 这台机器上共用库的测试总有一项红。只影响恰好等于 32 位最小整数的布尔配置，实际用不到。

**已知原因：** 测试假定 git 认 32 位最小整数，git 2.43.0 不认。从哪一版 git 起认，没有查。

**修复：** 最低版本已提到 git 2.45。2026-12-31 换成 2.56.1 后这条测试通过。
