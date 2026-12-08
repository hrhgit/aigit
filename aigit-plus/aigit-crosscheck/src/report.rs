//! `aigit crosscheck status`：记下的命中，和落地之后测试真坏的情况对照。
//!
//! 对照每次现算，不存：优先读 `aigit test status --json` 的结构化归因，并结合主干第一父提交线上
//! `refs/notes/aigit` 的 `tests: pass` / `tests: fail` 记录（支持 `culprit: <提交>` 或失败段落中的提交号）。

use crate::aigit;
use crate::git::{MainCommit, Repo};
use crate::state::{self, Hit};
use crate::{Result, check, short_id};
use serde::Serialize;
use std::collections::HashSet;

/// 往回看主干的多少个提交。
const LOG_LIMIT: usize = 1000;

/// 一条命中加上对照的结果。
#[derive(Debug, Serialize)]
pub struct HitView {
    #[serde(flatten)]
    pub hit: Hit,
    /// 给人看的一句话。
    pub text: String,
    /// `change` 在命中之后第一次落地的主干提交；还没落地是 `null`。
    pub landing: Option<String>,
    pub landed_at: Option<i64>,
    /// 比落地早多少秒发现（落地时间减第一次看到的时间）。
    pub lead_secs: Option<i64>,
    /// 落地之后第一条测试结果：`pass`、`fail`，还没测是 `null`。
    pub tests: Option<String>,
    /// `other` 在命中之后第一次落地的主干提交；`other` 为 `null` 或还没落地是 `null`。
    pub other_landing: Option<String>,
    pub other_landed_at: Option<i64>,
    /// 比 `other` 落地早多少秒发现（`other` 落地时间减第一次看到的时间）。
    pub other_lead_secs: Option<i64>,
    /// `other` 落地之后第一条测试结果：`pass`、`fail`，还没测是 `null`。
    pub other_tests: Option<String>,
    /// 测试失败并且怪到了这条命中两方任一次落地（“源自”它）：命中的确坏了。
    pub blamed: bool,
}

/// 某一类 `within` 的计数，口径和 `Summary` 一样。
#[derive(Debug, Default, Serialize)]
pub struct WithinSummary {
    pub hits: usize,
    pub tested: usize,
    pub blamed: usize,
}

/// 名字命中按 `within` 分的计数。
#[derive(Debug, Default, Serialize)]
pub struct ByWithin {
    pub code: WithinSummary,
    pub comment: WithinSummary,
    pub string: WithinSummary,
}

#[derive(Debug, Default, Serialize)]
pub struct Summary {
    pub hits: usize,
    pub active: usize,
    /// 会被坏到的一方已经落地的。
    pub landed: usize,
    /// 落地之后有测试结果的。
    pub tested: usize,
    /// 落地之后测试失败的。
    pub failed: usize,
    /// 测试失败并怪到这次落地的。
    pub blamed: usize,
    /// 测试怪到的落地一共几次。
    pub blamed_landings: usize,
    /// 测试怪到了、但事先没有命中的落地。
    pub missed: Vec<String>,
    /// 名字命中按 `within`（`code`、`comment`、`string`）分的计数。
    pub by_within: ByWithin,
}

#[derive(Debug, Serialize)]
pub struct AlarmView {
    pub kind: String,
    pub text: String,
    pub since: i64,
}

#[derive(Debug, Serialize)]
pub struct Status {
    pub ok: bool,
    pub installed: bool,
    /// 提示开关（`aigit-crosscheck.tell`，默认开）。
    pub tell: bool,
    pub checked_main: Option<String>,
    pub checked_at: Option<i64>,
    pub recovered: bool,
    pub rules: Vec<String>,
    pub problems: Vec<String>,
    pub alarms: Vec<AlarmView>,
    pub held: Vec<serde_json::Value>,
    pub summary: Summary,
    pub hits: Vec<HitView>,
}

