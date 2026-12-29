//! 各机采用到哪一版：经多机的事实交换互相报，名字是 `settings`（见 `docs/multi/protocol.md`）。

use super::adopt::{self, Standing};
use super::plugins::missing_text;
use crate::{Result, err, program};
use aigit_plugin_kit::git::Git;
use aigit_plugin_kit::{aigit, fsutil};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

const KEY: &str = "aigit-multi.fact.settings";
const BOTH: &str = "v1:both";
const REF: &str = "refs/aigit/facts/settings";

#[derive(Serialize, Deserialize)]
struct Fact {
    format: u32,
    #[serde(flatten)]
    standing: Standing,
}

/// 一台机器的情况。
#[derive(Debug, Clone, Serialize)]
pub struct Machine {
    pub machine: String,
    pub name: String,
    #[serde(rename = "self")]
    pub own: bool,
    pub state: State,
    /// 没跟上时的原因。
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Current,
    /// 用的是别的版本，还没换过来。
    Behind,
    /// 主干上的那份它采用不了。
    Refused,
    /// 设置用上了，插件缺程序或没装好。
    Incomplete,
    /// 没报过：没装设置程序，或版本太旧。
    Unknown,
}

pub fn is_registered(git: &Git) -> Result<bool> {
    Ok(git.config_local(KEY)?.as_deref() == Some(BOTH))
}

/// 登记对不对。没有 `aigit-settings` 程序时不该登记：多机找不到收发的程序，整次同步都会停。
pub fn is_settled(git: &Git) -> Result<bool> {
    Ok(is_registered(git)? == available(git)?)
}

fn available(git: &Git) -> Result<bool> {
    let name = super::PROGRAM.trim_start_matches("aigit-");
    Ok(program::resolve_at(Some(git), name, None)?.can_run())
}

pub fn register(git: &Git, on: bool) -> Result<bool> {
    let on = on && available(git)?;
    if is_registered(git)? == on {
        return Ok(false);
    }
    if on {
        git.set_local_config(KEY, BOTH)?;
    } else {
        git.unset_local_config(KEY)?;
    }
    Ok(true)
}

/// 内容没变就不动引用，不会多同步一次。
pub fn publish(git: &Git) -> Result<()> {
    let fact = Fact {
        format: 1,
        standing: adopt::standing(git),
    };
    let bytes = serde_json::to_vec(&fact)?;
    let out = git.run_input(&["hash-object", "-w", "--stdin"], Some(&bytes))?;
    let oid = out.checked(|| "写设置采用情况".into())?.text();
    if git.read_ref(REF)?.as_deref() != Some(&oid) {
        git.update_ref(REF, &oid)?;
    }
    Ok(())
}

fn received(git: &Git) -> PathBuf {
    git.data_dir.join("settings/machines.json")
}

/// `aigit-settings multi-facts`：收下别的机器报来的。
pub fn serve(git: &Git, request: &Value) -> Result<Value> {
    if request["protocol"] != 1 {
        return err("protocol", "需要 multi-facts v1");
    }
    match request["op"].as_str() {
        Some("refresh") => publish(git)?,
        Some("receive") => receive(git, &request["sources"])?,
        _ => return err("protocol", "需要 refresh 或 receive"),
    }
    Ok(json!({"ok": true, "protocol": 1, "op": request["op"], "result": {}}))
}

fn receive(git: &Git, sources: &Value) -> Result<()> {
    let mut all = BTreeMap::new();
    for (machine, blob) in sources.as_object().into_iter().flatten() {
        let bytes = git.checked(&["cat-file", "blob", blob.as_str().unwrap_or_default()])?;
        let fact: Fact = serde_json::from_slice(&bytes.stdout)?;
        // 比这里新的格式当成没报过。
        if fact.format == 1 {
            all.insert(machine.clone(), fact.standing);
        }
    }
    let path = received(git);
    let bytes = serde_json::to_vec_pretty(&all)?;
    if fs::read(&path).is_ok_and(|now| now == bytes) {
        return Ok(());
    }
    fs::create_dir_all(git.data_dir.join("settings"))?;
    fsutil::write_atomic(&path, &bytes, false, false)?;
    Ok(())
}

/// 各机和主干现在的 `.aigit/config`（`wanted`）比。没接多机时是空的。
pub fn collect(git: &Git, start: &Path, wanted: Option<&str>) -> Result<Vec<Machine>> {
    if git.config("aigit-multi.remote")?.is_none() {
        return Ok(Vec::new());
    }
    let Some((true, status)) = aigit::json(start, &["multi", "machines", "--json"]) else {
        return Ok(Vec::new());
    };
    let bytes = fs::read(received(git)).unwrap_or_default();
    let facts: BTreeMap<String, Standing> = serde_json::from_slice(&bytes).unwrap_or_default();
    let mut all = Vec::new();
    for row in status["machines"].as_array().into_iter().flatten() {
        if row["forgotten"] == true {
            continue;
        }
        let machine = row["machine"].as_str().unwrap_or_default().to_string();
        let own = row["self"] == true;
        let said = match own {
            true => Some(adopt::standing(git)),
            false => facts.get(&machine).cloned(),
        };
        let (state, detail) = said.map_or((State::Unknown, None), |s| compare(s, wanted));
        all.push(Machine {
            name: row["name"].as_str().unwrap_or_default().into(),
            machine,
            own,
            state,
            detail,
        });
    }
    all.sort_by(|a, b| (!a.own, &a.name).cmp(&(!b.own, &b.name)));
    Ok(all)
}

fn compare(said: Standing, wanted: Option<&str>) -> (State, Option<String>) {
    if let Some(refused) = said.refused {
        return (State::Refused, Some(refused.text));
    }
    if said.adopted.as_deref() != wanted {
        return (State::Behind, None);
    }
    let left = said
        .plugins
        .map(|p| p.text)
        .or_else(|| missing_text(&said.missing));
    match left {
        Some(text) => (State::Incomplete, Some(text)),
        None => (State::Current, None),
    }
}

pub fn render(machines: &[Machine]) -> Vec<String> {
    if machines.is_empty() {
        return Vec::new();
    }
    if machines.iter().all(|m| m.state == State::Current) {
        return vec![format!("各机情况：{} 台都用上了现在的设置", machines.len())];
    }
    let mut lines = vec!["各机情况".to_string()];
    for m in machines {
        let state = match m.state {
            State::Current => "用上了现在的设置",
            State::Behind => "还没用上现在的设置，同步后会自动换",
            State::Refused => "采用不了",
            State::Incomplete => "设置用上了，插件没装齐",
            State::Unknown => "没报过，可能没装设置程序或版本太旧",
        };
        let own = if m.own { "（这台）" } else { "" };
        let detail = m
            .detail
            .as_ref()
            .map(|d| format!("：{d}"))
            .unwrap_or_default();
        lines.push(format!("  {}{own}  {state}{detail}", m.name));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_machine_is_current_only_with_the_same_file_and_every_plugin() {
        let of = |adopted: &str, missing: &[&str]| Standing {
            adopted: Some(adopted.into()),
            missing: missing.iter().map(|m| (*m).into()).collect(),
            ..Standing::default()
        };
        let state = |said| compare(said, Some("a")).0;
        assert_eq!(state(of("a", &[])), State::Current);
        assert_eq!(state(of("b", &["card"])), State::Behind);
        assert_eq!(state(of("a", &["card"])), State::Incomplete);
        let refused = Standing {
            refused: Some(adopt::Problem {
                text: "x".into(),
                since: 1,
            }),
            ..of("a", &[])
        };
        assert_eq!(state(refused), State::Refused);
    }
}
