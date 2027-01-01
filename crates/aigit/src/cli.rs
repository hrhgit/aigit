//! Clap argument schema, localized help, and error formatting for `aigit`.
use crate::pkg;
use crate::plugin;
use aigit_core::error::Error;
use clap::{
    Arg, ArgAction, Args, Command, CommandFactory, FromArgMatches, Parser, Subcommand,
    error::{ContextKind, ErrorKind},
};
use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

#[derive(Parser)]
#[command(
    name = "aigit",
    version,
    disable_help_flag = true,
    disable_version_flag = true,
    about = "面向 agent 的版本管理：改动互相看得见，冲突早发现，排队原子落地"
)]
pub(crate) struct Cli {
    /// 在这个目录里运行
    #[arg(short = 'C', global = true, value_name = "目录")]
    pub dir: Option<PathBuf>,
    /// 输出 JSON
    #[arg(long, global = true)]
    pub json: bool,
    #[command(subcommand)]
    pub cmd: Cmd,
}

#[derive(Args)]
pub(crate) struct Describe {
    /// 这个改动的标题
    #[arg(long)]
    pub title: Option<String>,
    /// 标签，可以写多个；内核只存不解释
    #[arg(long = "label", value_name = "键=值")]
    pub labels: Vec<String>,
}

#[derive(Subcommand)]
pub(crate) enum Cmd {
    /// 在这个仓库里建立 aigit 中心
    Init {
        /// 主干从哪个分支现在的提交开始，默认是当前分支
        #[arg(long)]
        main: Option<String>,
    },
    /// 新建工作目录，或接上这个仓库已有的工作树
    Connect {
        path: PathBuf,
        /// 分支叫 aigit/<名字>，默认用目录名
        #[arg(long)]
        name: Option<String>,
    },
    /// 记下当前版本，并入主干的新内容，报告冲突
    Sync {
        #[command(flatten)]
        describe: Describe,
        /// 上一步写盘判断不了做完没有时用：不带确认码只预演，带上预演给的确认码才执行（只保全并归档那一步，不动文件、暂存区和分支）
        #[arg(long, value_name = "确认码", num_args = 0..=1, default_missing_value = "")]
        recover: Option<String>,
    },
    /// 和 sync 一样，但有冲突时把冲突标记写进文件来解
    Merge(Describe),
    /// 请求把当前版本落地到主干
    Land {
        /// 落地提交的说明；不写且未给 --title 时，若当前版本与 HEAD 树一致，取基线和主干之外最新的非合并提交说明，否则用改动标题
        #[arg(short, long)]
        message: Option<String>,
        /// 排上队就返回，不等结果
        #[arg(long)]
        no_wait: bool,
        #[command(flatten)]
        describe: Describe,
    },
    /// 撤回一次落地，或者把主干退回到某个提交（主干的历史不改，加一个撤回提交）
    Revert {
        /// 要撤回的落地：主干上的落地提交，或者改动号（撤它最近一次还算数的落地）
        #[arg(conflicts_with = "to", required_unless_present = "to")]
        what: Option<String>,
        /// 把主干退回到这个提交的内容；它要在主干的第一父提交这条线上
        #[arg(long, value_name = "提交")]
        to: Option<String>,
        /// 撤回提交的说明
        #[arg(short, long)]
        message: Option<String>,
        /// 排上队就返回，不等结果
        #[arg(long)]
        no_wait: bool,
    },
    /// 看这个目录和它的改动现在怎么样
    Status {
        /// 只核对版本记录，跳过对齐、队列和插件处理
        #[arg(long)]
        record_only: bool,
        /// 不查各插件的状态（只看这个目录本身）
        #[arg(long)]
        no_plugins: bool,
        /// 列出全部被撤回的落地（默认只列最近 20 次，且之后已有新落地的旧撤回会收成一行）
        #[arg(long)]
        all_reverted: bool,
        /// 展开所有目录的警报、主干失败说明和全部撤回记录
        #[arg(long)]
        all: bool,
    },
    /// 从现在起算另一个改动
    New { title: Option<String> },
    /// 关闭改动（默认是这个目录的），文件不动
    Close { id: Option<String> },
    /// 丢掉这个目录里主干没有的内容（先留备份）
    Abandon,
    /// 只记下当前版本，不动任何文件
    Publish {
        /// 只更新这些相对或绝对路径，可以写多个
        #[arg(long = "path", value_name = "路径")]
        paths: Vec<PathBuf>,
        /// 记完版本后顺带放开这个占位键，可以写多个
        #[arg(long = "release-hold", value_name = "键")]
        release_holds: Vec<String>,
        /// 先按空闲目录的规则跟上主干，不能跟上时报出原因
        #[arg(long)]
        catch_up: bool,
        /// 仅在需要记新版本时写入当前 agent，单换身份沿用已有版本
        #[arg(long)]
        agent_on_change: bool,
        #[command(flatten)]
        describe: Describe,
    },
    /// 按序号读事件
    Events {
        /// 只要序号大于它的
        #[arg(long, default_value_t = 0)]
        since: i64,
        #[arg(long)]
        change: Option<String>,
        #[arg(long, default_value_t = 1000)]
        limit: i64,
        /// 没有新事件时最多等这么多秒
        #[arg(long)]
        wait: Option<u64>,
        /// 只要这几种事件，可以写多个
        #[arg(long = "kind", value_name = "种类")]
        kinds: Vec<String>,
        /// 不要这几种事件，可以写多个
        #[arg(long, value_name = "种类")]
        exclude: Vec<String>,
    },
    /// 列出改动
    Ls {
        /// 包括已关闭的
        #[arg(long)]
        all: bool,
    },
    /// 看一个改动和它的所有版本
    Show { id: String },
    /// 落地队列
    Queue {
        #[command(subcommand)]
        cmd: QueueCmd,
    },
    /// 列出这个仓库里已接入的工作目录，和各自正在做的改动
    Dirs {
        /// 一并带出每个目录当前改动的现状（版本、排队记录、最近落成与冲突）
        #[arg(long)]
        status: bool,
    },
    /// 查看或占着这个目录一阵：不带键时列出占位，带键时占着（这期间主干的新内容不自动并进来）
    Hold {
        /// 谁占着（不写时只看；几个可以同时占，各放各的）
        #[arg(value_name = "键")]
        key: Option<String>,
        /// 占这么多秒，到时自动放开（默认 600）
        #[arg(long = "for", value_name = "秒")]
        secs: Option<u64>,
        /// 放开这个键的占用
        #[arg(long, conflicts_with = "secs")]
        release: bool,
        /// 只看谁占着，不占（和不带参数相同）
        #[arg(long, conflicts_with_all = ["secs", "release"])]
        list: bool,
    },
    /// 插件：管理落地前检查、事件订阅和状态汇报的程序
    Plugin {
        #[command(subcommand)]
        cmd: PluginCmd,
    },
    /// 插件底座：统一安装、升级、依赖解析、回退与本机仓库同步
    Plugins {
        #[command(subcommand)]
        cmd: pkg::PluginsCmd,
    },
    /// 从标准输入读一个 JSON 请求，输出 JSON 回答
    Request {
        /// 一行一个请求，一行一个回答，读到标准输入结束
        #[arg(long)]
        stream: bool,
        /// 每行等队列和事件收尾完成再回答，供需要按顺序启动后续程序的调用方使用
        #[arg(long, requires = "stream")]
        after_finish: bool,
    },
    /// git post-commit 钩子内部入口
    #[command(hide = true)]
    MainHook,
    #[command(external_subcommand)]
    External(Vec<OsString>),
}

