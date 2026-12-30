//! CLI entry point for `aigit-test`.

mod exec_args;

use aigit_test::engine::{RunOpts, RunReport};
use aigit_test::git::{Repo, short_id};
use aigit_test::narrow::Plan;
use aigit_test::{REGISTER_POINTS, Result, remote, status, worker};
use clap::{Parser, Subcommand};

use aigit_plugin_kit::Global;
use aigit_plugin_kit::aigit::format_point_keys;

fn install_about() -> String {
    format!(
        "登记到 {}、aigit.daemon.test，落地后自动在后台测主干",
        format_point_keys(REGISTER_POINTS)
    )
}

fn uninstall_about() -> String {
    format!(
        "从 {}、aigit.daemon.test 撤掉登记",
        format_point_keys(REGISTER_POINTS)
    )
}

#[derive(Parser)]
#[command(
    name = "aigit-test",
    version,
    about = "落地之后在主干上跑测试，坏了二分找出是哪次落地"
)]
struct Cli {
    #[command(flatten)]
    global: Global,

    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    #[command(about = install_about())]
    Install {
        /// 在测试空闲时移开格式不兼容的状态库，建立当前格式的新库
        #[arg(long, conflicts_with = "runner")]
        repair: bool,
        /// 共享主干结论。self 在本机测，完整机器号指定运行机，local 恢复各自测
        #[arg(long)]
        runner: Option<String>,
        /// 共享测试环境名称，默认操作系统和架构
        #[arg(long, requires = "runner")]
        environment: Option<String>,
    },
    #[command(hide = true)]
    MultiFacts,
    #[command(about = uninstall_about())]
    Uninstall,
    /// 查看测试状态、待测落地、已知失败和警报
    Status {
        /// 查看一项跨机测试的进度、结果和尝试号
        #[arg(conflicts_with = "on")]
        id: Option<String>,
        /// 列出安排在这台机器上的测试
        #[arg(long)]
        on: Option<String>,
    },
    /// 停止本机发起的跨机测试
    Stop { id: String },
    #[command(name = "_remote-tests", hide = true)]
    RemoteTests,
    #[command(name = "_remote-logs", hide = true)]
    RemoteLogs,
    /// 查看本机各仓库正在运行和等候的测试
    Jobs {
        /// 同时列出最近结束的 N 次请求及其排队和执行用时
        #[arg(long, value_name = "N")]
        recent: Option<usize>,
    },
    /// 从影子记录看有多少测试是重复的、复用结果会不会误判
    Repeats {
        /// 看最近几天
        #[arg(long, default_value_t = 14)]
        days: u32,
    },
    /// 查指定提交的完整测试记录，默认当前主干
    History { commit: Option<String> },
    /// 查看一次执行的原始输出，或在运行机显式发布该份日志
    Log {
        attempt: String,
        #[arg(long)]
        publish: bool,
    },
    /// 按本工作目录的修改运行受影响的测试块，无法缩小时说明原因
    Local {
        /// 只列出改动路径和将运行的命令
        #[arg(long)]
        plan: bool,
        /// 按包选时，连同受影响的其他包一起测，默认只测改到的包
        #[arg(long)]
        affected: bool,
    },
    /// 在当前目录运行一次测试并收回它的进程和临时文件，不登记主干测试结果
    Exec(exec_args::ExecArgs),
    /// 清掉这个工作目录的 target 里不会再用到的旧编译结果，exec 编译后会自动做
    Trim {
        /// 只说会清什么，不动手
        #[arg(short = 'n', long)]
        dry_run: bool,
    },
    #[cfg(windows)]
    #[command(name = "_launch", hide = true)]
    Launch {
        #[arg(last = true, required = true)]
        command: Vec<std::ffi::OsString>,
    },
    /// 测一次当前主干，指定机器时排队并返回测试号
    Run {
        /// 在这台机器上测（机器名或机器号）
        #[arg(long)]
        on: Option<String>,
        /// 忽略 aigit-test.mode，强制整套跑
        #[arg(long)]
        all: bool,
        /// 这一次不用缓存的结果，每块都重跑
        #[arg(long)]
        fresh: bool,
    },
    /// 查询指定主干提交的快检，缺少结果时在独立目录补测
    #[command(name = "fast")]
    FastCheck {
        /// 完整的主干提交号
        #[arg(long)]
        commit: String,
        /// 全局检查用 @all，命名块用 block:<名字>
        #[arg(long)]
        block: String,
    },
    #[command(name = "_review", hide = true)]
    Review,
    /// 判定指定提交的失败条目，读取版本化 JSON 请求
    Judge,
    /// 列出可以设置的项（供 `aigit settings` 调用）
    Settings,
    /// 由 aigit 调用：收到事件后唤醒后台测试进程并马上退出
    #[command(name = "on-event")]
    OnEvent,
    #[command(name = "_tick", hide = true)]
    Tick,
    /// 内部命令：后台测试循环
    #[command(name = "_worker", hide = true)]
    Worker,
    #[command(name = "_fast", hide = true)]
    Fast,
    #[command(name = "_repair", hide = true)]
    Repair,
    /// 交接一个来源的修复，读取版本化 JSON 请求
    RepairOpen,
    /// 结束已交接的修复，读取版本化 JSON 请求
    RepairClose,
    /// 核对自动修复的原失败是否仍在主干
    RepairCheck {
        id: String,
        #[arg(long, requires = "candidate", hide = true)]
        main: Option<String>,
        #[arg(long, requires = "main", hide = true)]
        candidate: Option<String>,
    },
}

