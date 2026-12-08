//! The `aigit` command. Every subcommand is a thin wrapper around the
//! kernel's request interface and the work-directory side.
mod backhook;
mod mainhook;
mod mirror;
mod notes;
mod plugin;
mod plugin_status;
mod queue_text;
mod request_cmd;
mod revert;
mod text;
mod wait;
mod workdir;

use aigit_core::error::{Error, Result, err};
use aigit_core::store::MAIN;
use aigit_core::{Git, Store, git, hook, overdue, platform, queue};
use clap::{Args, Parser, Subcommand, error::ErrorKind};
use serde_json::{Value, json};
use std::cell::{Cell, OnceCell};
use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use text::{
    change_line, dirs_text, entry_line, event_line, land_text, lines_or, short, show_text,
    work_text,
};
use workdir::{WorkDir, ask};

#[derive(Parser)]
#[command(
    name = "aigit",
    version,
    about = "面向 agent 的版本管理：改动互相看得见，冲突早发现，排队原子落地"
)]
struct Cli {
    /// 在这个目录里运行
    #[arg(short = 'C', global = true, value_name = "目录")]
    dir: Option<PathBuf>,
    /// 输出 JSON
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Args)]
struct Describe {
    /// 这个改动的标题
    #[arg(long)]
    title: Option<String>,
    /// 标签，可以写多个；内核只存不解释
    #[arg(long = "label", value_name = "键=值")]
    labels: Vec<String>,
}

#[derive(Subcommand)]
enum Cmd {
    /// 在这个仓库里建立 aigit 中心
    Init {
        /// 主干从哪个分支现在的提交开始，默认是当前分支
        #[arg(long)]
        main: Option<String>,
    },
    /// 新建一个工作目录
    Connect {
        path: PathBuf,
        /// 分支叫 aigit/<名字>，默认用目录名
        #[arg(long)]
        name: Option<String>,
    },
    /// 记下当前版本，并入主干的新内容，报告冲突
    Sync(Describe),
    /// 和 sync 一样，但有冲突时把冲突标记写进文件来解
    Merge(Describe),
    /// 请求把当前版本落地到主干
    Land {
        /// 落地提交的说明，默认用改动的标题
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
        /// 不查各插件的状态（只看这个目录本身）
        #[arg(long)]
        no_plugins: bool,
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
    /// 列出这个仓库里用着 aigit 的工作目录，和各自正在做的改动
    Dirs,
    /// 占着这个目录一阵：这期间主干的新内容不自动并进来（后台命令、构建、测试在用它时）
    Hold {
        /// 谁占着（几个可以同时占，各放各的）
        #[arg(long, default_value = "default")]
        key: String,
        /// 占这么多秒，到时自动放开（默认 600）
        #[arg(long = "for", value_name = "秒")]
        secs: Option<u64>,
        /// 放开这个 key 的占用
        #[arg(long, conflicts_with = "secs")]
        release: bool,
        /// 只看谁占着，不占
        #[arg(long, conflicts_with_all = ["secs", "release"])]
        list: bool,
    },
    /// 插件：落地前要问的程序、有事件时要告诉的程序
    Plugin {
        #[command(subcommand)]
        cmd: PluginCmd,
    },
    /// 从标准输入读一个 JSON 请求，输出 JSON 回答
    Request {
        /// 一行一个请求，一行一个回答，读到标准输入结束
        #[arg(long)]
        stream: bool,
    },
    /// git post-commit 钩子内部入口
    #[command(hide = true)]
    MainHook {
        /// git reference-transaction 钩子：分支移动之后
        #[arg(long)]
        moved: bool,
    },
    #[command(external_subcommand)]
    External(Vec<OsString>),
}

#[derive(Subcommand)]
enum QueueCmd {
    /// 列出排队的请求
    Ls {
        #[arg(long)]
        all: bool,
    },
    /// 把队列处理完（平时由 aigit 命令自动拉起）
    Run,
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
        /// hook 说还要等时也接着等，直到落了、被退回或取消
        #[arg(long)]
        settled: bool,
    },
}