#[derive(Subcommand)]
pub(crate) enum QueueCmd {
    /// 列出排队的请求
    Ls {
        #[arg(long)]
        all: bool,
    },
    /// 把队列处理完（平时由 aigit 命令自动拉起）
    Run {
        /// 由 aigit 在后台拉起：输出是 queue.log，一行一条 JSON
        #[arg(long, hide = true)]
        background: bool,
    },
    /// 让 hook 说“还要等”的请求重新问一遍
    Retry { entry: i64 },
    /// 取消一个请求
    Cancel { entry: i64 },
    /// 等一个请求离开队列（和 land 等的一样）
    Wait {
        entry: i64,
        /// 最多等这么多秒；到时还在排，退出码 3
        #[arg(long, value_name = "秒")]
        timeout: Option<u64>,
        /// hook 说还要等时也接着等，直到落了、被拒或取消
        #[arg(long)]
        settled: bool,
    },
}

#[derive(Subcommand)]
pub(crate) enum PluginCmd {
    /// 列出登记的程序和各自的情况
    Ls,
    /// 把还没送出的事件交给登记的程序（平时由留下事件的命令自动拉起）
    Run {
        /// 由 aigit 在后台拉起：输出是 plugin.log，一行一条 JSON
        #[arg(long, hide = true)]
        background: bool,
    },
    /// 把插件登记到 aigit.preLand、aigit.onEvent、aigit.status 里的一个或几个，并记下程序在哪
    Add {
        name: String,
        #[command(flatten)]
        points: plugin::Points,
        /// 只订阅这几种事件（配合 --on-event，写进 aigit.<名字>.events，可以重复）
        #[arg(long = "events", value_name = "种类")]
        events: Vec<String>,
    },
    /// 撤掉插件的登记（不说点时每个点都撤）
    Remove {
        name: String,
        #[command(flatten)]
        points: plugin::Points,
    },
}