fn main() {
    aigit_plugin_kit::version::handle(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
    let mut cli = Cli::parse();
    // 后台跑的命令出错只写到标准错误，没人读它的标准输出。
    cli.global.json &= !matches!(cli.cmd, Cmd::OnEvent | Cmd::Worker);
    match dispatch(&cli) {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            // `run` 出错就是没测成，和测试失败分开。
            let is_run = matches!(cli.cmd, Cmd::Run { .. } | Cmd::Exec(_) | Cmd::Local { .. });
            cli.global
                .fail("aigit-test", &e, if is_run { EXIT_NOT_TESTED } else { 1 });
        }
    }
}

fn dispatch(cli: &Cli) -> Result<i32> {
    use aigit_test::schedule::{self, Admission};
    let start = cli.global.start()?;
    let discover = || Repo::discover(&start);
    // Settled before queueing, so that the queue knows the real command.
    let plan = match &cli.cmd {
        Cmd::Exec(args) => args.plan(&start)?,
        _ => Plan::AsAsked,
    };
    match &plan {
        Plan::AsAsked => {}
        Plan::Instead(_, cut) => eprintln!("{}", cut.before()),
        Plan::Nothing(cut) => {
            let said =
                serde_json::json!({"ok": true, "passed": null, "exit_code": null, "narrowed": cut});
            cli.global.say(said, cut.before());
            return Ok(0);
        }
    }
    let job = match &cli.cmd {
        Cmd::Exec(_) => Some(("exec", None)),
        Cmd::Local { plan: false, .. } => Some(("local", None)),
        Cmd::Run { on: None, .. } => Some(("run", None)),
        Cmd::FastCheck { commit, .. } => Some(("fast", Some(commit.as_str()))),
        Cmd::Review => Some(("_review", None)),
        Cmd::Judge => Some(("judge", None)),
        Cmd::Repair => Some(("_repair", None)),
        Cmd::RepairCheck { .. } => Some(("repair-check", None)),
        Cmd::Fast => Some(("_fast", None)),
        Cmd::Worker => Some(("_worker", None)),
        _ => None,
    };
    let stdin = if matches!(cli.cmd, Cmd::Review | Cmd::Judge) {
        // The writer may be a test that already holds a slot. Drain its input
        // before waiting so a whole pipe cannot keep that test from finishing.
        Some(serde_json::from_reader::<_, serde_json::Value>(
            std::io::stdin().lock(),
        )?)
    } else {
        None
    };
    let _admission = if let Some((source, commit)) = job {
        let options = match &cli.cmd {
            Cmd::FastCheck { block, .. } => Some(vec![block.into()]),
            Cmd::Run { all, fresh, .. } => Some(schedule::run_options(*all, *fresh)),
            Cmd::Judge | Cmd::Review => {
                let request = stdin.as_ref().expect("review or judge request");
                Some(
                    ["block", "command_hash", "tests"]
                        .into_iter()
                        .filter_map(|name| request.get(name))
                        .map(|value| value.to_string().into())
                        .collect(),
                )
            }
            _ => None,
        };
        let command = match &cli.cmd {
            Cmd::Exec(args) => Some(args.command(&plan)),
            _ => options.as_deref(),
        };
        match schedule::enter_command(&start, source, commit, command)? {
            Admission::Ready(scope) => scope,
            Admission::Interrupted(signal) => return Ok(128 + signal),
        }
    } else {
        None
    };

    // What to say: as JSON, as text, and the exit code.
    let (said, text, code) = match &cli.cmd {
        Cmd::History { commit } => {
            let data = aigit_test::records::history(&discover()?, commit.as_deref())?;
            (data.to_string(), serde_json::to_string_pretty(&data)?, 0)
        }
        Cmd::Jobs { recent } => {
            let report = schedule::report(*recent)?;
            (serde_json::to_string(&report)?, report.text(), 0)
        }
        Cmd::Repeats { days } => {
            let report = aigit_test::shadow::report(*days)?;
            (serde_json::to_string(&report)?, report.text(), 0)
        }
        Cmd::Log { attempt, publish } => {
            let data = aigit_test::records::log(&discover()?, attempt, *publish)?;
            (
                data.to_string(),
                data["path"].as_str().unwrap_or_default().to_owned(),
                0,
            )
        }
        Cmd::Local { plan, affected } => {
            let report = aigit_test::local::run(&start, *plan, *affected, cli.global.json)?;
            (
                serde_json::to_string(&report)?,
                report.text(),
                report.exit_code(),
            )
        }
        Cmd::Settings => {
            let all = aigit_test::settings::all();
            let json = aigit_plugin_kit::settings::answer(&all).to_string();
            (json, aigit_plugin_kit::settings::text(&all), 0)
        }
        Cmd::Trim { dry_run } => {
            let root = aigit_plugin_kit::git::discover_dirs(&start, false)?
                .worktree
                .ok_or_else(|| aigit_test::Error::new("no_worktree", "这里不是工作目录"))?;
            let done = aigit_test::trim::trim(&root, &root.join("target"), *dry_run);
            let mut json = serde_json::to_value(&done)?;
            json["ok"] = true.into();
            json["dry_run"] = (*dry_run).into();
            (json.to_string(), done.to_string(), 0)
        }
        Cmd::Exec(args) => return args.run(&start, cli.global.json, &plan),
        Cmd::Repair => {
            aigit_test::repair::run(&discover()?)?;
            return Ok(0);
        }
        Cmd::RepairOpen | Cmd::RepairClose => {
            let request = serde_json::from_reader(std::io::stdin().lock())?;
            let repo = discover()?;
            let reply = if matches!(cli.cmd, Cmd::RepairOpen) {
                aigit_test::repair::open(&repo, request)?
            } else {
                aigit_test::repair::close(&repo, request)?
            };
            (reply.to_string(), reply.to_string(), 0)
        }
        Cmd::RepairCheck {
            id,
            main,
            candidate,
        } => {
            let result =
                aigit_test::repair::check(&discover()?, id, main.as_deref(), candidate.as_deref())?;
            (result.to_string(), result.to_string(), 0)
        }
        #[cfg(windows)]
        Cmd::Launch { command } => {
            use std::io::Read;
            let mut gate = [0u8];
            std::io::stdin().read_exact(&mut gate)?;
            if gate != [1] {
                return aigit_test::err("exec", "测试进程尚未加入作业");
            }
            let status = std::process::Command::new(&command[0])
                .args(&command[1..])
                .stdin(std::process::Stdio::null())
                .status()?;
            return Ok(aigit_test::platform::exit_code(status));
        }
        Cmd::MultiFacts => {
            let request: serde_json::Value = serde_json::from_reader(std::io::stdin().lock())?;
            let reply = if request["name"] == "test-jobs" {
                remote::receive(&discover()?, &request)?
            } else {
                aigit_test::shared::receive(&discover()?, request)?
            };
            (reply.to_string(), reply.to_string(), 0)
        }
        Cmd::Install { .. } | Cmd::Uninstall => {
            let repo = discover()?;
            let install = matches!(cli.cmd, Cmd::Install { .. });
            let preserved = if matches!(cli.cmd, Cmd::Install { repair: true, .. }) {
                aigit_test::state::repair_format(&repo)?
            } else {
                Vec::new()
            };
            let sharing = match &cli.cmd {
                Cmd::Install {
                    runner: Some(runner),
                    environment,
                    ..
                } => Some((runner.as_str(), environment.as_deref())),
                _ => None,
            };
            let changed = match sharing {
                Some((runner, environment)) => {
                    aigit_test::shared::configure(&repo, runner, environment)?
                }
                None if install => aigit_test::shared::refresh(&repo)?,
                None => aigit_test::shared::leave(&repo)?,
            };
            let mut said = aigit_plugin_kit::aigit::set_registered_points_with_events(
                &repo.common_dir,
                aigit_test::NAME,
                REGISTER_POINTS,
                worker::SUBSCRIBED_EVENTS,
                install,
            )?;
            if aigit_plugin_kit::daemon::register(&repo, aigit_test::NAME, install)? {
                said["changed"] = serde_json::json!(true);
            }
            if remote::register(&repo, install)? {
                said["changed"] = serde_json::json!(true);
            }
            if install {
                said["preserved"] = serde_json::json!(preserved);
                if !preserved.is_empty() {
                    said["changed"] = serde_json::json!(true);
                }
            }
            said["changed"] = serde_json::json!(changed || said["changed"] == true);
            if let Some((runner, _)) = sharing {
                said["runner"] = serde_json::json!(runner);
            }
            let keys = format_point_keys(REGISTER_POINTS);
            let mut text = match (install, said["changed"] == true) {
                (true, _)
                    if let Some((runner, _)) = sharing
                        && runner != "local"
                        && runner != "self" =>
                {
                    format!("aigit-test：接收机器 {runner} 的主干测试结论")
                }
                (true, false) => format!("aigit-test：已经登记在 {keys}"),
                (true, true) => format!("aigit-test：已登记到 {keys}，落地后会在后台自动测试主干"),
                (false, _) => format!("aigit-test：已从 {keys} 撤掉登记"),
            };
            for path in preserved {
                text.push_str(&format!("\n旧测试状态已移到 {}", path.display()));
            }
            (said.to_string(), text, 0)
        }
        Cmd::Status { id, on } if id.is_some() || on.is_some() => {
            let (data, text) = remote::status(&discover()?, id.as_deref(), on.as_deref())?;
            (data.to_string(), text, 0)
        }
        Cmd::Stop { id } => {
            let (data, text) = remote::stop(&discover()?, id)?;
            (data.to_string(), text, 0)
        }
        Cmd::Status { .. } => {
            let repo = discover()?;
            let (said, text) = match cli.global.json {
                true => (status::answer(&repo), String::new()),
                false => {
                    let report = status::collect(&repo)?;
                    (Ok(serde_json::Value::Null), status::render_text(&report))
                }
            };
            let said = match said {
                Err(e) if e.is_code("format") => {
                    let reg =
                        repo.check_points(aigit_test::NAME, REGISTER_POINTS, "aigit test install")?;
                    let mut result = e.to_json();
                    result["installed"] = serde_json::json!(reg.complete);
                    result["registration"] = reg.to_json();
                    result["alarms"] = serde_json::json!([{
                        "kind": "unsupported_format", "repair": "install", "text": e.message
                    }]);
                    aigit_plugin_kit::out::line(result);
                    return Ok(1);
                }
                result => result?,
            };
            (said.to_string(), text, 0)
        }
        Cmd::Run {
            on: Some(on),
            all,
            fresh,
        } => {
            let (data, text) = remote::submit(&discover()?, &start, on, *all, *fresh)?;
            (data.to_string(), text, 0)
        }
        Cmd::Run {
            on: None,
            all,
            fresh,
        } => {
            let opts = RunOpts {
                force_all: *all,
                fresh: *fresh,
                ..RunOpts::default()
            };
            let report = worker::run_foreground(&discover()?, opts)?;
            let (text, code) = (render_run_text(&report), report.exit_code());
            (serde_json::to_string(&report)?, text, code)
        }
        Cmd::FastCheck { commit, block } => {
            let result = aigit_test::fast::lookup(&discover()?, commit, block)?;
            let state = if result.timed_out {
                "超时"
            } else if result.check.passed {
                "通过"
            } else {
                "失败"
            };
            let text = format!("{} {} {state}", short_id(&result.main), result.check.block);
            (serde_json::to_string(&result)?, text, 0)
        }
        Cmd::Review => {
            let request = serde_json::from_value(stdin.expect("review request"))?;
            let result = aigit_test::fast::review(&discover()?, &request)?;
            (serde_json::to_string(&result)?, String::new(), 0)
        }
        Cmd::Judge => {
            let request = serde_json::from_value(stdin.expect("judge request"))?;
            let result = aigit_test::judge::run(&discover()?, request)?;
            (
                serde_json::to_string(&result)?,
                serde_json::to_string_pretty(&result)?,
                0,
            )
        }
        Cmd::RemoteTests => return remote::work(&discover()?).map(|()| 0),
        Cmd::RemoteLogs => return remote::transfer(&discover()?).map(|()| 0),
        Cmd::Tick => return worker::tick(&discover()?).map(|()| 0),
        Cmd::OnEvent => return worker::handle_on_event(&discover()?).map(|()| 0),
        Cmd::Fast => return aigit_test::fast::run(&discover()?).map(|()| 0),
        Cmd::Worker => return worker::run_worker(&discover()?).map(|()| 0),
    };
    cli.global.say(said, text);
    Ok(code)
}

