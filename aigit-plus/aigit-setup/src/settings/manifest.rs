//! 读主干上的仓库设置，校验后算出本机该生效的那份 git 配置。

use super::{MANIFEST, MERGE_DEFAULT, find, is_program_record};
use crate::{Error, Result, err, program};
use aigit_plugin_kit::git::{ConfigOriginEntry, Git, drop_cleared};
use aigit_plugin_kit::settings::{Kind, Scope, Setting, enabled_key, normalize_key};
use aigit_plugin_kit::util::fnv1a64;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::path::{Path, PathBuf};

const CHECKS: &str = ".aigit/checks/";
const HEADER: &str = "# aigit settings 由主干上的 .aigit/config 生成，改这里不算数\n";

/// 键（照 git 的写法归一）和它的各个值。
pub type Values = BTreeMap<String, Vec<String>>;

/// 主干里和设置有关的文件：路径到对象号。
pub type Sources = BTreeMap<String, String>;

pub fn sources(git: &Git, revision: &str) -> Result<Sources> {
    let args = [
        "ls-tree",
        "-r",
        "-z",
        "--full-tree",
        revision,
        "--",
        MANIFEST,
        CHECKS,
    ];
    let mut found = Sources::new();
    for record in git.checked(&args)?.records() {
        let Some((header, path)) = record.split_once('\t') else {
            continue;
        };
        let mut fields = header.split_whitespace();
        let (mode, _, oid) = (fields.next(), fields.next(), fields.next());
        if !matches!(mode, Some("100644" | "100755")) {
            return err("config", format!("主干中的 {path} 必须是普通文件"));
        }
        found.insert(path.into(), oid.unwrap_or_default().into());
    }
    Ok(found)
}

/// 一份设置文件里写的值。`blob` 是它的对象号。
pub fn read(git: &Git, blob: &str) -> Result<Values> {
    let out = git.run(&["config", "--blob", blob, "--null", "--list"])?;
    if out.code != 0 {
        let why = out.stderr.trim();
        return err("config", format!("{MANIFEST} 不是写对的 git 配置：{why}"));
    }
    let pairs = out.records().into_iter().map(|r| match r.split_once('\n') {
        Some((key, value)) => (key.to_string(), Some(value.to_string())),
        None => (r, None),
    });
    let mut values = Values::new();
    for (key, value) in drop_cleared(pairs.collect()) {
        // 只写键不写值，照 git 是开关的“开”。
        let value = value.unwrap_or_else(|| "true".into());
        values.entry(key).or_default().push(value);
    }
    Ok(values)
}

/// 校验仓库设置，一次给出全部不对的地方。本机不认识的键不算错。
pub fn check(all: &[Setting], values: &Values) -> Result<()> {
    let mut wrong = Vec::new();
    for (key, values) in values {
        if !key.starts_with("aigit.") && !key.starts_with("aigit-") && key != MERGE_DEFAULT {
            wrong.push(format!("{key} 和 aigit 无关"));
        } else if is_program_record(key) {
            wrong.push(format!("{key} 由程序写，不能放进仓库设置"));
        } else if let Some(setting) = find(all, key) {
            if setting.scope == Scope::Machine {
                wrong.push(format!("{key} 归机器，不能放进仓库设置"));
            }
            let bad = values.iter().filter_map(|v| setting.check(v).err());
            wrong.extend(bad);
        }
    }
    if wrong.is_empty() {
        return Ok(());
    }
    err("config", format!("{MANIFEST}：{}", wrong.join("；")))
}

/// 本机该生效的那份配置和它用到的检查脚本。
#[derive(Debug, Clone)]
pub struct Plan {
    pub name: String,
    pub text: String,
    pub entries: Vec<(String, String)>,
    pub scripts: Vec<(PathBuf, String)>,
}

