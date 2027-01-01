//! `aigit crosscheck status`：记下的命中，和落地之后测试真坏的情况对照。
//!
//! 对照从主干算出，`--json` 的回答在依据没变时复用上次的（`aigit_plugin_kit::snapshot`）：读主干最近 1000 步（含合并提交带进来的侧边落地）上 `refs/notes/aigit` 里 `tests` 来源的最后一段
//! （经 `aigit_plugin_kit::notes` 统一解析 `tests: pass` / `tests: fail` 及结构化 `culprit: <提交>`），
//! 不嵌套调用 `aigit test status`。

use crate::git::{MAIN_REF, MainCommit, Repo};
use crate::state::{self, Hit};
use crate::{Result, check, short_id};
use aigit_plugin_kit::aigit::RegistrationReport;
use aigit_plugin_kit::fix::{self, HeldNotice};
use aigit_plugin_kit::{notes, snapshot};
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
    pub registration: RegistrationReport,
    /// 提示开关（`aigit-crosscheck.tell`，默认开）。
    pub tell: bool,
    pub checked_main: Option<String>,
    pub checked_at: Option<i64>,
    pub recovered: bool,
    pub rules: Vec<String>,
    pub problems: Vec<String>,
    pub alarms: Vec<AlarmView>,
    pub held: Vec<HeldNotice>,
    pub summary: Summary,
    pub hits: Vec<HitView>,
}

/// `status --json` 的回答：依据没变就用上次的，不再重读主干历史。
pub fn answer(repo: &Repo) -> Result<serde_json::Value> {
    let inputs = snapshot::Inputs {
        refs: &[MAIN_REF, notes::NOTES_REF],
        // fix 独立重试，跟进状态变化也要让快照失效。
        files: vec![state::path(repo), repo.data_dir.join("fix/state.json")],
        locks: vec![],
    };
    snapshot::answer(repo, &repo.state_dir, inputs, || {
        Ok(snapshot::Answer {
            value: serde_json::to_value(collect(repo)?)?,
            keep: true,
        })
    })
}

pub fn collect(repo: &Repo) -> Result<Status> {
    let (st, _) = state::load(repo, false)?;
    let log = repo.main_log(LOG_LIMIT)?;
    let blamed_set = blamed_landings(&log);
    let all_dirs: Vec<String> = crate::peer::collect_dirs(&st.hits, &[])
        .into_iter()
        .map(str::to_string)
        .collect();
    let dir_refs: Vec<&str> = all_dirs.iter().map(String::as_str).collect();
    let mut hits = Vec::new();
    let mut s = Summary::default();
    let mut hit_landings = HashSet::new();
    for h in st.hits {
        let v = view(h, &log, &blamed_set, &dir_refs);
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
        if v.hit.kind == "name"
            && let Some(bucket) = match v.hit.within.as_deref() {
                Some("code") => Some(&mut s.by_within.code),
                Some("comment") => Some(&mut s.by_within.comment),
                Some("string") => Some(&mut s.by_within.string),
                _ => None,
            }
        {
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
    let (rules, problems) = crate::unique::load_rules(repo)?;
    let fallback_since = st.checked_at.unwrap_or_else(crate::now);
    let alarms = problems
        .iter()
        .map(|p| AlarmView {
            kind: "config".to_string(),
            text: p.clone(),
            since: st.problem_since.get(p).copied().unwrap_or(fallback_since),
        })
        .collect();
    let registration = repo.check_points(
        crate::NAME,
        crate::REGISTER_POINTS,
        "aigit crosscheck install",
    )?;
    Ok(Status {
        ok: true,
        installed: registration.complete,
        registration,
        tell: repo.config_bool("aigit-crosscheck.tell", true)?,
        checked_main: st.checked_main,
        checked_at: st.checked_at,
        recovered: st.recovered,
        rules: rules.into_iter().map(|r| r.name).collect(),
        problems,
        alarms,
        held: fix::held(repo, "crosscheck")?,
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
    let tests = log[..=idx]
        .iter()
        .rev()
        .find_map(|c| notes::parse_tests_note(&c.note).map(|n| n.outcome.as_str().to_string()));
    let c = &log[idx];
    (
        Some(c.commit.clone()),
        Some(c.time),
        Some(c.time - since),
        tests,
    )
}

fn view(hit: Hit, log: &[MainCommit], blamed: &HashSet<String>, all_dirs: &[&str]) -> HitView {
    let (landing, landed_at, lead_secs, tests) = landing_of(log, &hit.change, hit.first_seen);
    let (other_landing, other_landed_at, other_lead_secs, other_tests) = match &hit.other {
        Some(o) => landing_of(log, o, hit.first_seen),
        None => Landing::default(),
    };
    let blamed = [&landing, &other_landing]
        .into_iter()
        .any(|l| l.as_ref().is_some_and(|l| blamed.contains(l)));
    HitView {
        text: check::describe_with(&hit, all_dirs),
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

/// 从主干 `refs/notes/aigit` 的最新 `tests:` 段落读取失败归因提交（由 `aigit_plugin_kit::notes` 统一解析）。
fn blamed_landings(log: &[MainCommit]) -> HashSet<String> {
    let mut res = HashSet::new();
    for c in log {
        let Some(parsed) = notes::parse_tests_note(&c.note) else {
            continue;
        };
        for id in parsed.culprits {
            if let Some(full) = resolve_commit(log, &id) {
                res.insert(full);
            }
        }
    }
    res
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
        s.registration.format_status(),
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
    for h in &s.held {
        let dir = h.dir.as_deref().unwrap_or("找不到工作目录");
        out.push(format!("没交出去的话（{dir}，{}）：\n{}", h.reason, h.text));
    }
    out.join("\n")
}
