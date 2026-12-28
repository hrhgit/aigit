//! Words about the queue for the commands that act on one request
//! (`queue cancel`, `queue retry`, `queue wait`) and for the alarms `aigit
//! status` lists.
use crate::text::{entry_line, s, short};
use crate::workdir::items;
use aigit_core::error::Error;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// How many alarms of one plugin `aigit status` lists; it counts the rest.
const SHOWN: usize = 3;

/// What became of a request, said for someone who wanted it taken back
/// and did not get that; `None` when it is taken back.
fn not_canceled(e: &Value) -> Option<String> {
    let n = &e["entry"];
    let state = s(&e["state"]);
    let why = s(&e["detail"]["message"]);
    let why = match why.is_empty() {
        true => String::new(),
        false => format!("：{why}"),
    };
    Some(match state {
        "canceled" => return None,
        "landed" => format!("第 {n} 号已经落地了，取消不了（landed）"),
        "rejected" => format!("第 {n} 号已经被拒了，不用取消（rejected）{why}"),
        "noop" => format!("第 {n} 号没有要落的内容，已经结束了（noop）"),
        other => format!("第 {n} 号现在是 {other}，没有取消"),
    })
}

/// What `queue wait` found when it stopped waiting (it did not end in an
/// error: landed, already on main, told to wait, or still in line).
pub(crate) fn waited(r: &Value) -> String {
    let line = entry_line(&r["entry"]);
    if r["timed_out"] == true {
        return format!("等到时限还没离开队列：{line}");
    }
    line
}

/// The answer to `queue cancel`, and the exit code: the request when it is
/// taken back (0); when it is not (1), an error that says why, with the
/// request as it is in `data`. The request's fields stay at the top too, as
/// they were before this answered with an error (fields are only added),
/// but for `message`, which says why: the request's own is in `data`.
pub(crate) fn canceled(e: Value) -> (Value, String, i32) {
    let Some(why) = not_canceled(&e) else {
        let text = entry_line(&e);
        return (e, text, 0);
    };
    let mut said = e.clone();
    let refused = Error::new("cannot_cancel", why.clone()).with(e);
    if let (Some(top), Value::Object(error)) = (said.as_object_mut(), refused.to_json()) {
        top.extend(error);
    }
    (said, why, 1)
}

/// The answer to `queue retry`, and its words. A request that no longer
/// waits is not an error (whoever said to wait may come back late, after
/// the kernel asked again or the request was taken back): `retried` says
/// whether this put it back in line (the kernel says), `message` why not.
pub(crate) fn retried(mut e: Value) -> (Value, String) {
    let n = e["entry"].clone();
    let state = s(&e["state"]).to_string();
    let asked = e["retried"].as_bool().unwrap_or(false);
    e["retried"] = json!(asked);
    if asked {
        let text = entry_line(&e);
        return (e, text);
    }
    let why = format!("第 {n} 号现在不在等（{state}），没有重问");
    e["message"] = json!(why);
    let text = format!("{why}\n{}", entry_line(&e));
    (e, text)
}

/// "35 分钟" and the like.
fn how_long(secs: i64) -> String {
    let secs = secs.max(0);
    match secs {
        s if s < 60 => format!("{s} 秒"),
        s if s < 3600 => format!("{} 分钟", s / 60),
        s if s % 3600 < 60 => format!("{} 小时", s / 3600),
        s => format!("{} 小时 {} 分钟", s / 3600, s % 3600 / 60),
    }
}

