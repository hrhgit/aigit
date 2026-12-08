//! 拿数据：只经 aigit、各插件的命令和 JSON，加上读主干的 git 命令。不整理，整理在 `view`。

use aigit_plugin_kit::git::{Git, MAIN_REF};
use aigit_plugin_kit::platform::on_path;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// 不登记在 `aigit.preLand`、`aigit.onEvent` 里也要问一问的插件（比如合并驱动只登记在
/// git 的配置里，服务器上 `upstream` 也不登记在钩子里）。PATH 上没有这个程序就算没装。
pub const KNOWN_PLUGINS: [&str; 6] = [
    "agent",
    "test",
    "crosscheck",
    "bigfile",
    "mergedriver",
    "upstream",
];

/// 一个改动最多列多少个文件。
const MAX_FILES: usize = 200;
/// `Cache.shows` 单条最长留多久：即使无新事件且 `ls` 字段未变，到期也会重拉，防止 `dir.gone` 等漂移。
const SHOW_TTL: Duration = Duration::from_secs(60);
/// `Cache.culprits` 上限，超出时按当前在用集裁剪。
const MAX_CULPRITS: usize = 256;

/// 一条命令的结果：读成的 JSON，或者出错的那句话。
pub type Fetched = Result<Value, String>;

/// 一个插件问到的情况。
#[derive(Debug, Clone)]
pub enum PluginState {
    /// 没装：PATH 上没有程序，或者它自己说没装（`installed: false`）。
    Missing,
    /// 装了，但 `status --json` 没成。
    Failed(String),
    Ok(Value),
}

/// 一次拿到的全部原始数据。
#[derive(Debug, Default)]
pub struct Raw {
    /// 本机中心的机器号（内核提供时直接用，不靠改动反推）。
    pub machine: Option<String>,
    pub changes: Option<Fetched>,
    pub dirs: Option<Fetched>,
    pub queue: Option<Fetched>,
    /// 改动号 → `aigit show` 的结果（去掉了 `all_versions`）。
    pub shows: BTreeMap<String, Fetched>,
    /// 版本提交 → 它改了的文件（最多 `MAX_FILES` 个）和总数。
    pub files: BTreeMap<String, (Vec<String>, usize)>,
    /// 主干最近的提交：`commit`、`time`、`subject`、`author`、`change`、`version`、`who`、`note`。
    pub landings: Option<Fetched>,
    /// 超出最近 N 条主干记录、但被 `aigit-test` 指为 `culprit` 的落地提交。
    pub culprit_landings: BTreeMap<String, Value>,
    pub plugins: BTreeMap<String, PluginState>,
}

/// 在哪里、怎么拿。
pub struct Source {
    /// aigit 命令在哪个目录里跑：`aigit web start` 时所在的工作目录（`aigit agent status`
    /// 要在工作目录里跑），没有就是 git 公共目录。只跑看中心的命令；`aigit status`
    /// 看的是一个目录，不跑，主干和它的说明直接读 git。
    pub cwd: PathBuf,
    pub git: Git,
    /// 一条命令最多等多久。
    pub timeout: Duration,
    /// 最近的落地列几次。
    pub landings: usize,
}

/// 跨几次拿数据留着的：本机机器号、改动的 `show`、版本的文件、旧 culprit 提交，没变就不重拿。
#[derive(Default)]
pub struct Cache {
    machine: Option<String>,
    shows: HashMap<String, (String, Value, Instant)>,
    files: HashMap<String, (Vec<String>, usize)>,
    culprits: HashMap<String, Value>,
    /// 上一次推送给页面的总览（去掉了 `time`），避免每次重解析 JSON。
    pub(crate) comparable: Option<Value>,
}

impl Cache {
    /// 这个改动有了新的事件：下次重拿它的 `show`。
    pub fn forget(&mut self, change: &str) {
        self.shows.remove(change);
    }

    /// 读事件出错时清掉 `shows` 缓存，避免漏掉事件后长期读到陈旧状态。
    pub fn clear_shows(&mut self) {
        self.shows.clear();
    }
}

