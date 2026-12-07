//! Human-readable formatting for `aigit` command outputs.
use crate::workdir;
use serde_json::Value;

pub(crate) fn dirs_text(listed: &Value) -> String {
    let rows = listed["dirs"].as_array().into_iter().flatten();
    let lines: Vec<String> = rows
        .map(|row| {
            let doing = match row["change"].as_str() {
                Some(_) => format!("改动 {} {}", short(&row["change"]), s(&row["title"])),
                None => "没有进行中的改动".to_string(),
            };
            format!(
                "{}  {}  {}",
                s(&row["dir"]),
                s(&row["branch"]),
                doing.trim_end()
            )
        })
        .collect();
    if lines.is_empty() {
        return "没有用着 aigit 的工作目录".to_string();
    }
    lines.join("\n")
}

pub(crate) fn short(v: &Value) -> String {
    v.as_str().unwrap_or("").chars().take(8).collect()
}

pub(crate) fn s(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}

fn paths(v: &Value) -> String {
    v.as_array()
        .into_iter()
        .flatten()
        .map(s)
        .collect::<Vec<_>>()
        .join("、")
}

fn conflict_line(c: &Value) -> String {
    if c["with"].is_null() {
        format!("和主干冲突：{}", paths(&c["paths"]))
    } else {
        format!(
            "和改动 {} “{}”（{}）冲突：{}",
            short(&c["with"]),
            s(&c["title"]),
            s(&c["name"]),
            paths(&c["paths"])
        )
    }
}

fn entry_state(state: &str) -> &str {
    match state {
        "queued" => "排队中",
        "asking" => "在问 hook",
        "landing" => "正在落地",
        "waiting" => "hook 说还要等",
        "landed" => "已落地",
        "rejected" => "被退回",
        "canceled" => "已取消",
        "noop" => "内容已在主干里",
        other => other,
    }
}

pub(crate) fn entry_line(e: &Value) -> String {
    if e["to"].is_string() {
        return format!(
            "第 {} 号  把主干退回到 {}  {}",
            e["entry"],
            short(&e["to"]),
            entry_state(s(&e["state"]))
        );
    }
    let mut line = format!(
        "第 {} 号  改动 {}  版本 {}  {}",
        e["entry"],
        short(&e["change"]),
        short(&e["version"]),
        entry_state(s(&e["state"]))
    );
    let why = s(&e["detail"]["message"]);
    if !why.is_empty() {
        line.push_str(&format!("：{why}"));
    }
    line
}

pub(crate) fn change_line(c: &Value) -> String {
    let mut line = format!(
        "{}  {} 版  {}  {}",
        short(&c["id"]),
        c["versions"],
        s(&c["name"]),
        s(&c["title"])
    );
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
    let what = match s(&e["kind"]) {
        "opened" => format!("新改动 “{}”（{}）", s(&d["title"]), s(&d["name"])),
        "version" => format!("第 {} 版 {}", d["seq"], short(&d["version"])),
        "conflict_found" if d["with"].is_null() => format!("和主干冲突：{}", paths(&d["paths"])),
        "conflict_found" => format!("和改动 {} 冲突：{}", short(&d["with"]), paths(&d["paths"])),
        "conflict_cleared" if d["with"].is_null() => "和主干的冲突没有了".to_string(),
        "conflict_cleared" => format!("和改动 {} 的冲突没有了", short(&d["with"])),
        "enqueued" if !d["to"].is_null() => format!(
            "请求把主干退回到 {}（第 {} 号）",
            short(&d["to"]),
            d["entry"]
        ),
        "enqueued" if !d["reverts"].is_null() => {
            format!(
                "请求撤回落地 {}（第 {} 号）",
                short(&d["reverts"]),
                d["entry"]
            )
        }
        "enqueued" => format!(
            "请求落地版本 {}（第 {} 号）",
            short(&d["version"]),
            d["entry"]
        ),
        "candidate" => format!("第 {} 号生成了候选 {}", d["entry"], short(&d["candidate"])),
        "landed" => format!(
            "版本 {} 已落地，主干是 {}",
            short(&d["version"]),
            short(&d["main"])
        ),
        "reverted" => format!(
            "落地 {} 已撤回，主干是 {}{}",
            short(&d["landing"]),
            short(&d["main"]),
            if d["reopened"] == true {
                "；改动重新打开"
            } else {
                ""
            }
        ),
        "rejected" => format!("第 {} 号：{}", d["entry"], workdir::rejection(d)),
        "waiting" => format!("第 {} 号：hook 说还要等。{}", d["entry"], s(&d["message"])),
        "noop" => format!("第 {} 号：内容已经在主干里", d["entry"]),
        "canceled" => format!("第 {} 号已取消", d["entry"]),
        "closed" => format!("改动已关闭（{}）", s(&d["reason"])),
        "landings_dropped" => {
            let n = d["landings"].as_array().map_or(0, Vec::len);
            let k = d["carriers"].as_array().map_or(0, Vec::len);
            format!(
                "主干被 git 退回，丢下了 {n} 次落地；{k} 个进行中的改动并过这些内容，下次落地会带回主干"
            )
        }
        "main_advanced" if d["rewritten"] == true => {
            format!("主干被改写，现在在 {}", short(&d["to"]))
        }
        "main_advanced" => format!("主干前进到 {}", short(&d["to"])),
        "branch_apart" if d["kind"] == "unrelated" => {
            format!("分支 {} 和主干没有共同的历史，没有并入主干", s(&d["name"]))
        }
        "branch_apart" => format!(
            "分支 {} 上的新提交和主干冲突，没有并入主干：{}",
            s(&d["name"]),
            paths(&d["paths"])
        ),
        other => other.to_string(),
    };
    let change = short(&e["change"]);
    if change.is_empty() {
        format!("[{}] {what}", e["seq"])
    } else {
        format!("[{}] {change} {what}", e["seq"])
    }
}

