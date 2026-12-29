//! 拿数据：只经 aigit、各插件的命令和 JSON，加上读主干的 git 命令。不整理，整理在 `view`。

mod plugins;

use self::plugins::PluginCache;
use aigit_plugin_kit::git::{Git, MAIN_REF};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::time::Duration;

pub use crate::cmd::{Fetched, Ran, aigit_command, aigit_json, run_aigit, run_aigit_raw};

/// 不登记在 `aigit.status` 里也要问一问的插件（比如合并驱动只登记在
/// git 的配置里）。PATH 上没有这个程序就算没装。
pub const KNOWN_PLUGINS: [&str; 5] = ["agent", "test", "crosscheck", "bigfile", "mergedriver"];

/// 一个改动最多列多少个文件。
const MAX_FILES: usize = 200;
/// `Cache.culprits` 上限，超出时按当前在用集裁剪。
const MAX_CULPRITS: usize = 256;
/// 单个合并步展开的侧边提交上限（避免异常巨大的外部合并撑爆总览）。
const MAX_SIDE_PER_STEP: usize = 256;

/// 一个插件问到的情况。
#[derive(Debug, Clone, PartialEq)]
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

/// 跨几次拿数据留着的：本机机器号、版本的文件、旧 culprit 提交，没变就不重拿。
#[derive(Default)]
pub struct Cache {
    machine: Option<String>,
    files: HashMap<String, (Vec<String>, usize)>,
    culprits: HashMap<String, Value>,
    plugins: PluginCache,
    /// 上一次推送给页面的总览（去掉了 `time`），避免每次重解析 JSON。
    pub(crate) comparable: Option<Value>,
    pub(crate) work: crate::work::Cache,
    pub(crate) work_comparable: Option<Value>,
}

impl Source {
    fn json(&self, args: &[&str]) -> Fetched {
        aigit_json(&self.cwd, args, self.timeout)
    }

    fn request(&self, request: &[u8]) -> Fetched {
        run_aigit(&self.cwd, &["request"], Some(request), self.timeout)?.into_json()
    }

    /// 主干上记着的问题和还没记的候选（`aigit-issue`）。
    pub fn issues(&self) -> Value {
        self.ask(&["issue", "list", "--all", "--main"])
    }

    /// 插件的回答原样给页面；没答成的也说成 `ok: false`。
    pub(crate) fn ask(&self, args: &[&str]) -> Value {
        match run_aigit(&self.cwd, args, None, self.timeout) {
            Ok(ran) if ran.value.is_object() => ran.value,
            Ok(ran) => json!({"ok": false, "message": ran.message()}),
            Err(message) => json!({"ok": false, "message": message}),
        }
    }