/// 跑一条 aigit（`args` 后面自己加 `--json`），最多等 `timeout`。
pub fn aigit_json(cwd: &Path, args: &[&str], timeout: Duration) -> Fetched {
    let ran = run_aigit(cwd, args, None, timeout)?;
    if ran.ok && ran.value.is_object() && ran.value["ok"] != false {
        return Ok(ran.value);
    }
    let message = match ran.message() {
        m if m.is_empty() => "退出码不是 0，没说原因".to_string(),
        m => m,
    };
    Err(format!("{}：{message}", ran.what))
}

/// 一条 aigit 命令跑完的样子：退出码是不是 0、读成的 JSON（不是 JSON 是 `null`）、标准错误。
pub struct Ran {
    pub what: String,
    pub ok: bool,
    pub value: Value,
    pub stderr: String,
}

impl Ran {
    /// 没成时的那句话：命令自己的 `message`，没有就是标准错误。
    pub fn message(&self) -> String {
        if let Some(m) = self.value["message"]
            .as_str()
            .filter(|m| !m.trim().is_empty())
        {
            return m.to_string();
        }
        match self.stderr.trim() {
            "" if self.value.is_object() => String::new(),
            "" => "输出不是 JSON".to_string(),
            err => err.to_string(),
        }
    }
}

/// 跑一条 aigit（`args` 后面自己加 `--json`），`input` 写进它的标准输入，最多等 `timeout`。
/// 没能跑起来、超时是 `Err`；跑完了不管成没成都是 `Ok`。
pub fn run_aigit(
    cwd: &Path,
    args: &[&str],
    input: Option<&[u8]>,
    timeout: Duration,
) -> Result<Ran, String> {
    let mut cmd = Command::new(aigit_plugin_kit::aigit::exe());
    cmd.args(args).arg("--json").current_dir(cwd);
    for var in aigit_plugin_kit::git::LOCATION_VARS {
        cmd.env_remove(var);
    }
    let what = format!("aigit {}", args.join(" "));
    let (ok, stdout, stderr) =
        run_timed(&mut cmd, input, timeout).map_err(|e| format!("{what}：{e}"))?;
    Ok(Ran {
        what,
        ok,
        value: serde_json::from_slice(&stdout).unwrap_or(Value::Null),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
    })
}

/// 跑起来，最多等 `timeout`，过了就杀掉。退出码是不是 0、标准输出、标准错误。
fn run_timed(
    cmd: &mut Command,
    input: Option<&[u8]>,
    timeout: Duration,
) -> Result<(bool, Vec<u8>, Vec<u8>), String> {
    let stdin = if input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    };
    let mut child = cmd
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("没能运行：{e}"))?;
    let read = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut buf = vec![];
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_end(&mut buf);
            }
            buf
        })
    };
    let out = read(child.stdout.take().map(|p| Box::new(p) as _));
    let err = read(child.stderr.take().map(|p| Box::new(p) as _));
    let writer = if let (Some(input), Some(mut pipe)) = (input, child.stdin.take()) {
        let data = input.to_vec();
        Some(std::thread::spawn(move || {
            let _ = pipe.write_all(&data);
        }))
    } else {
        None
    };
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                if let Some(w) = writer {
                    let _ = w.join();
                }
                return Err(format!("超过 {} 秒没结束，停掉了", timeout.as_secs()));
            }
            Err(e) => return Err(e.to_string()),
        }
    };
    if let Some(w) = writer {
        let _ = w.join();
    }
    let stdout = out.join().unwrap_or_default();
    let stderr = err.join().unwrap_or_default();
    Ok((status.success(), stdout, stderr))
}

impl Source {
    fn json(&self, args: &[&str]) -> Fetched {
        aigit_json(&self.cwd, args, self.timeout)
    }

