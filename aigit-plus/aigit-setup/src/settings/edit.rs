//! 改设置：归机器的写本机 git 配置，归仓库的改主干上的 `.aigit/config`。
//! 后者直接在主干上做一版排队落地，不碰任何工作目录。

use super::manifest::{self, Values};
use super::{MANIFEST, MERGE_DEFAULT, adopt, declared, find, plugins};
use crate::{Error, Result, err};
use aigit_plugin_kit::git::{self, Git};
use aigit_plugin_kit::settings::{Kind, Scope, Setting, enabled_key, is_machine, normalize_key};
use aigit_plugin_kit::{aigit, center, fsutil, hash, platform};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

const WAIT_SECS: u64 = 600;
const ATTEMPTS: usize = 5;
const PRE_LAND: &str = "aigit.preLand";
/// 数据目录里 `hooks/pre-land` 这个检查程序的名字。
const PRE_LAND_HOOK: &str = "pre-land";

/// 可以改的全部设置。缺程序的插件也在，这样才能在这里替整个仓库关掉它。
pub fn catalog(git: &Git, start: &Path) -> Result<Vec<Setting>> {
    let mut all = declared(git, start)?;
    let main = git.main_commit()?;
    let sources = main.map(|main| manifest::sources(git, &main)).transpose()?;
    let blob = sources.as_ref().and_then(|s| s.get(MANIFEST));
    // 写坏的文件读不出来，改它正是为了修好。
    let values = blob.and_then(|blob| manifest::read(git, blob).ok());
    all.extend(plugins::undeclared(&all, &values.unwrap_or_default()));
    Ok(all)
}

/// `values` 是空的表示去掉这一项，回到默认值。
pub fn apply(git: &Git, start: &Path, key: &str, values: &[String]) -> Result<Value> {
    let all = catalog(git, start)?;
    let Some(setting) = find(&all, key) else {
        return err(
            "unknown_setting",
            format!("没有 {key} 这项设置，运行 aigit settings 看有哪些"),
        );
    };
    if key.contains('*') {
        return err("usage", format!("{key} 里的 * 要换成具体的名字"));
    }
    if values.len() > 1 && setting.kind != Kind::List {
        return err("usage", format!("{key} 只能写一个值"));
    }
    let mut wanted = Vec::new();
    for value in values {
        let value = match setting.kind {
            Kind::Machine => machine(git, start, value)?,
            _ => value.clone(),
        };
        let checked = setting.check(&value);
        checked.map_err(|why| Error::new("usage", why))?;
        wanted.push(setting.plain(&value));
    }
    let values = &wanted[..];
    let key = if setting.grouped() { key } else { &setting.key };
    match setting.scope {
        Scope::Machine => {
            let before = git.config_local_all(key)?;
            let changed = before != values;
            if changed {
                let raw: Vec<_> = values.iter().map(|v| setting.raw(v)).collect();
                write(git, &["--local"], key, &raw)?;
            }
            Ok(
                json!({"ok": true, "key": key, "scope": "machine", "values": values,
                      "changed": changed}),
            )
        }
        Scope::Repo => land(git, start, &all, key, values),
    }
}

/// 机器名换成完整的机器号，`self` 是这一台。
fn machine(git: &Git, start: &Path, name: &str) -> Result<String> {
    if is_machine(name) {
        return Ok(name.to_ascii_lowercase());
    }
    if name == "self" {
        let said = center::request(&git.common_dir, &json!({"op": "main"}))?;
        return Ok(said["machine"].as_str().unwrap_or_default().into());
    }
    let status = aigit::json(start, &["multi", "status", "--json"]);
    let status = status.map(|(_, said)| said).unwrap_or_default();
    let rows = status["machines"].as_array().cloned().unwrap_or_default();
    let mut rows: Vec<_> = rows.iter().filter(|m| m["forgotten"] != true).collect();
    let names: Vec<_> = rows.iter().filter_map(|m| m["name"].as_str()).collect();
    let names = names.join("、");
    rows.retain(|m| m["name"] == name);
    match rows[..] {
        [only] => Ok(only["machine"].as_str().unwrap_or_default().into()),
        [] => err("usage", format!("找不到机器 {name}，现有：{names}")),
        _ => err("usage", format!("不止一台机器叫 {name}，请写完整的机器号")),
    }
}