/// `outside`：本机别处写的配置，不含生成的那份。
pub fn plan(
    git: &Git,
    start: &Path,
    all: &[Setting],
    sources: &Sources,
    outside: &[ConfigOriginEntry],
) -> Result<Option<Plan>> {
    let Some(blob) = sources.get(MANIFEST) else {
        return Ok(None);
    };
    let values = read(git, blob)?;
    check(all, &values)?;
    let mut entries = effective(all, &values, outside);
    let mut scripts = Vec::new();
    let mut seen = BTreeSet::new();
    for name in values.get("aigit.preland").into_iter().flatten() {
        let plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-';
        if !name.bytes().all(plain) || !seen.insert(name) {
            return err(
                "config",
                format!("aigit.preLand 里的检查名非法或重复：{name:?}"),
            );
        }
        let source = format!("{CHECKS}{name}.sh");
        if let Some(oid) = sources.get(&source) {
            let path = git
                .data_dir
                .join(format!("settings/checks/{name}-{oid}.sh"));
            let program = path
                .to_str()
                .ok_or_else(|| Error::new("config", "检查脚本路径必须为 UTF-8"))?;
            entries.push((format!("aigit.{name}.program"), program.into()));
            scripts.push((path, oid.clone()));
        } else if !program::resolve_at(Some(git), name, Some(start))?.can_run() {
            return err(
                "config",
                format!(
                    "落地前检查 {name} 找不到：主干中没有 {source}，这台机器上也没有 aigit-{name}"
                ),
            );
        }
    }
    let text = render(&entries);
    Ok(Some(Plan {
        name: format!("{:016x}", fnv1a64(text.as_bytes())),
        text,
        entries,
        scripts,
    }))
}

/// 归仓库的设置全部写出来：仓库没写的写成默认值，否则本机的旧值会冒出来。
/// 空值表示前面写的都不算（同 git 的 `credential.helper`）。
fn effective(
    all: &[Setting],
    values: &Values,
    outside: &[ConfigOriginEntry],
) -> Vec<(String, String)> {
    let mut entries = Vec::new();
    let last = |s: &Setting| values.get(&normalize_key(&s.key)).and_then(|v| v.last());
    // 关掉的插件，写在别的程序那里的登记一起关掉。
    let is_off = |plugin: &str| {
        let switch = all.iter().find(|s| s.key == enabled_key(plugin));
        let value = switch.and_then(|s| last(s).or(s.default.as_ref()).map(|v| (s, v)));
        value.is_some_and(|(s, v)| s.is_on(v) == Some(false))
    };
    for setting in all.iter().filter(|s| s.scope == Scope::Repo) {
        let elsewhere = setting.read_by_others();
        let closed = elsewhere && is_off(&setting.plugin);
        let unset = match setting.kind {
            Kind::Switch if closed => setting.raw("false"),
            Kind::Switch => setting.raw(setting.default.as_deref().unwrap_or("false")),
            _ if closed || !elsewhere => String::new(),
            _ => setting.default.clone().unwrap_or_default(),
        };
        let keys: BTreeSet<String> = if setting.grouped() {
            let used = values.keys().chain(outside.iter().map(|e| &e.key));
            used.filter(|k| setting.matches(k)).cloned().collect()
        } else {
            [normalize_key(&setting.key)].into()
        };
        for key in keys {
            let written = match closed {
                true => &[],
                false => values.get(&key).map(Vec::as_slice).unwrap_or_default(),
            };
            let mut push = |value: &str| entries.push((key.clone(), value.to_string()));
            match (setting.kind, written.last()) {
                (Kind::List, _) => {
                    push("");
                    written.iter().for_each(|v| push(v));
                }
                (_, Some(last)) => push(&setting.raw(last)),
                (_, None) => push(&unset),
            }
        }
    }
    entries
}

fn render(entries: &[(String, String)]) -> String {
    let mut text = HEADER.to_string();
    for (key, value) in entries {
        let (section, name) = key.rsplit_once('.').expect("a key has a section");
        let head = match section.split_once('.') {
            Some((section, sub)) => format!("[{section} \"{}\"]", escape(sub)),
            None => format!("[{section}]"),
        };
        let _ = writeln!(text, "{head}\n\t{name} = \"{}\"", escape(value));
    }
    text
}

