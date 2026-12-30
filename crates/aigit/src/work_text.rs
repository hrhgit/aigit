//! Human-readable formatting for work-directory and bare-center status outputs
//! (`aigit status`, `aigit sync`, `aigit publish`, `aigit merge`).
use crate::notes::{main_note_lines, notified_dirs};
use crate::text::{
    conflict_lines, conflict_paths, entry_line, event_line, has_main_conflict, lines_or,
    main_checkout_has_conflict, mirror_line, paths, s, short,
};
use crate::workdir::{self, IN_LINE, PeerHint, items};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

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

fn record_line(record: &Value) -> Option<String> {
    match record["state"].as_str() {
        Some("gap") => {
            let count = record["count"].as_u64().unwrap_or(0);
            let files: Vec<&str> = items(&record["files"]).filter_map(Value::as_str).collect();
            let listed = if files.is_empty() {
                String::new()
            } else {
                format!("：{}", files.join("、"))
            };
            let tail = if record["truncated"] == true {
                "，其余省略"
            } else {
                ""
            };
            Some(format!("有 {count} 个文件的改动还没记下{listed}{tail}。"))
        }
        Some("unknown") => Some(format!(
            "没法核对这个目录有没有漏记：{}。",
            s(&record["message"])
        )),
        _ => None,
    }
}

