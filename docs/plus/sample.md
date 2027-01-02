# 采样记录

2027-01-02。用 `aigit sample record` 保存一次采集，返回可引用的编号。每个仓库在公共 Git 目录的 `aigit/sample/records.db` 存一份 SQLite 数据库，同仓库所有工作目录共用。离线可写可查。文档保存结论和采样编号。

## 首次记录与复测

下面的数值是用法示例。对象和场景用同一组名字反复记录，首次写明目标。一个对象可以有多个场景，例如新建目录和预热目录。

```sh
aigit sample record --object 自动跟进 --scene 预热目录 \
  --goal '验证减少 Git 调用能否缩短等待时间' --condition files=3000 \
  --doc 'docs/plan-native/follow-write.md#实测' \
  --metric 'cpu:s=2.4,2.6,2.5' --metric 'git:次=130,130,130' --json

aigit sample record --object 自动跟进 --scene 预热目录 \
  --metric 'cpu:s=2.1,2.0,2.2' --metric 'git:次=104,104,104' --json
```

每次返回独立的 `id`。默认记当前时间、当前工作目录的 HEAD、机器号和平台。普通 Git 仓库用机器名或主机名。补录时用 `--at 2027-01-01T12:00:00-08:00` 和 `--commit <提交>` 指定当时的时间和版本。时间统一转成 UTC，收到别机数据的时间另记为 `received_at`。有未提交的改动时，HEAD 只表示提交基线。

省略目标、条件或场景文档时，沿用该对象和场景在采集时刻之前或同一时刻的最新记录。补录早于第一条的记录时要填写目标。新填的条件或文档整组替换，旧采样仍保留当时的版本。多次传 `--doc` 可关联多篇方案，`--report` 只关联本次报告。文档按仓库相对路径、可选章节和提交号记录，默认用被测提交。写入时只检查路径格式和提交号。

## 给 AI 和脚本

`aigit sample record --stdin --json` 从标准输入收一个 JSON 对象。下面示例在同一场景下补录一次。可用 `data` 保存任意 JSON 原始数据，至少给出 `metrics` 或 `data`。文档可单独指定 `commit`。首次使用要给 `goal`，`conditions` 是字符串到字符串的映射。

```json
{
  "object": "自动跟进",
  "scene": "预热目录",
  "metrics": {"cpu": {"unit": "s", "values": [2.0, 2.2, 2.1]}},
  "reports": [{"path": "docs/plan-native/follow-inside.md", "section": "复测"}],
  "data": {"run": "release"}
}
```

## 查询和对比

```sh
aigit sample history --object 自动跟进 --scene 预热目录 --limit 5
aigit sample history --doc docs/plan-native/follow-write.md --json
aigit sample history --all --since 2027-01-01T00:00:00Z --json
aigit sample compare <新编号>
aigit sample compare <旧编号> <新编号> --json
```

历史从新到旧，支持 `--machine`、`--since`（含）和 `--until`（不含）。`--all` 汇总本机记录过或收到过采样的仓库，可在仓库外用。目录表只保存数据库路径，仓库搬走后旧路径缺失会报错。

只给一个编号时，找同一对象、场景版本、机器和平台的上一条。给两个编号时允许条件不同，列出差异。对同名同单位指标逐项计算中位数、差值和变化率，基准为零时变化率为空。缺数据或单位不同的指标列入 `skipped`。原始读数在历史和对比的 JSON 里。

## 联网汇总

装有 `aigit-multi` 且启用现状单时，`aigit-multi.fact.sample` 默认双向共享。每台机器按 `aigit-multi.factRefresh.sample` 整理本机采样，默认 60 秒，随正常同步发送。关闭共享用 `aigit settings off aigit-multi.fact.sample`。单机或只同步主干时仍可本地记录。

同步发本机记录的完整快照，沿用[插件事实接口](../multi/protocol.md#通用事实)。没有新增记录时沿用已有对象。接收按编号去重，冲突时拒收该来源的本批数据。收过的记录保留在本机，其他机器的记录不会再从本机转发。随本机历史增长，生成新快照和接收新快照的开销也会增长。
