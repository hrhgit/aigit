//! The `aigit` command. Every subcommand is a thin wrapper around the
//! kernel's request interface and the work-directory side.
mod mirror;
mod notes;
mod plugin;
mod workdir;

use aigit_core::error::{Error, Result, err};
use aigit_core::store::MAIN;
use aigit_core::{Git, Store, git, hook, platform, queue, request};
use clap::{Args, Parser, Subcommand};
use serde_json::{Value, json};
use std::cell::{Cell, OnceCell};
use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use workdir::{Outcome, WorkDir, ask};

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
    /// 看这个目录和它的改动现在怎么样
    Status,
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
    /// 插件：落地前要问的程序、有事件时要告诉的程序
    Plugin {
        #[command(subcommand)]
        cmd: PluginCmd,
    },
    /// 从标准输入读一个 JSON 请求，输出 JSON 回答
    Request,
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
}

#[derive(Subcommand)]
enum PluginCmd {
    /// 列出登记的程序和各自的情况
    Ls,
    /// 把还没送出的事件交给登记的程序（平时由留下事件的命令自动拉起）
    Run,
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

fn main() {
    let cli = Cli::parse();
    let requesting = matches!(cli.cmd, Cmd::Request);
    let as_json = cli.json || requesting;
    let queue_run = matches!(&cli.cmd, Cmd::Queue { cmd: QueueCmd::Run });
    // The command that hands events over does not start another of itself.
    let handing = matches!(
        cli.cmd,
        Cmd::Plugin {
            cmd: PluginCmd::Run
        }
    );
    let common = OnceCell::new();
    let spread = Cell::new(false);
    let opened = OnceCell::new();
    let result = run(cli, &common, &spread, &opened);
    let code = match result {
        Ok(o) => {
            if as_json {
                let mut value = o.value;
                if let Some(map) = value.as_object_mut() {
                    map.insert("ok".to_string(), json!(true));
                }
                say(&value.to_string());
            } else if !o.text.trim().is_empty() {
                say(o.text.trim_end());
            }
            o.code
        }
        Err(e) => {
            if as_json {
                let mut said = e.to_json();
                // A refused request says too which way of writing them
                // this center reads up to.
                if requesting {
                    said["protocol"] = json!(request::PROTOCOL);
                }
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
    // Whatever this command left behind for the plugins that are told of
    // events is handed to them by a program of its own. Nobody waits for it.
    if !handing {
        plugin::kick();
    }
    if !queue_run && let Some(common) = common.get() {
        workdir::kick_runner(common, opened.get(), spread.get());
    }
    if let Some(store) = opened.into_inner() {
        for error in store.take_refresh_errors() {
            eprintln!("aigit: 没能重算冲突：{}", error.message);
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

fn describe(wd: &mut WorkDir, d: &Describe) -> Result<bool> {
    if let Some(title) = &d.title {
        wd.state.title = Some(workdir::clean(title));
    }
    for label in &d.labels {
        // Kept as written. It becomes one line of a commit message, so it has to be one line.
        let pair = label.split_once('=').map(|(k, v)| (k.trim(), v.trim()));
        let Some((k, v)) = pair.filter(|(k, _)| !k.is_empty() && !label.contains(['\n', '\r']))
        else {
            let shown = label.escape_debug();
            return err("usage", format!("标签要写成一行 键=值，键不能空：{shown}"));
        };
        wd.state.labels.insert(k.to_string(), v.to_string());
    }
    let changed = d.title.is_some() || !d.labels.is_empty();
    if changed {
        wd.save()?;
    }
    Ok(changed)
}

fn run(
    cli: Cli,
    common: &OnceCell<PathBuf>,
    spread: &Cell<bool>,
    opened: &OnceCell<Store>,
) -> Result<Out> {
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
        let _ = common.set(store.git.common.clone());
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
            let _ = common.set(found);
            mirror::align(store, false, spread)?;
            let data = store.dir.to_string_lossy().into_owned();
            let branch = &store.main_branch;
            let text = format!("aigit 中心在 {data}：主干是 aigit/main，和分支 {branch} 保持对齐");
            // `main` is the branch, as it always was; `ref` is where main is kept.
            out(json!({"main": branch, "ref": MAIN, "dir": data}), text)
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
            store
                .git
                .at(&dir)
                .run(&["worktree", "add", "-q", "-b", &branch, &target, &main])?;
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
            let force = describe(&mut wd, &d)?;
            let mut r = workdir::sync(store, &mut wd, markers, force)?;
            r["mirror"] = mirror::state(store)?;
            let text = work_text(&r);
            out(r, text)
        }
        Cmd::Land {
            message,
            no_wait,
            describe: d,
        } => {
            if !no_wait && std::env::var_os(queue::IN_HOOK).is_some() {
                let text = format!(
                    "这条 aigit land 是从 pre-land hook 里运行的。它要等队列处理它的请求，而处理队列的程序正在等这个 hook 跑完，等不到。在 hook 里用 aigit land --no-wait：请求排在后面，hook 结束之后处理。放到后台、hook 结束后才运行的程序，去掉环境变量 {}",
                    queue::IN_HOOK
                );
                return err("nested", text);
            }
            let store = center()?;
            let mut wd = WorkDir::open(store, &dir)?;
            let force = describe(&mut wd, &d)?;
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
        Cmd::Status => {
            let store = center()?;
            let mut wd = WorkDir::open(store, &dir)?;
            let mut r = workdir::report(store, &mut wd, Outcome::default(), false)?;
            r["mirror"] = mirror::state(store)?;
            // Only words for people: not being able to read them fails nothing.
            let main = r["main"].as_str().map(str::to_string);
            r["main_note"] = notes::on_main(store, main.as_deref())
                .unwrap_or_else(|e| json!({"error": e.message}));
            let text = work_text(&r);
            out(r, text)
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
            let force = describe(&mut wd, &d)?;
            let mut r = workdir::publish_only(store, &mut wd, force, &paths, &dir)?;
            r["mirror"] = mirror::state(store)?;
            let text = work_text(&r);
            out(r, text)
        }
        Cmd::Events {
            since,
            change,
            limit,
            wait,
        } => {
            let store = center()?;
            let until = Instant::now() + Duration::from_secs(wait.unwrap_or(0));
            loop {
                let r = ask(
                    store,
                    json!({"op": "events", "since": since, "change": change, "limit": limit}),
                )?;
                let events = r["events"].as_array().cloned().unwrap_or_default();
                if !events.is_empty() || Instant::now() >= until {
                    let text = events.iter().map(event_line).collect::<Vec<_>>().join("\n");
                    return out(r, text);
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        Cmd::Ls { all } => {
            let store = center()?;
            store.reconcile()?;
            let r = ask(store, json!({"op": "changes", "all": all}))?;
            let lines: Vec<String> = r["changes"]
                .as_array()
                .into_iter()
                .flatten()
                .map(change_line)
                .collect();
            let text = if lines.is_empty() {
                "没有进行中的改动".to_string()
            } else {
                lines.join("\n")
            };
            out(r, text)
        }
        Cmd::Show { id } => {
            let store = center()?;
            store.reconcile()?;
            let r = ask(store, json!({"op": "show", "id": id}))?;
            let text = show_text(&r);
            out(r, text)
        }
        Cmd::Queue { cmd } => {
            let store = center()?;
            match cmd {
                QueueCmd::Ls { all } => {
                    let r = ask(store, json!({"op": "queue", "all": all}))?;
                    let lines: Vec<String> = r["entries"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(entry_line)
                        .collect();
                    let text = if lines.is_empty() {
                        "队列是空的".to_string()
                    } else {
                        lines.join("\n")
                    };
                    out(r, text)
                }
                QueueCmd::Run => {
                    // A runner says that it lives for as long as it does.
                    // Before it lands anything it notes that it owes the work
                    // directories main: dead before it has gone through
                    // them, it is followed by another (`kick_runner`).
                    let _alive = workdir::runner_lives(&store.dir)?;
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
                    // With the queue worked through and let go of, main goes
                    // to the work directories nobody is at work in.
                    if r["running"] == false {
                        match mirror::spread(store) {
                            Ok(dirs) => r["brought"] = json!(dirs),
                            Err(e) => eprintln!("aigit: 没能把主干带到各个工作目录：{}", e.message),
                        }
                        // Tried: what is left out follows the next time.
                        if let Err(e) = mirror::spread_paid(store) {
                            eprintln!("aigit: 没能记下主干已经带到各个工作目录：{}", e.message);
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
                    let text = entry_line(&r);
                    out(r, text)
                }
                QueueCmd::Cancel { entry } => {
                    let value = ask(store, json!({"op": "cancel", "entry": entry}))?;
                    let (text, code) = match s(&value["state"]) {
                        "canceled" => (entry_line(&value), 0),
                        "landing" => (format!("第 {entry} 号已经开始落地，取消不了"), 1),
                        _ => (format!("没有取消。{}", entry_line(&value)), 1),
                    };
                    Ok(Out { value, text, code })
                }
            }
        }
        Cmd::Dirs => {
            let store = center()?;
            let r = mirror::dirs(store)?;
            let text = dirs_text(&r);
            out(r, text)
        }
        Cmd::Plugin { cmd } => {
            let store = center()?;
            match cmd {
                PluginCmd::Ls => {
                    let r = plugin::list(store)?;
                    let text = plugin::list_text(&r);
                    out(r, text)
                }
                PluginCmd::Run => {
                    let r = plugin::run(store)?;
                    let text = if r["running"] == true {
                        "已经有一个程序在送事件".to_string()
                    } else {
                        let told = r["told"].as_object();
                        let sum: u64 = told
                            .into_iter()
                            .flatten()
                            .filter_map(|(_, n)| n.as_u64())
                            .sum();
                        format!("交出了 {sum} 个事件")
                    };
                    out(r, text)
                }
            }
        }
        Cmd::Request => {
            // Read and checked first: a request refused for how it is
            // written has done nothing, not even what every command does
            // first (`center`).
            let mut input = String::new();
            std::io::stdin().read_to_string(&mut input)?;
            let req: Value = serde_json::from_str(&input)
                .map_err(|e| Error::new("usage", format!("请求不是合法的 JSON：{e}")))?;
            request::check(&req)?;
            let store = center()?;
            let mut r = request::handle(store, &req)?;
            // Whoever sends requests from outside learns from any answer which
            // way of writing them this center reads up to.
            if let Some(answer) = r.as_object_mut() {
                answer.insert("protocol".into(), json!(request::PROTOCOL));
            }
            out(r, "")
        }
        Cmd::External(args) => {
            if std::env::var_os("AIGIT_NO_RUNNER").is_none()
                && let Ok(found) = Store::common_dir(&dir)
            {
                let _ = common.set(found);
            }
            external(&dir, &args)
        }
    }
}

/// `aigit <name> …` for a name we do not know runs the plugin of that name:
/// the program `aigit-<name>`, found the way the plugins named for a point
/// are (`hook.rs`), so that one plugin is the same program wherever it is
/// called from.
fn external(dir: &Path, args: &[OsString]) -> Result<Out> {
    let name = args
        .first()
        .map(|a| a.to_string_lossy().into_owned())
        .unwrap_or_default();
    let program = format!("aigit-{name}");
    let found = hook::plain(&name).then(|| platform::find_program(&program));
    let Some(path) = found.flatten() else {
        let text = format!("不认识的命令：{name}（也没有找到程序 {program}）");
        return err("usage", text);
    };
    let mut cmd = platform::hook_command(&path);
    cmd.args(&args[1.min(args.len())..]).current_dir(dir);
    if let Ok(exe) = std::env::current_exe() {
        cmd.env("AIGIT_EXE", exe);
    }
    match cmd.status() {
        Ok(status) => std::process::exit(status.code().unwrap_or(1)),
        Err(e) => err("usage", format!("没能运行 {}：{e}", path.display())),
    }
}

fn dirs_text(listed: &Value) -> String {
    let rows = listed["dirs"].as_array().into_iter().flatten();
    let lines: Vec<String> = rows
        .map(|row| {
            let doing = match row["change"].as_str() {
                Some(_) => format!("改动 {} {}", short(&row["change"]), s(&row["title"])),
                None => "没有进行中的改动".to_string(),
            };
            format!(
                "{}  {}  {}",
                s(&row["dir"]),
                s(&row["branch"]),
                doing.trim_end()
            )
        })
        .collect();
    if lines.is_empty() {
        return "没有用着 aigit 的工作目录".to_string();
    }
    lines.join("\n")
}

fn short(v: &Value) -> String {
    v.as_str().unwrap_or("").chars().take(8).collect()
}

fn s(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}

fn paths(v: &Value) -> String {
    v.as_array()
        .into_iter()
        .flatten()
        .map(s)
        .collect::<Vec<_>>()
        .join("、")
}

fn conflict_line(c: &Value) -> String {
    if c["with"].is_null() {
        format!("和主干冲突：{}", paths(&c["paths"]))
    } else {
        format!(
            "和改动 {} “{}”（{}）冲突：{}",
            short(&c["with"]),
            s(&c["title"]),
            s(&c["name"]),
            paths(&c["paths"])
        )
    }
}

fn entry_state(state: &str) -> &str {
    match state {
        "queued" => "排队中",
        "asking" => "在问 hook",
        "landing" => "正在落地",
        "waiting" => "hook 说还要等",
        "landed" => "已落地",
        "rejected" => "被退回",
        "canceled" => "已取消",
        "noop" => "内容已在主干里",
        other => other,
    }
}

fn entry_line(e: &Value) -> String {
    let mut line = format!(
        "第 {} 号  改动 {}  版本 {}  {}",
        e["entry"],
        short(&e["change"]),
        short(&e["version"]),
        entry_state(s(&e["state"]))
    );
    let why = s(&e["detail"]["message"]);
    if !why.is_empty() {
        line.push_str(&format!("：{why}"));
    }
    line
}

fn change_line(c: &Value) -> String {
    let mut line = format!(
        "{}  {} 版  {}  {}",
        short(&c["id"]),
        c["versions"],
        s(&c["name"]),
        s(&c["title"])
    );
    if c["state"] != "open" {
        line.push_str("  [已关闭]");
    }
    if c["conflicts"].as_i64().unwrap_or(0) > 0 {
        line.push_str(&format!("  [有 {} 处冲突]", c["conflicts"]));
    }
    line
}

fn event_line(e: &Value) -> String {
    let d = &e["data"];
    let what = match s(&e["kind"]) {
        "opened" => format!("新改动 “{}”（{}）", s(&d["title"]), s(&d["name"])),
        "version" => format!("第 {} 版 {}", d["seq"], short(&d["version"])),
        "conflict_found" if d["with"].is_null() => format!("和主干冲突：{}", paths(&d["paths"])),
        "conflict_found" => format!("和改动 {} 冲突：{}", short(&d["with"]), paths(&d["paths"])),
        "conflict_cleared" if d["with"].is_null() => "和主干的冲突没有了".to_string(),
        "conflict_cleared" => format!("和改动 {} 的冲突没有了", short(&d["with"])),
        "enqueued" if !d["reverts"].is_null() => {
            format!(
                "请求撤回落地 {}（第 {} 号）",
                short(&d["reverts"]),
                d["entry"]
            )
        }
        "enqueued" => format!(
            "请求落地版本 {}（第 {} 号）",
            short(&d["version"]),
            d["entry"]
        ),
        "candidate" => format!("第 {} 号生成了候选 {}", d["entry"], short(&d["candidate"])),
        "landed" => format!(
            "版本 {} 已落地，主干是 {}",
            short(&d["version"]),
            short(&d["main"])
        ),
        "reverted" => format!(
            "落地 {} 已撤回，主干是 {}{}",
            short(&d["landing"]),
            short(&d["main"]),
            if d["reopened"] == true {
                "；改动重新打开"
            } else {
                ""
            }
        ),
        "rejected" => format!("第 {} 号：{}", d["entry"], workdir::rejection(d)),
        "waiting" => format!("第 {} 号：hook 说还要等。{}", d["entry"], s(&d["message"])),
        "noop" => format!("第 {} 号：内容已经在主干里", d["entry"]),
        "canceled" => format!("第 {} 号已取消", d["entry"]),
        "closed" => format!("改动已关闭（{}）", s(&d["reason"])),
        "main_advanced" if d["rewritten"] == true => {
            format!("主干被改写，现在在 {}", short(&d["to"]))
        }
        "main_advanced" => format!("主干前进到 {}", short(&d["to"])),
        "branch_apart" if d["kind"] == "unrelated" => {
            format!("分支 {} 和主干没有共同的历史，没有并入主干", s(&d["name"]))
        }
        "branch_apart" => format!(
            "分支 {} 上的新提交和主干冲突，没有并入主干：{}",
            s(&d["name"]),
            paths(&d["paths"])
        ),
        other => other.to_string(),
    };
    let change = short(&e["change"]);
    if change.is_empty() {
        format!("[{}] {what}", e["seq"])
    } else {
        format!("[{}] {change} {what}", e["seq"])
    }
}

/// What stands between the branch `main` and main, when something does.
fn mirror_line(m: &Value) -> Option<String> {
    let name = s(&m["branch"]);
    match s(&m["state"]) {
        "conflict" => Some(format!(
            "分支 {name} 上的新提交和主干有冲突，没有并入主干：{}。在检出 {name} 的目录里运行 git merge aigit/main，解决后提交，两边就对齐了。",
            paths(&m["paths"])
        )),
        "bad_ref" => Some(format!("分支 {name} 没有和主干对齐：{}", s(&m["why"]))),
        "unrelated" => Some(format!(
            "分支 {name} 和主干没有共同的历史，aigit 不会让它们对齐。"
        )),
        "behind" if !s(&m["why"]).is_empty() => {
            Some(format!("分支 {name} 还没跟上主干：{}", s(&m["why"])))
        }
        "apart" if !s(&m["why"]).is_empty() => {
            Some(format!("分支 {name} 和主干不在一条线上：{}", s(&m["why"])))
        }
        _ => None,
    }
}

fn work_text(r: &Value) -> String {
    let mut lines = vec![];
    let st = &r["status"];
    if st.is_null() {
        lines.push("这个目录没有进行中的改动。".to_string());
    } else {
        let c = &st["change"];
        lines.push(format!(
            "改动 {} “{}”，共 {} 版",
            short(&c["id"]),
            s(&c["title"]),
            st["versions"]
        ));
    }
    if r["published"].is_string() {
        lines.push(format!("已记下新版本 {}。", short(&r["published"])));
    }
    if r["merged"] == true {
        lines.push("已把新内容并进文件。".to_string());
    }
    if r["caught_up_from"].is_string() {
        lines.push(format!(
            "这里没有命令在用的时候，主干的新内容已经自动并进了这个目录（之前基于 {}）。",
            short(&r["caught_up_from"])
        ));
    }
    let pending = paths(&r["pending"]);
    let unresolved = paths(&r["unresolved"]);
    if !unresolved.is_empty() {
        lines.push(format!(
            "这些文件里有冲突标记要解，解完运行 aigit sync：{unresolved}"
        ));
    } else if !pending.is_empty() {
        lines.push(format!("有新内容和这里的修改冲突，没有并入：{pending}"));
        lines.push("运行 aigit merge 把冲突写进文件来解。".to_string());
    } else if r["behind"] == true {
        lines.push("主干有新内容还没并入，运行 aigit sync。".to_string());
    }
    lines.extend(mirror_line(&r["mirror"]));
    let note = &r["main_note"];
    if let Some(text) = note["text"].as_str() {
        let at = match note["behind"].as_u64() {
            Some(0) => format!("主干 {} 上", short(&note["commit"])),
            _ => format!(
                "主干往回第 {} 个提交 {} 上",
                note["behind"],
                short(&note["commit"])
            ),
        };
        lines.push(format!("{at}有说明：{}", text.lines().next().unwrap_or("")));
    } else if let Some(e) = note["error"].as_str() {
        lines.push(format!("没能读主干上的说明：{e}"));
    }
    for c in st["conflicts"].as_array().into_iter().flatten() {
        lines.push(conflict_line(c));
    }
    let q = &st["queue"];
    if matches!(s(&q["state"]), "queued" | "asking" | "landing" | "waiting") {
        lines.push(format!("落地请求：{}", entry_line(q)));
    }
    match s(&r["closed"]) {
        "landed" => lines.push("这个改动已全部落地，已关闭。".to_string()),
        "empty" => lines.push("这个目录已经和主干一样，改动已关闭。".to_string()),
        _ => {}
    }
    let news: Vec<String> = r["events"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| {
            !matches!(
                s(&e["kind"]),
                "opened"
                    | "version"
                    | "enqueued"
                    | "candidate"
                    | "closed"
                    | "canceled"
                    | "branch_apart" // said above for as long as it stands
            )
        })
        .map(event_line)
        .collect();
    if !news.is_empty() {
        lines.push("新消息：".to_string());
        lines.extend(news.into_iter().map(|l| format!("  {l}")));
    }
    lines.join("\n")
}

fn land_text(v: &Value) -> String {
    let e = &v["entry"];
    match s(&e["state"]) {
        "landed" if v["work"].is_null() => format!(
            "已落地。但这个目录还没跟上主干：{}\n处理后运行 aigit sync",
            s(&v["work_error"]["message"])
        ),
        "landed" => {
            let mut text = format!(
                "已落地，主干现在是 {}。\n{}",
                short(&v["work"]["main"]),
                work_text(&v["work"])
            );
            if let Some(line) = mirror_line(&v["mirror"]) {
                text.push('\n');
                text.push_str(&line);
            }
            text
        }
        "noop" => "这些内容已经在主干里，没有新的要落地。".to_string(),
        "waiting" => format!(
            "hook 说还要等：{}\n等的事办完后运行 aigit queue retry {}",
            s(&e["detail"]["message"]),
            e["entry"]
        ),
        _ => format!("已排队，第 {} 号。", e["entry"]),
    }
}

fn show_text(r: &Value) -> String {
    let c = &r["change"];
    let mut lines = vec![format!(
        "改动 {}  “{}”  {}  {}",
        s(&c["id"]),
        s(&c["title"]),
        s(&c["name"]),
        if c["state"] == "open" {
            "进行中"
        } else {
            "已关闭"
        }
    )];
    for v in r["all_versions"].as_array().into_iter().flatten() {
        let landed = r["landed"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|l| l["version"] == v["commit"]);
        lines.push(format!(
            "  第 {} 版  {}  基线 {}  {}{}",
            v["seq"],
            s(&v["commit"]),
            short(&v["base"]),
            s(&v["name"]),
            if landed { "  [已落地]" } else { "" }
        ));
    }
    for conflict in r["conflicts"].as_array().into_iter().flatten() {
        lines.push(conflict_line(conflict));
    }
    lines.join("\n")
}