fn work_header_lines(r: &Value, st: &Value) -> Vec<String> {
    let mut lines = vec![];
    if let Some(line) = record_line(&r["record"]) {
        lines.push(line);
    }
    if st.is_null() {
        if let Some(line) = unpublished_line(r, false) {
            lines.push(line);
        } else if paths(&r["unresolved"]).is_empty()
            && (r["record"].is_null() || r["record"]["state"] == "clean")
        {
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
    if r["merged"] == true && paths(&r["unresolved"]).is_empty() {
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
            "aigit.followCommand 还没确认已把主干 {to} 完整并入。运行 aigit sync 核对并补齐。"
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
                "主干已并入当前分支，你的未落地提交 {short_sha} 仍在分支历史里，照常 aigit land 即可（git log --first-parent 可见）。"
            ));
        } else {
            lines.push(format!(
                "主干已并入当前分支，你的 {count} 个未落地提交（最新 {short_sha}）仍在分支历史里，照常 aigit land 即可（git log --first-parent 可见）。"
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

fn record_dirs_line(report: &Value) -> Option<String> {
    let count = report["record_dirs"].as_array()?.len();
    if count == 0 {
        return None;
    }
    let overdue = items(&report["record_dirs"])
        .filter(|dir| dir["alarm"] == true)
        .count();
    let mut line = format!("其他 {count} 个工作目录上次核对时有未记改动或未能核对");
    if overdue > 0 {
        line.push_str(&format!("，其中 {overdue} 个已到期"));
    }
    line.push('。');
    Some(line)
}

pub(crate) fn record_status_text(report: &Value) -> String {
    record_line(&report["record"])
        .into_iter()
        .chain(record_dirs_line(report))
        .collect::<Vec<_>>()
        .join("\n")
}

fn bare_center_text(r: &Value) -> String {
    let mut lines = vec![format!("主干 {}（裸仓库中心）", short(&r["main"]))];
    let (has_alarm_section, inline_mirror, mirror_alarm) = split_mirror_for_alarms(r);
    lines.extend(record_dirs_line(r));
    lines.extend(inline_mirror);
    if let Some(locks) = r["git_locks"].as_array() {
        lines.extend(workdir::git_locks::lines(locks));
    }
    lines.extend(main_note_lines(&r["main_note"], true));
    lines.extend(notified_dirs(r));
    let entries: Vec<String> = items(&r["queue"]).map(entry_line).collect();
    if entries.is_empty() {
        lines.push("队列是空的。".to_string());
    } else {
        lines.push(format!("队列（{} 条）：", entries.len()));
        lines.extend(entries.into_iter().map(|l| format!("  {l}")));
    }
    if has_alarm_section {
        lines.extend(crate::queue_text::alarm_lines(r, mirror_alarm, true).center);
    }
    lines.join("\n")
}

pub(crate) struct StatusHints<'a> {
    pub peers: &'a HashMap<String, PeerHint>,
    pub unresolved_on_disk: Option<&'a [String]>,
    pub all_reverted: bool,
    pub all: bool,
}

pub(crate) fn work_text(r: &Value) -> String {
    let empty = HashMap::new();
    let hints = StatusHints {
        peers: &empty,
        unresolved_on_disk: None,
        all_reverted: false,
        all: false,
    };
    text_of(r, false, &hints)
}

/// `aigit status`: the work report plus this directory's reverted landings,
/// peer-conflict display hints and disk marker check.
pub(crate) fn status_text_with_hints(r: &Value, hints: &StatusHints<'_>) -> String {
    text_of(r, true, hints)
}

fn text_of(r: &Value, with_reverted: bool, hints: &StatusHints<'_>) -> String {
    if r["workdir"].is_null() {
        return bare_center_text(r);
    }
    let st = &r["status"];
    let mut lines = work_header_lines(r, st);
    lines.extend(record_dirs_line(r));
    if with_reverted {
        lines.extend(crate::reverted_text::status_lines(r, hints.all_reverted));
    }
    lines.extend(work_details_with_hints(
        r,
        hints.peers,
        hints.unresolved_on_disk,
        hints.all,
    ));
    lines.join("\n")
}

pub(super) fn work_details(r: &Value) -> Vec<String> {
    work_details_with_hints(r, &HashMap::new(), None, false)
}

fn covered_main_conflict_paths(r: &Value) -> HashSet<&str> {
    let mut shown = HashSet::new();
    for key in ["unresolved", "pending"] {
        for p in items(&r[key]).filter_map(Value::as_str) {
            shown.insert(p);
        }
    }
    shown
}

/// What is left to resolve, told by what the files hold now: a binary file or
/// one marked `-merge` conflicts with no markers in it.
fn unresolved_lines(r: &Value, left: &[String], wrote: bool) -> Vec<String> {
    let root = std::path::Path::new(s(&r["workdir"]));
    let (marked, bare): (Vec<_>, Vec<_>) = left
        .iter()
        .map(String::as_str)
        .partition(|p| crate::workdir::has_markers(&root.join(p)).unwrap_or(true));
    let mut lines = Vec::new();
    if !marked.is_empty() {
        let what = match wrote {
            true => "已把冲突标记写进文件",
            false => "这些文件里有冲突标记要解",
        };
        lines.push(format!(
            "{what}，解完运行 aigit sync：{}",
            marked.join("、")
        ));
    }
    if !bare.is_empty() {
        lines.push(format!(
            "这些文件两边都动过，但里面没有冲突标记，可能只有一边的内容。对照主干改成要留的样子，再运行 aigit sync：{}",
            bare.join("、")
        ));
    }
    lines
}

fn sync_state_lines(r: &Value, unresolved_on_disk: Option<&[String]>) -> Vec<String> {
    let mut lines = Vec::new();
    let (pending, unresolved) = (paths(&r["pending"]), paths(&r["unresolved"]));
    let detail = &r["unfinished_write_detail"];
    let locks = r["git_locks"].as_array().filter(|locks| !locks.is_empty());
    if let Some(locks) = locks {
        lines.extend(workdir::git_locks::lines(locks));
    }
    if r["unfinished_write"] == true && detail["verdict"] == "unsettled" {
        lines.push(format!(
            "有一步写盘没做完，判断不了做完没有（{}）。{}",
            s(&detail["why"]),
            s(&detail["hint"])
        ));
        return lines;
    } else if r["unfinished_write"] == true {
        if locks.is_some() {
            lines.push("有一步写盘没做完。".into());
            return lines;
        }
        lines.push("有一步写盘没做完，运行 aigit sync 接着做。".to_string());
    }
    if !unresolved.is_empty() {
        match unresolved_on_disk {
            Some([]) => lines.push("冲突标记已去掉，运行 aigit sync 收尾。".to_string()),
            Some(left) => lines.extend(unresolved_lines(r, left, false)),
            None => {
                let left = crate::workdir::strings(&r["unresolved"]);
                lines.extend(unresolved_lines(r, &left, r["merged"] == true));
            }
        }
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
        let blocked = conflict_paths(&r["catch_up_blocked"]);
        if !blocked.is_empty() {
            if r["catch_up_blocked_conflict"] == true {
                lines.push(format!(
                    "主干有新内容和这里的修改冲突，没有自动并入：{blocked}"
                ));
                lines.push("运行 aigit merge 把冲突写进文件来解。".to_string());
            } else {
                lines.push(format!(
                    "主干的新内容改到了这里也在改的文件，没有自动并入：{blocked}。运行 aigit sync 并入。"
                ));
            }
        } else if r["caught_up_from"].is_string() {
            lines.push("在那之后主干又有新内容还没并入，运行 aigit sync。".to_string());
        } else {
            lines.push("主干有新内容还没并入，运行 aigit sync。".to_string());
        }
    }
    lines
}

fn work_details_with_hints(
    r: &Value,
    peers: &HashMap<String, PeerHint>,
    unresolved_on_disk: Option<&[String]>,
    all: bool,
) -> Vec<String> {
    let st = &r["status"];
    let mut lines = sync_state_lines(r, unresolved_on_disk);
    let (has_alarm_section, inline_mirror, mirror_alarm) = split_mirror_for_alarms(r);
    lines.extend(inline_mirror);
    if let Some(hook) = r["main_hook"].as_object() {
        let state = hook.get("state").and_then(Value::as_str);
        let why = hook.get("why").and_then(Value::as_str).unwrap_or("");
        let line = match state {
            Some("outdated") => format!("主检出钩子（post-commit）需要升级：{why}。"),
            Some("invalid") => format!("主检出钩子（post-commit）有问题：{why}。"),
            _ => format!("未安装主检出钩子（post-commit）：{why}。"),
        };
        lines.push(line);
    }
    let shown_main = covered_main_conflict_paths(r);
    let filtered_conflicts = Value::Array(
        items(&st["conflicts"])
            .filter(|c| {
                if !c["with"].is_null() || shown_main.is_empty() {
                    return true;
                }
                let ps: Vec<&str> = items(&c["paths"]).filter_map(Value::as_str).collect();
                ps.is_empty() || !ps.iter().all(|p| shown_main.contains(p))
            })
            .cloned()
            .collect(),
    );
    lines.extend(conflict_lines(
        &filtered_conflicts,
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
        let alarms = crate::queue_text::alarm_lines(r, mirror_alarm, all);
        lines.extend(alarms.local);
        lines.extend(main_note_lines(&r["main_note"], all));
        lines.extend(notified_dirs(r));
        lines.extend(alarms.center);
    }
    lines
}

pub(crate) fn dirs_text(listed: &Value) -> String {
    let line = |row: &Value| {
        let doing = match row["change"].as_str() {
            Some(_) => format!("改动 {} {}", short(&row["change"]), s(&row["title"])),
            None if !paths(&row["catch_up_blocked"]).is_empty() => {
                if row["catch_up_blocked_uncommitted"] == true {
                    "有没提交的修改（未发布为改动）".to_string()
                } else {
                    "有未发布的提交".to_string()
                }
            }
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
                for detail in work_details(&status) {
                    line.push_str("\n  ");
                    line.push_str(&detail);
                }
            }
        }
        line
    };
    lines_or(&listed["dirs"], line, "没有已接入的工作目录")
}