    /// 拿一遍。各条命令的错误留在各自的位置上，不让一条坏了全都没有。
    pub fn fetch(&self, cache: &mut Cache, plugins: Option<BTreeMap<String, PluginState>>) -> Raw {
        if cache.machine.is_none()
            && let Ok(main) = self.request(br#"{"protocol":2,"op":"main"}"#)
            && let Some(id) = main["machine"].as_str().filter(|s| !s.is_empty())
        {
            cache.machine = Some(id.to_string());
        }
        let mut raw = Raw {
            machine: cache.machine.clone(),
            ..Raw::default()
        };
        raw.plugins = std::thread::scope(|s| {
            let plugins = s.spawn(|| {
                plugins.unwrap_or_else(|| {
                    self.refresh_plugins(&mut cache.plugins, true);
                    cache.plugins.states()
                })
            });
            raw.changes = Some(self.request(
                br#"{"protocol":2,"op":"changes","open":true,"with":["dir","conflicts"]}"#,
            ));
            raw.dirs = Some(self.json(&["dirs"]));
            raw.queue = Some(self.json(&["queue", "ls"]));
            raw.landings = Some(self.landings());
            plugins.join().unwrap_or_default()
        });
        self.fetch_files(&mut raw, cache);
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
        let open: BTreeSet<_> = raw
            .changes
            .as_ref()
            .and_then(|r| r.as_ref().ok())
            .and_then(|v| v["changes"].as_array())
            .into_iter()
            .flatten()
            .filter_map(|c| c["id"].as_str())
            .collect();
        let mut needed = BTreeSet::new();
        if let Some(PluginState::Ok(test)) = raw.plugins.get("test") {
            for f in test["failures"].as_array().into_iter().flatten() {
                if let Some(commit) = f["culprit"]["commit"].as_str() {
                    needed.insert(commit.to_string());
                }
            }
        }
        if let Some(PluginState::Ok(cc)) = raw.plugins.get("crosscheck") {
            for h in cc["hits"].as_array().into_iter().flatten() {
                if h["active"] != true {
                    continue;
                }
                let closed = h["other"].as_str().is_some_and(|id| !open.contains(id));
                if closed && let Some(commit) = h["other_landing"].as_str() {
                    needed.insert(commit.to_string());
                }
            }
        }
        for commit in needed {
            if recent.contains(&commit)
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

    /// 只为还没见过的版本查文件，所有版本的提交和基线一次交给 Git。
    fn fetch_files(&self, raw: &mut Raw, cache: &mut Cache) {
        let Some(Ok(answer)) = &raw.changes else {
            return;
        };
        let open: BTreeMap<_, _> = answer["changes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| {
                let version = &c["latest"];
                Some((version["commit"].as_str()?, version["base"].as_str()?))
            })
            .collect();
        let mut input = String::new();
        for (commit, base) in &open {
            if !cache.files.contains_key(*commit) {
                input.push_str(&format!("{commit} {base}\n"));
            }
        }
        if !input.is_empty()
            && let Ok(out) = self.git.run_input(
                &[
                    "diff-tree",
                    "--stdin",
                    "--always",
                    "--format=%x00%H",
                    "-r",
                    "--name-only",
                    "-z",
                ],
                Some(input.as_bytes()),
            )
            && out.code == 0
        {
            read_file_batches(&out.stdout, &mut cache.files);
        }
        for commit in open.keys() {
            if let Some(files) = cache.files.get(*commit) {
                raw.files.insert((*commit).to_owned(), files.clone());
            }
        }
        if cache.files.len() > 4 * open.len().max(16) {
            cache.files.retain(|k, _| open.contains_key(k.as_str()));
        }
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

    /// 检查插件快照。回答有变化时才重新整理总览。
    pub fn poll_plugins(&self, cache: &mut Cache) -> Option<BTreeMap<String, PluginState>> {
        self.refresh_plugins(&mut cache.plugins, false)
            .then(|| cache.plugins.states())
    }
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

/// 每条提交记录以额外的 NUL 开始，文件名不会和提交号混淆。
/// Git 在首个文件名之前另写一个换行，去掉这一个，文件名本身的换行照留。
fn read_file_batches(data: &[u8], cache: &mut HashMap<String, (Vec<String>, usize)>) {
    let text = String::from_utf8_lossy(data);
    for record in text.trim_start_matches('\0').split("\0\0") {
        let mut fields = record.split_terminator('\0');
        let Some(commit) = fields.next() else {
            continue;
        };
        let mut files = Vec::new();
        let mut total = 0;
        for file in fields {
            if total < MAX_FILES {
                let name = if total == 0 {
                    file.strip_prefix('\n').unwrap_or(file)
                } else {
                    file
                };
                files.push(name.to_owned());
            }
            total += 1;
        }
        cache.insert(commit.to_owned(), (files, total));
    }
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
    fn batch_uses_nul_boundaries_even_for_oid_and_newline_filenames() {
        let mut files = HashMap::new();
        read_file_batches(b"\0one\0\n\nfile\0two\0\0two\0\0three\0\ng\0", &mut files);
        assert_eq!(
            files["one"],
            (vec!["\nfile".to_owned(), "two".to_owned()], 2)
        );
        assert_eq!(files["two"], (Vec::new(), 0));
        assert_eq!(files["three"], (vec!["g".to_owned()], 1));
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
