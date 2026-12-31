# 查询额度、等额度开工和原会话续做

2026-12-30 · 查询命令、定时等待和派工续做已接通，派工已通过假宿主端到端验证

**好不好做？**【源码＋判断】统一查询入口好做。等额度和原会话续做可复用派工，改动中等。难点是证明这张卡能用的所有途径都已耗尽。建议先接本机可读的 Magpie 和有明确窗口的直连订阅。四家都能准确自动续做，目前证据不足。见下文 A、C、D。

**Magpie 会影响查询吗？**【实测＋源码】会。本机 Codex 确实接了 Magpie。宿主登录的是账号甲，请求可能用账号乙或中转 API。宿主状态页可以正确显示甲，却答不了这张卡能否开工。Magpie 能分别给出订阅窗口和部分中转余额，自动选路还要核对模型、允许使用的账号和实际请求。见 B。

【实测范围】这台 Mac 上读帮助、已有文件和一次明确只读的网关缓存。以下耗时都是本机样本。没有发测试推理请求、刷新凭据、切换登录或制造耗尽。各家在线额度查询的实际耗时、扣费账单和耗尽退出均未实测。源码指所引版本，资料指厂商文档，建议均待确认。

## 首版范围和共用约定（2026-12-29 开工）

负责人 2026-12-29 已确认下面的范围和做法。

**派工进度（2026-12-31）。** 已接入 `agent stop-reason`、`agent quota` 和 `card retry --wait quota`。无重置时间时默认每 300 秒复查，可用 `aigit-dispatch.quotaInterval` 调整。假宿主已覆盖原会话续做、派工重启、手动停止、继续等待、未知时按重置点试一次、首次无会话、断网重试、同轮合并查询和缺少底座的提示。Go 迁移保留原黑盒测试。真实宿主的额度耗尽与恢复仍待验证。[派工说明][dispatch]

- **范围。** 做统一查询入口，以及因额度中断后自动在原会话续做。先接 Codex（直连和经 Magpie）与 Claude Code。agy、dsh 答“不支持”，照旧走现有重试。开工前不查，没额度的新卡会先跑一次再进入等待。
- **联网。** 经 Magpie 时只读它的缓存接口。直连时用宿主官方入口，登录续期由宿主自己做。aigit 不换账号、不购买、不用重置券，也不改 Magpie 的付费回退设置。
- **查询。** `aigit agent quota <宿主> [--model <模型>] [--json]`，由适配器的可选能力 `quota` 回答。`state` 只有 `available`、`exhausted`、`unknown`。另有 `reset_at`（Unix 秒，可空）、`read_at`、`source`、`reason`（原因码）、`windows`、`complete`（覆盖是否完整）。动态组里任一可用成员有额度就是 `available`，全部确认用完才是 `exhausted`，`reset_at` 取最早能恢复的那个。其余都是 `unknown`。
- **为什么停。** 适配器按会话和轮次给出结构化的停止原因：`quota`、`rate_limit`、`network`、`billing`、`auth`、`other`、`unknown`，可带 `reset_at`。没有结构化依据就答 `unknown`，不匹配报错文字。
- **等待。** 卡仍是 `waiting`，另记通用的 `wait`：`reason`、`check_at`、`since`。派工用 `aigit card retry <卡号> --expect <执行版本> --wait <原因码> --check-at <秒>` 写入。`check_at` 之前不算能开工，到点后照常告诉派工。任务卡不懂额度，只管到点。
- **到点。** 派工重查额度：可用就在原会话续做；仍用完就写新的 `check_at`；过了重置点仍是 `unknown`，同一个重置点只试一次。等额度不占普通重试次数。
- **叫起。** 靠 `aigit daemon`。没装时照样记下等待，并在卡和 `aigit dispatch status` 里说明要装它才能到点自动续。
- **隐私。** 账号、地址和报错原文留在执行机，卡和跨机事实里只放上面这些字段。

## A. 四家能查到什么

### Codex 0.180.0

- 【资料】交互用 `/status`。程序用官方 app-server 的 `account/read` 认当前登录及工作区，`account/rateLimits/read` 取快照，`account/rateLimits/updated` 收更新。按 `rateLimitsByLimitId` 选适用模型的限制，按 `windowDurationMins` 识别 300 和 10080 分钟，剩余为 `max(0,100-usedPercent)`，`resetsAt` 是 Unix 秒。窗口可能缺失，还要看 credits。[官方协议][cx]
- 【源码】订阅用量后端 `/wham/usage` 属内部接口。自定义提供方可配置 `usage_url`，返回的也可能是月度支出。指定线程和默认查询可读到不同来源。本机该项为空。查询属于用量读取，没有模型生成步骤，在线请求可能涉及登录续期。[提供方用量][cxp] [网关读数][mcl]
- 【实测】最近 25 份 `~/.codex/sessions` 下的 JSONL 中，扫描单文件中位约 4 毫秒。`token_count.rate_limits` 有记录，抽样时两窗口均未给出有效时长和重置时间。文件是历史快照，单靠它无法认定账号或可用性。[字段定义][cxr]

