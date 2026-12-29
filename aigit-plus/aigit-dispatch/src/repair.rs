//! A repair card gets a wall-clock limit and a check of the exact candidate.
//! The test plugin supplies evidence. Dispatch only controls its own worker.

use crate::Files;
use aigit_plugin_kit::{Error, Result, aigit::Point, center, err, fsutil, git::Git, now};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub fn id(card: &Value) -> Option<&str> {
    card["message"].as_str()?.strip_prefix("aigit-test:repair:")
}

#[derive(Deserialize)]
pub struct Start {
    pub deadline: i64,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub handoff: Option<Handoff>,
}

#[derive(Deserialize)]
pub struct Handoff {
    pub text: String,
}

pub fn start(git: &Git, id: &str) -> Result<Option<Start>> {
    let answer = verify(&git.common_dir, id, None)?;
    match answer["state"].as_str() {
        Some("fixed") => Ok(None),
        Some("abandoned") => err("repair_abandoned", "已经放弃交回这项修复"),
        Some("verifying") => err("busy", "修复版本正在复验"),
        Some("broken") => {
            let start: Start = serde_json::from_value(answer)?;
            check_deadline(Some(start.deadline))?;
            // Ordinary dispatch needs no queue hook. Register it before
            // starting the first repair that can publish a candidate.
            if !git
                .config_local_all(Point::PreLand.config_key())?
                .iter()
                .any(|v| v == "dispatch")
            {
                git.set_registered_points("dispatch", &[Point::PreLand], true)?;
            }
            Ok(Some(start))
        }
        Some("moved") => err("busy", "等待新主干的修复检查"),
        Some("expired") => Err(timeout()),
        _ => err("repair_unverified", "没有核实原失败仍在主干"),
    }
}

pub fn timeout() -> Error {
    Error::new("repair_timeout", "自动修复超过 10 分钟")
}

pub fn check_deadline(deadline: Option<i64>) -> Result<()> {
    if deadline.is_some_and(|end| now() >= end) {
        return Err(timeout());
    }
    Ok(())
}

pub fn verify(cwd: &Path, id: &str, candidate: Option<(&str, &str)>) -> Result<Value> {
    let mut args = vec!["test", "repair-check", id];
    if let Some((main, commit)) = candidate {
        args.extend(["--main", main, "--candidate", commit]);
    }
    center::command_json(cwd, &args)
}

fn guards(files: &Files) -> PathBuf {
    files.0.join("repairs")
}

fn marker(files: &Files, dir: &Path) -> Result<PathBuf> {
    let slot = dir
        .file_name()
        .ok_or_else(|| Error::new("dir", "找不到派工目录"))?;
    Ok(guards(files).join(slot))
}

pub fn mark(files: &Files, dir: &Path, id: &str) -> Result<()> {
    fs::create_dir_all(guards(files))?;
    fsutil::write_private_atomic(
        &marker(files, dir)?,
        &serde_json::to_vec(&json!({"dir":dir,"id":id}))?,
        false,
        true,
    )?;
    Ok(())
}

pub fn clear(files: &Files, dir: &Path) -> Result<()> {
    match fs::remove_file(marker(files, dir)?) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

#[derive(Deserialize)]
struct Guard {
    dir: PathBuf,
    id: String,
}

pub fn pre_land(git: &Git, files: &Files, entry: &Value) -> Result<Value> {
    let allow = || json!({"decision":"allow"});
    if entry["kind"] != "land" {
        return Ok(allow());
    }
    let active = match fs::read_dir(guards(files)) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(allow()),
        Err(e) => return Err(e.into()),
    };
    let mut guards = Vec::new();
    for file in active {
        match fs::read(file?.path()) {
            Ok(data) => guards.push(serde_json::from_slice::<Guard>(&data)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    if guards.is_empty() {
        return Ok(allow());
    }
    let Some(change) = entry["change"]["id"].as_str() else {
        return err("repair_protocol", "候选缺少改动号");
    };
    let changes = center::changes(&git.common_dir, &[change], false)?;
    let Some(dir) = changes["changes"][0]["dir"]["path"].as_str() else {
        return Ok(allow());
    };
    let Some(guard) = guards
        .iter()
        .find(|guard| fsutil::same_dir(&guard.dir, Path::new(dir)))
    else {
        return Ok(allow());
    };
    let (Some(main), Some(candidate)) = (entry["main"].as_str(), entry["candidate"].as_str())
    else {
        return err("repair_protocol", "候选缺少主干或提交号");
    };
    let answer = verify(&git.common_dir, &guard.id, Some((main, candidate)))?;
    let reason = match answer["state"].as_str() {
        Some("ready") => return Ok(allow()),
        Some("fixed") => "主干已经修好，结束这项修复",
        Some("expired") => "自动修复超过 10 分钟",
        Some("moved") => "主干已经前进，须核对当前候选",
        Some("handed_off") => "修复已经交接。运行 aigit test repair-check 查看如何交回修复",
        _ => "候选还未通过原失败的复验",
    };
    Ok(json!({"decision":"deny","reason":reason}))
}
