//! The `aigit` command. Every subcommand is a thin wrapper around the
//! kernel's request interface and the work-directory side.
mod center;
mod cli;
mod mainhook;
mod mirror;
mod notes;
mod plugin;
mod plugin_status;
mod queue_text;
mod request_cmd;
mod revert;
mod reverted_text;
mod text;
// Transitional format 1/2 -> 3 upgrade module (removed once `/srv/aigit` is on
// format 3 + one stable release).
mod upgrade;
mod version;
mod wait;
mod work_text;
mod workdir;

use aigit_core::error::{Error, Result, err};
use aigit_core::git;
use center::{Center, CenterSession, FinishOpts};
use clap::{Parser, error::ErrorKind};
use cli::{Cli, Cmd, PluginCmd, QueueCmd};
use serde_json::{Value, json};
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
            let raw: Vec<OsString> = std::env::args_os().skip(1).collect();
            if e.kind() == ErrorKind::DisplayHelp {
                cli::maybe_exit_top_level_help(&raw);
                e.exit();
            }
            if e.kind() == ErrorKind::DisplayVersion {
                e.exit();
            }
            if has_json_flag(raw.iter().map(OsString::as_os_str)) {
                say(&Error::new("usage", e.to_string().trim_end())
                    .to_json()
                    .to_string());
                std::process::exit(1);
            }
            if e.kind() == ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand {
                cli::maybe_exit_top_level_help(&raw);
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

fn main() {
    version::handle();
    let cli = parse_cli();
    let requesting = matches!(cli.cmd, Cmd::Request { .. });
    let streaming = matches!(cli.cmd, Cmd::Request { stream: true });
    // A stream says its answers itself, a line each.
    let is_external = matches!(cli.cmd, Cmd::External(_) | Cmd::Request { stream: true });
    let ext_json = matches!(
        &cli.cmd,
        Cmd::External(args) if has_json_flag(args.iter().skip(1).map(OsString::as_os_str))
    );
    let as_json = cli.json || requesting || ext_json;
    let finish_opts = FinishOpts {
        queue_run: matches!(&cli.cmd, Cmd::Queue { cmd: QueueCmd::Run }),
        handing_events: matches!(
            cli.cmd,
            Cmd::Plugin {
                cmd: PluginCmd::Run
            }
        ),
        is_hook: matches!(cli.cmd, Cmd::MainHook),
        writing: matches!(
            cli.cmd,
            Cmd::Connect { .. }
                | Cmd::Sync(_)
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
    };
    let is_abandon = matches!(cli.cmd, Cmd::Abandon);
    let mut session: Option<CenterSession> = None;
    let result = run(cli, &mut session);
    let skip_finish = is_abandon && result.is_err();
    let code = emit_result(result, is_external, as_json, requesting);
    // A stream already runs `session.finish(...)` after every line; a refused
    // `abandon` skips `finish` so no background `queue run` ingests commits on `main` (X38).
    if !streaming
        && !skip_finish
        && let Some(mut session) = session
    {
        session.finish(finish_opts);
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

enum BgLock {
    Taken(aigit_core::platform::LockGuard),
    Busy,
    NoCenter,
}

/// Take a background worker's exclusive lock (`runner.lock` or `event.lock`)
/// BEFORE `session.prepare()` runs `mirror::align` / `close_gone`, so a second
/// worker returns immediately without doing prepare work.
fn try_bg_lock(dir: &std::path::Path, lock_name: &str, unexport: bool) -> Result<BgLock> {
    let Ok(common) = Center::common_dir(dir) else {
        return Ok(BgLock::NoCenter);
    };
    if !center::is_initialized(&common) {
        return Ok(BgLock::NoCenter);
    }
    let data = common.join("aigit");
    match aigit_core::platform::LockGuard::try_take(&data.join(lock_name))? {
        Some(mut lock) => {
            if unexport {
                lock.unexport();
            }
            Ok(BgLock::Taken(lock))
        }
        None => Ok(BgLock::Busy),
    }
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
    let background = matches!(
        cli.cmd,
        Cmd::Queue { cmd: QueueCmd::Run }
            | Cmd::Plugin {
                cmd: PluginCmd::Run
            }
    );
    let session = session_slot.insert(CenterSession::new(dir.clone(), background));
    let markers = matches!(cli.cmd, Cmd::Merge(_));
    match cli.cmd {
        Cmd::Init {
            main,
            upgrade,
            dry_run,
        } => {
            // Transitional format 1/2 -> 3 upgrade entry (removed together with `upgrade/`
            // once `/srv/aigit` is on format 3 + one stable release).
            let (value, text) = if upgrade {
                upgrade::run(&dir, main.as_deref(), dry_run, session)?
            } else {
                workdir::init_command(&dir, main.as_deref(), session)?
            };
            out(value, text)
        }
        Cmd::Connect { path, name } => {
            let center = session.prepare()?;
            let (value, text) = workdir::connect_command(center, &dir, path, name)?;
            out(value, text)
        }
        Cmd::Sync(d) | Cmd::Merge(d) => {
            let desc = workdir::Describe::parse(d.title.as_deref(), &d.labels)?;
            let center = session.prepare()?;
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
            let center = session.prepare()?;
            let mut wd = WorkDir::open(center, &dir)?;
            let (mut value, code) =
                workdir::land(center, &mut wd, message.as_deref(), !no_wait, &desc)?;
            drop(wd);
            if !no_wait && value["ok"] != false && value["entry"]["state"] == "landed" {
                let target = value["work"]["main"]
                    .as_str()
                    .or_else(|| value["entry"]["candidate"].as_str())
                    .map(str::to_string);
                if let Some(target) = target.as_deref() {
                    mirror::wait_aligned(center, target);
                }
            }
            if value["ok"] != false {
                let main = value["work"]["main"].as_str().map(str::to_string);
                value["mirror"] = mirror::state_at(center, main.as_deref())?;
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
            let center = session.prepare()?;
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
            no_plugins,
            all_reverted,
        } => {
            let center = session.prepare_readonly()?;
            let r = workdir::status_command(center, &dir, no_plugins, all_reverted)?;
            let text = if cli.json {
                String::new()
            } else {
                let peers = workdir::peer_conflict_hints(center, &r)?;
                let uncommitted = workdir::uncommitted_hint(center, &r);
                work_text::status_text_with_hints(&r, &peers, uncommitted)
            };
            out(r, text)
        }
        Cmd::New { title } => {
            let center = session.prepare()?;
            let mut wd = WorkDir::open(center, &dir)?;
            let r = workdir::new_change(center, &mut wd, title.as_deref())?;
            out(r, "好，从现在起算另一个改动")
        }
        Cmd::Close { id } => {
            let center = session.prepare()?;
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
            let center = session.prepare_for_abandon()?;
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
            describe: d,
        } => {
            let desc = workdir::Describe::parse(d.title.as_deref(), &d.labels)?;
            let center = session.prepare()?;
            let mut wd = WorkDir::open(center, &dir)?;
            if catch_up {
                for key in &release_holds {
                    aigit_core::names::check_plain("占位键", key)?;
                }
                for key in &release_holds {
                    workdir::hold::release_locked(&wd.gitdir, key)?;
                }
                workdir::catch_up::before_publish(center, &mut wd)?;
            }
            let mut r = workdir::publish_only(
                center,
                &mut wd,
                &desc,
                &paths,
                if catch_up { &[] } else { &release_holds },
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
            let center = session.prepare()?;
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
            let center = session.prepare()?;
            let req = if all {
                json!({"op": "changes", "all": true})
            } else {
                json!({"op": "changes", "open": true})
            };
            let raw = ask(center, req)?;
            let r = workdir::cli_ls(&raw);
            let text = lines_or(&r["changes"], change_line, "没有进行中的改动");
            out(r, text)
        }
        Cmd::Show { id } => {
            let center = session.prepare()?;
            let raw = ask(
                center,
                json!({
                    "op": "changes",
                    "ids": [id],
                    "with": ["versions", "conflicts", "landings", "queue", "dir"],
                }),
            )?;
            let (machine, merge_rules) = center.center_meta()?;
            let mut r = workdir::cli_show(&raw, &machine, &merge_rules)?;
            workdir::tell_gone(center, &mut r);
            told(r, show_text)
        }
        Cmd::Queue { cmd } => {
            let runner_lock = if matches!(cmd, QueueCmd::Run) {
                match try_bg_lock(&dir, workdir::RUNNER_LOCK, true)? {
                    BgLock::Taken(lock) => Some(lock),
                    BgLock::Busy => {
                        let r = json!({"running": true, "processed": 0, "brought": []});
                        return out(r, "已经有一个处理程序在跑");
                    }
                    BgLock::NoCenter => None,
                }
            } else {
                None
            };
            let (center, initial) = session.prepare_with_align()?;
            match cmd {
                QueueCmd::Ls { all } => {
                    let raw = ask(center, json!({"op": "queue", "all": all}))?;
                    let r = workdir::cli_queue(&raw);
                    let text = lines_or(&r["entries"], entry_line, "队列是空的");
                    out(r, text)
                }
                QueueCmd::Run => {
                    // Landings are carried to the branch `main` when the
                    // queue has been worked through: once for all of them.
                    let after = |center: &Center| -> mirror::AlignResult {
                        match mirror::align(center, mirror::AlignMode::AfterBatch) {
                            Ok(res) => res,
                            Err(e) => {
                                let name = &center.main_branch;
                                eprintln!("aigit: 没能让分支 {name} 跟上主干：{}", e.message);
                                mirror::AlignResult::default()
                            }
                        }
                    };
                    let (r, text) = workdir::run_queue(center, runner_lock, initial, &after)?;
                    out(r, text)
                }
                QueueCmd::Retry { entry } => {
                    let r = workdir::retry_entry(center, entry)?;
                    let (r, text) = queue_text::retried(r);
                    out(r, text)
                }
                QueueCmd::Cancel { entry } => {
                    let raw = ask(center, json!({"op": "cancel", "entry": entry}))?;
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
            let center = session.prepare()?;
            let r = workdir::dirs(center, status)?;
            told(r, dirs_text)
        }
        Cmd::Plugin { cmd } => match cmd {
            PluginCmd::Ls => {
                let center = session.prepare()?;
                let r = plugin::list(center)?;
                told(r, plugin::list_text)
            }
            PluginCmd::Run => {
                let event_lock = match try_bg_lock(&dir, plugin::LOCK, false)? {
                    BgLock::Taken(lock) => Some(lock),
                    BgLock::Busy => {
                        let r = json!({"running": true, "told": {}});
                        return out(r, "已经有一个程序在送事件");
                    }
                    BgLock::NoCenter => None,
                };
                let center = session.prepare()?;
                let r = plugin::run(center, event_lock)?;
                let text = if r["running"] == true {
                    "已经有一个程序在送事件".to_string()
                } else {
                    let told = r["told"].as_object().into_iter().flatten();
                    let sum: u64 = told.filter_map(|(_, n)| n.as_u64()).sum();
                    format!("交出了 {sum} 个事件")
                };
                out(r, text)
            }
            PluginCmd::Add {
                name,
                points,
                events,
            } => {
                let common = Center::common_dir(&dir)?;
                let r = plugin::add(&common, &name, points, &events)?;
                told(r, plugin::add_text)
            }
            PluginCmd::Remove { name, points } => {
                let common = Center::common_dir(&dir)?;
                let r = plugin::remove(&common, &name, points)?;
                told(r, plugin::remove_text)
            }
        },
        Cmd::Request { stream } => {
            if stream {
                request_cmd::stream(session)?;
                return out(Value::Null, "");
            }
            let mut input = String::new();
            std::io::stdin().read_to_string(&mut input)?;
            let req = request_cmd::parse(&input)?;
            let center = session.open_for_request()?;
            out(request_cmd::answer(center, &req)?, "")
        }
        Cmd::MainHook => unreachable!("handled before nested check"),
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
