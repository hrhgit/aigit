//! Human-readable formatting for `aigit` command outputs.
use crate::workdir::{self, PeerHint, items};
use aigit_core::names::format_who;
use serde_json::Value;
use std::collections::HashMap;

pub(crate) use crate::work_text::work_text;

/// One line for each item of the array `v`, or `none` when there are none.
pub(crate) fn lines_or(v: &Value, line: impl Fn(&Value) -> String, none: &str) -> String {
    let lines: Vec<String> = items(v).map(line).collect();
    if lines.is_empty() {
        none.to_string()
    } else {
        lines.join("\n")
    }
}

pub(crate) fn dirs_text(listed: &Value) -> String {
    let line = |row: &Value| {
        let doing = match row["change"].as_str() {
            Some(_) => format!("改动 {} {}", short(&row["change"]), s(&row["title"])),
            None => "没有进行中的改动".to_string(),
        };
        let (dir, branch) = (s(&row["dir"]), s(&row["branch"]));
        let mut line = format!("{dir}  {branch}  {}", doing.trim_end());
        if row.get("status").is_some() {
            let mut status = row.clone();
            status["workdir"] = row["dir"].clone();
            status["main"] = listed["main"].clone();
            status["behind"] = serde_json::json!(row["base"] != listed["main"]);
            let base = short(&row["base"]);
            let main = short(&listed["main"]);
            if base.is_empty() {
                line.push_str(&format!("\n  基线未知，主干 {main}"));
            } else {
                line.push_str(&format!("\n  基线 {base}，主干 {main}"));
            }
            for rev in crate::reverted_text::summary_lines(&status) {
                line.push_str("\n  ");
                line.push_str(&rev);
            }
            if row["status"].is_object() || status["behind"] == true {
                for detail in crate::work_text::work_details(&status) {
                    line.push_str("\n  ");
                    line.push_str(&detail);
                }
            }
        }
        line
    };
    lines_or(&listed["dirs"], line, "没有已接入的工作目录")
}

pub(crate) fn short(v: &Value) -> String {
    s(v).chars().take(8).collect()
}

pub(crate) fn s(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}

const MAX_CONFLICT_PATHS: usize = 5;

pub(crate) fn paths(v: &Value) -> String {
    items(v).map(s).collect::<Vec<_>>().join("、")
}

fn conflict_paths(v: &Value) -> String {
    let all: Vec<&str> = items(v).map(s).collect();
    if all.len() <= MAX_CONFLICT_PATHS {
        all.join("、")
    } else {
        format!(
            "{} 等共 {} 个文件",
            all[..MAX_CONFLICT_PATHS].join("、"),
            all.len()
        )
    }
}

fn dir_display_name<'a>(dir: &'a str, all_dirs: &[&str]) -> &'a str {
    fn base(d: &str) -> Option<&str> {
        std::path::Path::new(d).file_name().and_then(|n| n.to_str())
    }
    match base(dir) {
        Some(b) if !b.is_empty() && all_dirs.iter().all(|&d| d == dir || base(d) != Some(b)) => b,
        _ => dir,
    }
}

pub(crate) fn conflict_line_with_hint(
    c: &Value,
    hint: Option<&PeerHint>,
    all_dirs: &[&str],
) -> String {
    let file_list = conflict_paths(&c["paths"]);
    if c["with"].is_null() {
        return format!("和主干冲突：{file_list}");
    }
    let who = format_who(&c["who"], s(&c["name"]));
    let title = s(&c["title"]);
    let id = short(&c["with"]);
    let dir_name = hint
        .and_then(|h| h.dir.as_deref())
        .filter(|p| !p.is_empty())
        .map(|p| dir_display_name(p, all_dirs));
    let detail = match dir_name {
        Some(name) => format!("目录 {name}，{id} “{title}”"),
        None => format!("{id} “{title}”"),
    };
    let tail = if hint.is_some_and(|h| h.contained_in_head) {
        "（它的提交都已在这个目录里，像是接力留下的，可以关掉）"
    } else {
        ""
    };
    format!("和 {who} 的改动冲突（{detail}）：{file_list}{tail}")
}

pub(crate) fn conflict_line(c: &Value) -> String {
    conflict_line_with_hint(c, None, &[])
}

