//! 卡只负责定时。重置点、是否已试过和用过的普通重试次数留在执行机。
use crate::Files;
use aigit_plugin_kit::{Error, Result, aigit, center, fsutil, git::Git, now};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{HashMap, hash_map::Entry},
    fs,
    path::{Path, PathBuf},
};

impl Files {
    pub fn quota(&self, id: &str) -> PathBuf {
        self.0.join(format!("{id}.quota"))
    }
}

#[derive(Default, Serialize, Deserialize)]
pub struct Wait {
    order_at: i64,
    reset_at: Option<i64>,
    tried_at: Option<i64>,
    model: Option<String>,
    pub retries: usize,
    #[serde(skip)]
    probing: bool,
}

fn next_check(git: &Git, at: i64) -> Result<i64> {
    git.config("aigit-dispatch.quotaInterval")?
        .as_deref()
        .unwrap_or("300")
        .trim()
        .parse::<i64>()
        .ok()
        .filter(|seconds| *seconds > 0)
        .and_then(|seconds| at.checked_add(seconds))
        .ok_or_else(|| Error::new("config", "aigit-dispatch.quotaInterval 要是大于 0 的秒数"))
}

// 底座启动时的搜索路径可能不含宿主，和实际启动一样补上派工登记的路径。
fn ask(git: &Git, card: &Value, args: &[&str]) -> Result<Value> {
    let dir = Path::new(card["dir"].as_str().unwrap_or_default());
    let mut cmd = aigit::command(dir);
    cmd.args(["agent"])
        .args(args)
        .arg("--json")
        .env_remove("AIGIT_AGENT")
        .env("PATH", aigit_plugin_kit::card::search_path(git)?);
    Ok(aigit::output(&mut cmd, None)
        .filter(|out| out.status.success())
        .and_then(|out| serde_json::from_slice::<Value>(&out.stdout).ok())
        .filter(|answer| answer["ok"] == true)
        .unwrap_or_default())
}

fn query(git: &Git, card: &Value, model: Option<&str>) -> Result<Value> {
    let mut args = vec!["quota", card["to"].as_str().unwrap_or_default()];
    if let Some(model) = model {
        args.extend(["--model", model]);
    }
    ask(git, card, &args)
}

/// 一次 cards-ready 共用同一份答复。只在同一执行机、宿主和模型间共用。
#[derive(Default)]
pub struct Round(HashMap<(String, Option<String>), Value>);

impl Round {
    pub fn recheck(&mut self, git: &Git, files: &Files, card: &Value) -> Result<Option<Wait>> {
        let order_at = card["order"]["at"].as_i64().unwrap_or(0);
        let mut wait = Wait {
            order_at,
            ..Wait::default()
        };
        if card["wait"]["reason"] != "quota" {
            return Ok(Some(wait));
        }
        wait.order_at = card["wait"]["started_order_at"]
            .as_i64()
            .unwrap_or(order_at);
        let path = files.quota(card["id"].as_str().unwrap());
        match fs::read(path) {
            Ok(bytes) => {
                let saved: Wait = serde_json::from_slice(&bytes)?;
                if saved.order_at == wait.order_at {
                    wait = saved;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
        let model = card["model"].as_str().or(wait.model.as_deref());
        let key = (
            card["to"].as_str().unwrap_or_default().to_owned(),
            model.map(str::to_owned),
        );
        let answer = match self.0.entry(key) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => entry.insert(query(git, card, model)?),
        };
        match answer["state"].as_str() {
            Some("available") => {
                // 续做后若再次进入等待，就从当前指令开始。
                wait.order_at = order_at;
                return Ok(Some(wait));
            }
            Some("exhausted") => wait.reset_at = answer["reset_at"].as_i64(),
            _ => {
                if let Some(reset) = wait.reset_at
                    && reset <= now()
                    && wait.tried_at != Some(reset)
                {
                    wait.tried_at = Some(reset);
                    wait.probing = true;
                    wait.save(files, card)?;
                    wait.order_at = order_at;
                    return Ok(Some(wait));
                }
            }
        }
        wait.defer(git, files, card)?;
        Ok(None)
    }
}

impl Wait {
    fn save(&self, files: &Files, card: &Value) -> Result<()> {
        let path = files.quota(card["id"].as_str().unwrap());
        fsutil::write_atomic(&path, &serde_json::to_vec(self)?, false, false)?;
        Ok(())
    }

    fn defer(&self, git: &Git, files: &Files, card: &Value) -> Result<()> {
        let at = now();
        let check_at = match self.reset_at {
            Some(reset) if reset > at => reset,
            _ => next_check(git, at)?,
        };
        self.save(files, card)?;
        center::command_json(
            &git.common_dir,
            &[
                "card",
                "retry",
                card["id"].as_str().unwrap(),
                "--wait",
                "quota",
                "--check-at",
                &check_at.to_string(),
                "--expect",
                card["dispatch_revision"].as_str().unwrap_or_default(),
                "--json",
            ],
        )?;
        Ok(())
    }

    /// 只问这轮的会话和起始时间。没有会话时，仍可问整个模型是否用完。
    pub fn interrupted(
        &mut self,
        git: &Git,
        files: &Files,
        card: &Value,
        turn: Option<&Value>,
        model: Option<&str>,
    ) -> Result<bool> {
        let stop = if let Some(turn) = turn
            && let Some(session) = turn["session"].as_str()
            && let Some(start) = turn["start"].as_i64()
        {
            ask(
                git,
                card,
                &[
                    "stop-reason",
                    card["to"].as_str().unwrap_or_default(),
                    session,
                    "--start",
                    &start.to_string(),
                ],
            )?
        } else {
            Value::Null
        };
        let probing = std::mem::take(&mut self.probing);
        match stop["reason"].as_str() {
            Some("quota") if stop["reset_at"].is_i64() => self.reset_at = stop["reset_at"].as_i64(),
            Some("quota" | "unknown") | None => {
                let snapshot = query(git, card, model)?;
                self.reset_at = match snapshot["state"].as_str() {
                    Some("exhausted") => snapshot["reset_at"].as_i64(),
                    _ if stop["reason"] == "quota" => None,
                    // 重置后试过仍然无法判断，不能再借普通重试反复启动。
                    Some("unknown") | None if probing => None,
                    _ => return Ok(false),
                };
            }
            Some(_) => return Ok(false),
        }
        // 修复卡的实际模型可能由复验提供，卡上没有填。
        if card["model"].is_null() {
            self.model = model.map(str::to_owned);
        }
        self.defer(git, files, card)?;
        Ok(true)
    }
}