/// 开关的简写：`crosscheck` 是装不装这个插件，不归仓库装卸的是它仅有的那个开关。
pub fn switch_key(all: &[Setting], name: &str) -> Result<String> {
    if name.contains('.') {
        return Ok(name.into());
    }
    let name = name.trim_start_matches("aigit-");
    let whole = enabled_key(name);
    if all.iter().any(|s| s.key == whole) {
        return Ok(whole);
    }
    let mine = |s: &&Setting| s.kind == Kind::Switch && s.plugin == name;
    let keys: Vec<_> = all.iter().filter(mine).map(|s| s.key.as_str()).collect();
    match keys[..] {
        [only] => Ok(only.into()),
        [] => err(
            "unknown_setting",
            format!(
                "{name} 没有可以开关的设置。只影响一台机器的插件用 aigit {name} install 或 uninstall"
            ),
        ),
        _ => err(
            "usage",
            format!("{name} 有几个开关，写全名字：{}", keys.join("、")),
        ),
    }
}

/// 把一项的值换成 `values`，别的内容和注释原样留着。
fn write(git: &Git, file: &[&str], key: &str, values: &[String]) -> Result<()> {
    if let [only] = values {
        git.checked(&[&["config"], file, &["--replace-all", key, only]].concat())?;
        return Ok(());
    }
    let cleared = git.run(&[&["config"], file, &["--unset-all", key]].concat())?;
    // 5：本来就没有。
    if cleared.code != 5 {
        cleared.checked(|| format!("去掉 {key}"))?;
    }
    for value in values {
        git.checked(&[&["config"], file, &["--add", key, value]].concat())?;
    }
    Ok(())
}

fn land(git: &Git, start: &Path, all: &[Setting], key: &str, values: &[String]) -> Result<Value> {
    let normal = normalize_key(key);
    let mut first_seen: Option<Vec<String>> = None;
    for _ in 0..ATTEMPTS {
        let Some(main) = git.main_commit()? else {
            return err("no_main", "还没有主干，先运行 aigit setup");
        };
        let sources = manifest::sources(git, &main)?;
        let blob = sources.get(MANIFEST);
        let now = match blob {
            Some(blob) => manifest::read(git, blob)?,
            None => Values::new(),
        };
        let plain = |v: &String| find(all, key).map_or_else(|| v.clone(), |s| s.plain(v));
        let current: Vec<_> = now.get(&normal).into_iter().flatten().map(plain).collect();
        if first_seen.get_or_insert_with(|| current.clone()) != &current {
            return Err(Error::new(
                "changed",
                format!("别人刚把 {key} 改成 {}，没有再改它", shown(&current)),
            ));
        }
        if current == values {
            adopt::refresh(git, start)?;
            return Ok(
                json!({"ok": true, "key": key, "scope": "repo", "values": values,
                             "changed": false, "here": here(git)}),
            );
        }
        // 第一次建仓库设置，本机已写的一起带上，免得一建就把正在用的检查和测试关掉。
        let taken = match blob {
            Some(_) => Values::new(),
            None => local_repo_values(git, all, &normal)?,
        };
        let draft = Draft::new(git, blob)?;
        for (key, values) in &taken {
            draft.write(key, values)?;
        }
        draft.write(key, values)?;
        let blob = draft.store()?;
        // 照各机采用时的规则整份走一遍，采用不了的不落地。
        let mut next = sources.clone();
        next.insert(MANIFEST.into(), blob.clone());
        manifest::plan(git, start, all, &next, &[])?;
        let title = format!("设置：{key} = {}", shown(values));
        let commit = draft.commit(&main, &blob, &title)?;
        let entry = submit(git, &commit)?;
        match entry["state"].as_str().unwrap_or_default() {
            "landed" | "noop" => {
                adopt::refresh(git, start)?;
                return Ok(
                    json!({"ok": true, "key": key, "scope": "repo", "values": values,
                                 "changed": true, "entry": entry, "taken": taken,
                                 "here": here(git)}),
                );
            }
            // 同时有人改了挨着的内容：在新的主干上重做，同一项被改过就在上面停下。
            "rejected" if entry["reason"] == "conflict" => close(git, &commit.change)?,
            "queued" | "waiting" => {
                return Ok(
                    json!({"ok": true, "key": key, "scope": "repo", "values": values,
                                 "changed": false, "entry": entry, "taken": taken}),
                );
            }
            _ => {
                close(git, &commit.change)?;
                let why = entry["detail"]["message"].as_str();
                let why = why.or(entry["reason"].as_str()).unwrap_or("没有给出原因");
                return err("rejected", format!("这次改动没能落地：{why}"));
            }
        }
    }
    err(
        "busy",
        format!("主干上的 {MANIFEST} 一直在变，{key} 没有改成"),
    )
}