fn escape(raw: &str) -> String {
    raw.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\t', "\\t")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outside(key: &str) -> ConfigOriginEntry {
        ConfigOriginEntry {
            scope: "local".into(),
            origin: "file:.git/config".into(),
            key: key.into(),
            value: "old".into(),
            raw_value: b"old".to_vec(),
        }
    }

    #[test]
    fn every_repo_setting_is_written_out() {
        let of = |kind, key: &str| Setting::new(Scope::Repo, kind, key, "", "");
        let all = vec![
            of(Kind::Switch, "aigit-x.tell").default("true"),
            of(Kind::Number, "aigit-x.max"),
            of(Kind::List, "aigit-x.skip"),
            of(Kind::Text, "aigit-x.block.*.cmd"),
            Setting::new(Scope::Machine, Kind::Number, "aigit-x.jobs", "", ""),
        ];
        let values = Values::from([
            ("aigit-x.skip".into(), vec!["a".into(), "b".into()]),
            ("aigit-x.block.One.cmd".into(), vec!["run \"it\"".into()]),
        ]);
        let entries = effective(&all, &values, &[outside("aigit-x.block.two.cmd")]);
        let got: Vec<_> = entries
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                ("aigit-x.tell", "true"),
                ("aigit-x.max", ""),
                ("aigit-x.skip", ""),
                ("aigit-x.skip", "a"),
                ("aigit-x.skip", "b"),
                ("aigit-x.block.One.cmd", "run \"it\""),
                ("aigit-x.block.two.cmd", ""),
            ]
        );
        assert!(render(&entries).contains("[aigit-x \"block.One\"]\n\tcmd = \"run \\\"it\\\"\""));
    }

    /// 共享开关写在多机那边，插件自己的节里没有它。
    #[test]
    fn settings_read_by_others_carry_defaults_and_close_with_their_plugin() {
        let mut all = vec![
            Setting::enabled("card", true, ""),
            Setting::new(Scope::Repo, Kind::Switch, "aigit-multi.fact.card", "", "")
                .default("true")
                .written("v1:both", "off"),
            Setting::new(
                Scope::Repo,
                Kind::Number,
                "aigit-multi.factRefresh.card",
                "",
                "",
            )
            .default("60"),
            Setting::new(Scope::Repo, Kind::Number, "aigit-card.days", "", "").default("7"),
        ];
        all.iter_mut().for_each(|s| s.plugin = "card".into());
        let got = |values: Values| {
            let entries = effective(&all, &values, &[]);
            entries.into_iter().map(|(_, v)| v).collect::<Vec<_>>()
        };
        assert_eq!(got(Values::new()), ["true", "v1:both", "60", ""]);
        let one = |key: &str| Values::from([(key.to_string(), vec!["false".to_string()])]);
        assert_eq!(got(one("aigit-multi.fact.card")), ["true", "off", "60", ""]);
        assert_eq!(
            got(one("aigit-setup.card.enabled")),
            ["false", "off", "", ""]
        );
    }

    #[test]
    fn a_bad_file_is_refused_with_every_reason() {
        let all = super::super::builtin();
        let one = |key: &str, value: &str| (key.to_string(), vec![value.to_string()]);
        let bad = Values::from([
            one("core.editor", "vi"),
            one("aigit.machinename", "a"),
            one("aigit.main", "dev"),
            one("aigit.follow", "maybe"),
        ]);
        let said = check(&all, &bad).unwrap_err().message;
        for key in [
            "core.editor",
            "aigit.machinename",
            "aigit.main",
            "aigit.follow",
        ] {
            assert!(said.contains(key), "{key}: {said}");
        }
        check(&all, &Values::from([one("aigit-notinstalled.x", "1")])).unwrap();
        check(&all, &Values::from([one("merge.default", "true")])).unwrap();
    }
}
