//! The `aigit` command. Every subcommand is a thin wrapper around the
//! kernel's request interface and the work-directory side.
#[macro_use]
mod background;
mod center;
mod cli;
mod follow;
mod mainhook;
mod mirror;
mod notes;
mod pkg;
mod plugin;
mod plugin_status;
mod queue;
mod queue_text;
mod request_cmd;
mod revert;
mod reverted_text;
mod session;
mod text;
mod version;
mod wait;
mod work_text;
mod workdir;

use aigit_core::error::{Result, err};
use aigit_core::git;
use center::Center;
use cli::{Cli, Cmd, PluginCmd, QueueCmd, has_json_flag};
use serde_json::{Value, json};
use session::{CenterSession, FinishMode, PrepareMode};
use std::ffi::OsString;
use std::io::Read;
use text::{
    change_line, dirs_text, entry_line, event_line, land_text, lines_or, short, show_text,
    work_text,
};
use workdir::WorkDir;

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

fn emit_result(
    result: Result<Out>,
    is_external: bool,
    as_json: bool,
    requesting: bool,
    status: bool,
) -> i32 {
    match result {
        Ok(o) => {
            if background::on() {
                if let Some(row) = background::summary(&o.value, &o.text) {
                    say(&row);
                }
            } else if !is_external {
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
            if background::on() {
                background::note("error", "aigit", &e.code, &e.message);
            } else if as_json {
                // A refused request says too which way of writing them
                // this center reads up to.
                let mut said = match requesting {
                    true => request_cmd::refused(&e),
                    false => e.to_json(),
                };
                if status {
                    said["record"] = workdir::Record::failed(e).report();
                    said["record_dirs"] = json!([]);
                }
                say(&said.to_string());
            } else {
                if status {
                    eprintln!("aigit: 没法核对这个目录有没有漏记：{}", e.message);
                } else {
                    eprintln!("aigit: {}", e.message);
                }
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

fn main() {
    aigit_core::platform::keep_std_handles();
    version::handle();
    let cli = cli::parse_cli(say);
    if matches!(
        cli.cmd,
        Cmd::Queue {
            cmd: QueueCmd::Run { background: true }
        } | Cmd::Plugin {
            cmd: PluginCmd::Run { background: true }
        }
    ) {
        background::enter();
    }
    if matches!(
        cli.cmd,
        Cmd::Queue {
            cmd: QueueCmd::Run { .. }
        }
    ) {
        // SAFETY: The CLI has not started workers or invoked plugins yet.
        // No thread can read the process environment concurrently here.
        unsafe { std::env::remove_var("AIGIT_AGENT") };
    }
    let requesting = matches!(cli.cmd, Cmd::Request { .. });
    let status = matches!(cli.cmd, Cmd::Status { .. });
    let record_only = matches!(
        cli.cmd,
        Cmd::Status {
            record_only: true,
            ..
        }
    );
    let streaming = matches!(cli.cmd, Cmd::Request { stream: true, .. });
    // A stream says its answers itself, a line each.
    let is_external = matches!(
        cli.cmd,
        Cmd::External(_)
            | Cmd::Request { stream: true, .. }
            | Cmd::Plugins {
                cmd: pkg::PluginsCmd::Exec { .. }
            }
    );
    let ext_json = matches!(
        &cli.cmd,
        Cmd::External(args) if has_json_flag(args.iter().skip(1).map(OsString::as_os_str))
    );
    let as_json = cli.json || requesting || ext_json;
    let finish_mode = if matches!(
        &cli.cmd,
        Cmd::Queue {
            cmd: QueueCmd::Run { .. }
        }
    ) {
        FinishMode::QueueRun
    } else if matches!(
        &cli.cmd,
        Cmd::Plugin {
            cmd: PluginCmd::Run { .. }
        }
    ) {
        FinishMode::PluginRun
    } else if matches!(cli.cmd, Cmd::MainHook) {
        FinishMode::Hook
    } else {
        FinishMode::Normal {
            writing: matches!(
                cli.cmd,
                Cmd::Connect { .. }
                    | Cmd::Sync { .. }
                    | Cmd::Merge(_)
                    | Cmd::Land { .. }
                    | Cmd::Revert { .. }
                    | Cmd::New { .. }
                    | Cmd::Close { .. }
                    | Cmd::Abandon
                    | Cmd::Publish { .. }
                    | Cmd::Queue {
                        cmd: QueueCmd::Retry { .. } | QueueCmd::Cancel { .. }
                    }
            ),
        }
    };
    let is_abandon = matches!(cli.cmd, Cmd::Abandon);
    let recovering = matches!(
        cli.cmd,
        Cmd::Sync {
            recover: Some(_),
            ..
        }
    );
    let mut session: Option<CenterSession> = None;
    let result = run(cli, &mut session);
    let skip_finish = record_only || recovering || (is_abandon && result.is_err());
    let code = emit_result(result, is_external, as_json, requesting, status);
    // A stream already runs `session.finish(...)` after every line; a refused
    // `abandon` skips `finish` so no background `queue run` ingests commits on `main` (X38).
    if !streaming
        && !skip_finish
        && let Some(mut session) = session
    {
        session.finish(finish_mode);
    }
    std::process::exit(code);
}

/// A command's answer, on its standard output. Nobody reading it (a pipe
/// closed early) stops nothing: what the command did is done, and what is
/// left to do when it ends (starting the runner) is still done.
fn say(text: &str) {
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{text}").and_then(|_| out.flush());
}

fn run(cli: Cli, session_slot: &mut Option<CenterSession>) -> Result<Out> {
    if matches!(cli.cmd, Cmd::MainHook) {
        return out(mainhook::dispatch(cli.dir.as_deref()), "");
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
    if let Cmd::Plugins { cmd } = cli.cmd {
        let res = pkg::run(cmd, &dir)?;
        return Ok(Out {
            value: res.value,
            text: res.text,
            code: res.code,
        });
    }
    if matches!(
        cli.cmd,
        Cmd::Land { .. }
            | Cmd::Revert { .. }
            | Cmd::Publish {
                agent_on_change: false,
                ..
            }
    ) {
        plugin::identify_caller(&dir);
    }
    let background = matches!(
        cli.cmd,
        Cmd::Queue {
            cmd: QueueCmd::Run { .. }
        } | Cmd::Plugin {
            cmd: PluginCmd::Run { .. }
        }
    );
    let session = session_slot.insert(CenterSession::new(dir.clone(), background));
    let markers = matches!(cli.cmd, Cmd::Merge(_));
    match cli.cmd {
        Cmd::Init { main } => {
            let (value, text) = workdir::init_command(&dir, main.as_deref(), session)?;
            out(value, text)
        }
        Cmd::Connect { path, name } => {
            let center = session.open(PrepareMode::Normal)?;
            let (value, text) = workdir::connect_command(center, &dir, path, name)?;
            out(value, text)
        }
        Cmd::Sync {
            recover: Some(code),
            ..
        } => {
            // Never align, recover or start background work before or after
            // inspecting a specific journal, including a stale confirmation.
            let center = session.open(PrepareMode::Request)?;
            let mut wd = WorkDir::open_readonly(center, &dir)?;
            let (value, text) = workdir::sync_recover(center, &mut wd, &code)?;
            out(value, text)
        }
        Cmd::Sync { describe: d, .. } | Cmd::Merge(d) => {
            let desc = workdir::Describe::parse(d.title.as_deref(), &d.labels)?;
            let center = session.open(PrepareMode::Normal)?;
            let mut wd = WorkDir::open(center, &dir)?;
            let mut r = workdir::sync(center, &mut wd, markers, &desc)?;
            let main = r["main"].as_str().map(str::to_string);
            r["mirror"] = mirror::state_at(center, main.as_deref())?;
            let blocked = !markers
                && r["pending"]
                    .as_array()
                    .is_some_and(|paths| !paths.is_empty());
            let text = work_text(&r);
            Ok(Out {
                value: r,
                text,
                code: if blocked { 1 } else { 0 },
            })
        }
        Cmd::Land {
            message,
            no_wait,
            describe: d,
        } => {
            let desc = workdir::Describe::parse(d.title.as_deref(), &d.labels)?;
            let center = session.open(PrepareMode::Normal)?;
            let mut wd = WorkDir::open(center, &dir)?;
            let mut res = workdir::land(center, &mut wd, message.as_deref(), !no_wait, &desc)?;
            drop(wd);
            if !no_wait && res.report["ok"] != false && res.report["entry"]["state"] == "landed" {
                let target = res.report["work"]["main"]
                    .as_str()
                    .or_else(|| res.report["entry"]["candidate"].as_str())
                    .map(str::to_string);
                if let Some(target) = target.as_deref() {
                    mirror::wait_aligned(center, target);
                }
            }
            if res.report["ok"] != false {
                let main = res.report["work"]["main"].as_str().map(str::to_string);
                res.report["mirror"] = mirror::state_at(center, main.as_deref())?;
            }
            let text = land_text(&res.report, res.default_title.as_deref());
            Ok(Out {
                value: res.report,
                text,
                code: res.code,
            })
        }
        Cmd::Revert {
            what,
            to,
            message,
            no_wait,
        } => {
            let center = session.open(PrepareMode::Normal)?;
            let (value, code) = revert::run(
                center,
                &dir,
                what.as_deref(),
                to.as_deref(),
                message.as_deref().unwrap_or(""),
                !no_wait,
            )?;
            let text = revert::text(&value);
            Ok(Out { value, text, code })
        }
        Cmd::Status {
            record_only,
            no_plugins,
            all_reverted,
            all,
        } => {
            if record_only {
                let center = session.open(PrepareMode::Request)?;
                return told(
                    workdir::record_status_command(center, &dir)?,
                    work_text::record_status_text,
                );
            }
            let all_reverted = all || all_reverted;
            let center = session.open(PrepareMode::Readonly)?;
            let r = workdir::status_command(center, &dir, no_plugins, all_reverted)?;
            let text = if cli.json {
                String::new()
            } else {
                let peers = workdir::peer_conflict_hints(center, &r)?;
                let unresolved_on_disk = workdir::unresolved_on_disk(center, &r);
                let hints = work_text::StatusHints {
                    peers: &peers,
                    unresolved_on_disk: unresolved_on_disk.as_deref(),
                    all_reverted,
                    all,
                };
                work_text::status_text_with_hints(&r, &hints)
            };
            out(r, text)
        }
        Cmd::New { title } => {
            let center = session.open(PrepareMode::Normal)?;
            let mut wd = WorkDir::open(center, &dir)?;
            let r = workdir::new_change(center, &mut wd, title.as_deref())?;
            out(r, "好，从现在起算另一个改动")
        }
        Cmd::Close { id } => {
            let center = session.open(PrepareMode::Normal)?;
            let mut wd = WorkDir::open(center, &dir).ok();
            let r = workdir::close(center, wd.as_mut(), id.as_deref())?;
            let text = format!("已关闭改动 {}", short(&r["change"]["id"]));
            out(r, text)
        }
        Cmd::Hold {
            key,
            secs,
            release,
            list,
        } => {
            let ask = workdir::hold::Ask {
                key: key.as_deref(),
                secs,
                release,
                list,
            };
            let r = workdir::hold::hold(&dir, &ask)?;
            let text = workdir::hold::text(&r);
            out(r, text)
        }
        Cmd::Abandon => {
            let center = session.open(PrepareMode::ForAbandon)?;
            let mut wd = WorkDir::open(center, &dir)?;
            let r = workdir::abandon(center, &mut wd)?;
            let backup = r["backup"].as_str().unwrap_or("").to_string();
            out(
                r,
                format!(
                    "已放弃，文件回到主干现在的内容。要找回刚才的内容：git checkout {backup} -- ."
                ),
            )
        }
        Cmd::Publish {
            paths,
            release_holds,
            catch_up,
            agent_on_change,
            describe: d,
        } => {
            let mut desc = workdir::Describe::parse(d.title.as_deref(), &d.labels)?;
            desc.agent_on_change = agent_on_change;
            let center = session.open(PrepareMode::Normal)?;
            let mut wd = WorkDir::open(center, &dir)?;
            let mut r = workdir::publish_only(
                center,
                &mut wd,
                &desc,
                &paths,
                &release_holds,
                catch_up,
                &dir,
            )?;
            let main = r["main"].as_str().map(str::to_string);
            r["mirror"] = mirror::state_at(center, main.as_deref())?;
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
            let center = session.open(PrepareMode::Normal)?;
            let ask_for = wait::EventsAsk {
                since,
                change,
                limit,
                wait,
                kinds,
                exclude,
            };
            let r = wait::events(center, &ask_for)?;
            let events = r["events"].as_array().cloned().unwrap_or_default();
            let text = events.iter().map(event_line).collect::<Vec<_>>().join("\n");
            out(r, text)
        }
        Cmd::Ls { all } => {
            let center = session.open(PrepareMode::Normal)?;
            let req = if all {
                json!({"op": "changes", "all": true})
            } else {
                json!({"op": "changes", "open": true})
            };
            let raw = center.ask(req)?;
            let r = workdir::cli_ls(&raw);
            let text = lines_or(&r["changes"], change_line, "没有进行中的改动");
            out(r, text)
        }
        Cmd::Show { id } => {
            let center = session.open(PrepareMode::Normal)?;
            let raw = center.ask(json!({
                "op": "changes",
                "ids": [id],
                "with": ["versions", "conflicts", "landings", "queue", "dir"],
            }))?;
            let (machine, merge_rules) = center.center_meta()?;
            let mut r = workdir::cli_show(&raw, &machine, &merge_rules)?;
            workdir::tell_gone(center, &mut r);
            told(r, show_text)
        }
        Cmd::Queue { cmd } => {
            // `queue run` takes neither of its locks here: they are tried
            // phase by phase in `queue::run`, and none is held through
            // `open(PrepareMode::Normal)`, whose alignment may call a slow
            // `followCommand`.
            let (center, initial) = session.open_with_align()?;
            match cmd {
                QueueCmd::Ls { all } => {
                    let raw = center.ask(json!({"op": "queue", "all": all}))?;
                    let mut r = workdir::cli_queue(&raw);
                    r["alarms"] = json!(queue::broken_checks(center)?);
                    let text = lines_or(&r["entries"], entry_line, "队列是空的");
                    out(r, text)
                }
                QueueCmd::Run { .. } => {
                    let (r, text) = queue::run(center, initial)?;
                    out(r, text)
                }
                QueueCmd::Retry { entry } => {
                    let r = queue::retry_entry(center, entry)?;
                    let (r, text) = queue_text::retried(r);
                    out(r, text)
                }
                QueueCmd::Cancel { entry } => {
                    let raw = center.ask(json!({"op": "cancel", "entry": entry}))?;
                    let r = workdir::cli_entry(&raw);
                    let (value, text, code) = queue_text::canceled(r);
                    Ok(Out { value, text, code })
                }
                QueueCmd::Wait {
                    entry,
                    timeout,
                    settled,
                } => {
                    let (value, code) = wait::queue_wait(center, entry, timeout, settled)?;
                    let text = queue_text::waited(&value);
                    Ok(Out { value, text, code })
                }
            }
        }
        Cmd::Dirs { status } => {
            let center = session.open(PrepareMode::Readonly)?;
            let r = workdir::dirs(center, status)?;
            told(r, dirs_text)
        }
        Cmd::Plugin { cmd } => match cmd {
            PluginCmd::Ls => {
                let center = session.open(PrepareMode::Normal)?;
                let r = plugin::list(center)?;
                told(r, plugin::list_text)
            }
            PluginCmd::Run { .. } => {
                if plugin::run_busy_before_prepare(&dir) {
                    let r = json!({"running": true, "told": {}});
                    return out(r, "已经有一个程序在送事件");
                }
                let center = session.open(PrepareMode::Normal)?;
                let r = plugin::run(center)?;
                let text = plugin::run_text(&r);
                out(r, text)
            }
            PluginCmd::Add {
                name,
                points,
                events,
            } => {
                let common = Center::common_dir(&dir)?;
                let r = plugin::add(&common, &name, points, &events)?;
                pkg::repos::remember_repo(&common);
                told(r, plugin::add_text)
            }
            PluginCmd::Remove { name, points } => {
                let common = Center::common_dir(&dir)?;
                let r = plugin::remove(&common, &name, points)?;
                told(r, plugin::remove_text)
            }
        },
        Cmd::Request {
            stream,
            after_finish,
        } => {
            if stream {
                request_cmd::stream(session, after_finish)?;
                return out(Value::Null, "");
            }
            let mut input = String::new();
            std::io::stdin().read_to_string(&mut input)?;
            let req = request_cmd::parse(&input)?;
            let center = session.open(PrepareMode::Request)?;
            out(request_cmd::answer(center, &req)?, "")
        }
        Cmd::MainHook | Cmd::Plugins { .. } => unreachable!("handled before session"),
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
