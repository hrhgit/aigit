//! `status`：装没装上、配了什么工具、解掉了几份冲突、在哪些文件。

use crate::git::Repo;
use crate::{Result, install, record, tool};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};

#[derive(Default)]
struct Count {
    merges: u64,
    solved: u64,
    by_tool: u64,
    by_inserts: u64,
    left: u64,
    last: i64,
}

impl Count {
    fn add(&mut self, r: &Value) {
        self.merges += 1;
        match r["by"].as_str() {
            Some("tool") => {
                self.solved += 1;
                self.by_tool += 1;
            }
            Some("inserts") => {
                self.solved += 1;
                self.by_inserts += 1;
            }
            _ => self.left += 1,
        }
        self.last = self.last.max(r["time"].as_i64().unwrap_or(0));
    }

    fn json(&self) -> Value {
        json!({
            "merges": self.merges,
            "solved": self.solved,
            "by_tool": self.by_tool,
            "by_inserts": self.by_inserts,
            "left": self.left,
            "last": self.last,
        })
    }
}

pub fn collect(repo: &Repo) -> Result<Value> {
    let records = record::read(repo)?;
    // 同一份冲突被叫了几次只算一次，按最后一次的结果。
    let mut latest: HashMap<String, &Value> = HashMap::new();
    let mut order = vec![];
    for r in &records {
        let key = r["key"].as_str().unwrap_or_default().to_string();
        if latest.insert(key.clone(), r).is_none() {
            order.push(key);
        }
    }
    let mut total = Count::default();
    let mut binary = 0;
    let mut files: BTreeMap<String, Count> = BTreeMap::new();
    for key in &order {
        let r = latest[key];
        if r["binary"] == true {
            binary += 1;
            continue;
        }
        total.add(r);
        let path = r["path"].as_str().unwrap_or_default().to_string();
        files.entry(path).or_default().add(r);
    }
    let mut rows: Vec<(String, Count)> = files.into_iter().collect();
    rows.sort_by(|a, b| b.1.solved.cmp(&a.1.solved).then(a.0.cmp(&b.0)));
    let files: Vec<Value> = rows
        .iter()
        .map(|(path, c)| {
            let mut v = c.json();
            v["path"] = json!(path);
            v
        })
        .collect();
    let configured_tool = tool::read_config(repo)?;
    let tool = configured_tool.as_ref().map(|t| t.command.clone());
    let base_dir = repo.common_dir.parent().unwrap_or(&repo.common_dir);
    let mut alarms = vec![];
    if let Some(t) = configured_tool.as_ref()
        && !tool::is_available(&t.command, base_dir)
        && let Some(since) = missing_since(&records)
    {
        alarms.push(json!({
            "kind": "tool_missing",
            "text": format!("配置的外部工具（{}）找不到，冲突只用内置规则解", t.key),
            "since": since,
        }));
    }
    let st = install::state(repo)?;
    let mut out = json!({
        "ok": true,
        "installed": st.installed,
        "as_default": st.as_default,
        "default": st.default,
        "driver": st.driver,
        "registration": st.registration.to_json(),
        "tool": tool,
        "calls": records.len(),
        "binary": binary,
        "files": files,
        "alarms": alarms,
        "held": [],
    });
    for (k, v) in total.json().as_object().unwrap() {
        if k != "last" {
            out[k] = v.clone();
        }
    }
    Ok(out)
}

/// 最近几次交给工具都找不到它：从第一次找不到算起。
fn missing_since(records: &[Value]) -> Option<i64> {
    let mut since = None;
    for r in records.iter().rev() {
        match r["tool"]["result"].as_str() {
            Some("missing") => since = r["time"].as_i64(),
            Some(_) => break,
            None => {}
        }
    }
    since
}

pub fn render(report: &Value) -> String {
    let mut out = String::new();
    if report["installed"] == true {
        if report["as_default"] == false {
            out.push_str(
                "已装上（仅按 .gitattributes）：写有 merge=aigit-mergedriver 的文件，合并时有冲突交给它\n",
            );
        } else {
            out.push_str("已装上：属性里没写 merge 的文件，合并时有冲突交给 aigit-mergedriver\n");
        }
    } else {
        let reg_line =
            aigit_plugin_kit::aigit::format_registration_from_json(&report["registration"])
                .unwrap_or_else(|| "没装上（aigit mergedriver install）".to_string());
        out.push_str(&format!("{reg_line}\n"));
        if report["driver"].is_string() {
            if report["as_default"] == true {
                out.push_str(
                    "注意：git 合并驱动仍在生效（merge.default = aigit-mergedriver）；要整个卸载请运行 aigit mergedriver uninstall\n",
                );
            } else {
                out.push_str(
                    "注意：git 合并驱动配置仍在（merge.aigit-mergedriver.driver）；要整个卸载请运行 aigit mergedriver uninstall\n",
                );
            }
        }
    }
    match report["tool"].as_str() {
        Some(t) => out.push_str(&format!("外部工具：{t}\n")),
        None => out.push_str("外部工具：没配，只用内置规则\n"),
    }
    for a in report["alarms"].as_array().into_iter().flatten() {
        out.push_str(&format!(
            "警报：{}\n",
            a["text"].as_str().unwrap_or_default()
        ));
    }
    out.push_str(&format!(
        "见过 {} 份冲突，解掉 {}（外部工具 {}，两边各插几行 {}），留给作者 {}\n",
        report["merges"], report["solved"], report["by_tool"], report["by_inserts"], report["left"]
    ));
    for f in report["files"].as_array().into_iter().flatten() {
        out.push_str(&format!(
            "  {}：解掉 {}，留给作者 {}\n",
            f["path"].as_str().unwrap_or_default(),
            f["solved"],
            f["left"]
        ));
    }
    out.trim_end().to_string()
}
