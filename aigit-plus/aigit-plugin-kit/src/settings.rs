//! 插件报出自己有哪些设置：`aigit-<名字> settings --json`（见 `docs/plus/settings.md`）。
//! 插件只说有什么、归谁管，读值仍各自按 git 配置读。

use crate::git::{Git, parse_bool};
use crate::{Error, aigit};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::Path;

pub const PROTOCOL: u32 = 1;

/// 主干上的仓库设置，git 配置格式。
pub const MANIFEST: &str = ".aigit/config";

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
    /// 一台机器的完整机器号。改的时候也可以给机器名，`self` 是这一台。
    Machine,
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
    /// 开关打开、关上时配置里各写什么，不写就是 `true`、`false`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub off: Option<String>,
    pub group: String,
    pub title: String,
    /// 哪个插件报出来的，由收集的一方填。内核自己的是空的。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub plugin: String,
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
            on: None,
            off: None,
            group: group.into(),
            title: title.into(),
            plugin: String::new(),
        }
    }

    /// 插件报出自己可以由仓库统一开关：打开是装上，关掉是撤登记，数据留着。
    pub fn enabled(plugin: &str, default: bool, title: &str) -> Self {
        let key = enabled_key(plugin);
        let default = if default { "true" } else { "false" };
        Self::new(Scope::Repo, Kind::Switch, &key, "插件", title).default(default)
    }

    /// 开和关在配置里写成 `on`、`off`。
    pub fn written(mut self, on: &str, off: &str) -> Self {
        (self.on, self.off) = (Some(on.into()), Some(off.into()));
        self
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

    /// 开关的值是开还是关，写成开关字或配置里的写法都认；看不懂是 `None`。
    pub fn is_on(&self, value: &str) -> Option<bool> {
        if self.on.as_deref() == Some(value) {
            return Some(true);
        }
        if self.off.as_deref() == Some(value) {
            return Some(false);
        }
        parse_bool(&self.key, Some(value)).ok()
    }

    /// 配置里实际写的值。
    pub fn raw(&self, value: &str) -> String {
        match (self.kind, self.is_on(value)) {
            (Kind::Switch, Some(true)) if let Some(on) = &self.on => on.clone(),
            (Kind::Switch, Some(false)) if let Some(off) = &self.off => off.clone(),
            _ => value.into(),
        }
    }

    /// 给人看、写进仓库设置的值：开关一律是 `true`、`false`。
    pub fn plain(&self, value: &str) -> String {
        match (self.kind, self.is_on(value)) {
            (Kind::Switch, Some(on)) => on.to_string(),
            _ => value.into(),
        }
    }

    /// 值写在别的程序的节里。那个程序不知道这里的默认值，也不知道这个插件关没关。
    pub fn read_by_others(&self) -> bool {
        !self.plugin.is_empty()
            && self.key != enabled_key(&self.plugin)
            && !self.key.starts_with(&format!("aigit-{}.", self.plugin))
    }

    /// 值写得对不对，不对时给出原因。
    pub fn check(&self, value: &str) -> Result<(), String> {
        let bad = |expect: String| Err(format!("{} 要是{expect}，不是 {value:?}", self.key));
        if value.trim().is_empty() {
            return bad("非空的值".into());
        }
        match self.kind {
            Kind::Switch if self.is_on(value).is_none() => bad("开关（true 或 false）".into()),
            Kind::Machine if !is_machine(value) => bad("完整的 32 位机器号".into()),
            Kind::Number if value.trim().parse::<u64>().is_ok_and(|n| n >= self.min) => Ok(()),
            Kind::Number => bad(format!("不小于 {} 的整数", self.min)),
            Kind::Choice if !self.choices.iter().any(|c| c == value) => {
                bad(self.choices.join("、") + " 里的一个")
            }
            _ => Ok(()),
        }
    }
}