fn resolve_help_dir(dir: Option<&Path>) -> PathBuf {
    match dir {
        Some(d) => std::path::absolute(d).unwrap_or_else(|_| d.to_path_buf()),
        None => std::env::current_dir().unwrap_or_default(),
    }
}

/// If `raw` (argv without program name) asks for top-level help (`aigit`,
/// `aigit --help`, `aigit -h`, `aigit help`, with optional global `-C`/`--json`),
/// return the working directory to inspect for `aigit.pluginPath`. Returns
/// `None` for subcommand help (`aigit land --help`, `aigit help land`, etc.).
fn top_level_help_dir(raw: &[OsString]) -> Option<PathBuf> {
    let mut dir: Option<PathBuf> = None;
    let mut saw_help = false;
    let mut i = 0;
    while i < raw.len() {
        let arg = &raw[i];
        if arg == "--" {
            return None;
        }
        if !saw_help && (arg == "-h" || arg == "--help") {
            return Some(resolve_help_dir(dir.as_deref()));
        }
        if arg == "--json" {
            i += 1;
            continue;
        }
        if arg == "-C" {
            let val = raw.get(i + 1)?;
            dir = Some(PathBuf::from(val));
            i += 2;
            continue;
        }
        if let Some(rest) = arg.to_str().and_then(|s| s.strip_prefix("-C"))
            && !rest.is_empty()
        {
            dir = Some(PathBuf::from(rest));
            i += 1;
            continue;
        }
        if !saw_help && arg == "help" {
            saw_help = true;
            i += 1;
            continue;
        }
        return None;
    }
    Some(resolve_help_dir(dir.as_deref()))
}

fn localize_help_subcommand(mut cmd: Command) -> Command {
    cmd.build();
    if cmd.find_subcommand("help").is_some() {
        cmd = cmd.mut_subcommand("help", |h| h.about("显示帮助信息或某个子命令的帮助"));
    }
    let names: Vec<String> = cmd
        .get_subcommands()
        .filter(|s| s.get_name() != "help")
        .map(|s| s.get_name().to_string())
        .collect();
    for name in names {
        cmd = cmd.mut_subcommand(&name, localize_help_subcommand);
    }
    cmd
}

