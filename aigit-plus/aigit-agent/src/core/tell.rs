//! Commands for people and other plugins: `aigit agent tell`, `install`,
//! `uninstall`. Their JSON output keeps its fields; new ones may be added.

use super::delivery::note::{CORE, Note, RecipientSpec, TELL};
use super::place::Place;
use super::run::{MAIN_REF, now};
use super::state;
use super::wake;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

pub const TELL_USAGE: &str = "用法：aigit -C <工作目录> agent tell --key <键> (--to <接收者>... | --to-writers | --to-responsible | --shared) [--todo [--next-tool <宿主>]] [--path <文件>]... [--paths-from <文件>] [--version <版本提交>] [--main <主干提交>] --text <话> | --version <版本提交> | --main <主干提交> | --checking | --clear";

/// A failure, as aigit reports one.
pub fn failure(code: &'static str, message: impl Into<String>) -> Value {
    aigit_plugin_kit::Error::new(code, message).to_json()
}

/// What a `tell` does: say words, confirm them for a newer version or main
/// (the version or main given without `--text`), say they are being
/// checked again, or take them back.
#[derive(Debug, PartialEq)]
enum Form {
    Say(String),
    Confirm,
    Checking,
    Clear,
}

struct TellArgs {
    key: String,
    form: Form,
    todo: bool,
    next_tool: Option<String>,
    raw_paths: Vec<String>,
    paths_from: Vec<String>,
    to: Vec<String>,
    writers: bool,
    responsible: bool,
    shared: bool,
    version: Option<String>,
    main: Option<String>,
}

/// A commit given on the command line: at least 7 hex digits (so it is
/// never taken for an option or a ref name).
fn commit_arg(option: &str, value: Option<&String>) -> Result<(), Value> {
    let Some(value) = value else {
        return Ok(());
    };
    if value.len() < 7 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(failure(
            "usage",
            format!("{option} 要给提交号（至少 7 位十六进制）：{value}"),
        ));
    }
    Ok(())
}

/// Which form the options make; anything that fits none is refused.
fn form_of(a: &TellArgs, text: Option<String>, clear: bool, checking: bool) -> Result<Form, Value> {
    let premise = a.version.is_some() || a.main.is_some();
    let marked = a.todo || !a.raw_paths.is_empty() || !a.paths_from.is_empty() || !a.to.is_empty();
    match (text, clear, checking) {
        (Some(text), false, false) => Ok(Form::Say(text)),
        (None, true, false) if !premise => Ok(Form::Clear),
        (None, false, true) if !premise && !marked => Ok(Form::Checking),
        (None, false, false) if premise && !marked => Ok(Form::Confirm),
        (None, false, false) if !premise => Err(failure(
            "usage",
            "要给 --text 说话、--clear 撤掉、--checking 说正在重新核对，或者只给 --version/--main 确认",
        )),
        (None, true, false) => Err(failure(
            "usage",
            "--version、--main 只和 --text 一起用，或者单独给来确认",
        )),
        (None, false, _) => Err(failure(
            "usage",
            "确认和 --checking 不改话和文件，不能带 --todo、--path、--paths-from；--checking 也不带版本",
        )),
        _ => Err(failure("usage", "--text、--clear、--checking 只能给一个")),
    }
}