### Claude Code 2.1.357

- 【实测＋资料】`claude auth status --json` 帮助可见，用于认登录。官方 `/usage` 报计划用量，SDK 返回助手消息 `usage_report.rate_limits.limits[]`，含 `kind/group/percent/resets_at/scope` 和额外付费用量，可能为空，格式仍属实验性。优先用官方入口，未找到可承诺稳定的独立本地额度文件。[命令][cc] [SDK][sdk]
- 【资料】状态栏输入 `rate_limits.five_hour/seven_day` 有 `used_percentage` 和 `resets_at`（秒），按 100 减已用。适用订阅在首次 API 回复后才有，挂接已有数据无新增推理。`/usage` 是本地命令，可联网查计划，启动开销和计费未量。普通 API 密钥的请求速率另算。[状态栏][cl] [SDK][sdk]

### Antigravity CLI（agy 1.6.5）

- 【实测】`agy help usage` 明列 `agy usage --json` 和 `--output-format stream-json`，查当前账号。安装目录的用户数据顶层未见独立用量文件。未确认返回中带可核对的账号字段，不能从模型名认账号。
- 【源码】Magpie 通过官方用量命令读取，旧版走 `/usage`。其归一化样例有 `pool/models/used/span/resetsAt`，含 18000 和 604800 秒。可按共享额度组算剩余，须先验证本版原始输出和套餐，不能照抄样例字段。属于用量读取，未见推理步骤，启动与联网耗时未知。[调用说明][ma] [样例][maf]

### DeepSeek Harness（dsh 0.2.2-rc.1）

- 【实测＋源码】本机启动器帮助未见独立额度命令。账号插件提供 `getProfile/getBalance`，可按同一登录查币种、充值及赠送余额，属于插件接口。公开 API 密钥可向 DeepSeek 查 `GET /user/balance`，有 `is_available`、`balance_infos` 和分币种总额，归属由使用的凭据确定。两者均未见通用 5 小时或周窗口。余额查询无推理步骤，在线耗时未知。第三方提供方另查各自接口。[账号插件][da] [余额 API][db]

## B. 这台 Mac 上的 Magpie 0.1.7986

- 【实测＋源码】`~/.codex/config.toml` 选中 Magpie，提供方和 `openai_base_url` 都与运行中 `gateway.json` 对得上，`requires_openai_auth=true`。默认模型属 `codex/`。`model_catalog_json` 指向 `magpie-models.json`，实有 `auto/`、`codex/`、`relink/`。本机没有 `magpie-desktop-models.json`，适配器优先读配置。[模型读取][models]
- 【实测】用网关本机 `GET /v1/magpie/quotas?kept=1&holds=0`，一次 HTTP 200，约 78 毫秒。两份 Codex 订阅分别有归属、`readAt`、5 小时和 7 天的 `used/remaining/resetsAt`。本机 `relink/` 配了中转密钥，只见余额，没有这两个窗口。Claude 旧缓存有窗口，本次接口未列出。`quotas.json` 里的历史条目多于当前账号，不能数文件里的条目来派工。
- 【源码】`kept=1` 只读上次结果，`holds=0` 省去遍历用量日志，无上游请求。裸 GET 会主动查询。界面看 Usage 页，命令有 `magpie accounts [agent] --json`、`magpie quota --json`，后者覆盖部分密钥余额。主动查询可能刷新登录，显式刷新 Claude 还可能启动它。`magpie quota wait codex` 等任一已开启的 Codex 账号，直接问厂商，无法回答特定自动组是否可用。建议 aigit 用缓存接口并检查权限、时间和覆盖范围。[HTTP][mg] [范围][ms] [命令][mq] [账号][mac]
- 【源码＋判断】订阅账号按提供方、工作区和实际账号分别查。密钥只能看到中转商提供的余额、周期或自定义限制，有的多个密钥共用钱包。中转背后的订阅归属可能完全不可见。余额大于零也可能受模型限制。缓存接口是 Magpie 自有接口，升级要核对字段。[账号与余额][mp]