pub(crate) fn conflict_lines(
    conflicts: &Value,
    workdir: Option<&str>,
    hints: &HashMap<String, PeerHint>,
) -> Vec<String> {
    let mut dirs: Vec<&str> = workdir.filter(|w| !w.is_empty()).into_iter().collect();
    for h in hints.values() {
        if let Some(p) = h.dir.as_deref().filter(|p| !p.is_empty()) {
            dirs.push(p);
        }
    }
    dirs.sort_unstable();
    dirs.dedup();
    items(conflicts)
        .map(|c| {
            let hint = c["with"].as_str().and_then(|id| hints.get(id));
            conflict_line_with_hint(c, hint, &dirs)
        })
        .collect()
}

fn entry_state(state: &str) -> &str {
    match state {
        "queued" => "排队中",
        "waiting" => "hook 说还要等",
        "landed" => "已落地",
        "rejected" => "被拒",
        "canceled" => "已取消",
        "noop" => "内容已在主干里",
        other => other,
    }
}

pub(crate) fn entry_line(e: &Value) -> String {
    let (n, mut state) = (&e["entry"], entry_state(s(&e["state"])));
    if e["state"] == "canceled" && e["reason"] == "replaced" {
        state = "被同一个改动更新的一版顶替了";
    }
    let mut line = match s(&e["kind"]) {
        "rollback" => format!("第 {n} 号  把主干退回到 {}  {state}", short(&e["to"])),
        "revert" => format!("第 {n} 号  撤回落地 {}  {state}", short(&e["reverts"])),
        _ => {
            let (change, version) = (short(&e["change"]), short(&e["version"]));
            format!("第 {n} 号  改动 {change}  版本 {version}  {state}")
        }
    };
    let why = s(&e["detail"]["message"]);
    if !why.is_empty() {
        line.push_str(&format!("：{why}"));
    }
    line
}

pub(crate) fn change_line(c: &Value) -> String {
    let (id, who, title) = (
        short(&c["id"]),
        format_who(&c["who"], s(&c["name"])),
        s(&c["title"]),
    );
    let mut line = format!("{id}  {} 版  {who}  {title}", c["versions"]);
    if c["state"] != "open" {
        line.push_str("  [已关闭]");
    }
    if c["conflicts"].as_i64().unwrap_or(0) > 0 {
        line.push_str(&format!("  [有 {} 处冲突]", c["conflicts"]));
    }
    line
}

pub(crate) fn event_line(e: &Value) -> String {
    let d = &e["data"];
    let (n, sh) = (&d["entry"], |key: &str| short(&d[key]));
    let what = match s(&e["kind"]) {
        "opened" => format!(
            "新改动 “{}”（{}）",
            s(&d["title"]),
            format_who(&d["who"], s(&d["name"]))
        ),
        "version" => format!("第 {} 版 {}", d["seq"], sh("version")),
        "conflict_found" if d["with"].is_null() => format!("和主干冲突：{}", paths(&d["paths"])),
        "conflict_found" if d["with_who"].is_object() => format!(
            "和 {} 的改动冲突（{}）：{}",
            format_who(&d["with_who"], ""),
            sh("with"),
            paths(&d["paths"])
        ),
        "conflict_found" => format!("和改动 {} 冲突：{}", sh("with"), paths(&d["paths"])),
        "conflict_cleared" if d["with"].is_null() => "和主干的冲突没有了".to_string(),
        "conflict_cleared" if d["with_who"].is_object() => format!(
            "和 {} 的改动（{}）的冲突没有了",
            format_who(&d["with_who"], ""),
            sh("with")
        ),
        "conflict_cleared" => format!("和改动 {} 的冲突没有了", sh("with")),
        "enqueued" => match s(&d["kind"]) {
            "rollback" => format!("请求把主干退回到 {}（第 {n} 号）", sh("to")),
            "revert" => format!("请求撤回落地 {}（第 {n} 号）", sh("reverts")),
            _ => format!("请求落地版本 {}（第 {n} 号）", sh("version")),
        },
        "candidate" => format!("第 {n} 号生成了候选 {}", sh("candidate")),
        "landed" => format!("版本 {} 已落地，主干是 {}", sh("version"), sh("main")),
        "reverted" => {
            let again = if d["reopened"] == true {
                "；改动重新打开"
            } else {
                ""
            };
            format!(
                "落地 {} 已撤回，主干是 {}{again}",
                sh("landing"),
                sh("main")
            )
        }
        "rejected" => format!("第 {n} 号：{}", workdir::rejection(d)),
        "waiting" if d["auto"] == true => format!("第 {n} 号：{}", auto_waiting_line(d)),
        "waiting" => format!("第 {n} 号：hook 说还要等。{}", s(&d["message"])),
        "noop" => format!("第 {n} 号：内容已经在主干里"),
        "canceled" if d["reason"] == "replaced" => {
            format!("第 {n} 号被同一个改动更新的一版顶替了，不再落")
        }
        "canceled" => format!("第 {n} 号已取消"),
        "closed" => format!("改动已关闭（{}）", s(&d["reason"])),
        "main_advanced" if d["rewritten"] == true => format!("主干被改写，现在在 {}", sh("to")),
        "main_advanced" => format!("主干前进到 {}", sh("to")),
        "dir_connected" => {
            let (dir, branch) = (s(&d["dir"]), s(&d["branch"]));
            match branch.is_empty() {
                true => format!("接入工作目录 {dir}"),
                false => format!("接入工作目录 {dir}（分支 {branch}）"),
            }
        }
        other => other.to_string(),
    };
    let change = short(&e["change"]);
    if change.is_empty() {
        format!("[{}] {what}", e["seq"])
    } else {
        format!("[{}] {change} {what}", e["seq"])
    }
}

