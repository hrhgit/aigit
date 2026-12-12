//! Human-readable formatting for work-directory and bare-center status outputs
//! (`aigit status`, `aigit sync`, `aigit publish`, `aigit merge`).
use crate::text::{
    conflict_lines, entry_line, event_line, has_main_conflict, main_checkout_has_conflict,
    mirror_line, paths, s, short,
};
use crate::workdir::{self, IN_LINE, PeerHint, items};
use serde_json::Value;
use std::collections::HashMap;

fn is_tests_source(item: &Value, first_line: &str) -> bool {
    match item["source"].as_str() {
        Some(src) => src == "tests",
        None => crate::notes::source_and_outcome(first_line).0 == Some("tests"),
    }
}

fn item_outcome<'a>(item: &'a Value, first_line: &str) -> Option<&'a str> {
    if let Some(val) = item.get("outcome") {
        return val.as_str();
    }
    crate::notes::source_and_outcome(first_line).1
}

/// Current main (`behind == 0`) shows every latest note; older commits
/// (`behind > 0`) only stay visible when the structured conclusion is `fail`.
fn show_main_note_item(behind: u64, outcome: Option<&str>) -> bool {
    behind == 0 || outcome == Some("fail")
}

fn format_main_note_group(is_tests: bool, behind: u64, commit: &str, said: &str) -> String {
    match (is_tests, behind) {
        (_, 0) => format!("主干 {commit} 上有说明：{said}"),
        (true, n) => format!(
            "最新测过的是较早的主干提交 {commit}（非当前主干，之后还有 {n} 个提交没测）：{said}"
        ),
        (false, n) => format!(
            "较早的主干提交 {commit}（非当前主干，之后还有 {n} 个提交无新说明）上有说明：{said}"
        ),
    }
}

fn main_note_lines(note: &Value) -> Vec<String> {
    let Some(text) = note["text"].as_str() else {
        return note["error"]
            .as_str()
            .map(|e| vec![format!("没能读主干上的说明：{e}")])
            .unwrap_or_default();
    };
    let fallback_commit = short(&note["commit"]);
    let fallback_behind = note["behind"].as_u64().unwrap_or(0);
    if let Some(latest) = note["latest"].as_array().filter(|a| !a.is_empty()) {
        let mut groups: Vec<(bool, u64, String, Vec<&str>)> = vec![];
        for item in latest {
            let Some(first) = item["text"].as_str().and_then(|t| t.lines().next()) else {
                continue;
            };
            let behind = item["behind"].as_u64().unwrap_or(fallback_behind);
            if !show_main_note_item(behind, item_outcome(item, first)) {
                continue;
            }
            let commit = match item["commit"].as_str() {
                Some(_) => short(&item["commit"]),
                None => fallback_commit.clone(),
            };
            let tests_tag = behind > 0 && is_tests_source(item, first);
            if let Some((_, _, _, list)) = groups
                .iter_mut()
                .find(|(t, b, c, _)| *t == tests_tag && *b == behind && *c == commit)
            {
                list.push(first);
            } else {
                groups.push((tests_tag, behind, commit, vec![first]));
            }
        }
        return groups
            .into_iter()
            .map(|(is_tests, behind, commit, list)| {
                format_main_note_group(is_tests, behind, &commit, &list.join("；"))
            })
            .collect();
    }
    let first = text.lines().next().unwrap_or("");
    let (source, outcome) = crate::notes::source_and_outcome(first);
    if !show_main_note_item(fallback_behind, outcome) {
        return vec![];
    }
    let tests_tag = fallback_behind > 0 && source == Some("tests");
    vec![format_main_note_group(
        tests_tag,
        fallback_behind,
        &fallback_commit,
        first,
    )]
}

fn idle_last_landed_line(r: &Value) -> Option<String> {
    let last = &r["last_landed"];
    if last.is_object() {
        let (id, title, main) = (
            short(&last["change"]),
            s(&last["title"]),
            short(&last["main"]),
        );
        let named = match title.is_empty() {
            true => format!("改动 {id}"),
            false => format!("改动 {id} “{title}”"),
        };
        if last["reverted"].is_string() {
            if last["relanded"].is_string() {
                return Some(format!(
                    "上一个{named}已落地（主干 {}）。",
                    short(&last["relanded"])
                ));
            }
            return Some(format!("上一个{named}的落地已撤回（提交 {main}）。"));
        }
        return Some(format!("上一个{named}已落地（主干 {main}）。"));
    }
    None
}

