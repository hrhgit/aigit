//! `aigit agent models`: what each host accepts as `--model` and `--effort`.

use crate::{extension, hosts};
use serde_json::{Value, json};
use std::{collections::BTreeSet, path::Path, thread};

pub(super) const USAGE: &str = "用法：aigit agent models [<宿主名>] [--json]：列出宿主能用的模型和各自的思考强度，不写宿主名就列全部";

pub(super) fn command(cwd: &Path, args: &[String]) -> Value {
    let mut ids = args.iter().map(String::as_str).filter(|a| *a != "--json");
    match (ids.next(), ids.next()) {
        (Some(id), None) if !id.starts_with('-') => host(cwd, id),
        (None, _) => all(cwd),
        _ => json!({"ok":false,"error":"usage","message":USAGE}),
    }
}

fn host(cwd: &Path, id: &str) -> Value {
    match extension::models(cwd, id) {
        Ok(list) => {
            json!({"ok":true,"agent":id,"complete":list.complete,"models":list.models})
        }
        Err(error) => {
            json!({"ok":false,"agent":id,"error":error.code,"message":error.message})
        }
    }
}

/// One host that cannot answer does not hide the others.
fn all(cwd: &Path) -> Value {
    let registered = super::config_cache::read_local_hosts(cwd).unwrap_or_default();
    let ids: BTreeSet<&str> = hosts::names()
        .into_iter()
        .chain(registered.sorted_ids().map(String::as_str))
        .collect();
    let hosts: Vec<Value> = thread::scope(|scope| {
        let asked: Vec<_> = ids
            .into_iter()
            .map(|id| scope.spawn(move || host(cwd, id)))
            .collect();
        asked
            .into_iter()
            .map(|one| one.join().expect("listing thread"))
            .collect()
    });
    json!({"ok":true,"hosts":hosts})
}

pub(super) fn text(value: &Value) -> String {
    let Some(hosts) = value["hosts"].as_array() else {
        return lines(value).join("\n");
    };
    let mut out = Vec::new();
    for host in hosts {
        out.push(format!("{}：", host["agent"].as_str().unwrap_or_default()));
        out.extend(lines(host).into_iter().map(|line| format!("  {line}")));
    }
    out.join("\n")
}

fn lines(host: &Value) -> Vec<String> {
    let Some(models) = host["models"].as_array() else {
        return vec![format!(
            "没能列出：{}",
            host["message"].as_str().unwrap_or("原因未知")
        )];
    };
    let mut lines: Vec<String> = models
        .iter()
        .map(|model| {
            let efforts: Vec<&str> = model["efforts"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            let efforts = if efforts.is_empty() {
                "强度未列出".to_owned()
            } else {
                efforts.join(" ")
            };
            format!("{}  {efforts}", model["model"].as_str().unwrap_or_default())
        })
        .collect();
    if host["complete"] != true {
        lines.push("（没列出的模型也可能能用）".into());
    }
    lines
}