fn parse_tell_args(args: &[String]) -> Result<TellArgs, Value> {
    let mut key = None;
    let mut text = None;
    let mut todo = false;
    let mut next_tool = None;
    let mut clear = false;
    let mut checking = false;
    let mut raw_paths = Vec::new();
    let mut paths_from = Vec::new();
    let mut to = Vec::new();
    let (mut writers, mut responsible, mut shared) = (false, false, false);
    let mut version = None;
    let mut main = None;

    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        // An option with a value takes it as `--name value` or `--name=value`.
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (arg.as_str(), None),
        };
        match (name, inline) {
            ("--todo", None) => todo = true,
            ("--to-writers", None) => writers = true,
            ("--to-responsible", None) => responsible = true,
            ("--shared", None) => shared = true,
            ("--clear", None) => clear = true,
            ("--checking", None) => checking = true,
            // `tell` always prints JSON.
            ("--json", None) => {}
            (
                "--key" | "--text" | "--path" | "--paths-from" | "--to" | "--version" | "--main"
                | "--next-tool",
                _,
            ) => {
                let value = match inline {
                    Some(value) => value.to_string(),
                    None => iter.next().cloned().ok_or_else(|| {
                        failure("usage", format!("{name} 后面要给值。{TELL_USAGE}"))
                    })?,
                };
                match name {
                    "--key" => key = Some(value),
                    "--next-tool" => next_tool = Some(value),
                    "--text" => text = Some(value),
                    "--path" => raw_paths.push(value),
                    "--paths-from" => paths_from.push(value),
                    "--to" => {
                        if value.trim().is_empty() {
                            return Err(failure("usage", "--to 后面要给接收者地址"));
                        }
                        to.push(value);
                    }
                    "--version" => version = Some(value),
                    _ => main = Some(value),
                }
            }
            _ => {
                return Err(failure(
                    "usage",
                    format!("不认识的参数：{arg}。{TELL_USAGE}"),
                ));
            }
        }
    }

    let Some(key) = key else {
        return Err(failure("usage", TELL_USAGE));
    };
    if key.is_empty() || text.as_deref().is_some_and(|t| t.trim().is_empty()) {
        return Err(failure("usage", "--key 和 --text 不能是空的"));
    }
    let mut parsed = TellArgs {
        key,
        form: Form::Clear,
        todo,
        next_tool,
        raw_paths,
        paths_from,
        to,
        writers,
        responsible,
        shared,
        version,
        main,
    };
    parsed.form = form_of(&parsed, text, clear, checking)?;
    let modes = [!parsed.to.is_empty(), writers, responsible, shared]
        .into_iter()
        .filter(|v| *v)
        .count();
    if modes > 1 || (modes > 0 && !matches!(parsed.form, Form::Say(_))) {
        return Err(failure("usage", "发送新提醒时只能选一种收件方式"));
    }
    if shared && todo {
        return Err(failure(
            "usage",
            "共享提醒只供读改相关文件时查看，待办请指定接收者",
        ));
    }
    commit_arg("--version", parsed.version.as_ref())?;
    commit_arg("--main", parsed.main.as_ref())?;
    Ok(parsed)
}

/// Normalize a repository-relative path: strip leading `./` and redundant `.`,
/// reject absolute paths or `..` escaping the repository root.
fn normalize_path(raw: &str) -> Result<String, Value> {
    if raw.is_empty() {
        return Err(failure("usage", "路径不能是空的"));
    }
    let has_drive =
        raw.len() >= 2 && raw.as_bytes()[0].is_ascii_alphabetic() && raw.as_bytes()[1] == b':';
    if raw.starts_with('/') || raw.starts_with('\\') || Path::new(raw).is_absolute() || has_drive {
        return Err(failure(
            "usage",
            format!("路径要从仓库顶层算，不能是绝对路径：{raw}"),
        ));
    }
    let mut parts: Vec<&str> = Vec::new();
    for seg in raw.split(['/', '\\']) {
        match seg {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    return Err(failure("usage", format!("路径不能用 .. 跳出仓库：{raw}")));
                }
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        return Err(failure("usage", format!("路径不能是空的：{raw}")));
    }
    if parts[0] == ".git" {
        return Err(failure(
            "usage",
            format!("路径不能在 .git 目录下（挂在这里的话永远不会触发）：{raw}"),
        ));
    }
    Ok(parts.join("/"))
}

fn collect_paths(raw_paths: &[String], paths_from: &[String]) -> Result<Vec<String>, Value> {
    let mut out = BTreeSet::new();
    for raw in raw_paths {
        out.insert(normalize_path(raw)?);
    }
    for source in paths_from {
        let content = if source == "-" {
            std::io::read_to_string(std::io::stdin())
                .map_err(|e| failure("usage", format!("没能从标准输入读路径：{e}")))?
        } else {
            fs::read_to_string(source)
                .map_err(|e| failure("usage", format!("没能读取路径文件 {source}：{e}")))?
        };
        for line in content.lines().map(str::trim).filter(|l| !l.is_empty()) {
            out.insert(normalize_path(line)?);
        }
    }
    Ok(out.into_iter().collect())
}