/// `aigit test run`：没测成（没配命令、`mode=off`、超时、命令起不来）时的退出码。
const EXIT_NOT_TESTED: i32 = 2;

fn render_run_text(r: &RunReport) -> String {
    if r.skipped {
        return format!(
            "aigit-test：{}",
            r.notice.as_deref().unwrap_or("未运行测试")
        );
    }
    let commit = r.commit.as_deref().map(short_id).unwrap_or("无");
    let mut head = if r.passed {
        format!("aigit-test：主干 {commit} 测试通过")
    } else if let Some(notice) = &r.notice {
        format!("aigit-test：主干 {commit} 待复核（{notice}）")
    } else {
        format!("aigit-test：主干 {commit} 测试失败")
    };
    if let Some(shared) = &r.shared {
        head.push_str(&format!(
            "（复用运行机 {} 的结论，环境 {}）",
            shared.runner, shared.environment
        ));
    } else if r.units.is_empty() {
        return format!("{head}（自上次测试以来无相关改动）");
    }
    let mut lines = vec![head];
    for u in &r.units {
        let mut line = format!("  - {}：{}", u.block, u.state);
        if u.cached {
            line.push_str("（复用结果）");
        }
        if u.not_run {
            line.push_str("（没跑起来）");
        } else if u.unverified {
            line.push_str("（复核超时，待复核；旧失败仍记在原提交上）");
        } else if u.timed_out {
            line.push_str("（超时）");
        }
        if let Some(c) = &u.culprit {
            line.push_str(&format!("，源自 {}", short_id(c)));
        }
        if !u.failed_tests.is_empty() {
            let preview: Vec<&str> = u.failed_tests.iter().take(5).map(String::as_str).collect();
            let extra = if u.failed_tests.len() > 5 {
                format!(" 等 {} 个", u.failed_tests.len())
            } else {
                String::new()
            };
            line.push_str(&format!("，失败测试：{}{extra}", preview.join(", ")));
        }
        if let Some(err) = &u.report_error {
            line.push_str(&format!("（报告解析失败：{err}）"));
        }
        lines.push(line);
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use aigit_test::engine::{RunReport, UnitSummary};

    fn report(skipped: bool, passed: bool, units: &[(&str, bool)]) -> RunReport {
        RunReport {
            ok: true,
            skipped,
            notice: None,
            shared: None,
            commit: None,
            passed,
            units: units
                .iter()
                .map(|(state, timed_out)| UnitSummary {
                    block: "test".into(),
                    state: (*state).into(),
                    cached: false,
                    timed_out: *timed_out,
                    not_run: *state == "not_run",
                    culprit: None,
                    failed_tests: Vec::new(),
                    report_error: None,
                    unverified: false,
                })
                .collect(),
            note: None,
        }
    }

    #[test]
    fn run_exit_code_covers_report_outcomes() {
        let cases = [
            (report(true, false, &[]), 2, "skipped"),
            (report(false, true, &[]), 0, "passed"),
            (report(false, false, &[]), 1, "failed without unit details"),
            (
                report(false, false, &[("timeout", true)]),
                2,
                "timeout only",
            ),
            (
                report(false, false, &[("timeout", true), ("timeout", true)]),
                2,
                "all failed units timed out",
            ),
            (
                report(false, false, &[("timeout", true), ("fail", false)]),
                1,
                "real failure beside timeout",
            ),
            (report(false, false, &[("fail", false)]), 1, "real failure"),
        ];

        for (input, expected, case) in cases {
            assert_eq!(input.exit_code(), expected, "{case}");
        }
    }
}