/// 改成了、这台机器上却没做齐的事，没有是 `None`。
fn here(git: &Git) -> Option<String> {
    let now = adopt::standing(git);
    now.plugins
        .map(|p| p.text)
        .or_else(|| plugins::missing_text(&now.missing))
}

fn shown(values: &[String]) -> String {
    match values {
        [] => "默认值".into(),
        _ => values.join("、"),
    }
}

/// 本机配置里写着、但归仓库的设置，加上装着的插件，不含正要改的 `except`。
fn local_repo_values(git: &Git, all: &[Setting], except: &str) -> Result<Values> {
    let mut found = plugins::used_here(git, all)?;
    let pattern = format!("^(aigit[.-]|{MERGE_DEFAULT}$)");
    for (key, value) in git.config_local_regexp(&pattern)? {
        let Some(setting) = find(all, &key).filter(|s| s.scope == Scope::Repo) else {
            continue;
        };
        let value = match setting.kind {
            _ if value.trim().is_empty() => continue,
            Kind::Machine if value == "self" => machine(git, &git.common_dir, "self")?,
            // 本机写的不是这个开关认得的值，说明用的是别的东西，不能替它打开。
            Kind::Switch if setting.is_on(&value).is_none() => "false".into(),
            Kind::Machine if !is_machine(&value) => continue,
            _ => setting.plain(&value),
        };
        found.entry(key).or_default().push(value);
    }
    found.remove(except);
    Ok(found)
}

struct Commit {
    id: String,
    change: String,
}

/// 正在改的那份设置，放在数据目录里的临时文件，用完就删。
struct Draft<'a> {
    git: &'a Git,
    file: PathBuf,
    index: PathBuf,
}

impl<'a> Draft<'a> {
    fn new(git: &'a Git, blob: Option<&String>) -> Result<Self> {
        let dir = git.data_dir.join("settings");
        fs::create_dir_all(&dir)?;
        let draft = Self {
            git,
            file: fsutil::temp_path(&dir.join("edit")),
            index: fsutil::temp_path(&dir.join("index")),
        };
        let body = match blob {
            Some(blob) => git.checked(&["cat-file", "blob", blob])?.stdout,
            None => Vec::new(),
        };
        fs::write(&draft.file, body)?;
        Ok(draft)
    }

    fn write(&self, key: &str, values: &[String]) -> Result<()> {
        write(
            self.git,
            &["--file", &self.file.to_string_lossy()],
            key,
            values,
        )
    }

    fn store(&self) -> Result<String> {
        // 不过滤：主干上存的就是这些字节。
        let body = fs::read(&self.file)?;
        let args = ["hash-object", "-w", "--stdin"];
        let out = self.git.run_input(&args, Some(&body))?;
        Ok(out.checked(|| "写设置文件".into())?.text())
    }

    fn commit(&self, main: &str, blob: &str, title: &str) -> Result<Commit> {
        let run = |args: &[&str], input: Option<&[u8]>| -> Result<String> {
            let mut cmd = self.git.command();
            cmd.args(args).env("GIT_INDEX_FILE", &self.index);
            for (key, value) in identity(self.git)? {
                cmd.env(key, value);
            }
            let out = git::output(&mut cmd, input)?;
            Ok(out.checked(|| format!("git {}", args[0]))?.text())
        };
        run(&["read-tree", main], None)?;
        let entry = format!("100644,{blob},{MANIFEST}");
        run(&["update-index", "--add", "--cacheinfo", &entry], None)?;
        let tree = run(&["write-tree"], None)?;
        let change = change_id(main, blob);
        let message = format!("{title}\n\n{}", trailers(self.git, &change)?);
        let args = ["commit-tree", &tree, "-p", main];
        let id = run(&args, Some(message.as_bytes()))?;
        Ok(Commit { id, change })
    }
}

