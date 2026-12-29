//! 拿数据：只经 aigit、各插件的命令和 JSON，加上读主干的 git 命令。不整理，整理在 `view`。

use aigit_plugin_kit::aigit::PluginLocator;
use aigit_plugin_kit::git::{Git, MAIN_REF};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub use crate::cmd::{Fetched, Ran, aigit_command, aigit_json, run_aigit, run_aigit_raw};

/// 不登记在 `aigit.status` 里也要问一问的插件（比如合并驱动只登记在
/// git 的配置里）。PATH 上没有这个程序就算没装。
pub const KNOWN_PLUGINS: [&str; 5] = ["agent", "test", "crosscheck", "bigfile", "mergedriver"];

/// 一个改动最多列多少个文件。
const MAX_FILES: usize = 200;
/// `Cache.shows` 单条最长留多久：即使无新事件且 `ls` 字段未变，到期也会重拉，防止 `dir.gone` 等漂移。
const SHOW_TTL: Duration = Duration::from_secs(60);
/// `Cache.culprits` 上限，超出时按当前在用集裁剪。
const MAX_CULPRITS: usize = 256;
/// 单个合并步展开的侧边提交上限（避免异常巨大的外部合并撑爆总览）。
const MAX_SIDE_PER_STEP: usize = 256;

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
    /// aigit 命令在哪个目录里跑：`aigit web start` 时所在的工作目录（`aigit agent status --summary`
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
    pub(crate) work: crate::work::Cache,
    pub(crate) work_comparable: Option<Value>,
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

impl Source {
    fn json(&self, args: &[&str]) -> Fetched {
        aigit_json(&self.cwd, args, self.timeout)
    }

    /// 各宿主能用的模型和思考强度，发任务卡的表单打开时才问。
    pub fn models(&self) -> Value {
        self.ask(&["agent", "models"])
    }

    /// 主干上记着的问题和还没记的候选（`aigit-issue`）。
    pub fn issues(&self) -> Value {
        self.ask(&["issue", "list", "--all", "--main"])
    }

    /// 插件的回答原样给页面；没答成的也说成 `ok: false`。
    fn ask(&self, args: &[&str]) -> Value {
        match run_aigit(&self.cwd, args, None, self.timeout) {
            Ok(ran) if ran.value.is_object() => ran.value,
            Ok(ran) => json!({"ok": false, "message": ran.message()}),
            Err(message) => json!({"ok": false, "message": message}),
        }
    }