/// The full commit of a version given with `--version`, and its tree: a
/// commit aigit recorded as a version of some change (it names it in
/// `Aigit-Change`). Anything else is refused, so that a word is never held
/// for a version that will never come.
fn version_commit(place: &Place, given: &str) -> Result<(String, String), Value> {
    let format = "--format=%H%x1f%T%x1f%(trailers:key=Aigit-Change,valueonly,separator=%x2c)";
    let out = place
        .git(&["log", "-1", "--no-walk", format, given, "--"])
        .unwrap_or_default();
    let mut fields = out.trim().splitn(3, '\x1f');
    match (fields.next(), fields.next(), fields.next()) {
        (Some(commit), Some(tree), Some(change))
            if !commit.is_empty() && !tree.is_empty() && !change.trim().is_empty() =>
        {
            Ok((commit.to_string(), tree.to_string()))
        }
        _ => Err(failure(
            "unknown_version",
            format!(
                "{given} 不是 aigit 记下的哪一版（找不到这个提交，或者它不是版本提交），这句话没有记下"
            ),
        )),
    }
}

/// The full commit given with `--main`, and main as it is now: a commit on
/// main's history. Anything else is refused, so that a word is never held
/// for a main that will never come.
fn main_commit(place: &Place, given: &str) -> Result<(String, String), Value> {
    let refused = || {
        failure(
            "unknown_main",
            format!(
                "{given} 不是主干上的提交（找不到这个提交，或者它不在主干的历史里），这句话没有记下"
            ),
        )
    };
    let given_commit = format!("{given}^{{commit}}");
    let out = place
        .git(&["rev-parse", &given_commit, MAIN_REF])
        .map_err(|_| refused())?;
    let mut lines = out.lines();
    let (Some(commit), Some(main)) = (lines.next(), lines.next()) else {
        return Err(refused());
    };
    if !place.is_ancestor(commit, main) {
        return Err(refused());
    }
    Ok((commit.to_string(), main.to_string()))
}