### 哪些限额会传回来

- 【源码】普通响应默认转发几种请求编号，其他头可由 `ReplyHeaders` 指定。本机两项均未另配。网关会读上游 `x-codex-primary-*`、`secondary-*` 和 `codex.rate_limits` 记到实际订阅。WebSocket 路径会在事件和响应头间转换，具体能否收到取决于路径和上游。Claude 订阅桥可用这次或该账号已存的读数生成 `anthropic-ratelimit-unified-*`。[默认头][mh] [读数][mcl] [上行][mw] [下行][mws] [Claude 测试][mcc]
- 【源码】ChatGPT 订阅拒绝时可保留 `x-codex-*`、`usage_limit_reached` 和重置时间。Magpie 也会把部分要求等待超过 5 分钟的 429 改写成这个类型并算出 `resets_at`。混合失败时还可能返回先前的其他错误。响应最多说明这次返回的情况，单凭它无法判定全组耗尽。[拒绝回复][mo] [改写][mf] [选择错误][mg]
- 【实测＋源码】已有请求中，订阅路径有 `providerAccount`，中转有 `providerKeyId`。先按本次响应编号关联用量记录，取 `route_id` 查 `magpie route <编号> --json` 或 Routing 页，区分 `handed_on` 的失败尝试与最终接单者。来源可用 `GET /v1/magpie/usage/requests` 或 `usage.jsonl`。仅同会话同时间、并发时无法唯一对应就报未知。本次没有从 `req` 字段验证到 `auto/` 样本。[路由命令][mr] [请求记录][mrt]
- 【源码＋建议】`auto/` 是动态组。只算该执行机、调用权限、模型、固定账号、会话绑定及允许回退范围内可选的成员，考虑停用、自设上限、共享池和额外付费策略。任一确定可接就可试。全部确定因窗口用尽才等。每个账号要等所有卡住它的窗口恢复，取最晚时间，各可替换账号之间取最早时间。名单不全、余额不明或混合失败报未知。到点重查，不能将百分比相加。[选路][mrt] [权限][ms]

### 同一账号会互相挤掉吗

- 【源码】Magpie 文档明确写了默认从文件导入新的 ChatGPT、Google 登录会先刷新，原工具会掉登录。Codex 的 `--access-only` 不让网关续期，过期后另需处理。读取宿主现有登录时，Codex 路径会回写轮换后的凭据，钥匙串路径刷新前还会重读。重复使用旧刷新凭据可能收到 `refresh_token_reused`，导致查询失败。[导入和刷新][mp] [本机帮助对应实现][mac]
- 【源码＋判断】Claude 文件导入保留原凭据。独立登录同一账号是否互相影响、这台机器是否发生过冲突均未证实。普通 API 密钥没有上述登录轮换过程。建议由原管理方续期，aigit 只读结果，鉴权失败单报。[账号说明][mp]

## C. 中断能否识别

【源码】当前无人值守启动使用 Codex exec、Claude 和 agy 打印模式、dsh headless。`is_failed_stop_reason` 已认 `rate_limit/quota/quota_exceeded`，只归为失败。退出码、单独的 429、等待秒数及报错文字均不足以判定耗尽。[启动][launch] [停止原因][fields]

| 宿主 | 可用信号和缺口 |
|---|---|
| Codex | 【源码＋实测】exec 出错可退 1，`--json` 的 `turn.failed.error` 只有 message。优先查本轮 `task_complete.error.codex_error_info=usage_limit_exceeded`，或 app-server 的 `usageLimitExceeded`。另有 `rateLimitExceeded`、连接失败和各级支出上限。时间另取同一来源窗口。本机最近 100 份记录见 291 个完成事件，未命中该耗尽码。[退出][ce] [输出][cj] [会话读取][mc] [错误枚举][ci] |
| Claude | 【资料】未核实耗尽专用退出码。`--verbose --output-format stream-json` 可读 `rate_limit_event.rate_limit_info` 的 `rejected`、可选 `resetsAt`。`credits_required`、`billing_error` 要处理付费。`system/api_retry` 可区分无响应、限流和过载，开启宿主重试监控时有 `usage_limit.resets_at`。中间重试要等最终结果。未证实历史会话保留全部事件。[SDK][sdk] [重试][cr] |
| agy | 【实测＋源码】支持 JSON 输出。现有适配器看 `terminationReason` 和 error。Magpie 的旧版样例从提示文字取重置时间。本版未核实专用退出码、会话耗尽码和结构化重置时间。仅凭 `RESOURCE_EXHAUSTED` 或 429 无法区分临时限流，须另查用量。[适配器][ag] [样例][mat] |
| dsh | 【源码＋实测】headless 完成退 0，其他终止退 1。45 份压缩会话里 142 条 `turn/end`，6 条含 `data.reason.error.code`，未见耗尽样本。上游 402 和部分文本归类都可能报 `QUOTA`，账号插件可改成 `ACCOUNT_QUOTA`。另有 `RATE_LIMIT/AUTH/SERVER`。重试延迟并非窗口重置时间，未见通用重置字段。[退出][de] [错误][dt] [账号][dq] |