#[derive(Subcommand)]
enum PluginCmd {
    /// 列出登记的程序和各自的情况
    Ls,
    /// 把还没送出的事件交给登记的程序（平时由留下事件的命令自动拉起）
    Run,
    /// 把插件登记到 aigit.preLand、aigit.onEvent、aigit.status 里的一个或几个，并记下程序在哪
    Add {
        name: String,
        #[command(flatten)]
        points: plugin::Points,
    },
    /// 撤掉插件的登记（不说点时每个点都撤）
    Remove {
        name: String,
        #[command(flatten)]
        points: plugin::Points,
    },
}

struct Out {
    value: Value,
    text: String,
    code: i32,
}

fn out(value: Value, text: impl Into<String>) -> Result<Out> {
    Ok(Out {
        value,
        text: text.into(),
        code: 0,
    })
}

/// An answer, with the words for people made from it.
fn told(value: Value, words: impl Fn(&Value) -> String) -> Result<Out> {
    let text = words(&value);
    out(value, text)
}

fn has_json_flag<'a>(args: impl IntoIterator<Item = &'a std::ffi::OsStr>) -> bool {
    args.into_iter()
        .take_while(|a| *a != "--")
        .any(|a| a == "--json")
}

fn guard_in_hook(name: &str, no_wait: bool) -> Result<()> {
    if !no_wait && std::env::var_os(queue::IN_HOOK).is_some() {
        let text = format!(
            "这条 aigit {name} 是从 pre-land hook 里运行的。它要等队列处理它的请求，而处理队列的程序正在等这个 hook 跑完，等不到。在 hook 里用 aigit {name} --no-wait：请求排在后面，hook 结束之后处理。放到后台、hook 结束后才运行的程序，去掉环境变量 {}",
            queue::IN_HOOK
        );
        return err("nested", text);
    }
    Ok(())
}

fn main() {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(e) => {
            if matches!(e.kind(), ErrorKind::DisplayHelp | ErrorKind::DisplayVersion) {
                e.exit();
            }
            let raw: Vec<OsString> = std::env::args_os().skip(1).collect();
            if has_json_flag(raw.iter().map(OsString::as_os_str)) {
                say(&Error::new("usage", e.to_string().trim_end())
                    .to_json()
                    .to_string());
                std::process::exit(1);
            }
            e.exit();
        }
    };
    let requesting = matches!(cli.cmd, Cmd::Request { .. });
    // A stream says its answers itself, a line each.
    let is_external = matches!(cli.cmd, Cmd::External(_) | Cmd::Request { stream: true });
    let ext_json = matches!(
        &cli.cmd,
        Cmd::External(args) if has_json_flag(args.iter().skip(1).map(OsString::as_os_str))
    );
    let as_json = cli.json || requesting || ext_json;
    let queue_run = matches!(&cli.cmd, Cmd::Queue { cmd: QueueCmd::Run });
    let is_hook = matches!(cli.cmd, Cmd::MainHook { .. });
    // The command that hands events over does not start another of itself.
    let handing = matches!(
        cli.cmd,
        Cmd::Plugin {
            cmd: PluginCmd::Run
        }
    );
    let spread = Cell::new(false);
    let opened = OnceCell::new();
    let result = run(cli, &spread, &opened);
    let code = match result {
        Ok(o) => {
            if !is_external {
                if as_json {
                    let mut value = o.value;
                    // An answer that says itself it did not do what was
                    // asked (`queue cancel`) keeps its `ok: false`.
                    if let Some(map) = value.as_object_mut() {
                        map.entry("ok").or_insert(json!(true));
                    }
                    say(&value.to_string());
                } else if !o.text.trim().is_empty() {
                    say(o.text.trim_end());
                }
            }
            o.code
        }
        Err(e) => {
            if as_json {
                // A refused request says too which way of writing them
                // this center reads up to.
                let said = match requesting {
                    true => request_cmd::refused(&e),
                    false => e.to_json(),
                };
                say(&said.to_string());
            } else {
                eprintln!("aigit: {}", e.message);
                for path in e.data["paths"].as_array().into_iter().flatten() {
                    eprintln!("  {}", path.as_str().unwrap_or(""));
                }
                if let Some(detail) = e.data["detail"].as_str() {
                    eprintln!("{detail}");
                }
            }
            1
        }
    };
    // Before the plugins are kicked: an alarm said here is theirs too.
    if !queue_run
        && !is_hook
        && let Some(store) = opened.get()
    {
        workdir::kick_runner(store, spread.get());
    }
    // Whatever this command left behind for the plugins that are told of
    // events is handed to them by a program of its own. Nobody waits for it.
    if !handing && !is_hook {
        plugin::kick(opened.get());
    }
    if let Some(store) = opened.into_inner() {
        for error in store.take_refresh_errors() {
            eprintln!("aigit: 没能重算冲突：{}", error.message);
        }
        // Main was found put back from landings, and nobody was told.
        for said in store.take_dropped() {
            if let Some(text) = backhook::dropped_text(&store, &said) {
                eprintln!("{text}");
            }
        }
    }
    std::process::exit(code);
}

