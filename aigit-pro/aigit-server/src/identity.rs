//! 用传输层给出的机器号和 Git 作者核对新落地、版本及现状单归属。
use crate::gate::{Update, absent, git};
use aigit_multi_kit::manifest::{self, ParsedManifest};
use aigit_plugin_kit::{Error, Result, err, git::trailers};
use std::collections::BTreeMap;

pub(super) struct Identity {
    machine: String,
    name: String,
    email: String,
    versions: BTreeMap<String, String>,
}

impl Identity {
    pub fn load() -> Result<Self> {
        let field = |key: &str| {
            std::env::var(key)
                .ok()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| Error::new("identity", format!("推送端缺少传输层身份 {key}")))
        };
        Ok(Self {
            machine: field("AIGIT_PUSH_MACHINE")?,
            name: field("AIGIT_PUSH_NAME")?,
            email: field("AIGIT_PUSH_EMAIL")?,
            versions: BTreeMap::new(),
        })
    }

    pub fn reference(&mut self, update: &Update) -> Result<()> {
        if let Some(machine) = update.name.strip_prefix("refs/aigit/machines/") {
            if machine != self.machine || absent(&update.new) {
                return err("identity", "只能用本机的现状单登记或注销");
            }
            return self.manifest(&update.new);
        }
        if let Some(version) = update.name.strip_prefix("refs/aigit/v/") {
            let Some((change, oid)) = version.split_once('/') else {
                return err("identity", "版本引用格式错误");
            };
            let tip = if absent(&update.new) {
                &update.old
            } else {
                &update.new
            };
            if oid != tip || !absent(&update.old) && !absent(&update.new) {
                return err("identity", "版本引用只能按原提交号创建或删除");
            }
            return self.version(change, oid);
        }
        if update.name.starts_with("refs/aigit/") {
            return err("identity", "未登记的多机引用");
        }
        Ok(())
    }

    fn version(&mut self, change: &str, oid: &str) -> Result<()> {
        if !matches!(oid.len(), 40 | 64) || !oid.bytes().all(|b| b.is_ascii_hexdigit()) {
            return err("identity", "版本提交号无效");
        }
        if self
            .versions
            .insert(oid.into(), change.into())
            .is_some_and(|c| c != change)
        {
            return err("identity", "同一个版本指向不同改动");
        }
        Ok(())
    }

    fn manifest(&mut self, oid: &str) -> Result<()> {
        let data = git(&["cat-file", "blob", &format!("{oid}:manifest.json")], None)?
            .checked(|| "读取现状单".into())?;
        // 接收时对象仍在 Git 的临时目录里，与其它身份检查共用同一个 git 环境。
        let parsed = manifest::parse(&data.stdout, |ids| {
            let mut command = std::process::Command::new(aigit_plugin_kit::platform::git_program());
            command.env("GIT_NO_REPLACE_OBJECTS", "1");
            manifest::read_parts_with(command, ids)
        })?;
        let item = match parsed {
            ParsedManifest::UnsupportedFormat { .. } => {
                return err("format", "现状单格式不受支持，请各机一起升级");
            }
            ParsedManifest::Forgotten(m) if m.machine == self.machine => return Ok(()),
            ParsedManifest::Active(m) if m.machine == self.machine => m,
            _ => return err("identity", "现状单上填写的机器和推送身份不同"),
        };
        for (change, entry) in &item.changes {
            if let Some(oid) = &entry.latest {
                self.version(change, oid)?;
            }
        }
        for entry in item.landed.values() {
            self.version(&entry.change, &entry.commit)?;
        }
        Ok(())
    }

    pub fn verify(self, main: Option<&Update>) -> Result<()> {
        // 版本按批查。主干取新引入的整个祖先差集，包含分叉合并的侧边，排除已经公认的历史。
        if !self.versions.is_empty() {
            let input = self.versions.keys().cloned().collect::<Vec<_>>().join("\n");
            let records = log(&["--no-walk", "--stdin"], Some(input.as_bytes()))?;
            let count = self.check_commits(&records, true)?;
            if count != self.versions.len() {
                return err("identity", "没有查到现状单声明的全部版本");
            }
        }
        if let Some(update) = main {
            let range = if absent(&update.old) {
                update.new.clone()
            } else {
                format!("{}..{}", update.old, update.new)
            };
            let records = log(&[&range], None)?;
            self.check_commits(&records, false)?;
        }
        Ok(())
    }

    fn check_commits(&self, records: &str, versions: bool) -> Result<usize> {
        let mut fields = records.split_terminator('\0');
        let mut count = 0;
        while let Some(sha) = fields.next() {
            let (Some(name), Some(email), Some(message)) =
                (fields.next(), fields.next(), fields.next())
            else {
                return err("format", "Git 提交记录缺少作者或说明");
            };
            count += 1;
            let change = trailers(message, "Aigit-Change");
            let version = trailers(message, "Aigit-Version");
            let machine = trailers(message, "Aigit-Machine");
            if !versions && change.is_empty() && version.is_empty() && machine.is_empty() {
                continue;
            }
            let machine_id = machine
                .last()
                .and_then(|v| v.split_once(' '))
                .map(|(id, _)| id);
            if machine.len() != 1
                || machine_id != Some(&self.machine)
                || name != self.name
                || email != self.email
            {
                return err(
                    "identity",
                    format!("提交 {sha} 的作者或机器号不符合推送身份"),
                );
            }
            if versions
                && (change.len() != 1
                    || change.last() != self.versions.get(sha)
                    || !version.is_empty())
            {
                return err("identity", format!("版本 {sha} 的改动号与引用不一致"));
            }
            if !versions
                && (!change.is_empty() || !version.is_empty())
                && (change.len() != 1 || version.len() != 1)
            {
                return err("identity", format!("落地 {sha} 的改动或版本信息不完整"));
            }
        }
        Ok(count)
    }
}

fn log(extra: &[&str], input: Option<&[u8]>) -> Result<String> {
    let mut args = vec!["log", "-z", "--format=%H%x00%an%x00%ae%x00%B"];
    args.extend_from_slice(extra);
    let out = git(&args, input)?.checked(|| "批量核对提交身份".into())?;
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}