/// `tell --key <key> [--todo] [--path <file>]... [--paths-from <file>]
/// [--version <commit>] [--main <commit>] --text <text>`; `tell --key <key>`
/// with only `--version` and/or `--main` (confirm), `--checking` or
/// `--clear`; acting on the current work directory (`aigit -C <dir>`).
///
/// The notes are held like the core's own (`note.rs`) and said by the same
/// rules. Saying again under the same key replaces what waits; the same
/// words with the same paths and `todo` flag are not said twice (said again
/// for another `--version` or `--main`, they are confirmed for it, as with
/// the version or main given alone). `--checking`: the teller is looking at
/// them again; they wait (`premise.rs`). `--clear` takes back what has not
/// been said (and forgets what has, so the same words would be said again).
pub fn tell(cwd: &Path, args: &[String]) -> Result<Value, Value> {
    let mut parsed = parse_tell_args(args)?;
    let paths = collect_paths(&parsed.raw_paths, &parsed.paths_from)?;
    if parsed.next_tool.is_some()
        && (!parsed.todo
            || parsed.to.len() != 1
            || !paths.is_empty()
            || !matches!(parsed.form, Form::Say(_)))
    {
        return Err(failure(
            "usage",
            "--next-tool 需要 --todo、一个 --to 会话号和 --text，不能挂文件",
        ));
    }
    if matches!(parsed.form, Form::Say(_)) && !parsed.todo && paths.is_empty() {
        return Err(failure(
            "no_paths",
            "知道就行的话要挂在文件上，请加 --path 或 --paths-from；要 agent 办的事请加 --todo",
        ));
    }
    if matches!(parsed.form, Form::Say(_))
        && !parsed.shared
        && !parsed.writers
        && !parsed.responsible
        && parsed.to.is_empty()
    {
        return Err(failure(
            "no_recipient",
            "请用 --to 指定接收者，按文件找修改者用 --to-writers，共享附注用 --shared",
        ));
    }
    let Some(place) = Place::locate(cwd) else {
        return Err(failure(
            "not_aigit",
            format!("{} 不是用着 aigit 的仓库里的工作目录", cwd.display()),
        ));
    };
    let root = place.root.to_string_lossy().into_owned();
    let version = parsed.version.as_ref();
    let version = version.map(|v| version_commit(&place, v)).transpose()?;
    let main = parsed.main.as_ref();
    let main = main.map(|m| main_commit(&place, m)).transpose()?;
    let state_error = |e| failure("state", e);
    let mut locked = state::lock_light(&place.data(), &root).map_err(state_error)?;
    if (parsed.writers || parsed.responsible) && !paths.is_empty() {
        locked.ensure_seen_loaded().map_err(state_error)?;
    }
    let state = &mut locked.state;
    // Recheck the directory owner under the same lock that accepts the note.
    if let Some(host) = parsed.next_tool.as_deref()
        && (!state.session.select_root(Some(host), Some(&parsed.to[0]))
            || state.active_owner() != Some(parsed.to[0].as_str())
            || state.session.idle.is_idle())
    {
        return Err(failure(
            "not_active",
            "该目录当前没有指定宿主和会话正在工作",
        ));
    }
    // Main as it is now: the freshest this plugin can know.
    if let Some((_, now_main)) = &main {
        state.repo.main = Some(now_main.clone());
    }
    let key = parsed.key;
    let main = main.map(|(commit, _)| commit);
    let (mut todo, mut paths) = (parsed.todo, paths);
    let (mut waiting, mut cleared, mut confirmed, mut checking) = (false, false, false, false);
    let mut should_wake = false;
    match parsed.form {
        Form::Clear => {
            cleared = state.withdraw(TELL, &key)
                || (super::reverted::is_key(&key) && state.withdraw(CORE, &key));
        }
        Form::Say(text) => {
            if parsed.writers || parsed.responsible {
                parsed.to = state.writers_for(&paths);
                if todo {
                    parsed.to.truncate(1);
                }
                if parsed.responsible && parsed.to.is_empty() {
                    parsed.to.extend(state.active_owner().map(str::to_owned));
                }
                if parsed.to.is_empty() || parsed.to.iter().any(String::is_empty) {
                    return Err(failure(
                        "no_recipient",
                        "找不到接收者，请指定会话或子任务编号",
                    ));
                }
            }
            let to = if parsed.shared {
                RecipientSpec::Shared
            } else {
                RecipientSpec::ids(parsed.to.clone())
            };
            let mut note = Note::new(to, TELL, &key, todo, paths.clone(), text);
            note.next_tool = parsed.next_tool.is_some();
            if let Some((commit, tree)) = &version {
                let p = note.premise_mut();
                p.version = Some(commit.clone());
                p.version_tree = Some(tree.clone());
            }
            if let Some(m) = &main {
                note.premise_mut().main = Some(m.clone());
            }

            // Explicit addresses stay eligible even after their session ends.
            waiting = state.put(note, false);
            should_wake = todo && waiting;
        }
        Form::Confirm | Form::Checking => {
            let at = now();
            let done = if parsed.form == Form::Confirm {
                state.confirm(TELL, &key, version.clone(), main.clone())
            } else {
                state.checking(TELL, &key, at)
            };
            if let (Some(waits), Some(note)) = (done, state.note(TELL, &key)) {
                (todo, paths) = (note.todo, note.paths.clone());
                waiting = waits;
                confirmed = parsed.form == Form::Confirm;
                checking = parsed.form == Form::Checking;
                should_wake = todo && confirmed && waiting;
            }
        }
    }
    // Wake snapshots seen files when stirred and takes a full lock on return.
    // Surface read errors before committing the todo, while tell can still fail.
    let should_wake = should_wake && wake::may_wake(state);
    if should_wake {
        locked.ensure_seen_loaded().map_err(state_error)?;
    }
    // Told as done: on the disk first, before releasing the lock for wake I/O.
    locked.save(true).map_err(state_error)?;
    if waiting && todo && locked.state.session.ended.is_some() {
        let state = locked.state.clone();
        drop(locked);
        if let Err(e) = wake::follow_up(&state) {
            eprintln!("aigit-agent: {e}");
        }
    } else if should_wake {
        match wake::wake(&place.data(), locked) {
            Ok(relocked) => {
                waiting = relocked
                    .state
                    .note(TELL, &key)
                    .is_some_and(|w| !w.finished());
            }
            Err(e) => {
                // Words are already durably saved; waking is best-effort and
                // must never turn `tell` into a failure.
                eprintln!("aigit-agent: {e}");
            }
        }
    }
    Ok(json!({
        "ok": true,
        "dir": root,
        "key": key,
        "todo": todo,
        "next_tool": parsed.next_tool.is_some(),
        "paths": paths,
        "to": parsed.to, "shared":parsed.shared,
        "version": version.as_ref().map(|(commit, _)| commit),
        "main": main,
        "waiting": waiting,
        "cleared": cleared,
        "confirmed": confirmed,
        "checking": checking,
    }))
}