/// What stands between the branch `main` and main, when something does.
fn mirror_line(m: &Value) -> Option<String> {
    let name = s(&m["branch"]);
    match s(&m["state"]) {
        "conflict" => Some(format!(
            "分支 {name} 上的新提交和主干有冲突，没有并入主干：{}。在检出 {name} 的目录里运行 git merge aigit/main，解决后提交，两边就对齐了。",
            paths(&m["paths"])
        )),
        "bad_ref" => Some(format!("分支 {name} 没有和主干对齐：{}", s(&m["why"]))),
        "unrelated" => Some(format!(
            "分支 {name} 和主干没有共同的历史，aigit 不会让它们对齐。"
        )),
        "behind" if !s(&m["why"]).is_empty() => {
            Some(format!("分支 {name} 还没跟上主干：{}", s(&m["why"])))
        }
        "apart" if !s(&m["why"]).is_empty() => {
            Some(format!("分支 {name} 和主干不在一条线上：{}", s(&m["why"])))
        }
        _ => None,
    }
}

/// Landings main was put back from that this directory still has.
fn carried_line(carried: &Value) -> Option<String> {
    let list = carried.as_array().filter(|l| !l.is_empty())?;
    let mut files: Vec<&str> = list
        .iter()
        .flat_map(|c| c["paths"].as_array().into_iter().flatten())
        .filter_map(Value::as_str)
        .collect();
    files.sort_unstable();
    files.dedup();
    let commits: Vec<String> = list.iter().map(|c| short(&c["landing"])).collect();
    Some(format!(
        "这个目录带着主干上已经被退掉的 {} 次落地的内容（{}），下次落地会把它们带回主干。不要的话，在这里 git revert --no-edit {} 把它们去掉再落地；要留着就不用管。",
        list.len(),
        files.join("、"),
        commits.join(" ")
    ))
}

