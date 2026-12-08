//! 主干：排队的请求、最近的落地和结果、测试好没好、坏了是哪次落地、谁在修。

use super::Ctx;
use serde_json::{Value, json};

pub fn build(ctx: &Ctx, queue: Option<&Value>, landings: Option<&Value>) -> Value {
    let queue = queue.map(|q| {
        let entries = q["entries"].as_array().into_iter().flatten();
        let rows = entries.map(|e| {
            let change = e["change"].as_str().unwrap_or("");
            json!({
                "entry": e["entry"], "state": e["state"], "message": e["message"],
                "reason": e["reason"], "detail": e["detail"], "enqueued": e["enqueued"],
                "updated": e["updated"], "attempts": e["attempts"],
                "change": if change.is_empty() { Value::Null } else { ctx.brief(change) },
            })
        });
        Value::Array(rows.collect())
    });
    let landings = landings.map(|l| {
        let rows = l.as_array().into_iter().flatten().map(|c| {
            let mut row = c.clone();
            let author = c["author"].as_str().unwrap_or("");
            if !c["who"].is_null() {
                row["who"] = c["who"].clone();
                row["who_text"] = json!(super::who_text(&c["who"], author));
            } else if let Some(change) = c["change"].as_str() {
                let (who, text) = ctx.who(change);
                row["who"] = who;
                row["who_text"] = json!(if text.is_empty() {
                    author.to_string()
                } else {
                    text
                });
            }
            row["tests"] = note_tests(&c["note"]);
            row
        });
        Value::Array(rows.collect())
    });
    let commit = landings
        .as_ref()
        .and_then(|l| l.get(0))
        .map_or(Value::Null, |c| c["commit"].clone());
    let tests = tests(ctx, landings.as_ref());
    json!({
        "commit": commit,
        "queue": queue.unwrap_or(Value::Null),
        "landings": landings.unwrap_or(Value::Null),
        "tests": tests,
    })
}

/// 主干提交上的说明里测试的结果：`tests: pass` 是 `"pass"`，`tests: fail` 是 `"fail"`。
fn note_tests(note: &Value) -> Value {
    let Some(text) = note.as_str() else {
        return Value::Null;
    };
    let line = text
        .lines()
        .rev()
        .find(|l| l.trim_start().starts_with("tests:"));
    match line.map(|l| l.trim_start()["tests:".len()..].trim()) {
        Some(r) if r.starts_with("pass") => json!("pass"),
        Some(r) if r.starts_with("fail") => json!("fail"),
        _ => Value::Null,
    }
}

/// 主干的测试。装了 `aigit-test` 用它的 `status`；没装退回主干提交上的说明（git notes）；
/// 都没有是 `null`。
fn tests(ctx: &Ctx, landings: Option<&Value>) -> Value {
    let landings: Vec<&Value> = landings
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .collect();
    if let Some(t) = ctx.plugin("test") {
        let failures: Vec<Value> = t["failures"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|f| {
                let mut f = f.clone();
                if let Some(obj) = f.as_object_mut() {
                    obj.remove("output_tail");
                }
                f["culprit_landing"] = culprit(ctx, &landings, &f["culprit"]);
                f
            })
            .collect();
        let has_failing = failures.iter().any(|f| f["state"] != "flaky");
        let has_flaky = failures.iter().any(|f| f["state"] == "flaky");
        let state = if has_failing {
            "fail"
        } else if has_flaky {
            "flaky"
        } else if !t["last_tested"].is_null() && t["last_tested"] == t["last_passed"] {
            "pass"
        } else {
            "unknown"
        };
        return json!({
            "source": "aigit-test", "state": state, "tested": t["last_tested"],
            "passed": t["last_passed"], "running": t["running"], "untested": t["untested"]["count"],
            "failures": failures, "configured": t["configured"],
        });
    }
    let noted = landings.iter().find(|c| !c["tests"].is_null());
    let Some(noted) = noted else {
        return Value::Null;
    };
    let behind = landings.iter().position(|c| c["commit"] == noted["commit"]);
    json!({
        "source": "note", "state": noted["tests"], "tested": noted["commit"],
        "passed": if noted["tests"] == "pass" { noted["commit"].clone() } else { Value::Null },
        "running": null, "untested": behind, "failures": [], "configured": null,
        "note": noted["note"],
    })
}

/// 把测坏的落地提交（`aigit-test` 的 `culprit` 对象）对上改动，再看谁在修：改动还开着，就是交上它的那个目录。
fn culprit(ctx: &Ctx, landings: &[&Value], culprit: &Value) -> Value {
    let Some(commit) = culprit["commit"].as_str() else {
        return Value::Null;
    };
    let external = culprit["external"].as_bool().unwrap_or(false);
    let landing = landings
        .iter()
        .copied()
        .find(|c| c["commit"] == commit)
        .or_else(|| ctx.raw.culprit_landings.get(commit));
    let change = culprit["change"]
        .as_str()
        .or_else(|| landing.and_then(|c| c["change"].as_str()));
    let Some(change) = change else {
        return json!({"commit": commit, "change": null, "external": external, "fixer": null});
    };
    let mut brief = ctx.brief_with_landing(change, landing);
    if brief["dir"].is_null() && !culprit["dir"].is_null() {
        brief["dir"] = culprit["dir"].clone();
    }
    let open = ctx.change(change).is_some_and(|c| c["state"] == "open");
    let fixer = if open { ctx.brief(change) } else { Value::Null };
    json!({
        "commit": commit,
        "change": brief,
        "subject": landing.map(|c| c["subject"].clone()),
        "external": external,
        "fixer": fixer,
    })
}