/// 决定一个插件装不装的那项设置。
pub fn enabled_key(plugin: &str) -> String {
    format!("aigit-setup.{plugin}.enabled")
}

/// 是不是完整的机器号。
pub fn is_machine(value: &str) -> bool {
    value.len() == 32 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

/// 主干上有没有仓库设置。有了以后，归仓库的设置写在本机是不生效的。
pub fn managed(git: &Git) -> crate::Result<bool> {
    let Some(main) = git.main_commit()? else {
        return Ok(false);
    };
    let found = git.checked(&["ls-tree", "--name-only", &main, "--", MANIFEST])?;
    Ok(!found.text().is_empty())
}

/// 改一项设置（`values` 空的是回到默认值），等它落地。返回 `aigit settings` 的回答。
/// 没落地就算失败：后面的步骤要靠它生效。
pub fn change(cwd: &Path, key: &str, values: &[&str]) -> crate::Result<Value> {
    let mut args = vec!["settings", "--json"];
    match values {
        [] => args.extend(["unset", key]),
        _ => args.extend(["set", key, "--"]),
    }
    args.extend(values);
    let Some((ok, said)) = aigit::json(cwd, &args) else {
        return Err(Error::new("settings", "无法运行 aigit settings"));
    };
    if !ok || said["ok"] != true {
        let why = said["message"].as_str().unwrap_or("没有给出原因");
        return Err(Error::new("settings", format!("{key} 没改成：{why}")));
    }
    if said["changed"] != true && said["entry"].is_object() {
        let entry = &said["entry"]["entry"];
        let text = format!("{key} 的改动还在排队（{entry} 号），落地后再运行一次");
        return Err(Error::new("queued", text));
    }
    Ok(said)
}

/// 仓库统一管设置时改仓库里的开关，返回真；还没统一管的返回假，由调用的一方写本机。
pub fn turn(git: &Git, cwd: &Path, key: &str, on: bool) -> crate::Result<bool> {
    let managed = managed(git)?;
    if managed {
        change(cwd, key, &[if on { "true" } else { "false" }])?;
    }
    Ok(managed)
}

/// 一项共享开关：打开时那个插件的事实在各机之间收发。
pub fn shared(name: &str, default: bool, title: &str) -> Setting {
    let key = format!("aigit-multi.fact.{name}");
    let default = if default { "true" } else { "false" };
    Setting::new(Scope::Repo, Kind::Switch, &key, "共享", title)
        .default(default)
        .written("v1:both", "off")
}

/// 配合 [`shared`]：后台隔多少秒重新整理一次要发出去的内容。
pub fn shared_refresh(name: &str, seconds: &str, title: &str) -> Setting {
    let key = format!("aigit-multi.factRefresh.{name}");
    Setting::new(Scope::Repo, Kind::Number, &key, "共享", title).default(seconds)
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
        assert!(of(Kind::Machine).check("windows-wsl").is_err());
        assert!(of(Kind::Machine).check(&"0a".repeat(16)).is_ok());
        let said = answer(std::slice::from_ref(&choice)).to_string();
        assert_eq!(parse_answer(said.as_bytes()), Some(vec![choice]));
    }

    #[test]
    fn a_switch_can_stand_for_other_values() {
        let mut card = Setting::new(Scope::Repo, Kind::Switch, "aigit-multi.fact.card", "", "")
            .written("v1:both", "off");
        for on in ["true", "on", "v1:both"] {
            assert!(card.check(on).is_ok());
            assert_eq!(
                (card.raw(on), card.plain(on)),
                ("v1:both".into(), "true".into())
            );
        }
        assert_eq!(
            (card.raw("false"), card.plain("off")),
            ("off".into(), "false".into())
        );
        assert!(card.check("v1:publish").is_err());
        card.plugin = "card".into();
        assert!(card.read_by_others());
        card.key = "aigit-card.ready".into();
        assert!(!card.read_by_others());
        card.key = enabled_key("card");
        assert!(!card.read_by_others());
    }
}
