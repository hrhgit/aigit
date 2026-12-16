//! 读取 pre-receive 的事务。保留 Git 的临时对象目录，在检查通过之前只读新对象。
use crate::identity::Identity;
use aigit_plugin_kit::{Result, err, git, platform};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::{self, BufRead};
use std::path::PathBuf;
use std::process::Command;

#[derive(Serialize, Deserialize)]
pub(super) struct Policy {
    pub protocol: u32,
    pub branch: String,
    pub identity: bool,
    pub checks: Vec<PathBuf>,
}

pub(super) struct Update {
    pub name: String,
    pub old: String,
    pub new: String,
}

fn parse(line: &str) -> Result<Update> {
    let mut parts = line.split_whitespace();
    let (Some(old), Some(new), Some(name), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return err("format", "需要 Git 的 old new ref 三列");
    };
    Ok(Update {
        name: name.into(),
        old: old.into(),
        new: new.into(),
    })
}

pub(super) fn absent(oid: &str) -> bool {
    oid.bytes().all(|b| b == b'0')
}

pub(super) fn git(args: &[&str], input: Option<&[u8]>) -> Result<git::Out> {
    let mut cmd = Command::new(platform::git_program());
    cmd.env("GIT_NO_REPLACE_OBJECTS", "1").args(args);
    git::output(&mut cmd, input)
}

pub(super) fn check(policy: Policy) -> Result<()> {
    if policy.protocol != 1 {
        return err(
            "protocol",
            "接收钩子需要 v1 协议，请重跑 aigit server setup",
        );
    }
    let main_ref = format!("refs/heads/{}", policy.branch);
    let mut main = None;
    let mut identity = policy.identity.then(Identity::load).transpose()?;
    for line in io::stdin().lock().lines() {
        let update = parse(&line?)?;
        if update.name == main_ref {
            if absent(&update.new) {
                return err("protected", "共有主干不能删除");
            }
            if !absent(&update.old)
                && git(
                    &["merge-base", "--is-ancestor", &update.old, &update.new],
                    None,
                )?
                .code
                    != 0
            {
                return err("protected", "共有主干只允许快进");
            }
            main = Some(update);
        } else if let Some(actor) = identity.as_mut() {
            actor.reference(&update)?;
        }
    }
    if let Some(actor) = identity {
        actor.verify(main.as_ref())?;
    }
    let Some(update) = main else { return Ok(()) };
    let request = json!({"protocol":1,"op":"check","reference":main_ref,"before":update.old,"commit":update.new});
    let input = serde_json::to_vec(&request)?;
    for path in policy.checks {
        let out = git::output(&mut Command::new(&path), Some(&input))?;
        let answer: Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
        if out.code != 0
            || answer["protocol"] != 1
            || answer["commit"] != update.new
            || !answer["allow"].is_boolean()
        {
            return err(
                "check_error",
                format!(
                    "检查程序 {} 缺少对应提交的 v1 结论，退出码 {}，{}",
                    path.display(),
                    out.code,
                    out.stderr.trim()
                ),
            );
        }
        if answer["allow"] != true {
            let reason = answer["message"].as_str().unwrap_or("未通过远端检查");
            return err("gate", format!("{}：{reason}", path.display()));
        }
    }
    Ok(())
}