/// Build the `aigit` clap command with Chinese descriptions for `-h`/`--help`,
/// `-V`/`--version`, and the `help` subcommand.
pub(crate) fn command() -> Command {
    let cmd = Cli::command()
        .arg(
            Arg::new("help")
                .short('h')
                .long("help")
                .action(ArgAction::Help)
                .global(true)
                .help("显示帮助信息"),
        )
        .arg(
            Arg::new("version")
                .short('V')
                .long("version")
                .action(ArgAction::Version)
                .help("显示版本号"),
        );
    localize_help_subcommand(cmd)
}

fn external_commands_section(dir: &Path) -> Option<String> {
    let cmd = Cli::command();
    let mut builtins: HashSet<&str> = cmd.get_subcommands().map(|s| s.get_name()).collect();
    builtins.insert("help");
    let found = plugin::external_commands(dir, &builtins);
    if found.is_empty() {
        return None;
    }
    let mut out = String::from("外部命令：\n");
    for name in found {
        out.push_str("  ");
        out.push_str(&name);
        out.push('\n');
    }
    out.push_str("用 aigit <名字> --help 看各自的说明");
    Some(out)
}

/// If `raw` asks for top-level help and at least one `aigit-<name>` external
/// command is found, re-render clap help with the `外部命令` section appended
/// and exit with clap's status code.
pub(crate) fn maybe_exit_top_level_help(raw: &[OsString]) {
    let Some(dir) = top_level_help_dir(raw) else {
        return;
    };
    let Some(section) = external_commands_section(&dir) else {
        return;
    };
    let argv = std::iter::once(OsString::from("aigit")).chain(raw.iter().cloned());
    if let Err(err) = command().after_help(section).try_get_matches_from(argv) {
        err.exit();
    }
}

pub(crate) fn has_json_flag<'a>(args: impl IntoIterator<Item = &'a OsStr>) -> bool {
    args.into_iter()
        .take_while(|a| *a != "--")
        .any(|a| a == "--json")
}

fn format_clap_error(e: &clap::Error) -> Option<String> {
    let usage = e
        .get(ContextKind::Usage)
        .map(|v| v.to_string())
        .unwrap_or_default();
    let summary = match e.kind() {
        ErrorKind::MissingRequiredArgument => {
            let missing = e.get(ContextKind::InvalidArg)?.to_string();
            format!(
                "缺少必填参数：{}",
                missing
                    .lines()
                    .map(str::trim)
                    .collect::<Vec<_>>()
                    .join("、")
            )
        }
        ErrorKind::UnknownArgument => {
            let arg = e.get(ContextKind::InvalidArg)?.to_string();
            format!("不认识的选项或参数：{arg}")
        }
        ErrorKind::InvalidValue | ErrorKind::ValueValidation => {
            let arg = e
                .get(ContextKind::InvalidArg)
                .map(|v| v.to_string())
                .unwrap_or_default();
            let val = e
                .get(ContextKind::InvalidValue)
                .map(|v| v.to_string())
                .unwrap_or_default();
            if arg.is_empty() {
                format!("参数值不合法：{val}")
            } else {
                format!("参数 {arg} 的值不合法：{val}")
            }
        }
        ErrorKind::ArgumentConflict => {
            let arg = e.get(ContextKind::InvalidArg)?.to_string();
            let prior = e
                .get(ContextKind::PriorArg)
                .map(|v| v.to_string())
                .unwrap_or_default();
            if prior.is_empty() {
                format!("参数 {arg} 不能这样组合使用")
            } else {
                format!("参数 {arg} 不能和 {prior} 一起使用")
            }
        }
        ErrorKind::TooManyValues => {
            let arg = e.get(ContextKind::InvalidArg)?.to_string();
            format!("参数 {arg} 给多了")
        }
        ErrorKind::TooFewValues => {
            let arg = e.get(ContextKind::InvalidArg)?.to_string();
            format!("参数 {arg} 给少了")
        }
        _ => return None,
    };
    let mut lines = vec![format!("aigit: {summary}")];
    if !usage.is_empty() {
        let u = usage
            .strip_prefix("Usage: ")
            .unwrap_or(usage.as_str())
            .trim();
        lines.push(format!("用法：{u}"));
    }
    lines.push("用 --help 查看完整说明".to_string());
    Some(lines.join("\n"))
}

