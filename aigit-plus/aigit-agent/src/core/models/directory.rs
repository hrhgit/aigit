//! Read only the model catalog advertised by the selected machine.
use super::{all, host};
use aigit_plugin_kit::{Error, Result, aigit, center, err, git::Git, machines, version::Info};
use serde_json::{Value, json};
use std::path::Path;

const FACT: &str = "aigit-multi.fact.agent";
const REFERENCE: &str = "refs/aigit/facts/agent";

pub(crate) fn unregister(git: &Git) -> Result<bool> {
    if git.config_local(FACT)?.as_deref() == Some("v1:publish") {
        git.unset_local_config(FACT)?;
        return Ok(true);
    }
    Ok(false)
}

/// Collect outside the sync loop so a slow adapter cannot delay a landing.
pub(crate) fn refresh(cwd: &Path) -> Result<()> {
    let git = Git::discover(cwd, false)?;
    if git.config("aigit-multi.remote")?.is_some()
        && !git.config_bool("aigit-multi.paused", false)?
        && git.config_bool("aigit-multi.versions", true)?
        && git.config(FACT)?.as_deref() != Some("off")
        && git.on_event("agent")?
    {
        let mut agent = std::process::Command::new(std::env::current_exe()?);
        agent
            .current_dir(cwd)
            .env("PATH", aigit_plugin_kit::card::search_path(&git)?)
            .args(["models", "--publish", "--json"]);
        aigit::output_result(&mut agent, None)?.checked(|| "更新本机模型清单".into())?;
    }
    Ok(())
}

pub(super) fn publish(cwd: &Path) -> Result<Value> {
    let git = Git::discover(cwd, false)?;
    let report = local(cwd, &git, None)?;
    let bytes = serde_json::to_vec(&report)?;
    let oid = git
        .run_input(&["hash-object", "-w", "--stdin"], Some(&bytes))?
        .checked(|| "写本机模型清单".into())?
        .text();
    if git.read_ref(REFERENCE)?.as_deref() != Some(&oid) {
        git.update_ref(REFERENCE, &oid)?;
    }
    if git.config_local(FACT)?.as_deref() != Some("v1:publish") {
        git.set_local_config(FACT, "v1:publish")?;
    }
    Ok(report)
}

fn local(cwd: &Path, git: &Git, id: Option<&str>) -> Result<Value> {
    let mut report = match id {
        Some(id) => json!({"ok": true,"hosts":[host(cwd,id)]}),
        None => all(cwd),
    };
    let status = super::super::status::status(cwd, &["--summary".into()]);
    if let Some(entries) = status["dirs"].as_array() {
        let dirs: Vec<_> = entries.iter().map(|row| json!({
            "dir":row["dir"],"agent":row["agent"],"session":row["session"],"sessions":row["sessions"],
            "session_ended":row["session_ended"],"idle":row["idle"],"blocked":row["blocked"],
            "last_hook":row["last_hook"],"main_conflict":row["main_conflict"]
        })).collect();
        report["busy"] = json!(
            dirs.iter()
                .flat_map(|d| d["sessions"].as_array().into_iter().flatten())
                .filter(|d| d["session"].is_string()
                    && d["session_ended"].is_null()
                    && d["idle"].is_null())
                .count()
        );
        report["dirs"] = json!(dirs);
    }
    report["format"] = json!(1);
    report["system"] = json!(std::env::consts::OS);
    report["arch"] = json!(std::env::consts::ARCH);
    report["version"] = json!(Info::current("aigit-agent", env!("CARGO_PKG_VERSION")).text());
    report["dispatch"] = json!(
        git.config_regexp(r"^aigit-card\.ready\.")?
            .iter()
            .any(|(_, v)| v == "v1")
    );
    if let Some((true, status)) = aigit::json(cwd, &["multi", "status", "--local-record", "--json"])
    {
        report["record"] = status["local_record"].clone();
        report["daemon_version"] = status["daemon_version"].clone();
    }
    Ok(report)
}

fn read(git: &Git, row: &Value) -> Result<Value> {
    let oid = row["fact_oids"]["agent"]
        .as_str()
        .ok_or_else(|| Error::new("not_reported", "这台机器尚未上报模型清单"))?;
    let data = git.checked(&["cat-file", "blob", oid])?;
    let value: Value = serde_json::from_slice(&data.stdout)?;
    if value["format"] != 1
        || !value["hosts"]
            .as_array()
            .is_some_and(|hosts| hosts.iter().all(|h| h["agent"].is_string()))
    {
        return err("format", "无法读取目标机器上报的模型清单");
    }
    Ok(value)
}

fn machine_report(git: &Git, cwd: &Path, row: &Value, id: Option<&str>, single: bool) -> Value {
    let mut report = if row["self"] == true {
        local(cwd, git, id)
    } else {
        read(git, row)
    }
    .unwrap_or_else(|e| e.to_json());
    if let Some(agent) = id
        && let Some(hosts) = report["hosts"].as_array_mut()
    {
        hosts.retain(|h| h["agent"] == agent);
        if single {
            let selected = hosts.pop().unwrap_or_else(|| {
                json!({
                    "agent": agent,
                    "ok": false,
                    "error": "host_unavailable",
                    "message": format!("目标机器没有登记 {agent}")
                })
            });
            let fields = report.as_object_mut().unwrap();
            fields.remove("hosts");
            fields.extend(selected.as_object().unwrap().clone());
        }
    }
    for field in [
        "machine",
        "name",
        "self",
        "written",
        "stale",
        "missing_on_remote",
        "main",
        "facts",
    ] {
        report[field] = row[field].clone();
    }
    report
}

pub(super) fn query(cwd: &Path, machine: Option<&str>, id: Option<&str>) -> Result<Value> {
    let git = Git::discover(cwd, false)?;
    let status = if git.config("aigit-multi.remote")?.is_some() {
        center::command_json(cwd, &["multi", "machines", "--json"])?
    } else {
        Value::Null
    };
    let mut rows = status["machines"].as_array().cloned().unwrap_or_default();
    rows.retain(|row| row["forgotten"] != true);
    if !rows.iter().any(|row| row["self"] == true) {
        let main = center::request(cwd, &json!({"op":"main"}))?;
        rows.insert(
            0,
            json!({
                "machine":main["machine"],
                "name":git.config("aigit.machineName")?.unwrap_or_else(||"本机".into()),
                "self":true,
                "main":main["main"]
            }),
        );
    }
    if let Some(name) = machine {
        let row = machines::resolve(&rows, name)?;
        return Ok(machine_report(&git, cwd, &row, id, true));
    }
    let machines: Vec<_> = rows
        .iter()
        .map(|row| machine_report(&git, cwd, row, id, false))
        .collect();
    Ok(json!({"ok":true,"machines":machines}))
}