/// Single formatter for mirror status across `status`, `sync`, `publish`, `land`,
/// and alarms. When `conflict_here` is true (displayed in the blocked main
/// checkout itself while it currently conflicts with main), advise resolving
/// the conflict instead of telling the user to run `aigit sync` there.
pub(crate) fn mirror_line(m: &Value, conflict_here: bool) -> Option<String> {
    let name = match s(&m["branch"]) {
        "" => s(&m["name"]),
        b => b,
    };
    let state = match s(&m["state"]) {
        "" => s(&m["kind"]),
        st => st,
    };
    let (why, paths) = (s(&m["why"]), paths(&m["paths"]));
    Some(match state {
        "conflict" => format!(
            "分支 {name} 上的新提交和主干有冲突，没有并入主干：{paths}。在检出 {name} 的目录里运行 git merge aigit/main，解决后提交，两边就对齐了。"
        ),
        "bad_ref" => format!("分支 {name} 没有和主干对齐：{why}"),
        "unrelated" => format!("分支 {name} 和主干没有共同的历史，aigit 不会让它们对齐。"),
        "apart" if !why.is_empty() => format!("分支 {name} 和主干不在一条线上：{why}"),
        "blocked" if m["dirty"] == true && m["failed"] != true => {
            let dir = s(&m["dir"]);
            let lag = match m["behind_count"].as_u64().unwrap_or(0) {
                0 => format!("{name} 落后主干"),
                n => format!("{name} 落后主干 {n} 次落地"),
            };
            let action = if conflict_here {
                "先解掉这里和主干的冲突（aigit merge）"
            } else {
                "在那里运行 aigit sync 跟上"
            };
            if dir.is_empty() {
                format!("主检出有没提交的修改，{lag}；{action}")
            } else {
                format!("主检出 {dir} 有没提交的修改，{lag}；{action}")
            }
        }
        "blocked" | "behind" if !why.is_empty() => format!("分支 {name} 还没跟上主干：{why}"),
        "blocked" => format!("分支 {name} 还没跟上主干"),
        _ => return None,
    })
}

fn same_path(a: &str, b: &str) -> bool {
    std::fs::canonicalize(a)
        .ok()
        .is_some_and(|ca| std::fs::canonicalize(b).ok().is_some_and(|cb| ca == cb))
}

pub(crate) fn has_main_conflict(r: &Value) -> bool {
    items(&r["pending"]).next().is_some()
        || items(&r["status"]["conflicts"]).any(|c| c["with"].is_null())
}

pub(crate) fn main_checkout_has_conflict(r: &Value, m: &Value) -> bool {
    let here = s(&r["workdir"]);
    if here.is_empty() {
        return false;
    }
    let dir = s(&m["dir"]);
    let is_main_checkout = if !dir.is_empty() {
        here == dir || same_path(here, dir)
    } else {
        let name = match s(&m["branch"]) {
            "" => s(&m["name"]),
            b => b,
        };
        !name.is_empty() && s(&r["branch"]) == format!("refs/heads/{name}")
    };
    if !is_main_checkout || items(&r["unresolved"]).next().is_some() {
        return false;
    }
    has_main_conflict(r)
}