/// The plugin's name in `aigit plugin add|remove`.
pub const NAME: &str = "agent";

/// Single-source list of aigit registration points for `install`, `uninstall`,
/// `--help`, and human-readable confirmation text.
pub const REGISTER_POINTS: &[aigit_plugin_kit::aigit::Point] = &[
    aigit_plugin_kit::aigit::Point::OnEvent,
    aigit_plugin_kit::aigit::Point::Status,
];

/// `install`: register all points in [`REGISTER_POINTS`].
/// `uninstall`: remove them. Host hooks are installed via each host's own
/// plugin commands, not here.
pub fn install(dir: &Path, args: &[String], on: bool) -> Value {
    if args
        .iter()
        .any(|a| a != "--json" && !(on && a == "--repair"))
    {
        let cmd = if on {
            "install [--repair]"
        } else {
            "uninstall"
        };
        return failure("usage", format!("用法：aigit agent {cmd} [--json]"));
    }
    let preserved = if on {
        let Some(place) = Place::locate_repo(dir) else {
            return failure("not_aigit", "这里不是用着 aigit 的仓库");
        };
        match super::repair::prepare(&place.data(), args.iter().any(|a| a == "--repair")) {
            Ok(paths) => paths,
            Err(err) => return err.to_json(),
        }
    } else {
        Vec::new()
    };
    let mut result = match aigit_plugin_kit::aigit::set_registered_points_with_events(
        dir,
        NAME,
        REGISTER_POINTS,
        super::events::SUBSCRIBED_EVENTS,
        on,
    ) {
        Ok(v) => v,
        Err(e) => return e.to_json(),
    };
    let registered = aigit_plugin_kit::git::Git::discover(dir, false)
        .and_then(|git| {
            let changed = aigit_plugin_kit::daemon::register(&git, NAME, on)?;
            if !on {
                return Ok(super::models::unregister(&git)? || changed);
            }
            Ok(changed)
        });
    match registered {
        Ok(true) => result["changed"] = json!(true),
        Ok(false) => (),
        Err(e) => return e.to_json(),
    }
    if !preserved.is_empty() {
        result["changed"] = json!(true);
    }
    if on {
        result["preserved"] = json!(preserved);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_string()).collect()
    }

    #[test]
    fn explicit_recipients_keep_unknown_addresses_and_allow_multiple_targets() {
        let parsed = parse_tell_args(&args(&[
            "--key",
            "k",
            "--text",
            "hello",
            "--to",
            "ended-session",
            "--to=worker-2",
        ]))
        .expect("explicit addresses are accepted without a registry lookup");
        assert_eq!(parsed.to, ["ended-session", "worker-2"]);
    }

    #[test]
    fn explicit_recipients_only_apply_when_saying_a_note() {
        assert!(parse_tell_args(&args(&["--key", "k", "--clear", "--to", "a"])).is_err());
    }
}