/// A command's answer, on its standard output. Nobody reading it (a pipe
/// closed early) stops nothing: what the command did is done, and what is
/// left to do when it ends (starting the runner) is still done.
fn say(text: &str) {
    use std::io::Write;
    let _ = writeln!(std::io::stdout().lock(), "{text}");
}

fn apply_describe(wd: &mut WorkDir, d: &Describe) -> Result<bool> {
    wd.apply_describe(workdir::Describe::parse(d.title.as_deref(), &d.labels)?)
}

fn run(cli: Cli, spread: &Cell<bool>, opened: &OnceCell<Store>) -> Result<Out> {
    // The git post-commit hook exits quietly when invoked inside a git that
    // aigit itself started, and never fails the already-finished commit.
    if let Cmd::MainHook { moved } = cli.cmd {
        if std::env::var_os(git::NESTED).is_some() {
            return out(json!({"action": "skip", "reason": "nested"}), "");
        }
        let value = match cli
            .dir
            .as_deref()
            .map(std::path::absolute)
            .unwrap_or_else(std::env::current_dir)
        {
            Ok(dir) if moved => backhook::run(&dir),
            Ok(dir) => mainhook::run(&dir),
            Err(e) => {
                eprintln!("aigit: 提交后钩子没能确定当前目录：{e}");
                json!({"action": "error", "error": e.to_string()})
            }
        };
        return out(value, "");
    }
    // Run by a hook of a git that a command of ours started: that command
    // holds its locks (a work directory, the queue) until git is done, and
    // git is not done until its hook is.
    if std::env::var_os(git::NESTED).is_some() {
        let text = format!(
            "这条 aigit 命令是从 git 的 hook 里运行的，而那个 git 是另一条 aigit 命令启动的。外面那条命令拿着锁在等 git 做完，这里再等它，两边都走不了，所以不运行。要在这样的 hook 里用 aigit：放到后台运行、不等它结束，并去掉环境变量 {}",
            git::NESTED
        );
        return err("nested", text);
    }
    let dir = match &cli.dir {
        Some(d) => std::path::absolute(d)?,
        None => std::env::current_dir()?,
    };
    // Every command first looks at what git has done to the branch `main`
    // since the last one (`mirror.rs`). If that cannot be done, the command
    // works with main as it is: nothing it does depends on the branch.
    let center = || -> Result<&Store> {
        let _ = opened.set(Store::discover(&dir)?);
        let store = opened.get().expect("opened the center");
        // Whoever was named since the last command is told of events from
        // here on: of what this command does first too.
        if let Err(e) = plugin::notice(store) {
            eprintln!("aigit: 没能看有哪些程序要告诉事件：{}", e.message);
        }
        if let Err(e) = mirror::align(store, false, spread) {
            let name = &store.main_branch;
            eprintln!("aigit: 没能对齐分支 {name} 和主干：{}", e.message);
        }
        // The changes of work directories that are gone are ended.
        if let Err(e) = workdir::close_gone(store) {
            eprintln!("aigit: 没能结束工作目录已经不在的改动：{}", e.message);
        }
        Ok(store)
    };
    let markers = matches!(cli.cmd, Cmd::Merge(_));
    match cli.cmd {
        Cmd::Init { main } => {
            let found = match Store::common_dir(&dir) {
                Ok(common) => common,
                Err(e) if e.code == "not_a_repo" => {
                    Git::around(&dir).run(&["init", "-q"])?;
                    Store::common_dir(&dir)?
                }
                Err(e) => return Err(e),
            };
            let _ = opened.set(Store::init(&found, &dir, main.as_deref())?);
            let store = opened.get().expect("initialized the center");
            mirror::align(store, false, spread)?;
            let hook = mainhook::install(store, &dir)?;
            let data = store.dir.to_string_lossy().into_owned();
            let branch = &store.main_branch;
            let mut text =
                format!("aigit 中心在 {data}：主干是 aigit/main，和分支 {branch} 保持对齐");
            if let Some(note) = hook["why"].as_str() {
                text.push('\n');
                text.push_str(note);
            }
            // `main` is the branch, as it always was; `ref` is where main is kept.
            out(
                json!({"main": branch, "ref": MAIN, "dir": data, "main_hook": hook}),
                text,
            )
        }
        Cmd::Connect { path, name } => {
            let store = center()?;
            let path = std::path::absolute(dir.join(path))?;
            let name = name
                .or_else(|| path.file_name().map(|n| n.to_string_lossy().into_owned()))
                .unwrap_or_default();
            // Its branch is `aigit/<name>`, and git writes `refs/aigit/<…>`
            // the same way for short. Where file names do not tell the two
            // cases of a letter apart, git finds `aigit/Main` under
            // `aigit/main` as well.
            let first = name.split('/').next().unwrap_or_default();
            let ours = ["main", "v", "cand", "abandoned"];
            if ours.iter().any(|own| first.eq_ignore_ascii_case(own)) {
                let text = format!(
                    "工作目录的名字不能是 {first} 或以 {first}/ 开头：它的分支 aigit/{name} 会和 aigit 自己的引用（主干是 aigit/main）重名。用 --name 另起一个名字"
                );
                return err("name", text);
            }
            let branch = format!("aigit/{name}");
            let main = store.reconcile()?;
            let target = path.to_string_lossy().into_owned();
            let add = ["worktree", "add", "-q", "-b", &branch, &target, &main];
            store.git.at(&dir).run(&add)?;
            let target = store.git.at(&path).run(&["rev-parse", "--show-toplevel"])?;
            // A work directory of ours from the start: main is brought into it
            // as it moves.
            WorkDir::open(store, &path)?.enlist()?;
            out(
                json!({"path": target, "branch": branch, "base": main}),
                format!("已建好工作目录 {target}（分支 {branch}）"),
            )
        }
        Cmd::Sync(d) | Cmd::Merge(d) => {
            let store = center()?;
            let mut wd = WorkDir::open(store, &dir)?;
            let force = apply_describe(&mut wd, &d)?;
            let mut r = workdir::sync(store, &mut wd, markers, force)?;
            r["mirror"] = mirror::state(store)?;
            told(r, work_text)
        }
        Cmd::Land {
            message,
            no_wait,
            describe: d,
        } => {
            guard_in_hook("land", no_wait)?;
            let store = center()?;
            let mut wd = WorkDir::open(store, &dir)?;
            let force = apply_describe(&mut wd, &d)?;
            let (mut value, code) = workdir::land(
                store,
                &mut wd,
                message.as_deref().unwrap_or(""),
                !no_wait,
                force,
            )?;
            value["mirror"] = mirror::state(store)?;
            let text = land_text(&value);
            Ok(Out { value, text, code })
        }
        Cmd::Revert {
            what,
            to,
            message,
            no_wait,
        } => {
            guard_in_hook("revert", no_wait)?;
            let store = center()?;
            let (value, code) = revert::run(
                store,
                &dir,
                what.as_deref(),
                to.as_deref(),
                message.as_deref().unwrap_or(""),
                !no_wait,
            )?;
            let text = revert::text(&value);
            Ok(Out { value, text, code })
        }
        Cmd::Status { no_plugins } => {
            let store = center()?;
            let (mut r, wd_root, flush_to) = {
                let mut wd = WorkDir::open(store, &dir)?;
                let (mut r, flush_to) = workdir::report_status(store, &mut wd)?;
                r["mirror"] = mirror::state(store)?;
                if let Some(hook) = mainhook::status(store, &wd.root)? {
                    r["main_hook"] = hook;
                }
                (r, wd.root.clone(), flush_to)
            };
            if let Some(seq) = flush_to {
                store.durable_to(seq)?;
            }
            // Only words for people: not being able to read them fails nothing.
            let main = r["main"].as_str().map(str::to_string);
            r["main_note"] = notes::on_main(store, main.as_deref())
                .unwrap_or_else(|e| json!({"error": e.message}));
            // Requests in line too long, as they are now (`overdue.rs`).
            let limits = overdue::Limits::of(store);
            r["queue_alarms"] = json!(overdue::alarms(store, limits)?);
            // Release the workdir lock before invoking plugins so any plugin
            // inspecting this workdir cannot deadlock on it.
            r["plugins"] = if no_plugins || plugin_status::in_plugin_status() {
                json!([])
            } else {
                plugin_status::collect(store, &wd_root)?
            };
            told(r, work_text)
        }
        Cmd::New { title } => {
            let store = center()?;
            let mut wd = WorkDir::open(store, &dir)?;
            let r = workdir::new_change(store, &mut wd, title.as_deref())?;
            out(r, "好，从现在起算另一个改动")
        }
        Cmd::Close { id } => {
            let store = center()?;
            let mut wd = WorkDir::open(store, &dir).ok();
            let r = workdir::close(store, wd.as_mut(), id.as_deref())?;
            let text = format!("已关闭改动 {}", short(&r["change"]["id"]));
            out(r, text)
        }
        Cmd::Hold {
            key,
            secs,
            release,
            list,
        } => {
            let store = center()?;
            let secs = (!list && !release).then(|| secs.unwrap_or(workdir::hold::DEFAULT_SECS));
            let ask = workdir::hold::Ask {
                key: &key,
                secs,
                release,
            };
            let r = workdir::hold::hold(store, &dir, &ask)?;
            let text = workdir::hold::text(&r);
            out(r, text)
        }
        Cmd::Abandon => {
            let store = center()?;
            let mut wd = WorkDir::open(store, &dir)?;
            let r = workdir::abandon(store, &mut wd)?;
            let backup = r["backup"].as_str().unwrap_or("").to_string();
            out(
                r,
                format!(
                    "已放弃，文件回到主干现在的内容。要找回刚才的内容：git checkout {backup} -- ."
                ),
            )
        }
        Cmd::Publish { paths, describe: d } => {
            let store = center()?;
            let mut wd = WorkDir::open(store, &dir)?;
            let force = apply_describe(&mut wd, &d)?;
            let mut r = workdir::publish_only(store, &mut wd, force, &paths, &dir)?;
            r["mirror"] = mirror::state(store)?;
            told(r, work_text)
        }
        Cmd::Events {
            since,
            change,
            limit,
            wait,
            kinds,
            exclude,
        } => {
            let store = center()?;
            let ask_for = wait::EventsAsk {
                since,
                change,
                limit,
                wait,
                kinds,
                exclude,
            };
            let r = wait::events(store, &ask_for)?;
            let events = r["events"].as_array().cloned().unwrap_or_default();
            let text = events.iter().map(event_line).collect::<Vec<_>>().join("\n");
            out(r, text)
        }
        Cmd::Ls { all } => {
            let store = center()?;
            let r = ask(store, json!({"op": "changes", "all": all}))?;
            let text = lines_or(&r["changes"], change_line, "没有进行中的改动");
            out(r, text)
        }
        Cmd::Show { id } => {
            let store = center()?;
            let mut r = ask(store, json!({"op": "show", "id": id}))?;
            workdir::tell_gone(store, &mut r);
            told(r, show_text)
        }
        Cmd::Queue { cmd } => {
            // Take the shared runner-alive lock before `center()` runs `mirror::align`
            // so callers checking `runner_alive` (and tests waiting for runners to exit)
            // see this runner for its whole lifetime, not only after `center()` finishes.
            let _alive = if matches!(cmd, QueueCmd::Run)
                && let Ok(found) = Store::common_dir(&dir)
                && found.join("aigit").join("state.db").is_file()
            {
                Some(workdir::runner_lives(&found.join("aigit"))?)
            } else {
                None
            };
            let store = center()?;
            match cmd {
                QueueCmd::Ls { all } => {
                    let r = ask(store, json!({"op": "queue", "all": all}))?;
                    let text = lines_or(&r["entries"], entry_line, "队列是空的");
                    out(r, text)
                }
                QueueCmd::Run => {
                    // A runner says that it lives for as long as it does.
                    // Before it lands anything it notes that it owes the work
                    // directories main: dead before it has gone through
                    // them, it is followed by another (`kick_runner`).
                    let _alive = match _alive {
                        Some(lock) => lock,
                        None => workdir::runner_lives(&store.dir)?,
                    };
                    if queue::has_work(&store.db)? {
                        mirror::owe_spread(store)?;
                    }
                    // Landings are carried to the branch `main` when the
                    // queue has been worked through: once for all of them.
                    let after = |store: &Store| {
                        if let Err(e) = mirror::align(store, true, spread) {
                            let name = &store.main_branch;
                            eprintln!("aigit: 没能让分支 {name} 跟上主干：{}", e.message);
                        }
                    };
                    let mut r = queue::run(store, &after)?;
                    r["brought"] = json!([]);
                    // With the queue worked through and let go of, main goes
                    // to the work directories nobody is at work in.
                    if r["running"] == false {
                        let owed_token = mirror::spread_owed_token(store).ok().flatten();
                        match mirror::spread(store) {
                            Ok(dirs) => {
                                r["brought"] = json!(dirs);
                                // Only clear if spread succeeded and no newer main/owe arrived.
                                if let Err(e) = mirror::spread_paid(store, owed_token.as_deref()) {
                                    eprintln!(
                                        "aigit: 没能记下主干已经带到各个工作目录：{}",
                                        e.message
                                    );
                                }
                            }
                            Err(e) => eprintln!("aigit: 没能把主干带到各个工作目录：{}", e.message),
                        }
                    }
                    let text = if r["running"] == true {
                        "已经有一个处理程序在跑".to_string()
                    } else {
                        let dirs = r["brought"].as_array().map_or(0, Vec::len);
                        let more = match dirs {
                            0 => String::new(),
                            n => format!("，把主干并进了 {n} 个工作目录"),
                        };
                        format!("处理了 {} 个请求{more}", r["processed"])
                    };
                    out(r, text)
                }
                QueueCmd::Retry { entry } => {
                    let r = ask(store, json!({"op": "retry", "entry": entry}))?;
                    let (r, text) = queue_text::retried(r);
                    out(r, text)
                }
                QueueCmd::Cancel { entry } => {
                    let r = ask(store, json!({"op": "cancel", "entry": entry}))?;
                    let (value, text, code) = queue_text::canceled(r);
                    Ok(Out { value, text, code })
                }
                QueueCmd::Wait {
                    entry,
                    timeout,
                    settled,
                } => {
                    let (value, code) = wait::queue_wait(store, entry, timeout, settled)?;
                    let text = queue_text::waited(&value);
                    Ok(Out { value, text, code })
                }
            }
        }
        Cmd::Dirs => {
            let store = center()?;
            let r = mirror::dirs(store)?;
            told(r, dirs_text)
        }
        Cmd::Plugin { cmd } => match cmd {
            PluginCmd::Ls => {
                let store = center()?;
                let r = plugin::list(store)?;
                told(r, plugin::list_text)
            }
            PluginCmd::Run => {
                let store = center()?;
                let r = plugin::run(store)?;
                let text = if r["running"] == true {
                    "已经有一个程序在送事件".to_string()
                } else {
                    let told = r["told"].as_object().into_iter().flatten();
                    let sum: u64 = told.filter_map(|(_, n)| n.as_u64()).sum();
                    format!("交出了 {sum} 个事件")
                };
                out(r, text)
            }
            PluginCmd::Add { name, points } => {
                let common = Store::common_dir(&dir)?;
                let r = plugin::add(&common, &name, points)?;
                told(r, plugin::add_text)
            }
            PluginCmd::Remove { name, points } => {
                let common = Store::common_dir(&dir)?;
                let r = plugin::remove(&common, &name, points)?;
                told(r, plugin::remove_text)
            }
        },
        Cmd::Request { stream } => {
            if stream {
                request_cmd::stream(&center)?;
                return out(Value::Null, "");
            }
            let mut input = String::new();
            std::io::stdin().read_to_string(&mut input)?;
            let req = request_cmd::parse(&input)?;
            let store = center()?;
            out(request_cmd::answer(store, &req)?, "")
        }
        Cmd::MainHook { .. } => unreachable!("handled before nested check"),
        Cmd::External(mut args) => {
            // `aigit --json <name> …` is `aigit <name> --json …`: the plugin
            // is told, not this command (it says nothing of its own).
            if cli.json && !has_json_flag(args.iter().skip(1).map(OsString::as_os_str)) {
                args.insert(1.min(args.len()), "--json".into());
            }
            external(&dir, &args)
        }
    }
}