/// Civil UTC timestamp `YYYY-MM-DD HH:MM:SS UTC` from Unix seconds.
fn utc_time(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (h, m, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = mp + if mp < 10 { 3 } else { -9 };
    let y = y + i64::from(mo <= 2);
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{m:02}:{s:02} UTC")
}

fn infra_kind_text(kind: &str) -> &str {
    match kind {
        "not_found" => "找不到程序",
        "bad_config" => "配置不对",
        "spawn" => "无法启动",
        "timeout" => "超时",
        "flood" => "输出超限",
        "bad_answer" => "回答格式不对",
        "crash" => "没跑完",
        other => other,
    }
}

/// One queue or `pre-land` infrastructure alarm line for `aigit status`.
pub(crate) fn queue_alarm_line(a: &Value) -> String {
    if a["alarm"] == "hook_infra" {
        let prog = s(&a["program"]);
        let kind = infra_kind_text(s(&a["kind"]));
        let first = utc_time(a["first_seen"].as_i64().unwrap_or(0));
        let why = s(&a["message"]).lines().next().unwrap_or("");
        let why = why.strip_prefix(&format!("{prog}：")).unwrap_or(why);
        let tail = match why.is_empty() {
            true => String::new(),
            false => format!("：{why}"),
        };
        let passed = match a["passed"] == true {
            true => "，改动没经它检查就放行",
            false => "",
        };
        return format!("  pre-land：{prog} 出故障（{kind}，首次 {first}）{passed}{tail}");
    }
    let n = &a["entry"];
    let what = match a["change"].is_string() {
        true => format!("第 {n} 号（改动 {}）", short(&a["change"])),
        false => format!("第 {n} 号"),
    };
    let waited = how_long(a["waited"].as_i64().unwrap_or(0));
    let at = match s(&a["state"]) {
        "waiting" => {
            // What a plugin said is passed on under its name already.
            let why = s(&a["message"]).lines().next().unwrap_or("");
            match (s(&a["by"]), why) {
                ("" | "pre-land", "") => "在等 hook".to_string(),
                ("" | "pre-land", why) => format!("在等 hook：{why}"),
                (by, "") => format!("在等 aigit-{by}"),
                (_, why) => format!("在等 {why}"),
            }
        }
        _ => match a["ahead"].as_i64().unwrap_or(0) {
            0 => "排在最前面".to_string(),
            ahead => format!("前面还有 {ahead} 个请求"),
        },
    };
    format!("  队列：{what}排了 {waited}，{at}")
}

pub(crate) struct AlarmLines {
    pub local: Vec<String>,
    pub center: Vec<String>,
}

/// Split the human view only. A plugin can report both local issues and
/// repository-wide issues, so apply the existing display limit separately.
pub(crate) fn alarm_lines(r: &Value, mirror_alarm: Option<String>, all: bool) -> AlarmLines {
    let mut local = vec![];
    let mut center: Vec<String> = items(&r["queue_alarms"]).map(queue_alarm_line).collect();
    if let Some(line) = mirror_alarm {
        center.push(format!("  主干分支：{line}"));
    }
    let owners = directories(r);
    let mut elsewhere = 0;
    let mut failed = vec![];
    for p in items(&r["plugins"]) {
        let name = s(&p["name"]);
        if p["ok"] == false {
            failed.push(format!(
                "没能查插件 aigit-{name} 的状态：{}",
                s(&p["error"])
            ));
            continue;
        }
        let mut local_count = 0;
        let mut center_count = 0;
        for a in items(&p["alarms"]) {
            let (list, count, prefix) = match owners.get(s(&a["dir"])) {
                Some(Directory::Here) => (&mut local, &mut local_count, "本目录："),
                Some(Directory::Other(_)) if !all => {
                    elsewhere += 1;
                    continue;
                }
                Some(Directory::Other(label)) => (&mut center, &mut center_count, label.as_str()),
                None => (&mut center, &mut center_count, ""),
            };
            *count += 1;
            if all || *count <= SHOWN {
                let first = s(&a["text"]).lines().next().unwrap_or("");
                let text = if first.is_empty() {
                    s(&a["kind"])
                } else {
                    first
                };
                list.push(format!("  aigit-{name}：{prefix}{text}"));
            }
        }
        if !all {
            for (lines, count) in [(&mut local, local_count), (&mut center, center_count)] {
                if count > SHOWN {
                    let more = count - SHOWN;
                    lines.push(format!(
                        "  aigit-{name}：还有 {more} 条（aigit {name} status）"
                    ));
                }
            }
        }
    }
    if !local.is_empty() {
        local.insert(0, "本目录警报：".to_string());
    }
    if !center.is_empty() {
        center.insert(0, "警报：".to_string());
    }
    center.extend(failed);
    for w in items(&r["plugin_path_warnings"]) {
        if let Some(msg) = w["message"].as_str().filter(|m| !m.is_empty()) {
            center.push(msg.to_string());
        }
    }
    if elsewhere > 0 {
        center.push(format!(
            "其他目录有 {elsewhere} 条警报，运行 aigit status --all 查看全部。"
        ));
    }
    AlarmLines { local, center }
}

enum Directory {
    Here,
    Other(String),
}

/// Normalize once per distinct directory. Disambiguate duplicate names even
/// when the alarms are from different plugins or refer to the current root.
fn directories(r: &Value) -> HashMap<&str, Directory> {
    let mut dirs: HashSet<_> = items(&r["plugins"])
        .flat_map(|p| items(&p["alarms"]))
        .filter_map(|a| a["dir"].as_str().filter(|d| !d.is_empty()))
        .collect();
    if dirs.is_empty() {
        return HashMap::new();
    }
    let here = r["workdir"].as_str().map(|root| {
        dirs.insert(root);
        same_form(root)
    });
    let mut names = HashMap::new();
    for &dir in &dirs {
        *names.entry(Path::new(dir).file_name()).or_insert(0) += 1;
    }
    dirs.into_iter()
        .map(|dir| {
            let owner = if here.as_ref().is_some_and(|path| *path == same_form(dir)) {
                Directory::Here
            } else {
                let base = Path::new(dir).file_name();
                let label = base
                    .filter(|_| names[&base] == 1)
                    .and_then(|p| p.to_str())
                    .unwrap_or(dir);
                Directory::Other(format!("目录 {label}："))
            };
            (dir, owner)
        })
        .collect()
}

/// A path written the one way, so two ways of writing it compare equal.
fn same_form(dir: &str) -> PathBuf {
    std::fs::canonicalize(dir).unwrap_or_else(|_| PathBuf::from(dir))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn how_long_reads_well() {
        assert_eq!(how_long(5), "5 秒");
        assert_eq!(how_long(35 * 60 + 4), "35 分钟");
        assert_eq!(how_long(7200 + 30), "2 小时");
        assert_eq!(how_long(3600 + 5 * 60), "1 小时 5 分钟");
    }

    #[test]
    fn plugin_alarms_show_three_and_count_the_rest() {
        let alarms: Vec<Value> = (1..=5)
            .map(|i| json!({"kind": "k", "text": format!("第 {i} 条\n细节")}))
            .collect();
        let r = json!({"workdir": "/no/such/w1", "plugins": [{"name": "agent", "ok": true, "alarm_count": 5, "alarms": alarms}]});
        let lines = alarm_lines(&r, None, false).center;
        assert_eq!(lines[0], "警报：");
        assert_eq!(lines[1], "  aigit-agent：第 1 条");
        assert_eq!(lines[3], "  aigit-agent：第 3 条");
        assert_eq!(lines[4], "  aigit-agent：还有 2 条（aigit agent status）");
        assert_eq!(lines.len(), 5);
    }

    #[test]
    fn plugin_alarms_say_which_directory_this_one_first() {
        let r = json!({"workdir": "/no/such/repo/w1", "plugins": [{"name": "agent", "ok": true,
        "alarms": [
            {"kind": "k", "text": "别处的", "dir": "/no/such/repo/w2"},
            {"kind": "k", "text": "说过了", "dir": "/no/such/repo/w3"},
            {"kind": "k", "text": "同名", "dir": "/no/such/other/w2"},
            {"kind": "k", "text": "这里的", "dir": "/no/such/repo/w1"},
            {"kind": "k", "text": "整个仓库的"},
        ]}]});
        let brief = alarm_lines(&r, None, false);
        assert_eq!(brief.local[1], "  aigit-agent：本目录：这里的");
        assert_eq!(brief.center[1], "  aigit-agent：整个仓库的");
        assert_eq!(
            brief.center[2],
            "其他目录有 3 条警报，运行 aigit status --all 查看全部。"
        );
        assert_eq!(brief.center.len(), 3);
        let full = alarm_lines(&r, None, true);
        assert_eq!(full.local, brief.local);
        let lines = full.center;
        assert_eq!(lines[1], "  aigit-agent：目录 /no/such/repo/w2：别处的");
        assert_eq!(lines[2], "  aigit-agent：目录 w3：说过了");
        assert_eq!(lines[3], "  aigit-agent：目录 /no/such/other/w2：同名");
        assert_eq!(lines[4], "  aigit-agent：整个仓库的");
    }

    #[test]
    fn utc_time_formats_epoch_and_modern_dates() {
        assert_eq!(utc_time(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(utc_time(1_765_267_200), "2025-12-09 08:00:00 UTC");
    }

    #[test]
    fn hook_infra_alarm_line_names_program_kind_and_first_seen() {
        let a = json!({
            "alarm": "hook_infra",
            "program": "aigit-broken",
            "by": "broken",
            "infra": true,
            "kind": "timeout",
            "entry": 3,
            "first_seen": 1_765_267_200,
            "last_seen": 1_765_267_260,
            "message": "aigit-broken：hook 超时\n第二行",
        });
        let line = queue_alarm_line(&a);
        assert_eq!(
            line,
            "  pre-land：aigit-broken 出故障（超时，首次 2025-12-09 08:00:00 UTC）：hook 超时"
        );
    }

    #[test]
    fn a_request_that_waits_says_on_whom() {
        let a = json!({"entry": 3, "change": "abcdef0123456789", "state": "waiting",
                       "waited": 2400, "by": "test", "message": "aigit-test：跑测试中\n第二行"});
        let line = queue_alarm_line(&a);
        assert!(line.contains("第 3 号"), "{line}");
        assert!(line.contains("排了 40 分钟"), "{line}");
        assert!(line.ends_with("在等 aigit-test：跑测试中"), "{line}");
    }

    #[test]
    fn cancel_that_did_not_happen_is_an_error() {
        let e = json!({"entry": 4, "state": "rejected", "message": "落 a", "detail": {"message": "冲突"}});
        let (said, why, code) = canceled(e);
        assert_eq!(code, 1);
        assert_eq!(said["ok"], false);
        assert_eq!(said["error"], "cannot_cancel");
        assert_eq!(said["message"], why.as_str());
        assert!(why.contains("已经被拒了"), "{why}");
        assert!(why.contains("rejected"), "{why}");
        // The request as before, at the top and in `data`.
        assert_eq!(said["state"], "rejected");
        assert_eq!(said["entry"], 4);
        assert_eq!(said["data"]["message"], "落 a");
        let (_, _, code) = canceled(json!({"entry": 4, "state": "canceled"}));
        assert_eq!(code, 0);
    }
}
