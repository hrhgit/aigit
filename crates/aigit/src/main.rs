//! The `aigit` command. Every subcommand is a thin wrapper around the
//! kernel's request interface and the work-directory side.
mod cli;
mod compat;
mod githook;
mod mirror;
mod notes;
mod plugin;
mod plugin_status;
mod queue_text;
mod request_cmd;
mod revert;
mod text;
mod version;
mod wait;
mod workdir;

use aigit_core::error::{Error, Result, err};
use aigit_core::{Store, git};
use clap::{Parser, error::ErrorKind};
use cli::{Cli, Cmd, PluginCmd, QueueCmd};
use serde_json::{Value, json};
use std::cell::{Cell, OnceCell};
use std::ffi::{OsStr, OsString};
use std::io::Read;
use text::{
    change_line, dirs_text, entry_line, event_line, land_text, lines_or, short, show_text,
    work_text,
};
use workdir::{WorkDir, ask};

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

fn has_json_flag<'a>(args: impl IntoIterator<Item = &'a OsStr>) -> bool {
    args.into_iter()
        .take_while(|a| *a != "--")
        .any(|a| a == "--json")
}

fn parse_cli() -> Cli {
    match Cli::try_parse() {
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
    }
}

fn emit_result(result: Result<Out>, is_external: bool, as_json: bool, requesting: bool) -> i32 {
    match result {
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
    }
}

fn finish_after_command(
    opened: OnceCell<Store>,
    spread: bool,
    queue_run: bool,
    handing: bool,
    is_hook: bool,
) {
    // Before the plugins are kicked: an alarm said here is theirs too.
    if !queue_run
        && !is_hook
        && let Some(store) = opened.get()
    {
        workdir::kick_runner(store, spread);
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
            if let Some(text) = githook::dropped_text(&store, &said) {
                eprintln!("{text}");
            }
        }
    }
}

fn main() {
    version::handle();
    let cli = parse_cli();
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
    let code = emit_result(result, is_external, as_json, requesting);
    finish_after_command(opened, spread.get(), queue_run, handing, is_hook);
    std::process::exit(code);
}

/// A command's answer, on its standard output. Nobody reading it (a pipe
/// closed early) stops nothing: what the command did is done, and what is
/// left to do when it ends (starting the runner) is still done.
fn say(text: &str) {
    use std::io::Write;
    let _ = writeln!(std::io::stdout().lock(), "{text}");
}

