//! 可以设置的项，供 `aigit settings` 列出，默认值和 [`crate::config::Config`] 一致。
//! 换了 `runner`，各机收发测试结论的登记由 [`crate::shared::follow`] 跟着换。

use aigit_plugin_kit::settings::{Kind, Scope, Setting};

pub fn all() -> Vec<Setting> {
    let of = |scope, kind, key: &str, title: &str| {
        Setting::new(scope, kind, &format!("aigit-test.{key}"), "测试", title)
    };
    let repo = |kind, key, title| of(Scope::Repo, kind, key, title);
    let machine = |kind, key, title| of(Scope::Machine, kind, key, title);
    vec![
        Setting::enabled("test", true, "落地后在主干上跑测试，坏了找出是哪次落地"),
        repo(
            Kind::Machine,
            "runner",
            "由哪台机器跑主干测试，没设就各测各的",
        ),
        repo(
            Kind::Text,
            "environment",
            "共用的测试结论是在什么环境里得出的",
        ),
        repo(Kind::Text, "cmd", "测试整个仓库的命令"),
        repo(
            Kind::Text,
            "packagesCmd",
            "只测几个包的命令，{packages} 换成 -p 甲 -p 乙",
        )
        .default("cargo test {packages}"),
        repo(Kind::Text, "rerun", "只重跑单条测试的命令模板"),
        repo(Kind::Text, "fastCmd", "快速检查的命令"),
        repo(
            Kind::Switch,
            "shareFast",
            "在本机的独立仓库间共用同样的 Cargo 快检",
        )
        .default("true"),
        repo(Kind::Choice, "mode", "落地后测哪些")
            .choices(&["part", "all", "off"])
            .default("part"),
        repo(Kind::Number, "timeout", "一次测试最多跑多少秒")
            .default("1800")
            .min(1),
        repo(
            Kind::Number,
            "restHours",
            "后台测完一轮主干后，至少歇几小时再测，0 是不歇",
        )
        .default("0"),
        repo(
            Kind::Switch,
            "shadow",
            "记下每次 aigit run 的输入指纹和结果，用来核对能省多少重复测试",
        )
        .default("true"),
        repo(
            Kind::Switch,
            "narrow",
            "用 aigit run 要测的范围写大了，就只测改到的包",
        )
        .default("true"),
        repo(Kind::Switch, "autoBlocks", "自动挑受影响的测试块").default("false"),
        repo(Kind::Switch, "graphCheck", "按依赖关系核对测试块").default("true"),
        repo(Kind::Number, "alarmAfter", "连续几次失败才报警")
            .default("3")
            .min(1),
        repo(Kind::Number, "goneDays", "测试消失后提醒几天")
            .default("14")
            .min(1),
        repo(Kind::List, "report", "测试报告放在哪"),
        repo(Kind::List, "global", "改了就要全测的文件"),
        repo(Kind::List, "ignore", "改了不用测的文件"),
        repo(Kind::Text, "block.*.cmd", "这一块的测试命令"),
        repo(
            Kind::Text,
            "block.*.rerun",
            "这一块只重跑单条测试的命令模板",
        ),
        repo(Kind::Text, "block.*.fastCmd", "这一块的快速检查命令"),
        repo(
            Kind::Switch,
            "block.*.useGlobalFast",
            "这一块复用全仓快速检查",
        )
        .default("false"),
        repo(Kind::Text, "block.*.merge", "几块合成一次跑时共用的开头"),
        repo(Kind::List, "block.*.paths", "这一块管哪些文件"),
        repo(Kind::List, "block.*.report", "这一块的测试报告放在哪"),
        machine(Kind::Number, "jobs", "同时跑几个测试").min(1),
        machine(Kind::Text, "fixer", "自动修复的宿主，可附模型和思考强度"),
        machine(Kind::Text, "dir", "在哪个目录里测"),
        machine(Kind::List, "env", "测试时带上的环境变量，写成 名字=值"),
        machine(
            Kind::Switch,
            "isolateFastCargo",
            "直接 Cargo 快检只继承工具链、系统必需项和本机指定的变量",
        )
        .default("false"),
        machine(
            Kind::Switch,
            "trimBuilds",
            "编译后清掉构建目录里不会再用到的旧结果",
        )
        .default("true"),
        machine(Kind::Switch, "readSet", "记录测试读了哪些文件").default("true"),
        machine(Kind::Number, "readSetRefreshDays", "几天重新记录一次").default("7"),
        machine(Kind::Number, "readSetRefreshRuns", "几轮重新记录一次").default("50"),
    ]
}
