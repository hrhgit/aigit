//! Human-readable formatting for `aigit` command outputs.
use crate::workdir::{self, IN_LINE, items};
use aigit_core::names::format_who;
use serde_json::Value;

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
        format!("{dir}  {branch}  {}", doing.trim_end())
    };
    lines_or(&listed["dirs"], line, "没有已接入的工作目录")
}

pub(crate) fn short(v: &Value) -> String {
    s(v).chars().take(8).collect()
}

pub(crate) fn s(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}

fn paths(v: &Value) -> String {
    items(v).map(s).collect::<Vec<_>>().join("、")
}

fn conflict_line(c: &Value) -> String {
    if c["with"].is_null() {
        format!("和主干冲突：{}", paths(&c["paths"]))
    } else {
        let who = format_who(&c["who"], s(&c["name"]));
        let title = s(&c["title"]);
        format!(
            "和 {who} 的改动冲突（{} “{title}”）：{}",
            short(&c["with"]),
            paths(&c["paths"])
        )
    }
}

fn entry_state(state: &str) -> &str {
    match state {
        "queued" => "排队中",
        "waiting" => "hook 说还要等",
        "landed" => "已落地",
        "rejected" => "被退回",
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

fn main_checkout_has_conflict(r: &Value, m: &Value) -> bool {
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
    items(&r["pending"]).next().is_some()
        || items(&r["status"]["conflicts"]).any(|c| c["with"].is_null())
}

fn main_note_lines(note: &Value) -> Vec<String> {
    let format_at = |behind: u64, commit: &str, said: &str| match behind {
        0 => format!("主干 {commit} 上有说明：{said}"),
        n => format!("较早的主干提交 {commit}（往回第 {n} 个，非当前主干）上有说明：{said}"),
    };
    let Some(text) = note["text"].as_str() else {
        return note["error"]
            .as_str()
            .map(|e| vec![format!("没能读主干上的说明：{e}")])
            .unwrap_or_default();
    };
    let fallback_commit = short(&note["commit"]);
    let fallback_behind = note["behind"].as_u64().unwrap_or(0);
    let mut groups: Vec<(u64, String, Vec<&str>)> = vec![];
    for item in items(&note["latest"]) {
        let Some(first) = item["text"].as_str().and_then(|t| t.lines().next()) else {
            continue;
        };
        let commit = match item["commit"].as_str() {
            Some(_) => short(&item["commit"]),
            None => fallback_commit.clone(),
        };
        let behind = item["behind"].as_u64().unwrap_or(fallback_behind);
        if let Some((_, _, list)) = groups
            .iter_mut()
            .find(|(b, c, _)| *b == behind && *c == commit)
        {
            list.push(first);
        } else {
            groups.push((behind, commit, vec![first]));
        }
    }
    if groups.is_empty() {
        let first = text.lines().next().unwrap_or("");
        return vec![format_at(fallback_behind, &fallback_commit, first)];
    }
    groups
        .into_iter()
        .map(|(behind, commit, list)| format_at(behind, &commit, &list.join("；")))
        .collect()
}

fn work_header_lines(r: &Value, st: &Value) -> Vec<String> {
    let mut lines = vec![];
    if st.is_null() {
        lines.push("这个目录没有进行中的改动。".to_string());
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
                    lines.push(format!(
                        "上一个{named}已落地（主干 {}）。",
                        short(&last["relanded"])
                    ));
                } else {
                    lines.push(format!(
                        "上一个{named}的落地被撤回了。这个目录跟上主干以后，那份内容留在这里，算没落地的修改。"
                    ));
                }
            } else {
                lines.push(format!("上一个{named}已落地（主干 {main}）。"));
            }
        }
    } else {
        let (id, title) = (short(&st["change"]["id"]), s(&st["change"]["title"]));
        lines.push(format!("改动 {id} “{title}”，共 {} 版", st["versions"]));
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
    if r["workdir"].is_null() {
        return bare_center_text(r);
    }
    let st = &r["status"];
    let mut lines = work_header_lines(r, st);
    let (pending, unresolved) = (paths(&r["pending"]), paths(&r["unresolved"]));
    if !unresolved.is_empty() {
        lines.push(format!(
            "这些文件里有冲突标记要解，解完运行 aigit sync：{unresolved}"
        ));
    } else if r["merging"].is_string() {
        let to = short(&r["merging"]);
        lines.push(format!(
            "主干 {to} 已并进文件，但 HEAD 还没跟上，运行 aigit sync 把它做完。"
        ));
    } else if !pending.is_empty() {
        lines.push(format!("有新内容和这里的修改冲突，没有并入：{pending}"));
        lines.push("运行 aigit merge 把冲突写进文件来解。".to_string());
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
    lines.extend(items(&st["conflicts"]).map(conflict_line));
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
        } else if items(&st["landed"]).any(|l| l["reverted"].is_string())
            && items(&st["landed"]).all(|l| l["reverted"].is_string())
        {
            let id = short(&st["change"]["id"]);
            lines.push(format!("改动 {id} 已撤回，可以接着改或者 aigit abandon。"));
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
    lines.join("\n")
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
            if let Some(line) = mirror_line(&v["mirror"], conflict_here) {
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
        let mut reverted = false;
        for l in items(&r["landed"]).filter(|l| l["version"] == v["commit"]) {
            if l["reverted"].is_null() {
                live = true;
            } else {
                reverted = true;
            }
        }
        let landed = if live {
            "  [已落地]"
        } else if reverted {
            "  [已撤回]"
        } else {
            ""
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