pub fn collect(repo: &Repo) -> Result<Status> {
    let st = state::load(repo);
    let log = repo.main_log(LOG_LIMIT)?;
    let blamed_set = blamed_landings(repo, &log);
    let mut hits = Vec::new();
    let mut s = Summary::default();
    let mut hit_landings = HashSet::new();
    for h in st.hits {
        let v = view(h, &log, &blamed_set);
        s.hits += 1;
        s.active += v.hit.active as usize;
        if let Some(l) = &v.landing {
            s.landed += 1;
            hit_landings.insert(l.clone());
        }
        if let Some(l) = &v.other_landing {
            hit_landings.insert(l.clone());
        }
        s.tested += v.tests.is_some() as usize;
        s.failed += (v.tests.as_deref() == Some("fail")) as usize;
        s.blamed += v.blamed as usize;
        if let Some(bucket) = match v.hit.within.as_deref() {
            Some("code") => Some(&mut s.by_within.code),
            Some("comment") => Some(&mut s.by_within.comment),
            Some("string") => Some(&mut s.by_within.string),
            _ => None,
        } {
            bucket.hits += 1;
            bucket.tested += v.tests.is_some() as usize;
            bucket.blamed += v.blamed as usize;
        }
        hits.push(v);
    }
    s.blamed_landings = blamed_set.len();
    s.missed = log
        .iter()
        .filter(|c| blamed_set.contains(&c.commit) && !hit_landings.contains(&c.commit))
        .map(|c| c.commit.clone())
        .collect();
    let (rules, _) = crate::unique::load_rules(repo)?;
    let alarm_since = st.checked_at.unwrap_or_else(crate::now);
    let alarms = st
        .problems
        .iter()
        .map(|p| AlarmView {
            kind: "config".to_string(),
            text: p.clone(),
            since: alarm_since,
        })
        .collect();
    Ok(Status {
        ok: true,
        installed: repo.on_event(crate::NAME)?,
        tell: repo.config_bool("aigit-crosscheck.tell", true)?,
        checked_main: st.checked_main,
        checked_at: st.checked_at,
        recovered: st.recovered,
        rules: rules.into_iter().map(|r| r.name).collect(),
        problems: st.problems,
        alarms,
        held: vec![],
        summary: s,
        hits,
    })
}

/// 一次落地：主干提交、落地时间、比落地早多少秒发现、落地之后第一条测试结果。
type Landing = (Option<String>, Option<i64>, Option<i64>, Option<String>);

/// 找 `change` 在 `since` 之后最早的一次落地，以及该次落地之后第一条 `tests:` 说明。
fn landing_of(log: &[MainCommit], change: &str, since: i64) -> Landing {
    // log 最新的在前；找命中之后最早的一次落地。
    let Some(idx) = log
        .iter()
        .rposition(|c| c.change.as_deref() == Some(change) && c.time >= since)
    else {
        return Landing::default();
    };
    let tests = log[..=idx].iter().rev().find_map(|c| {
        c.note.lines().find_map(|l| {
            let l = l.trim();
            l.strip_prefix("tests:").map(|r| {
                if r.trim_start().starts_with("fail") {
                    "fail".to_string()
                } else {
                    "pass".to_string()
                }
            })
        })
    });
    let c = &log[idx];
    (
        Some(c.commit.clone()),
        Some(c.time),
        Some(c.time - since),
        tests,
    )
}

fn view(hit: Hit, log: &[MainCommit], blamed: &HashSet<String>) -> HitView {
    let (landing, landed_at, lead_secs, tests) = landing_of(log, &hit.change, hit.first_seen);
    let (other_landing, other_landed_at, other_lead_secs, other_tests) = match &hit.other {
        Some(o) => landing_of(log, o, hit.first_seen),
        None => Landing::default(),
    };
    let blamed = [&landing, &other_landing]
        .into_iter()
        .any(|l| l.as_ref().is_some_and(|l| blamed.contains(l)));
    HitView {
        text: check::describe(&hit),
        landing,
        landed_at,
        lead_secs,
        tests,
        other_landing,
        other_landed_at,
        other_lead_secs,
        other_tests,
        blamed,
        hit,
    }
}

/// 优先从 `aigit test status --json` 读取结构化归因提交，并补充主干 `tests: fail` 笔记段落中指到的提交
/// （支持结构化 `culprit: <提交>` / `tests-culprit: <提交>` 字段与失败块中的提交短号，不依赖中文措辞）。
fn blamed_landings(repo: &Repo, log: &[MainCommit]) -> HashSet<String> {
    let mut res = HashSet::new();
    for id in aigit::test_blamed_commits(repo) {
        if let Some(full) = resolve_commit(log, &id) {
            res.insert(full);
        }
    }
    for c in log {
        for para in c.note.split("\n\n") {
            let mut lines = para.lines().map(str::trim).filter(|l| !l.is_empty());
            let Some(head) = lines.next() else { continue };
            if !head.starts_with("tests: fail") {
                continue;
            }
            for line in lines {
                if let Some(id) = structured_culprit(line) {
                    if let Some(full) = resolve_commit(log, id) {
                        res.insert(full);
                    }
                    continue;
                }
                for token in hex_commit_tokens(line) {
                    if let Some(full) = resolve_commit(log, token) {
                        res.insert(full);
                    }
                }
            }
        }
    }
    res
}