const MAX_REVERT_BODY_LINES: usize = 4;

fn unpublished_counts(r: &Value) -> (u64, u64) {
    let u = &r["unpublished"];
    (
        u["commits"].as_u64().unwrap_or(0),
        u["files"].as_u64().unwrap_or(0),
    )
}

fn blocks_unpublished_action(r: &Value) -> bool {
    if r["unfinished_write"] == true
        || !paths(&r["unresolved"]).is_empty()
        || r["merging"].is_string()
        || r["following"].is_string()
        || !paths(&r["pending"]).is_empty()
        || (r["behind"] == true && has_main_conflict(r))
    {
        return true;
    }
    let m = &r["mirror"];
    let state = match s(&m["state"]) {
        "" => s(&m["kind"]),
        st => st,
    };
    if matches!(state, "conflict" | "unrelated" | "bad_ref") {
        let branch_name = match s(&m["branch"]) {
            "" => s(&m["name"]),
            b => b,
        };
        if !branch_name.is_empty() && s(&r["branch"]) == format!("refs/heads/{branch_name}") {
            return true;
        }
    }
    false
}

fn unpublished_line(r: &Value, has_change: bool) -> Option<String> {
    let (commits, files) = unpublished_counts(r);
    if commits == 0 {
        return None;
    }
    let prefix = if has_change {
        format!("最新版本之后还有 {commits} 个提交还没发布")
    } else {
        format!("这个目录有 {commits} 个提交还没发布")
    };
    let detail = if files > 0 {
        format!("{prefix}（改了 {files} 个文件）。")
    } else {
        format!("{prefix}。")
    };
    if blocks_unpublished_action(r) {
        Some(detail)
    } else {
        Some(format!(
            "{detail}运行 aigit land 落地到主干，或先运行 aigit publish 让别人看见。"
        ))
    }
}

fn work_header_lines(r: &Value, st: &Value) -> Vec<String> {
    let mut lines = vec![];
    if st.is_null() {
        if let Some(line) = unpublished_line(r, false) {
            lines.push(line);
        } else if paths(&r["unresolved"]).is_empty() {
            lines.push("这个目录没有进行中的改动。".to_string());
        }
        if let Some(line) = idle_last_landed_line(r) {
            lines.push(line);
        }
    } else {
        let (id, title) = (short(&st["change"]["id"]), s(&st["change"]["title"]));
        lines.push(format!("改动 {id} “{title}”，共 {} 版", st["versions"]));
        if let Some(line) = unpublished_line(r, true) {
            lines.push(line);
        }
    }
    if r["published"].is_string() {
        lines.push(format!("已记下新版本 {}。", short(&r["published"])));
    }
    if r["merged"] == true {
        lines.push("已把新内容并进文件。".to_string());
    }
    if r["caught_up_from"].is_string() {
        let from = short(&r["caught_up_from"]);
        let to = if r["caught_up_to"].is_string() {
            short(&r["caught_up_to"])
        } else {
            short(&r["base"])
        };
        if to.is_empty() {
            lines.push(format!(
                "这里没有命令在用的时候，主干的新内容已经自动并进了这个目录（之前基于 {from}）。"
            ));
        } else {
            lines.push(format!(
                "这里没有命令在用的时候，主干的新内容已经自动并进了这个目录（之前基于 {from}，并到 {to}）。"
            ));
        }
    }
    if r["following"].is_string() {
        let to = short(&r["following"]);
        lines.push(format!(
            "aigit.followCommand 被叫去把主干 {to} 并进这个目录，还没核对它做没做完：下一条 sync 或 publish 核对。"
        ));
    }
    if let Some(why) = r["catch_up_error"].as_str() {
        lines.push(format!(
            "上次自动跟主干没成功：{why}。运行 aigit sync 可以再试。"
        ));
    }
    if let Some(under) = r["commits_under_catch_up"].as_object()
        && let (Some(first), Some(count)) = (
            under.get("first").and_then(Value::as_str),
            under.get("count").and_then(Value::as_u64),
        )
        && count > 0
    {
        let short_sha: String = first.chars().take(7).collect();
        if count == 1 {
            lines.push(format!(
                "你的提交 {short_sha} 在并入主干之下（git log --first-parent 可见）。"
            ));
        } else {
            lines.push(format!(
                "你的提交 {short_sha} 等 {count} 个在并入主干之下（git log --first-parent 可见）。"
            ));
        }
    }
    lines
}

