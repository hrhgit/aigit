//! 向 aigit-fix 报告当前问题。序号在来源提交快照的锁内分配。
use crate::{Error, Result, aigit, center, fsutil, git::Git};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{fs, process::Command};

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct HeldNotice {
    pub change: String,
    pub dir: Option<String>,
    pub key: String,
    pub todo: bool,
    pub paths: Vec<String>,
    pub text: String,
    pub reason: String,
    pub since: i64,
}

fn call(mut cmd: Command, op: &str, source: &str, input: Option<&[u8]>) -> Result<Option<Value>> {
    let out = aigit::output(cmd.args(["fix", op, "--source", source, "--json"]), input)
        .ok_or_else(|| Error::new("aigit", "无法运行 aigit fix"))?;
    let answer: Value = serde_json::from_slice(&out.stdout)?;
    if answer["error"] == "plugin_not_found" {
        return Ok(None);
    }
    center::checked(answer, "aigit fix", &out.stderr).map(Some)
}

pub fn held(git: &Git, source: &str) -> Result<Vec<HeldNotice>> {
    if git.config_local("aigit-dispatch.guard.fix")?.as_deref() != Some("v1") {
        return Ok(vec![]);
    }
    let Some(mut out) = call(aigit::command(&git.common_dir), "status", source, None)? else {
        return Ok(vec![]);
    };
    Ok(serde_json::from_value(out["held"].take())?)
}

pub struct Report {
    source: &'static str,
    data: Vec<u8>,
}

impl Report {
    pub fn prepare(
        git: &Git,
        source: &'static str,
        main: &str,
        items: Vec<Value>,
        recovery: Option<&str>,
    ) -> Result<Option<Self>> {
        if git.config_local("aigit-dispatch.guard.fix")?.as_deref() != Some("v1") {
            return Ok(None);
        }
        let path = git.data_dir.join(source).join("fix-seq");
        let seq = match fs::read(&path) {
            Ok(raw) => serde_json::from_slice::<u64>(&raw)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
            Err(e) => return Err(e.into()),
        } + 1;
        fsutil::write_private_atomic(&path, &serde_json::to_vec(&seq)?, false, true)?;
        let data = serde_json::to_vec(
            &json!({"version":1,"seq":seq,"main":main,"items":items,"recovery":recovery}),
        )?;
        Ok(Some(Self { source, data }))
    }

    pub fn send(self, cmd: Command) -> Result<()> {
        call(cmd, "sync", self.source, Some(&self.data))?;
        Ok(())
    }
}