## D. 推荐接法（调研时的建议，首版以上面的约定为准）

【调研时的旧行为】断网和额度中断共用 10、60、300 秒三次机会，未落地也占次数，耗完 `paused/failed`。异常且无会话直接失败。当时 `card retry` 改成 waiting，派工进程持锁睡眠。`waiting_for` 只列前置卡，空数组会被当成可开工。[派工说明][dispatch] [执行][run] [卡操作][card] [就绪][state]

1. **查询。** 在 `aigit agent models` 旁加 `aigit agent quota <宿主> --model … --json`，适配器 metadata 可选声明 `quota`，沿用 host-kit 请求和答复校验。传执行目录、模型和可选会话。返回来源、读取时间、账号代称、窗口、余额单位、覆盖是否完整、可用／耗尽／未知及原因码。网关读取共用一份。原始账号、地址和错误正文留在执行机，卡上只记决策需要的字段。[适配器][kit] [调用][ext]
2. **开工前。** 执行机在前置卡就绪、领取工作目录前用实际启动配置查。跨机沿既有派工送到执行端，由执行端查询和唤醒，发卡机只看带时间的摘要。首次查不到建议照常试，明确无余额、登录失效或套餐不支持则报阻塞。没有恢复时间但已证实窗口耗尽，按底座后续轮次重查。
3. **中断后。** 适配器按本次会话和轮次返回结构化终止原因。先查原卡仍归本次派工且宿主已退出。确认耗尽时带派工次序条件写入 `waiting`、`wait_reason=quota`、`check_at`，保留原会话、目录、模型和思考强度。专门返回等待结果，跳过 `card end` 和普通重试计数，释放进程锁。未开工不占目录。中断后原会话无法确认则暂停说明。[会话和锁][run] [目录保留][slot]
4. **到点。** `card ready` 和 `dispatch wanted` 同时检查等待条件。复用 `aigit daemon → aigit-card _tick`（默认每 60 秒）及写卡、请求开头的检查。没装底座时，进程全退出后只能等下一次事件。锁内复核执行机、次序、前置卡、停卡和当前会话，确认可用再领取，原会话走 `--resume`。迟到的结果不能重开已停或已改派的卡。[底座][daemon] [续做测试][test]
5. **不确定时。** 已等待的卡遇到旧缓存或查询失败，显示原因及上次核实时间，继续复查。过了重置点的旧读数失效。若只能被动收集用量，可能一直没有新读数，建议此时按该重置点只试一次原任务，记录已试过的窗口。普通网络失败沿用现有重试。相同执行配置每轮合并查询，避免多张卡反复拉取。禁止匹配 message 或日志末行。[现有重试][run]

【建议】首版涉及 agent、host-kit 和宿主适配器、card 等待字段与展示、dispatch 开工和收场、跨机摘要及定向测试。沿用底座和内核接口。重点验证重启后续原会话、手动停卡、并发唤醒、跨机改派、账号切换、旧读数和多卡同时抢到最后一点额度。额度快照无法预留额度。

【简版】只做查询和中断后按明确重置时间续原会话，省掉开工前查询和动态组判断。代价是新卡仍可能白跑一次，未知时间需要人工处理。Magpie 自带的 Codex 续做仅覆盖特定登录切换及托管会话，覆盖不到当前 `codex exec`。[实现][mc]

**当时请负责人拍板的问题**（已定，见上面的首版范围）

- 首版是否按推荐范围做开工前检查，还是先做简版？
- 是否允许宿主主动联网查用量并自行续期？仅用缓存时，是否同意到期无新数据试一次，未知的新卡照常开工？
- 自动组选路是否接受现有网关允许的付费回退？建议沿用已授权的范围，aigit 不主动换登录、购买或消耗重置券。
- 是否把安装底座作为承诺无人值守到点续做的条件？

