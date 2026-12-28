//! 插件报出自己有哪些设置：`aigit-<名字> settings --json`（见 `docs/plus/settings.md`）。
//! 插件只说有什么、归谁管，读值仍各自按 git 配置读。

use crate::git::parse_bool;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const PROTOCOL: u32 = 1;

/// 归谁管：整个仓库一致，还是各机自己定。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    Repo,
    Machine,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Switch,
    Number,
    Choice,
    Text,
    /// 可以写多条。
    List,
}

/// 一项设置。`key` 里的 `*` 代表一段自起的名字，如 `aigit-test.block.*.cmd`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Setting {
    pub key: String,
    pub scope: Scope,
    #[serde(rename = "type")]
    pub kind: Kind,
    /// 没设时用什么，只给人看；开关必须写。
    #[serde(default)]
    pub default: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<String>,
    /// 数字最小是多少。
    #[serde(default)]
    pub min: u64,
    pub group: String,
    pub title: String,
}

impl Setting {
    pub fn new(scope: Scope, kind: Kind, key: &str, group: &str, title: &str) -> Self {
        Self {
            key: key.into(),
            scope,
            kind,
            default: None,
            choices: Vec::new(),
            min: 0,
            group: group.into(),
            title: title.into(),
        }
    }

    pub fn default(mut self, value: &str) -> Self {
        self.default = Some(value.into());
        self
    }

    pub fn min(mut self, min: u64) -> Self {
        self.min = min;
        self
    }

    pub fn choices(mut self, choices: &[&str]) -> Self {
        self.choices = choices.iter().map(|c| (*c).into()).collect();
        self
    }

    /// 键里有没有自起的名字。
    pub fn grouped(&self) -> bool {
        self.key.contains('*')
    }

    /// 是不是这一项的键。节名和最后一段不分大小写，中间的名字分。
    pub fn matches(&self, key: &str) -> bool {
        let (want, got) = (normalize_key(&self.key), normalize_key(key));
        match want.split_once('*') {
            None => want == got,
            Some((head, tail)) => {
                got.len() > head.len() + tail.len() && got.starts_with(head) && got.ends_with(tail)
            }
        }
    }

    /// 值写得对不对，不对时给出原因。
    pub fn check(&self, value: &str) -> Result<(), String> {
        let bad = |expect: String| Err(format!("{} 要是{expect}，不是 {value:?}", self.key));
        if value.trim().is_empty() {
            return bad("非空的值".into());
        }
        match self.kind {
            Kind::Switch if parse_bool(&self.key, Some(value)).is_err() => {
                bad("开关（true 或 false）".into())
            }
            Kind::Number if value.trim().parse::<u64>().is_ok_and(|n| n >= self.min) => Ok(()),
            Kind::Number => bad(format!("不小于 {} 的整数", self.min)),
            Kind::Choice if !self.choices.iter().any(|c| c == value) => {
                bad(self.choices.join("、") + " 里的一个")
            }
            _ => Ok(()),
        }
    }
}

/// `settings --json` 的回答。
pub fn answer(settings: &[Setting]) -> Value {
    json!({"ok": true, "protocol": PROTOCOL, "settings": settings})
}

/// 给人看的一行一项。
pub fn text(settings: &[Setting]) -> String {
    let line = |s: &Setting| format!("{}  {}", s.key, s.title);
    settings.iter().map(line).collect::<Vec<_>>().join("\n")
}

/// 读别的插件的回答；协议不认得或样子不对是 `None`。
pub fn parse_answer(bytes: &[u8]) -> Option<Vec<Setting>> {
    let mut said: Value = serde_json::from_slice(bytes).ok()?;
    if said["ok"] != true || said["protocol"] != PROTOCOL {
        return None;
    }
    serde_json::from_value(said["settings"].take()).ok()
}

/// 照 git 列配置时的写法：节名和最后一段小写，中间的名字不变。
pub fn normalize_key(key: &str) -> String {
    match (key.find('.'), key.rfind('.')) {
        (Some(a), Some(b)) => {
            key[..a].to_ascii_lowercase() + &key[a..b] + &key[b..].to_ascii_lowercase()
        }
        _ => key.to_ascii_lowercase(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_match_the_way_git_compares_them() {
        let cmd = Setting::new(
            Scope::Repo,
            Kind::Text,
            "aigit-test.block.*.fastCmd",
            "",
            "",
        );
        assert!(cmd.matches("AIGIT-test.block.Core.x.fastcmd"));
        assert!(!cmd.matches("aigit-test.block.fastcmd"));
        assert!(!cmd.matches("aigit-test.block.core.cmd"));
        assert_eq!(normalize_key("A.B.C.D"), "a.B.C.d");
        assert_eq!(normalize_key("A.B"), "a.b");
    }

    #[test]
    fn values_are_checked_by_kind() {
        let of = |kind| Setting::new(Scope::Repo, kind, "a.b", "", "");
        assert!(of(Kind::Switch).check("off").is_ok());
        assert!(of(Kind::Switch).check("maybe").is_err());
        assert!(of(Kind::Number).min(1).check("0").is_err());
        assert!(of(Kind::Number).check("0").is_ok());
        let choice = of(Kind::Choice).choices(&["part", "all"]);
        assert!(choice.check("all").is_ok());
        assert!(choice.check("some").is_err());
        assert!(of(Kind::Text).check(" ").is_err());
        let said = answer(std::slice::from_ref(&choice)).to_string();
        assert_eq!(parse_answer(said.as_bytes()), Some(vec![choice]));
    }
}