fn work_events_lines(r: &Value) -> Vec<String> {
    let news: Vec<String> = items(&r["events"])
        .filter(|e| {
            let kind = s(&e["kind"]);
            if kind == "rejected" && !workdir::show_rejection(&r["status"], e) {
                return false;
            }
            !matches!(
                kind,
                "opened"
                    | "version"
                    | "enqueued"
                    | "candidate"
                    | "closed"
                    | "canceled"
                    // Conflicts are said above as they are now; one found
                    // and since cleared is not news to act on.
                    | "conflict_found"
                    | "conflict_cleared"
                    | "dir_connected"
            )
        })
        .map(event_line)
        .collect();
    if news.is_empty() {
        return vec![];
    }
    let mut lines = Vec::with_capacity(news.len() + 1);
    lines.push("新消息：".to_string());
    lines.extend(news.into_iter().map(|l| format!("  {l}")));
    lines
}

fn split_mirror_for_alarms(r: &Value) -> (bool, Option<String>, Option<String>) {
    let has_alarm_section = r["queue_alarms"].is_array()
        || r["plugins"].is_array()
        || r["plugin_path_warnings"].is_array();
    let mirror_msg = mirror_line(&r["mirror"], main_checkout_has_conflict(r, &r["mirror"]));
    if has_alarm_section && r["mirror"]["alarm"] == true {
        (true, None, mirror_msg)
    } else {
        (has_alarm_section, mirror_msg, None)
    }
}

fn bare_center_text(r: &Value) -> String {
    let mut lines = vec![format!("主干 {}（裸仓库中心）", short(&r["main"]))];
    let (has_alarm_section, inline_mirror, mirror_alarm) = split_mirror_for_alarms(r);
    lines.extend(inline_mirror);
    lines.extend(main_note_lines(&r["main_note"]));
    let entries: Vec<String> = items(&r["queue"]).map(entry_line).collect();
    if entries.is_empty() {
        lines.push("队列是空的。".to_string());
    } else {
        lines.push(format!("队列（{} 条）：", entries.len()));
        lines.extend(entries.into_iter().map(|l| format!("  {l}")));
    }
    if has_alarm_section {
        lines.extend(crate::queue_text::alarm_lines(r, mirror_alarm));
    }
    lines.join("\n")
}

pub(crate) fn work_text(r: &Value) -> String {
    text_of(r, false, &HashMap::new())
}

/// `aigit status`: the work report plus this directory's reverted landings and
/// peer-conflict display hints (directory name and relay containment).
pub(crate) fn status_text_with_peers(r: &Value, peers: &HashMap<String, PeerHint>) -> String {
    text_of(r, true, peers)
}

fn text_of(r: &Value, with_reverted: bool, peers: &HashMap<String, PeerHint>) -> String {
    if r["workdir"].is_null() {
        return bare_center_text(r);
    }
    let st = &r["status"];
    let mut lines = work_header_lines(r, st);
    if with_reverted {
        lines.extend(reverted_lines(r));
    }
    lines.extend(work_details_with_peers(r, peers));
    lines.join("\n")
}