fn run(cli: Cli, spread: &Cell<bool>, opened: &OnceCell<Store>) -> Result<Out> {
    if let Cmd::MainHook { moved } = cli.cmd {
        return out(githook::dispatch(cli.dir.as_deref(), moved), "");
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
    // since the last one (`mirror/align.rs`). If that cannot be done, the command
    // works with main as it is: nothing it does depends on the branch.
    // Done once a process: a stream of requests (`request --stream`) asks
    // for the center before each line.
    let center_aligned = std::cell::RefCell::new(mirror::AlignResult::default());
    let center = || -> Result<&Store> {
        if let Some(store) = opened.get() {
            return Ok(store);
        }
        let _ = opened.set(Store::discover(&dir)?);
        let store = opened.get().expect("opened the center");
        // Whoever was named since the last command is told of events from
        // here on: of what this command does first too.
        if let Err(e) = plugin::notice(store) {
            eprintln!("aigit: 没能看有哪些程序要告诉事件：{}", e.message);
        }
        match mirror::align(store, false, spread) {
            Ok(res) => *center_aligned.borrow_mut() = res,
            Err(e) => {
                let name = &store.main_branch;
                eprintln!("aigit: 没能对齐分支 {name} 和主干：{}", e.message);
            }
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
            let (value, text) = workdir::init_command(&dir, main.as_deref(), spread, opened)?;
            out(value, text)
        }
        Cmd::Connect { path, name } => {
            let store = center()?;
            let (value, text) = workdir::connect_command(store, &dir, path, name)?;
            out(value, text)
        }
        Cmd::Sync(d) | Cmd::Merge(d) => {
            let desc = workdir::Describe::parse(d.title.as_deref(), &d.labels)?;
            let store = center()?;
            let mut wd = WorkDir::open(store, &dir)?;
            let mut r = workdir::sync(store, &mut wd, markers, &desc)?;
            let main = r["main"].as_str().map(str::to_string);
            r["mirror"] = mirror::state_at(store, main.as_deref())?;
            told(r, work_text)
        }
        Cmd::Land {
            message,
            no_wait,
            describe: d,
        } => {
            wait::guard_in_hook("land", no_wait)?;
            let desc = workdir::Describe::parse(d.title.as_deref(), &d.labels)?;
            let store = center()?;
            let mut wd = WorkDir::open(store, &dir)?;
            let (mut value, code) = workdir::land(
                store,
                &mut wd,
                message.as_deref().unwrap_or(""),
                !no_wait,
                &desc,
            )?;
            if value["ok"] != false {
                value["mirror"] = mirror::state(store)?;
            }
            let text = land_text(&value);
            Ok(Out { value, text, code })
        }
        Cmd::Revert {
            what,
            to,
            message,
            no_wait,
        } => {
            wait::guard_in_hook("revert", no_wait)?;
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
            let r = workdir::status_command(store, &dir, no_plugins)?;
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
            let desc = workdir::Describe::parse(d.title.as_deref(), &d.labels)?;
            let store = center()?;
            let mut wd = WorkDir::open(store, &dir)?;
            let mut r = workdir::publish_only(store, &mut wd, &desc, &paths, &dir)?;
            let main = r["main"].as_str().map(str::to_string);
            r["mirror"] = mirror::state_at(store, main.as_deref())?;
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
            if matches!(cmd, QueueCmd::Wait { .. }) {
                wait::guard_in_hook("queue wait", false)?;
            }
            // Take the shared runner-alive lock before `center()` runs `mirror::align`
            // so callers checking `runner_alive` (and tests waiting for runners to exit)
            // see this runner for its whole lifetime, not only after `center()` finishes.
            let alive = if matches!(cmd, QueueCmd::Run)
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
                    // Landings are carried to the branch `main` when the
                    // queue has been worked through: once for all of them.
                    let initial = std::mem::take(&mut *center_aligned.borrow_mut());
                    let after = |store: &Store| -> mirror::AlignResult {
                        match mirror::align(store, true, spread) {
                            Ok(res) => res,
                            Err(e) => {
                                let name = &store.main_branch;
                                eprintln!("aigit: 没能让分支 {name} 跟上主干：{}", e.message);
                                mirror::AlignResult::default()
                            }
                        }
                    };
                    let (r, text) = workdir::run_queue(store, alive, initial, &after)?;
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
        Cmd::Dirs { status } => {
            let store = center()?;
            let r = workdir::dirs(store, status)?;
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
                request_cmd::stream(&center, spread)?;
                return out(Value::Null, "");
            }
            let mut input = String::new();
            std::io::stdin().read_to_string(&mut input)?;
            let req = request_cmd::parse(&input)?;
            let store = center()?;
            out(request_cmd::answer(store, &req, spread)?, "")
        }
        Cmd::MainHook { .. } => unreachable!("handled before nested check"),
        Cmd::External(mut args) => {
            // `aigit --json <name> …` is `aigit <name> --json …`: the plugin
            // is told, not this command (it says nothing of its own).
            if cli.json && !has_json_flag(args.iter().skip(1).map(OsString::as_os_str)) {
                args.insert(1.min(args.len()), "--json".into());
            }
            let code = plugin::run_external(&dir, cli.dir.is_some(), &args)?;
            Ok(Out {
                value: Value::Null,
                text: String::new(),
                code,
            })
        }
    }
}