pub(crate) fn parse_cli(say: impl Fn(&str)) -> Cli {
    match command()
        .try_get_matches()
        .and_then(|m| Cli::from_arg_matches(&m))
    {
        Ok(cli) => cli,
        Err(e) => {
            let raw: Vec<OsString> = std::env::args_os().skip(1).collect();
            if e.kind() == ErrorKind::DisplayHelp {
                maybe_exit_top_level_help(&raw);
                e.exit();
            }
            if e.kind() == ErrorKind::DisplayVersion {
                e.exit();
            }
            if has_json_flag(raw.iter().map(OsString::as_os_str)) {
                let msg = format_clap_error(&e).unwrap_or_else(|| e.to_string());
                say(&Error::new("usage", msg.trim_end()).to_json().to_string());
                std::process::exit(1);
            }
            if e.kind() == ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand {
                maybe_exit_top_level_help(&raw);
                e.exit();
            }
            if let Some(msg) = format_clap_error(&e) {
                eprintln!("{msg}");
                std::process::exit(e.exit_code());
            }
            e.exit();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::top_level_help_dir;
    use std::ffi::OsString;
    use std::path::PathBuf;

    fn os(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    #[test]
    fn top_level_help_dir_distinguishes_top_level_from_subcommand_help() {
        assert!(top_level_help_dir(&os(&[])).is_some());
        assert!(top_level_help_dir(&os(&["--help"])).is_some());
        assert!(top_level_help_dir(&os(&["-h"])).is_some());
        assert!(top_level_help_dir(&os(&["help"])).is_some());
        assert!(top_level_help_dir(&os(&["--json", "--help"])).is_some());
        assert_eq!(
            top_level_help_dir(&os(&["-C", "/tmp", "--help"])),
            Some(PathBuf::from("/tmp"))
        );
        assert_eq!(
            top_level_help_dir(&os(&["-C/tmp", "help"])),
            Some(PathBuf::from("/tmp"))
        );

        assert!(top_level_help_dir(&os(&["land", "--help"])).is_none());
        assert!(top_level_help_dir(&os(&["land", "-h"])).is_none());
        assert!(top_level_help_dir(&os(&["help", "land"])).is_none());
        assert!(top_level_help_dir(&os(&["help", "--help"])).is_none());
        assert!(top_level_help_dir(&os(&["queue", "ls", "--help"])).is_none());
    }

    #[test]
    fn localized_help_and_missing_argument_error_are_chinese() {
        let rendered = super::command().render_help().to_string();
        assert!(
            rendered.contains("新建工作目录，或接上这个仓库已有的工作树"),
            "{rendered}"
        );
        assert!(rendered.contains("状态汇报"), "{rendered}");
        assert!(rendered.contains("显示帮助信息"), "{rendered}");
        assert!(rendered.contains("显示版本号"), "{rendered}");
        assert!(!rendered.contains("Print help"), "{rendered}");
        assert!(!rendered.contains("Print version"), "{rendered}");
        assert!(!rendered.contains("Print this message"), "{rendered}");

        let err = super::command()
            .try_get_matches_from(["aigit", "show"])
            .unwrap_err();
        let msg = super::format_clap_error(&err).expect("formatted error");
        assert!(msg.contains("缺少必填参数：<ID>"), "{msg}");
        assert!(msg.contains("用法：aigit show <ID>"), "{msg}");
    }
}
