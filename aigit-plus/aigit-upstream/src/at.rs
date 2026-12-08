//! `aigit upstream at <改动> -- <aigit 参数…>`：在服务器上给一个改动所在的目录
//! 放一条 aigit 命令。目录在哪台机器，就放进那台机器的信箱；就在这台机器上
//! 就直接跑。只能放 aigit 的命令。

use crate::Result;
use crate::mail::MailBox;
use crate::run::Runner;
use aigit_plugin_kit::git::Git;
use serde_json::{Value, json};
use std::path::Path;

pub fn at(git: &Git, change: &str, args: &[String]) -> Result<Value> {
    at_with(&Runner::new(&git.common_dir), &git.data_dir, change, args)
}

/// 同 `at`，用给的 `run` 跑 aigit（`data_dir` 是服务器的数据目录，信箱在那里）。
pub fn at_with(run: &Runner, data_dir: &Path, change: &str, args: &[String]) -> Result<Value> {
    if args.is_empty() {
        return crate::err(
            "usage",
            "要写在那个目录里运行的 aigit 参数：at <改动> -- <参数…>",
        );
    }
    let shown = run.request(&json!({"op": "show", "id": change}));
    let shown = crate::machine::checked(shown)?;
    let change = shown["change"]["id"].as_str().unwrap_or(change).to_string();
    let dir = &shown["dir"];
    let (Some(machine), Some(path)) = (dir["machine"].as_str(), dir["path"].as_str()) else {
        let text = format!("改动 {change} 没记着是从哪个目录交上来的，不知道送到哪里");
        return crate::err("dir_unknown", text);
    };
    match dir["gone"].as_bool() {
        // 就在这台机器上。
        Some(false) => {
            let mut full = vec!["-C", path];
            full.extend(args.iter().map(String::as_str));
            let out = run.at(Path::new(path)).aigit_out(&full, None)?;
            Ok(
                json!({"ok": out.code == 0, "ran": true, "machine": machine, "dir": path,
                "code": out.code, "output": out.text()}),
            )
        }
        Some(true) => crate::err("dir_gone", format!("改动 {change} 的目录 {path} 已经没了")),
        None => {
            let id = MailBox::open(data_dir)?.put(machine, &change, path, args)?;
            Ok(json!({"ok": true, "ran": false, "mail": id, "machine": machine, "dir": path}))
        }
    }
}