    /// 拿一遍。各条命令的错误留在各自的位置上，不让一条坏了全都没有。
    pub fn fetch(&self, cache: &mut Cache) -> Raw {
        if cache.machine.is_none()
            && let Ok(ran) = run_aigit(
                &self.cwd,
                &["request"],
                Some(br#"{"protocol":2,"op":"main"}"#),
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

    /// 主干最近几步的提交：按第一父提交线的步排先后，同一步里由合并提交带进来的
    /// 侧边提交跟在那一步下面，带落地的改动、版本、三段名字和说明（git notes）。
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
        let steps = parse_landings_with_parents(&text);
        let side_n = format!("-n{}", self.landings.max(MAX_SIDE_PER_STEP));
        let mut list = Vec::with_capacity(steps.len());
        for (entry, parents) in steps {
            list.push(entry);
            if parents.len() > 1 {
                let mut side_args: Vec<&str> = vec![
                    "log",
                    "--topo-order",
                    &side_n,
                    "--notes=aigit",
                    LANDING_FORMAT,
                ];
                side_args.extend(parents[1..].iter().map(String::as_str));
                side_args.extend(["--not", &parents[0]]);
                let side_out = self.git.checked(&side_args).map_err(|e| e.message)?;
                let side_text = String::from_utf8_lossy(&side_out.stdout).into_owned();
                list.extend(
                    parse_landings_with_parents(&side_text)
                        .into_iter()
                        .map(|(v, _)| v),
                );
            }
        }
        Ok(Value::Array(list))
    }

    /// 单独查某一次落地提交（用于超出最近 N 条的 `culprit`）。
    fn landing_of(&self, commit: &str) -> Result<Option<Value>, String> {
        let args = ["log", "-n1", "--notes=aigit", LANDING_FORMAT, commit];
        let out = self.git.run(&args).map_err(|e| e.message)?;
        if out.code != 0 {
            return Ok(None);
        }
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        Ok(parse_landings_with_parents(&text)
            .into_iter()
            .next()
            .map(|(v, _)| v))
    }

    /// 只问登记了 status 的插件和已知支持 status 的程序。落地检查和事件处理可以只读标准输入。
    fn plugins(&self) -> BTreeMap<String, PluginState> {
        let mut names: BTreeSet<String> = KNOWN_PLUGINS.iter().map(|s| s.to_string()).collect();
        if let Ok(listed) = self.json(&["plugin", "ls"]) {
            for p in listed["plugins"].as_array().into_iter().flatten() {
                if p["point"] == "status"
                    && let Some(name) = p["name"].as_str().filter(|n| !n.is_empty())
                {
                    names.insert(name.to_string());
                }
            }
        }
        names.remove(crate::NAME);
        let locator = &PluginLocator::load(&self.git);
        std::thread::scope(|s| {
            let asked: Vec<_> = names
                .into_iter()
                .map(|name| s.spawn(move || (name.clone(), self.plugin(&name, locator))))
                .collect();
            asked.into_iter().filter_map(|h| h.join().ok()).collect()
        })
    }

    fn plugin(&self, name: &str, locator: &PluginLocator) -> PluginState {
        if locator.find(name).is_none() {
            return PluginState::Missing;
        }
        let status = match name {
            "agent" => self.json(&["agent", "status", "--summary"]),
            _ => self.json(&[name, "status"]),
        };
        match status {
            Ok(v) if v["installed"] == false && !plugin_has_live_state(&v) => PluginState::Missing,
            Ok(v) => PluginState::Ok(v),
            Err(e) => PluginState::Failed(e),
        }
    }
}

/// 插件虽然回报 `installed: false`，只要它有活跃警报或留存话，就不按 Missing 丢弃。
fn plugin_has_live_state(v: &Value) -> bool {
    let non_empty = |k: &str| v[k].as_array().is_some_and(|a| !a.is_empty());
    non_empty("alarms") || non_empty("held")
}

const LANDING_FORMAT: &str = "--format=%H%x1f%P%x1f%ct%x1f%an%x1f%ae%x1f%s%x1f%(trailers:key=Aigit-Change,valueonly,separator=%x1d)%x1f%(trailers:key=Aigit-Version,valueonly,separator=%x1d)%x1f%(trailers:key=Aigit-Machine,valueonly,separator=%x1d)%x1f%(trailers:key=Aigit-Agent,valueonly,separator=%x1d)%x1f%N%x1e";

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

fn parse_landings_with_parents(text: &str) -> Vec<(Value, Vec<String>)> {
    let mut list = vec![];
    for rec in aigit_plugin_kit::git::split_log_records(text) {
        let f: Vec<&str> = rec.split('\x1f').collect();
        if f.len() < 11 {
            continue;
        }
        let parents: Vec<String> = f[1].split_whitespace().map(str::to_string).collect();
        let opt = |s: Option<&str>| s.map_or(Value::Null, |v| json!(v));
        let note = {
            let s = f[10].trim();
            if s.is_empty() { Value::Null } else { json!(s) }
        };
        let (machine_id, machine) = parse_machine_trailer(f[8]);
        let agent = last_trailer(f[9]);
        let who = if machine_id.is_some() || agent.is_some() {
            json!({
                "name": f[3],
                "email": f[4],
                "machine": machine,
                "machine_id": machine_id,
                "agent": agent,
            })
        } else {
            Value::Null
        };
        let entry = json!({
            "commit": f[0],
            "time": f[2].parse::<i64>().unwrap_or(0),
            "author": f[3],
            "subject": f[5],
            "change": opt(last_trailer(f[6])),
            "version": opt(last_trailer(f[7])),
            "who": who,
            "note": note,
        });
        list.push((entry, parents));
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

    #[test]
    fn installed_false_with_live_alarms_or_held_is_not_treated_as_missing() {
        assert!(!plugin_has_live_state(&json!({
            "ok": true, "installed": false, "alarms": [], "held": []
        })));
        assert!(plugin_has_live_state(&json!({
            "ok": true, "installed": false,
            "alarms": [{"kind": "failing", "text": "x", "since": 1}],
            "held": []
        })));
        assert!(plugin_has_live_state(&json!({
            "ok": true, "installed": false,
            "alarms": [],
            "held": [{"key": "k", "dir": "/w", "reason": "no_agent", "since": 1}]
        })));
    }
}
