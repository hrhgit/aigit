---
status: fixed
area: aigit-agent
seen: 2027-01-01 ruihuas-MacBook-Air.local eb446184
---

# Codex 子 agent 独立开卡后，自动记下的版本和落地归到主会话

**现象：** 主任务卡 a6bf974b 和子任务卡 81a2e64f 各用一个工作目录。子 agent 运行 aigit agent whoami，来源为 host，身份与子卡一致。改动 5ae8eb2b 的第 1 至 3 版、第 5 至 8 版都记在主会话名下。第 4 版 9e4cf282 由子 agent 手动 sync，未带会话号。主卡列出落地 eb446184e，子卡写完结果后仍是 active，manual_record_clean 为 true，pending 和 landed 为空，delivery 为 null。已按文件核对，5 个文件的最终内容都在主干。

**重现：** Codex 主会话开卡，派出子 agent 在另一个已接入的工作目录开卡。子 agent 通过工具改文件，中途手动 sync 一次，再改已新增的函数和测试，按正常流程落地并写结果。对照子 agent 的 CODEX_THREAD_ID、aigit agent whoami、aigit show 的 all_versions[].who.agent 和两张卡的 landed。实机观察到一次，结卡还取决于中间版本和落地的差异。

**影响：** 独立工作目录也会把落地算到主卡。子卡的结果已保存，等它完成的后续任务可能一直等。可核对主干内容和改动的落地记录。

**已知原因：** 开卡按 CODEX_THREAD_ID 识别子线程。Codex 的工具事件共用主会话 session_id，自动记版本取所属会话。缺会话号的第 4 版按目录归子卡。用同一条 merge 读取请求将第 4 版合回落地，find.rs 冲突，fileclass.rs 和 file_declarations.rs 又加入旧版函数和测试，后两个文件未报冲突，交付核对无法认定旧版已被接替。另见[共用目录时后半段由另一会话记下](2026-12-30-card-stuck-after-peer-records-later-edits.md)。

**处理：** Codex 的 agent_id 对应子线程 CODEX_THREAD_ID。底座保留父会话送话地址，同时给独立子目录的版本记录、落地和卡片传递子线程身份。TestCodexChildWorktreeOwnership 已核对两版署名、子卡和主干内容。