/// The listed reverted landings, newest revert first, and how many more
/// there are when the list stops short of `reverted_total`.
fn reverted_lines(r: &Value) -> Vec<String> {
    let listed: Vec<&Value> = items(&r["reverted"]).collect();
    let skipped = r["reverted_skipped"].as_u64().unwrap_or(0);
    if listed.is_empty() && skipped == 0 {
        return vec![];
    }
    let mut lines = Vec::new();
    if !listed.is_empty() {
        lines.push("这个目录被撤回的落地（最新的撤回在前）：".to_string());
        for row in &listed {
            let landing = short(&row["landing"]);
            let revert_commit = short(&row["revert_commit"]);
            let title = match s(&row["title"]).trim() {
                "" => format!("落地 {landing}"),
                title => format!("“{title}”（落地 {landing}）"),
            };
            let (reason_title, reason_body) = if row["default_reason"] == true {
                (String::new(), String::new())
            } else {
                let (parsed_title, parsed_body) =
                    workdir::split_reason_title_body(s(&row["reason"]));
                let body = match row.get("reason_body").and_then(Value::as_str) {
                    Some(b) if !b.trim().is_empty() => b.to_string(),
                    Some(_) => String::new(),
                    None => parsed_body,
                };
                (parsed_title, body)
            };
            let reason = if reason_title.is_empty() {
                String::new()
            } else {
                format!("：{reason_title}")
            };
            let sep = if reason.ends_with('。') { "" } else { "。" };
            let files = paths(&row["files"]);
            lines.push(format!(
                "  {title} 被 {revert_commit} 撤回{reason}{sep}改到的文件：{files}"
            ));
            let body_lines: Vec<&str> = reason_body
                .lines()
                .map(str::trim_end)
                .filter(|l| !l.trim().is_empty() && !l.starts_with("Aigit-"))
                .collect();
            for line in body_lines.iter().take(MAX_REVERT_BODY_LINES) {
                lines.push(format!("    {line}"));
            }
            if body_lines.len() > MAX_REVERT_BODY_LINES {
                let rest = body_lines.len() - MAX_REVERT_BODY_LINES;
                lines.push(format!(
                    "    ……（另有 {rest} 行，完整说明见 git show {revert_commit}）"
                ));
            }
            if !landing.is_empty() {
                lines.push(format!(
                    "    原内容未丢：git show {landing} 看原改动（要的话在新主干上重做）"
                ));
            }
        }
        let more = r["reverted_total"]
            .as_u64()
            .map_or(0, |total| total.saturating_sub(listed.len() as u64));
        if more > 0 {
            lines.push(format!(
                "另有 {more} 次，用 aigit status --all-reverted 看全部。"
            ));
        }
    }
    if skipped > 0 {
        lines.push(format!(
            "另有 {skipped} 条撤回记录的目标提交找不到，已跳过。"
        ));
    }
    lines
}

pub(super) fn work_details(r: &Value) -> Vec<String> {
    work_details_with_peers(r, &HashMap::new())
}