/// `aigit <name> …` for a name we do not know runs the plugin of that name:
/// the program `aigit-<name>`, found the way the plugins named for a point
/// are (`hook::locate`), so that one plugin is the same program wherever it
/// is called from.
fn external(dir: &Path, args: &[OsString]) -> Result<Out> {
    let name = args
        .first()
        .map(|a| a.to_string_lossy().into_owned())
        .unwrap_or_default();
    let program = format!("aigit-{name}");
    if !hook::plain(&name) {
        return err("usage", format!("不认识的命令：{name}"));
    }
    // Inside a repository, where its registration says (`hook::locate`).
    let found = match Store::common_dir(dir) {
        Ok(common) => hook::locate(&Git::new(&common), &name).map_err(|m| m.message),
        Err(_) => platform::find_program(&program).ok_or_else(|| format!("没有找到程序 {program}")),
    };
    let path = match found {
        Ok(path) => path,
        // Its own code: a caller can tell "no such plugin" from a plugin
        // that refused its arguments (`usage`).
        Err(why) => {
            let text = format!("不认识的命令：{name}（{why}）");
            let data = json!({"name": name, "program": program});
            return Err(Error::new("plugin_not_found", text).with(data));
        }
    };
    let mut cmd = platform::hook_command(&path);
    cmd.args(&args[1.min(args.len())..]).current_dir(dir);
    hook::as_command(&mut cmd);
    match cmd.status() {
        Ok(status) => Ok(Out {
            value: Value::Null,
            text: String::new(),
            code: status.code().unwrap_or(1),
        }),
        Err(e) => err("usage", format!("没能运行 {}：{e}", path.display())),
    }
}