    /// 拿一遍。各条命令的错误留在各自的位置上，不让一条坏了全都没有。
    pub fn fetch(&self, cache: &mut Cache) -> Raw {
        if cache.machine.is_none()
            && let Ok(ran) = run_aigit(
                &self.cwd,
                &["request"],
                Some(br#"{"op":"main"}"#),
                self.timeout,
            )
            && ran.ok
            && let Some(id) = ran.value["machine"].as_str().filter(|s| !s.is_empty())
        {
            cache.machine = Some(id.to_string());
        }
        let mut raw = Raw {
            machine: cache.machine.clone(),
            ..Raw::default()
        };
        let plugins = std::thread::scope(|s| {
            let plugins = s.spawn(|| self.plugins());
            raw.changes = Some(self.json(&["ls"]));
            raw.dirs = Some(self.json(&["dirs"]));
            raw.queue = Some(self.json(&["queue", "ls"]));
            raw.landings = Some(self.landings());
            plugins.join().unwrap_or_default()
        });
        raw.plugins = plugins;
        self.fetch_changes(&mut raw, cache);
        self.fetch_culprits(&mut raw, cache);
        raw
    }

    /// 补查不在最近 N 次落地里的提交：`aigit-test` 的故障 culprit，以及 `aigit-crosscheck`
    /// 指向已关闭改动的 `other_landing`，避免旧回归误报“没人在修”或交叉检查丢标题/名字。
    fn fetch_culprits(&self, raw: &mut Raw, cache: &mut Cache) {
        let recent: BTreeSet<String> = raw
            .landings
            .as_ref()
            .and_then(|r| r.as_ref().ok())
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
            .filter_map(|c| c["commit"].as_str().map(str::to_string))
            .collect();
        let mut needed: Vec<String> = vec![];
        if let Some(PluginState::Ok(test)) = raw.plugins.get("test") {
            for f in test["failures"].as_array().into_iter().flatten() {
                if let Some(commit) = f["culprit"]["commit"].as_str() {
                    needed.push(commit.to_string());
                }
            }
        }
        if let Some(PluginState::Ok(cc)) = raw.plugins.get("crosscheck") {
            for h in cc["hits"].as_array().into_iter().flatten() {
                if h["active"] != true {
                    continue;
                }
                let closed = h["other"]
                    .as_str()
                    .is_some_and(|id| !raw.shows.contains_key(id));
                if closed && let Some(commit) = h["other_landing"].as_str() {
                    needed.push(commit.to_string());
                }
            }
        }
        for commit in needed {
            if recent.contains(&commit)
                || raw.culprit_landings.contains_key(&commit)
                || !(4..=64).contains(&commit.len())
                || !commit.bytes().all(|b| b.is_ascii_hexdigit())
            {
                continue;
            }
            let entry = match cache.culprits.get(&commit) {
                Some(v) => Some(v.clone()),
                None => self.landing_of(&commit).ok().flatten().inspect(|v| {
                    cache.culprits.insert(commit.clone(), v.clone());
                }),
            };
            if let Some(v) = entry {
                raw.culprit_landings.insert(commit, v);
            }
        }
        prune_culprits(&mut cache.culprits, &raw.culprit_landings);
    }

    /// 每个进行中的改动的 `show` 和最新一版改了的文件。`ls` 里的字段未变、本地目录列表未变化、
    /// 缓存未过期且无新事件提到它时复用上次结果。
    fn fetch_changes(&self, raw: &mut Raw, cache: &mut Cache) {
        let Some(Ok(changes)) = &raw.changes else {
            return;
        };
        let list = changes["changes"].as_array().cloned().unwrap_or_default();
        let open: BTreeSet<String> = list
            .iter()
            .filter_map(|c| c["id"].as_str().map(str::to_string))
            .collect();
        let local_dirs: Option<BTreeSet<&str>> = raw.dirs.as_ref().and_then(|r| {
            r.as_ref().ok().map(|v| {
                v["dirs"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|d| d["dir"].as_str())
                    .collect()
            })
        });
        cache.shows.retain(|id, _| open.contains(id));
        for c in &list {
            let Some(id) = c["id"].as_str() else { continue };
            let key = format!(
                "{}/{}/{}/{}/{}",
                c["versions"], c["conflicts"], c["landed"], c["state"], c["title"]
            );
            let cached = cache
                .shows
                .get(id)
                .filter(|(k, v, at)| show_cache_valid(k, &key, v, *at, local_dirs.as_ref()));
            let show = match cached {
                Some((_, v, _)) => Ok(v.clone()),
                None => self.json(&["show", id]).map(|mut v| {
                    if let Some(obj) = v.as_object_mut() {
                        obj.remove("all_versions");
                    }
                    cache
                        .shows
                        .insert(id.to_string(), (key, v.clone(), Instant::now()));
                    v
                }),
            };
            if let Ok(show) = &show {
                let (base, commit) = (&show["version"]["base"], &show["version"]["commit"]);
                if let (Some(base), Some(commit)) = (base.as_str(), commit.as_str()) {
                    let files = match cache.files.get(commit) {
                        Some(f) => f.clone(),
                        None => {
                            let f = self.files(base, commit);
                            cache.files.insert(commit.to_string(), f.clone());
                            f
                        }
                    };
                    raw.files.insert(commit.to_string(), files);
                }
            }
            raw.shows.insert(id.to_string(), show);
        }
        if cache.files.len() > 4 * open.len().max(16) {
            let keep: BTreeSet<&String> = raw.files.keys().collect();
            cache.files.retain(|k, _| keep.contains(k));
        }
    }

    /// 一个版本比它的基线改了哪些文件。读不出来是空的。
    fn files(&self, base: &str, commit: &str) -> (Vec<String>, usize) {
        let args = [
            "diff-tree",
            "-r",
            "-z",
            "--name-only",
            "--no-commit-id",
            base,
            commit,
        ];
        let Ok(out) = self.git.run(&args) else {
            return (vec![], 0);
        };
        if out.code != 0 {
            return (vec![], 0);
        }
        let mut all = out.records();
        let total = all.len();
        all.truncate(MAX_FILES);
        (all, total)
    }

    /// 主干第一父提交线上最近的几个提交，带落地的改动、版本、三段名字和说明（git notes）。
    fn landings(&self) -> Fetched {
        let Some(_) = self.git.main_commit().map_err(|e| e.message)? else {
            return Ok(json!([]));
        };
        let n = format!("-n{}", self.landings.max(1));
        let args = [
            "log",
            &n,
            "--first-parent",
            "--notes=aigit",
            LANDING_FORMAT,
            MAIN_REF,
        ];
        let out = self.git.checked(&args).map_err(|e| e.message)?;
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        Ok(Value::Array(parse_landings(&text)))
    }

    /// 单独查某一次落地提交（用于超出最近 N 条的 `culprit`）。
    fn landing_of(&self, commit: &str) -> Result<Option<Value>, String> {
        let args = ["log", "-n1", "--notes=aigit", LANDING_FORMAT, commit];
        let out = self.git.run(&args).map_err(|e| e.message)?;
        if out.code != 0 {
            return Ok(None);
        }
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        Ok(parse_landings(&text).into_iter().next())
    }

    /// 要问的插件：登记了的，加上 `KNOWN_PLUGINS` 里 PATH 上有程序的。几个一起问。
    fn plugins(&self) -> BTreeMap<String, PluginState> {
        let mut names: BTreeSet<String> = KNOWN_PLUGINS.iter().map(|s| s.to_string()).collect();
        if let Ok(listed) = self.json(&["plugin", "ls"]) {
            for p in listed["plugins"].as_array().into_iter().flatten() {
                if let Some(name) = p["name"].as_str() {
                    names.insert(name.to_string());
                }
            }
        }
        names.remove(crate::NAME);
        std::thread::scope(|s| {
            let asked: Vec<_> = names
                .into_iter()
                .map(|name| s.spawn(move || (name.clone(), self.plugin(&name))))
                .collect();
            asked.into_iter().filter_map(|h| h.join().ok()).collect()
        })
    }

    fn plugin(&self, name: &str) -> PluginState {
        let program = format!("aigit-{name}{}", std::env::consts::EXE_SUFFIX);
        if on_path(&program).is_none() && on_path(&format!("aigit-{name}")).is_none() {
            return PluginState::Missing;
        }
        match self.json(&[name, "status"]) {
            Ok(v) if v["installed"] == false => PluginState::Missing,
            Ok(v) => PluginState::Ok(v),
            Err(e) => PluginState::Failed(e),
        }
    }
}

const LANDING_FORMAT: &str = "--format=%H%x1f%ct%x1f%an%x1f%ae%x1f%s%x1f%(trailers:key=Aigit-Change,valueonly,separator=%x1d)%x1f%(trailers:key=Aigit-Version,valueonly,separator=%x1d)%x1f%(trailers:key=Aigit-Machine,valueonly,separator=%x1d)%x1f%(trailers:key=Aigit-Agent,valueonly,separator=%x1d)%x1f%N%x1e";

fn last_trailer(raw: &str) -> Option<&str> {
    raw.split('\x1d').map(str::trim).rfind(|s| !s.is_empty())
}

fn parse_machine_trailer(raw: &str) -> (Option<&str>, Option<&str>) {
    match last_trailer(raw).and_then(|s| s.split_once(char::is_whitespace)) {
        Some((id, name)) if !id.is_empty() && !name.trim().is_empty() => {
            (Some(id), Some(name.trim()))
        }
        _ => (None, None),
    }
}

fn parse_landings(text: &str) -> Vec<Value> {
    let mut list = vec![];
    for rec in text.split('\x1e') {
        let f: Vec<&str> = rec.trim_start_matches('\n').split('\x1f').collect();
        if f.len() < 10 {
            continue;
        }
        let opt = |s: Option<&str>| s.map_or(Value::Null, |v| json!(v));
        let note = {
            let s = f[9].trim();
            if s.is_empty() { Value::Null } else { json!(s) }
        };
        let (machine_id, machine) = parse_machine_trailer(f[7]);
        let agent = last_trailer(f[8]);
        let who = if machine_id.is_some() || agent.is_some() {
            json!({
                "name": f[2],
                "email": f[3],
                "machine": machine,
                "machine_id": machine_id,
                "agent": agent,
            })
        } else {
            Value::Null
        };
        list.push(json!({
            "commit": f[0],
            "time": f[1].parse::<i64>().unwrap_or(0),
            "author": f[2],
            "subject": f[4],
            "change": opt(last_trailer(f[5])),
            "version": opt(last_trailer(f[6])),
            "who": who,
            "note": note,
        }));
    }
    list
}

fn show_cache_valid(
    cached_key: &str,
    want_key: &str,
    cached_show: &Value,
    fetched_at: Instant,
    local_dirs: Option<&BTreeSet<&str>>,
) -> bool {
    if cached_key != want_key || fetched_at.elapsed() >= SHOW_TTL {
        return false;
    }
    if let Some(dirs) = local_dirs
        && let Some(gone) = cached_show["dir"]["gone"].as_bool()
        && let Some(path) = cached_show["dir"]["path"].as_str()
    {
        let present = dirs.contains(path);
        if (!gone && !present) || (gone && present) {
            return false;
        }
    }
    true
}

fn prune_culprits(cache: &mut HashMap<String, Value>, active: &BTreeMap<String, Value>) {
    if cache.len() > MAX_CULPRITS {
        cache.retain(|k, _| active.contains_key(k));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn show_cache_invalidates_when_local_dir_flips_or_ttl_expires() {
        let show_live = json!({"dir": {"path": "/w/a", "gone": false}});
        let show_gone = json!({"dir": {"path": "/w/a", "gone": true}});
        let with_a: BTreeSet<&str> = ["/w/a"].into_iter().collect();
        let empty: BTreeSet<&str> = BTreeSet::new();
        let now = Instant::now();
        assert!(show_cache_valid("k", "k", &show_live, now, Some(&with_a)));
        assert!(
            !show_cache_valid("k", "k", &show_live, now, Some(&empty)),
            "本地目录消失后应立即失效"
        );
        assert!(
            !show_cache_valid("k", "k", &show_gone, now, Some(&with_a)),
            "已消失目录重新出现后应立即失效"
        );
        let expired = now.checked_sub(SHOW_TTL + Duration::from_secs(1));
        if let Some(old) = expired {
            assert!(!show_cache_valid("k", "k", &show_live, old, Some(&with_a)));
        }
    }

    #[test]
    fn culprits_cache_is_pruned_above_limit() {
        let mut cache = HashMap::new();
        for i in 0..(MAX_CULPRITS + 20) {
            cache.insert(format!("{i:08x}"), json!({"commit": format!("{i:08x}")}));
        }
        let mut active = BTreeMap::new();
        active.insert("00000001".to_string(), json!({"commit": "00000001"}));
        prune_culprits(&mut cache, &active);
        assert_eq!(cache.len(), 1);
        assert!(cache.contains_key("00000001"));
    }
}