impl Drop for Draft<'_> {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.file);
        let _ = fs::remove_file(&self.index);
    }
}

fn change_id(main: &str, blob: &str) -> String {
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let seed = format!("{main} {blob} {at} {}", std::process::id());
    hash::sha256_hex(seed.as_bytes())[..32].into()
}

/// 作者照内核记版本的规则取：`aigit.name`、git 的 `user.name`、登录名。
fn identity(git: &Git) -> Result<[(&'static str, String); 4]> {
    let first = |keys: [&str; 2]| -> Result<Option<String>> {
        for key in keys {
            if let Some(value) = git.config(key)?.filter(|v| !v.trim().is_empty()) {
                return Ok(Some(value));
            }
        }
        Ok(None)
    };
    let login = || std::env::var("USER").or_else(|_| std::env::var("USERNAME"));
    let name = first(["aigit.name", "user.name"])?
        .or_else(|| login().ok())
        .unwrap_or_else(|| "aigit".into());
    let email =
        first(["aigit.email", "user.email"])?.unwrap_or_else(|| format!("{name}@aigit.local"));
    Ok([
        ("GIT_AUTHOR_NAME", name.clone()),
        ("GIT_AUTHOR_EMAIL", email.clone()),
        ("GIT_COMMITTER_NAME", name),
        ("GIT_COMMITTER_EMAIL", email),
    ])
}

fn trailers(git: &Git, change: &str) -> Result<String> {
    let said = center::request(&git.common_dir, &json!({"op": "main"}))?;
    let machine = said["machine"].as_str().unwrap_or_default();
    let name = git
        .config("aigit.machineName")?
        .filter(|name| !name.trim().is_empty())
        .or_else(platform::hostname)
        .unwrap_or_else(|| "unknown".into());
    let mut text = format!("Aigit-Change: {change}\nAigit-Machine: {machine} {name}\n");
    if let Ok(agent) = std::env::var("AIGIT_AGENT")
        && !agent.is_empty()
    {
        text += &format!("Aigit-Agent: {agent}\n");
    }
    Ok(text)
}

/// 记下这一版、排队，等到有结果或等满时间。
fn submit(git: &Git, commit: &Commit) -> Result<Value> {
    let cwd = &git.common_dir;
    let publish = json!({"op": "publish", "change": commit.change, "commit": commit.id,
                         "expect": {"latest": null}});
    center::request(cwd, &publish)?;
    // 改设置不过落地前检查，否则写错的检查会连关掉它的这次改动一起挡住。
    // 结论写在版本上，主干前进后重做候选也算数。
    let mut checks = git.config_all(PRE_LAND)?;
    checks.push(PRE_LAND_HOOK.into());
    for by in checks.iter().filter(|by| !by.trim().is_empty()) {
        center::request(
            cwd,
            &json!({"op": "verdict", "by": by, "commit": commit.id, "decision": "pass",
                    "message": "改设置不过落地前检查"}),
        )?;
    }
    let enqueue = json!({"op": "enqueue", "change": commit.change, "version": commit.id});
    let entry = match center::request(cwd, &enqueue) {
        Ok(entry) => entry,
        Err(e) => {
            close(git, &commit.change)?;
            return Err(e);
        }
    };
    let Some(id) = entry["entry"].as_i64() else {
        return Ok(entry);
    };
    let (_, said) = center::queue_wait(cwd, id, WAIT_SECS, false)?;
    let found = [&said["entry"], &said["data"]["entry"]];
    let found = found.into_iter().find(|v| v.is_object());
    Ok(found.cloned().unwrap_or(entry))
}

fn close(git: &Git, change: &str) -> Result<()> {
    let request = json!({"op": "close", "change": change, "reason": "设置没有落地"});
    center::request(&git.common_dir, &request).map(|_| ())
}