/// Mirror status line after `land` / `revert` finishes landing: uses
/// `mirror_line` when a specific block/conflict exists, and otherwise states
/// honestly when `aigit.follow` is on but the main checkout is still aligning.
pub(crate) fn landing_mirror_line(m: &Value, conflict_here: bool) -> Option<String> {
    if let Some(line) = mirror_line(m, conflict_here) {
        return Some(line);
    }
    let state = match s(&m["state"]) {
        "" => s(&m["kind"]),
        st => st,
    };
    if state == "behind" && m["follow"] == true {
        let name = match s(&m["branch"]) {
            "" => s(&m["name"]),
            b => b,
        };
        let at = short(&m["at"]);
        return Some(match (name.is_empty(), at.is_empty()) {
            (false, false) => format!("主检出还在对齐（分支 {name} 当前在 {at}）。"),
            _ => "主检出还在对齐。".to_string(),
        });
    }
    None
}

pub(crate) fn land_text(v: &Value) -> String {
    let e = &v["entry"];
    match s(&e["state"]) {
        "landed" => {
            let mut text = if v["work"].is_null() {
                let why = s(&v["work_error"]["message"]);
                format!("已落地。但这个目录还没跟上主干：{why}\n处理后运行 aigit sync")
            } else {
                let main = short(&v["work"]["main"]);
                format!("已落地，主干现在是 {main}。\n{}", work_text(&v["work"]))
            };
            let conflict_here =
                v["work"].is_object() && main_checkout_has_conflict(&v["work"], &v["mirror"]);
            if let Some(line) = landing_mirror_line(&v["mirror"], conflict_here) {
                text.push('\n');
                text.push_str(&line);
            }
            text
        }
        "noop" => "这些内容已经在主干里，没有新的要落地。".to_string(),
        "waiting" => waiting_text(e),
        _ => format!("已排队，第 {} 号。", e["entry"]),
    }
}

fn waiting_who(by: &str) -> String {
    if by.is_empty() || by == crate::plugin::pre_land::POINT {
        "hook".to_string()
    } else {
        format!("aigit-{by}")
    }
}

fn auto_waiting_line(detail: &Value) -> String {
    let who = waiting_who(s(&detail["by"]));
    let raw = s(&detail["message"]);
    let rest = raw
        .strip_prefix(&format!("{who}："))
        .unwrap_or(if raw == who { "" } else { raw });
    match rest.is_empty() {
        true => format!("已交给 {who}，会自动收尾"),
        false => format!("已交给 {who}，会自动收尾：{rest}"),
    }
}

/// A queue entry the hook said to wait for, and what to do about it.
pub(crate) fn waiting_text(e: &Value) -> String {
    let detail = &e["detail"];
    if detail["auto"] == true {
        return auto_waiting_line(detail);
    }
    let why = s(&detail["message"]);
    format!(
        "hook 说还要等：{why}\n等的事办完后运行 aigit queue retry {}",
        e["entry"]
    )
}

