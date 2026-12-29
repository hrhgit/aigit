//! `aigit agent models`: what each host accepts as `--model` and `--effort`.

use crate::{extension, hosts};
use serde_json::{Value, json};
use std::{collections::BTreeSet, path::Path, thread};

mod directory;
pub(super) use directory::{refresh, unregister};

pub(super) const USAGE: &str = "用法：aigit agent models [<宿主名>] [--on <机器> | --all-machines] [--json] 列出模型和各自的思考强度。用 aigit agent models --publish 立即更新本机上报记录";

pub(super) fn command(cwd: &Path, args: &[String]) -> Value {
    let mut args = args.iter().map(String::as_str).filter(|a| *a != "--json");
    let mut agent = None;
    let mut machine = None;
    let mut all_machines = false;
    let usage = || json!({"ok":false,"error":"usage","message":USAGE});
    while let Some(arg) = args.next() {
        match arg {
            "--on" if machine.is_none() && !all_machines => {
                let Some(name) = args.next().filter(|s| !s.starts_with('-') && !s.is_empty())
                else {
                    return usage();
                };
                machine = Some(name);
            }
            "--all-machines" if machine.is_none() && !all_machines => all_machines = true,
            "--publish"
                if agent.is_none()
                    && machine.is_none()
                    && !all_machines
                    && args.next().is_none() =>
            {
                return directory::publish(cwd).unwrap_or_else(|e| e.to_json());
            }
            id if !id.starts_with('-') && agent.is_none() => agent = Some(id),
            _ => return usage(),
        }
    }
    if machine.is_some() || all_machines {
        return directory::query(cwd, machine, agent).unwrap_or_else(|e| e.to_json());
    }
    agent.map_or_else(|| all(cwd), |id| host(cwd, id))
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
    if let Some(rows) = value["machines"].as_array() {
        return rows
            .iter()
            .map(|row| {
                let name = row["name"].as_str().unwrap_or_default();
                let id = aigit_plugin_kit::short_id(row["machine"].as_str().unwrap_or_default());
                let ready = match row["dispatch"].as_bool() {
                    Some(true) => "已启用派工",
                    Some(false) => "未启用派工",
                    None => "派工状态未知",
                };
                format!("{name} ({id}) · {ready}\n{}", text(row))
            })
            .collect::<Vec<_>>()
            .join("\n");
    }
    if value["ok"] == false {
        return value["message"]
            .as_str()
            .unwrap_or("没有模型记录")
            .to_owned();
    }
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