[cx]: https://developers.openai.com/codex/app-server/
[cxp]: https://github.com/openai/codex/blob/main/codex-rs/app-server/README.md#provider-spend-in-account-usage-reads
[cxr]: https://github.com/openai/codex/blob/main/codex-rs/protocol/src/protocol.rs
[ce]: https://github.com/openai/codex/blob/main/codex-rs/exec/src/lib.rs
[cj]: https://github.com/openai/codex/blob/main/codex-rs/exec/src/exec_events.rs
[ci]: https://github.com/openai/codex/blob/main/codex-rs/app-server-protocol/schema/typescript/v2/CodexErrorInfo.ts
[cc]: https://code.claude.com/docs/en/commands
[cl]: https://code.claude.com/docs/en/statusline
[cr]: https://code.claude.com/docs/en/headless#handle-api-retries
[sdk]: https://platform.claude.com/docs/en/agent-sdk/typescript
[db]: https://api-docs.deepseek.com/api/get-user-balance
[da]: https://github.com/deepseek-ai/deepseek-harness/blob/687f282e86/packages/credentials/deepseek-account/src/index.ts
[de]: https://github.com/deepseek-ai/deepseek-harness/blob/687f282e86/packages/bundle/headless/src/index.ts
[dt]: https://github.com/deepseek-ai/deepseek-harness/blob/687f282e86/packages/llm/llm-deepseek/src/transport.ts
[dq]: https://github.com/deepseek-ai/deepseek-harness/blob/687f282e86/packages/llm/llm-deepseek-account/src/index.ts
[mp]: https://github.com/yetone/magpie/blob/v0.1.7986/docs/subsystems/providers-accounts.md
[mrt]: https://github.com/yetone/magpie/blob/v0.1.7986/docs/subsystems/gateway-routing.md
[ma]: https://github.com/yetone/magpie/blob/v0.1.7986/internal/provider/agy_asked.go
[maf]: https://github.com/yetone/magpie/blob/v0.1.7986/internal/provider/testdata/agy-cli-0.1.115-usage.json
[mat]: https://github.com/yetone/magpie/blob/v0.1.7986/internal/provider/agy_acp_quota_test.go
[mac]: https://github.com/yetone/magpie/blob/v0.1.7986/internal/cli/accounts_cli.go
[mq]: https://github.com/yetone/magpie/blob/v0.1.7986/internal/cli/quota_cli.go
[mr]: https://github.com/yetone/magpie/blob/v0.1.7986/internal/cli/route_cli.go
[mg]: https://github.com/yetone/magpie/blob/v0.1.7986/internal/gateway/gateway.go
[ms]: https://github.com/yetone/magpie/blob/v0.1.7986/internal/gateway/quotas_scope.go
[mcl]: https://github.com/yetone/magpie/blob/v0.1.7986/internal/gateway/codex_limits.go
[mh]: https://github.com/yetone/magpie/blob/v0.1.7986/internal/provider/replyheaders.go
[mw]: https://github.com/yetone/magpie/blob/v0.1.7986/internal/gateway/codex_socket.go
[mws]: https://github.com/yetone/magpie/blob/v0.1.7986/internal/gateway/responses_ws.go
[mcc]: https://github.com/yetone/magpie/blob/v0.1.7986/internal/gateway/claude_ratelimit_headers_test.go
[mo]: https://github.com/yetone/magpie/blob/v0.1.7986/internal/gateway/codex_out_reply.go
[mf]: https://github.com/yetone/magpie/blob/v0.1.7986/internal/gateway/far_reset.go
[mc]: https://github.com/yetone/magpie/blob/v0.1.7986/internal/provider/codex_continue.go
[models]: ../../aigit-plus/aigit-agent/adapters/codex/src/models.rs
[launch]: ../plus/agent/launch.md
[fields]: ../../aigit-plus/aigit-agent/host-kit/src/fields.rs
[ag]: ../../aigit-plus/aigit-agent/adapters/agy/src/lib.rs
[kit]: ../../aigit-plus/aigit-agent/host-kit/src/adapter.rs
[ext]: ../../aigit-plus/aigit-agent/src/extension/launch.rs
[dispatch]: ../plus/dispatch.md#自动接着做
[run]: ../../aigit-plus/aigit-dispatch/run.go
[card]: ../../aigit-plus/aigit-card/src/main.rs
[state]: ../../aigit-plus/aigit-card/src/state.rs
[slot]: ../../aigit-plus/aigit-dispatch/slot.go
[test]: ../../aigit-plus/aigit-dispatch/tests/dispatch.rs
[daemon]: ../plugins/daemon.md