fn work_details_with_peers(r: &Value, peers: &HashMap<String, PeerHint>) -> Vec<String> {
    let st = &r["status"];
    let mut lines = Vec::new();
    let (pending, unresolved) = (paths(&r["pending"]), paths(&r["unresolved"]));
    if r["unfinished_write"] == true {
        lines.push("有一步写盘没做完，运行 aigit sync 接着做。".to_string());
    }
    if !unresolved.is_empty() {
        lines.push(format!(
            "这些文件里有冲突标记要解，解完运行 aigit sync：{unresolved}"
        ));
    } else if r["merging"].is_string() {
        let to = short(&r["merging"]);
        lines.push(format!(
            "主干 {to} 已并进文件，但 HEAD 还没跟上，运行 aigit sync 把它做完。"
        ));
    } else if !pending.is_empty() || (r["behind"] == true && has_main_conflict(r)) {
        if pending.is_empty() {
            lines.push(
                "主干有新内容和这里的修改冲突，没有并入。运行 aigit merge 把冲突写进文件来解。"
                    .to_string(),
            );
        } else {
            lines.push(format!("主干有新内容和这里的修改冲突，没有并入：{pending}"));
            lines.push("运行 aigit merge 把冲突写进文件来解。".to_string());
        }
    } else if r["behind"] == true {
        if r["caught_up_from"].is_string() {
            lines.push("在那之后主干又有新内容还没并入，运行 aigit sync。".to_string());
        } else {
            lines.push("主干有新内容还没并入，运行 aigit sync。".to_string());
        }
    }
    let (has_alarm_section, inline_mirror, mirror_alarm) = split_mirror_for_alarms(r);
    lines.extend(inline_mirror);
    if let Some(why) = r["main_hook"]["why"].as_str() {
        lines.push(format!("未安装主检出钩子（post-commit）：{why}。"));
    }
    lines.extend(main_note_lines(&r["main_note"]));
    lines.extend(conflict_lines(
        &st["conflicts"],
        r["workdir"].as_str(),
        peers,
    ));
    let q = &st["queue"];
    if IN_LINE.contains(&s(&q["state"])) {
        lines.push(format!("落地请求：{}", entry_line(q)));
    }
    if r["closed"].is_null() && st.is_object() {
        let active_landed = st["version"]["commit"].as_str().and_then(|cur| {
            items(&st["landed"])
                .filter(|l| l["reverted"].is_null() && l["version"].as_str() == Some(cur))
                .last()
        });
        if let Some(hit) = active_landed {
            lines.push(format!("当前版本已落地（主干 {}）。", short(&hit["main"])));
        }
    }
    match s(&r["closed"]) {
        "landed" => lines.push("这个改动已全部落地，已关闭。".to_string()),
        "empty" => lines.push("这个目录已经和主干一样，改动已关闭。".to_string()),
        _ => {}
    }
    lines.extend(work_events_lines(r));
    if has_alarm_section {
        lines.extend(crate::queue_text::alarm_lines(r, mirror_alarm));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::main_note_lines;
    use serde_json::json;

    #[test]
    fn main_note_lines_filter_older_non_fail_and_show_current_or_older_fail() {
        let older_tests_fail = json!({
            "commit": "1111111100000000", "behind": 20, "text": "tests: fail\n- all：失败",
            "latest": [{"source": "tests", "outcome": "fail", "commit": "1111111100000000", "behind": 20, "text": "tests: fail\n- all：失败"}]
        });
        assert_eq!(
            main_note_lines(&older_tests_fail),
            vec![
                "最新测过的是较早的主干提交 11111111（非当前主干，之后还有 20 个提交没测）：tests: fail"
            ]
        );

        let older_flaky = json!({
            "commit": "aaaa111100000000", "behind": 8,
            "text": "tests: flaky（时好时坏，不怪任何落地）\n- all：时好时坏（不怪任何落地）",
            "latest": [{"source": "tests", "outcome": "flaky", "commit": "aaaa111100000000", "behind": 8, "text": "tests: flaky（时好时坏，不怪任何落地）\n- all：时好时坏（不怪任何落地）"}]
        });
        assert!(main_note_lines(&older_flaky).is_empty());

        let mixed_older_non_fail = json!({
            "commit": "2222222200000000", "behind": 5, "text": "tests: pass\n\nlint: ok",
            "latest": [
                {"source": "tests", "outcome": "pass", "commit": "2222222200000000", "behind": 5, "text": "tests: pass"},
                {"source": "lint", "outcome": "ok", "commit": "2222222200000000", "behind": 5, "text": "lint: ok"}
            ]
        });
        assert!(main_note_lines(&mixed_older_non_fail).is_empty());

        let mixed_older_one_fail = json!({
            "commit": "2222222200000000", "behind": 5, "text": "tests: pass\n\nlint: fail",
            "latest": [
                {"source": "tests", "outcome": "pass", "commit": "2222222200000000", "behind": 5, "text": "tests: pass"},
                {"source": "lint", "outcome": "fail", "commit": "2222222200000000", "behind": 5, "text": "lint: fail"}
            ]
        });
        assert_eq!(
            main_note_lines(&mixed_older_one_fail),
            vec![
                "较早的主干提交 22222222（非当前主干，之后还有 5 个提交无新说明）上有说明：lint: fail"
            ]
        );

        let current_both = json!({
            "commit": "3333333300000000", "behind": 0, "text": "lint: ok\n\ntests: flaky（时好时坏，不怪任何落地）",
            "latest": [
                {"source": "lint", "outcome": "ok", "commit": "3333333300000000", "behind": 0, "text": "lint: ok"},
                {"source": "tests", "outcome": "flaky", "commit": "3333333300000000", "behind": 0, "text": "tests: flaky（时好时坏，不怪任何落地）"}
            ]
        });
        assert_eq!(
            main_note_lines(&current_both),
            vec!["主干 33333333 上有说明：lint: ok；tests: flaky（时好时坏，不怪任何落地）"]
        );

        let fallback_pass =
            json!({"commit": "4444444400000000", "behind": 3, "text": "tests: pass"});
        assert!(main_note_lines(&fallback_pass).is_empty());
        let fallback_fail =
            json!({"commit": "4444444400000000", "behind": 3, "text": "tests: fail"});
        assert_eq!(
            main_note_lines(&fallback_fail),
            vec![
                "最新测过的是较早的主干提交 44444444（非当前主干，之后还有 3 个提交没测）：tests: fail"
            ]
        );
    }
}