pub(crate) fn show_text(r: &Value) -> String {
    let c = &r["change"];
    let (id, title, who) = (
        s(&c["id"]),
        s(&c["title"]),
        format_who(&c["who"], s(&c["name"])),
    );
    let state = if c["state"] == "open" {
        "进行中"
    } else {
        "已关闭"
    };
    let mut lines = vec![format!("改动 {id}  “{title}”  {who}  {state}")];
    for v in items(&r["all_versions"]) {
        let mut live = false;
        let mut reverted_pairs: Vec<(String, String)> = Vec::new();
        for l in items(&r["landed"]).filter(|l| l["version"] == v["commit"]) {
            if l["reverted"].is_null() {
                live = true;
            } else {
                reverted_pairs.push((short(&l["main"]), short(&l["reverted"])));
            }
        }
        let landed = if live {
            "  [已落地]".to_string()
        } else if !reverted_pairs.is_empty() {
            let details: Vec<String> = reverted_pairs
                .iter()
                .filter(|(land, rev)| !land.is_empty() && !rev.is_empty())
                .map(|(land, rev)| format!("落地 {land}，被 {rev} 撤回"))
                .collect();
            let last_land = reverted_pairs
                .iter()
                .rev()
                .find(|(land, _)| !land.is_empty())
                .map(|(land, _)| land.as_str());
            match (details.is_empty(), last_land) {
                (false, Some(land)) => {
                    format!("  [已撤回]（{}；git show {land}）", details.join("；"))
                }
                (false, None) => format!("  [已撤回]（{}）", details.join("；")),
                (true, _) => "  [已撤回]".to_string(),
            }
        } else {
            String::new()
        };
        let (commit, base, who) = (
            s(&v["commit"]),
            short(&v["base"]),
            format_who(&v["who"], s(&v["name"])),
        );
        lines.push(format!(
            "  第 {} 版  {commit}  基线 {base}  {who}{landed}",
            v["seq"]
        ));
    }
    lines.extend(items(&r["conflicts"]).map(conflict_line));
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn conflict_line_truncates_over_five_paths_and_shows_dir_name_and_relay_hint() {
        let main_six = json!({
            "with": null,
            "paths": ["a.rs", "b.rs", "c.rs", "d.rs", "e.rs", "f.rs"],
        });
        assert_eq!(
            conflict_line(&main_six),
            "和主干冲突：a.rs、b.rs、c.rs、d.rs、e.rs 等共 6 个文件"
        );

        let conflicts = json!([
            {
                "with": "ff5730ea11111111",
                "name": "Alice",
                "who": {"name": "Alice", "machine": "dev", "agent": null},
                "title": "task relay",
                "paths": ["p1", "p2", "p3", "p4", "p5", "p6"],
            },
            {
                "with": "73cff16d22222222",
                "name": "Alice",
                "who": {"name": "Alice", "machine": "dev", "agent": null},
                "title": "gone dir",
                "paths": ["p1", "p2"],
            },
            {
                "with": "9988776633333333",
                "name": "Bob",
                "who": {"name": "Bob", "machine": "dev", "agent": null},
                "title": "same basename",
                "paths": ["x.rs"],
            }
        ]);
        let mut hints = HashMap::new();
        hints.insert(
            "ff5730ea11111111".to_string(),
            PeerHint {
                dir: Some("/tmp/wt/w1".into()),
                contained_in_head: true,
            },
        );
        hints.insert(
            "73cff16d22222222".to_string(),
            PeerHint {
                dir: None,
                contained_in_head: false,
            },
        );
        hints.insert(
            "9988776633333333".to_string(),
            PeerHint {
                dir: Some("/tmp/other/w3".into()),
                contained_in_head: false,
            },
        );
        let lines = conflict_lines(&conflicts, Some("/tmp/wt/w3"), &hints);
        assert_eq!(
            lines[0],
            "和 Alice@dev 的改动冲突（目录 w1，ff5730ea “task relay”）：p1、p2、p3、p4、p5 等共 6 个文件（它的提交都已在这个目录里，像是接力留下的，可以关掉）"
        );
        assert_eq!(
            lines[1],
            "和 Alice@dev 的改动冲突（73cff16d “gone dir”）：p1、p2"
        );
        assert_eq!(
            lines[2],
            "和 Bob@dev 的改动冲突（目录 /tmp/other/w3，99887766 “same basename”）：x.rs"
        );
    }

    #[test]
    fn show_text_includes_landing_and_revert_commits_for_reverted_versions() {
        let shown = json!({
            "change": {
                "id": "13d1b6228ca96958",
                "title": "w1",
                "name": "alice",
                "who": {"name": "alice", "machine": "m2", "agent": null},
                "state": "closed",
            },
            "all_versions": [{
                "seq": 1,
                "commit": "e15eb68a7bdef2ff41ba4a4ecf698cb00f4cc312",
                "base": "5c4421c300000000",
                "name": "alice",
                "who": {"name": "alice", "machine": "m2", "agent": null},
            }],
            "landed": [{
                "version": "e15eb68a7bdef2ff41ba4a4ecf698cb00f4cc312",
                "main": "b814ee4a11111111",
                "reverted": "b03ef83c22222222",
            }],
            "conflicts": [],
        });
        let text = show_text(&shown);
        assert!(
            text.contains("[已撤回]（落地 b814ee4a，被 b03ef83c 撤回；git show b814ee4a）"),
            "{text}"
        );
    }
}