pub(crate) fn work_text(r: &Value) -> String {
    let mut lines = vec![];
    let st = &r["status"];
    if st.is_null() {
        lines.push("这个目录没有进行中的改动。".to_string());
    } else {
        let c = &st["change"];
        lines.push(format!(
            "改动 {} “{}”，共 {} 版",
            short(&c["id"]),
            s(&c["title"]),
            st["versions"]
        ));
    }
    if r["published"].is_string() {
        lines.push(format!("已记下新版本 {}。", short(&r["published"])));
    }
    if r["merged"] == true {
        lines.push("已把新内容并进文件。".to_string());
    }
    if r["caught_up_from"].is_string() {
        lines.push(format!(
            "这里没有命令在用的时候，主干的新内容已经自动并进了这个目录（之前基于 {}）。",
            short(&r["caught_up_from"])
        ));
    }
    let pending = paths(&r["pending"]);
    let unresolved = paths(&r["unresolved"]);
    if !unresolved.is_empty() {
        lines.push(format!(
            "这些文件里有冲突标记要解，解完运行 aigit sync：{unresolved}"
        ));
    } else if !pending.is_empty() {
        lines.push(format!("有新内容和这里的修改冲突，没有并入：{pending}"));
        lines.push("运行 aigit merge 把冲突写进文件来解。".to_string());
    } else if r["behind"] == true {
        lines.push("主干有新内容还没并入，运行 aigit sync。".to_string());
    }
    lines.extend(mirror_line(&r["mirror"]));
    lines.extend(carried_line(&r["carried"]));
    if let Some(why) = r["main_hook"]["why"].as_str() {
        lines.push(format!("未安装 post-commit 钩子：{why}。"));
    }
    let note = &r["main_note"];
    if let Some(text) = note["text"].as_str() {
        let at = match note["behind"].as_u64() {
            Some(0) => format!("主干 {} 上", short(&note["commit"])),
            _ => format!(
                "主干往回第 {} 个提交 {} 上",
                note["behind"],
                short(&note["commit"])
            ),
        };
        lines.push(format!("{at}有说明：{}", text.lines().next().unwrap_or("")));
    } else if let Some(e) = note["error"].as_str() {
        lines.push(format!("没能读主干上的说明：{e}"));
    }
    for c in st["conflicts"].as_array().into_iter().flatten() {
        lines.push(conflict_line(c));
    }
    let q = &st["queue"];
    if matches!(s(&q["state"]), "queued" | "asking" | "landing" | "waiting") {
        lines.push(format!("落地请求：{}", entry_line(q)));
    }
    match s(&r["closed"]) {
        "landed" => lines.push("这个改动已全部落地，已关闭。".to_string()),
        "empty" => lines.push("这个目录已经和主干一样，改动已关闭。".to_string()),
        _ => {}
    }
    let news: Vec<String> = r["events"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| {
            !matches!(
                s(&e["kind"]),
                "opened"
                    | "version"
                    | "enqueued"
                    | "candidate"
                    | "closed"
                    | "canceled"
                    | "branch_apart" // said above for as long as it stands
            )
        })
        .map(event_line)
        .collect();
    if !news.is_empty() {
        lines.push("新消息：".to_string());
        lines.extend(news.into_iter().map(|l| format!("  {l}")));
    }
    lines.join("\n")
}

pub(crate) fn land_text(v: &Value) -> String {
    let e = &v["entry"];
    match s(&e["state"]) {
        "landed" if v["work"].is_null() => format!(
            "已落地。但这个目录还没跟上主干：{}\n处理后运行 aigit sync",
            s(&v["work_error"]["message"])
        ),
        "landed" => {
            let mut text = format!(
                "已落地，主干现在是 {}。\n{}",
                short(&v["work"]["main"]),
                work_text(&v["work"])
            );
            if let Some(line) = mirror_line(&v["mirror"]) {
                text.push('\n');
                text.push_str(&line);
            }
            text
        }
        "noop" => "这些内容已经在主干里，没有新的要落地。".to_string(),
        "waiting" => format!(
            "hook 说还要等：{}\n等的事办完后运行 aigit queue retry {}",
            s(&e["detail"]["message"]),
            e["entry"]
        ),
        _ => format!("已排队，第 {} 号。", e["entry"]),
    }
}

pub(crate) fn show_text(r: &Value) -> String {
    let c = &r["change"];
    let mut lines = vec![format!(
        "改动 {}  “{}”  {}  {}",
        s(&c["id"]),
        s(&c["title"]),
        s(&c["name"]),
        if c["state"] == "open" {
            "进行中"
        } else {
            "已关闭"
        }
    )];
    for v in r["all_versions"].as_array().into_iter().flatten() {
        let landed = r["landed"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|l| l["version"] == v["commit"]);
        lines.push(format!(
            "  第 {} 版  {}  基线 {}  {}{}",
            v["seq"],
            s(&v["commit"]),
            short(&v["base"]),
            s(&v["name"]),
            if landed { "  [已落地]" } else { "" }
        ));
    }
    for conflict in r["conflicts"].as_array().into_iter().flatten() {
        lines.push(conflict_line(conflict));
    }
    lines.join("\n")
}