/// 识别结构化非散文键：`culprit: <hex>`、`tests-culprit: <hex>`、`culprit=<hex>`。
fn structured_culprit(line: &str) -> Option<&str> {
    let trimmed = line.trim_start_matches(['-', '*', ' ']);
    let lower = trimmed.to_ascii_lowercase();
    let rest_idx = if lower.starts_with("tests-culprit:") {
        "tests-culprit:".len()
    } else if lower.starts_with("culprit:") {
        "culprit:".len()
    } else if lower.starts_with("culprit=") {
        "culprit=".len()
    } else {
        return None;
    };
    let val = trimmed[rest_idx..].trim();
    let hex_len = val.bytes().take_while(|b| b.is_ascii_hexdigit()).count();
    (7..=40).contains(&hex_len).then_some(&val[..hex_len])
}

/// 抽取一行里由非字母数字字符分隔、长度为 7..=40 的小写十六进制提交号候选。
fn hex_commit_tokens(line: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_alphanumeric() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_alphanumeric() {
                i += 1;
            }
            let tok = &line[start..i];
            if (7..=40).contains(&tok.len())
                && tok
                    .bytes()
                    .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
            {
                out.push(tok);
            }
        } else {
            i += 1;
        }
    }
    out
}

/// 把完整或前缀提交号解析成 `log` 里唯一对应的完整提交号。
fn resolve_commit(log: &[MainCommit], prefix: &str) -> Option<String> {
    let prefix = prefix.trim();
    if prefix.len() < 7 {
        return None;
    }
    let mut matches = log.iter().filter(|x| x.commit.starts_with(prefix));
    let first = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    Some(first.commit.clone())
}

/// 给人看的 `status`。
pub fn render_text(s: &Status) -> String {
    let mut out = vec![format!(
        "aigit-crosscheck：{}，提示开关{}",
        if s.installed {
            "已登记"
        } else {
            "没有登记（aigit crosscheck install）"
        },
        if s.tell { "开" } else { "关" }
    )];
    match (&s.checked_main, s.checked_at) {
        (Some(m), Some(_)) => out.push(format!("上次检查时主干在 {}", short_id(m))),
        _ => out.push("还没检查过".to_string()),
    }
    if s.recovered {
        out.push("记录读不出来，从头记了".to_string());
    }
    if !s.rules.is_empty() {
        out.push(format!("唯一编号规则：{}", s.rules.join("、")));
    }
    for p in &s.problems {
        out.push(format!("问题：{p}"));
    }
    let m = &s.summary;
    out.push(format!(
        "命中 {} 条（还在 {}），落地了 {}，测了 {}，测试失败 {}，怪到这次落地 {}；测试怪到的落地 {} 次，事先没命中 {} 次",
        m.hits,
        m.active,
        m.landed,
        m.tested,
        m.failed,
        m.blamed,
        m.blamed_landings,
        m.missed.len()
    ));
    let w = &m.by_within;
    let within: Vec<String> = [
        ("code", &w.code),
        ("comment", &w.comment),
        ("string", &w.string),
    ]
    .iter()
    .map(|(k, b)| format!("{k} {}（测 {} / 怪 {}）", b.hits, b.tested, b.blamed))
    .collect();
    out.push(format!("按位置（名字命中）：{}", within.join("，")));
    for v in &s.hits {
        let within = v
            .hit
            .within
            .as_deref()
            .map(|w| format!("[{w}] "))
            .unwrap_or_default();
        let mut line = format!(
            "- [{}] {}改动 {}：{}",
            if v.hit.active { "在" } else { "过" },
            within,
            short_id(&v.hit.change),
            v.text
        );
        let sides = [
            ("落地", &v.landing, &v.tests),
            ("另一方落地", &v.other_landing, &v.other_tests),
        ];
        for (what, landing, tests) in sides {
            if let Some(l) = landing {
                let tests = tests
                    .as_ref()
                    .map_or("还没测".into(), |t| format!("测试 {t}"));
                line.push_str(&format!("；{what} {}，{tests}", short_id(l)));
            }
        }
        if v.blamed {
            line.push_str("，坏了怪到它");
        }
        out.push(line);
    }
    out.join("\n")
}
