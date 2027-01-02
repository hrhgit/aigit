//! 全仓整词归因。顺序和改动号按当前范围读一次，Git 仍负责逐提交判定
//! -S。只复用“这个名字在这个提交里是否变了”，不复用对某个改动的结论。
use super::{AUTHOR_FORMAT, MainWho, Repo, author};
use crate::{Result, err};
use aigit_plugin_kit::{fact_store::valid_oid, fsutil, hash};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::Write;

const FILE: &str = "attribution.json";
type Facts = BTreeMap<String, BTreeMap<String, bool>>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Basis {
    format: u32,
    git: String,
    config: String,
    locale: Vec<Option<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Saved {
    basis: Basis,
    facts: Facts,
}

#[derive(Debug, Clone)]
struct Row {
    id: String,
    change: Option<String>,
    merge: bool,
}

#[derive(Debug, Clone)]
pub(super) struct Index {
    ranges: HashMap<String, Option<Vec<Row>>>,
    old: Saved,
    used: Facts,
}

#[derive(Debug, Clone, Default)]
pub(super) enum Lookups {
    #[default]
    Pending,
    Disabled,
    Ready(Box<Index>),
}

impl Lookups {
    pub(super) fn index(&mut self, repo: &Repo) -> Result<Option<&mut Index>> {
        if matches!(self, Self::Pending) {
            *self = Self::open(repo)?;
        }
        Ok(match self {
            Self::Ready(index) => Some(index),
            _ => None,
        })
    }

    fn open(repo: &Repo) -> Result<Self> {
        // GIT_CONFIG 只重定向 git config 的读取，git log 仍读仓库配置。
        if !repo.stable_history() || std::env::var_os("GIT_CONFIG").is_some() {
            return Ok(Self::Disabled);
        }
        let config = repo
            .config_regexp_opt(r"^(diff\.|log\.|core\.bigfilethreshold$|submodule\..*\.ignore$)")?;
        // 外部转换器可在相同的对象上给出不同内容。
        if config
            .iter()
            .any(|(k, _)| k.ends_with(".textconv") || k == "log.showsignature")
        {
            return Ok(Self::Disabled);
        }
        let basis = Basis {
            format: 1,
            git: repo.checked(&["--version"])?.text(),
            config: hash::sha256_hex(&serde_json::to_vec(&config)?),
            locale: ["LC_ALL", "LC_CTYPE", "LC_COLLATE", "LANG"]
                .map(|key| std::env::var(key).ok())
                .into(),
        };
        let old = fs::read(repo.state_dir.join(FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Saved>(&bytes).ok())
            .filter(|old| old.basis == basis)
            .unwrap_or_else(|| Saved {
                basis,
                facts: Facts::new(),
            });
        Ok(Self::Ready(Box::new(Index {
            ranges: HashMap::new(),
            old,
            used: Facts::new(),
        })))
    }
}

impl Repo {
    pub(crate) fn save_attribution(&self) {
        let Lookups::Ready(index) = self.attribution.take() else {
            return;
        };
        let Index { old, used, .. } = *index;
        if old.facts != used
            && let Ok(bytes) = serde_json::to_vec(&Saved {
                basis: old.basis,
                facts: used,
            })
        {
            let _ = fsutil::write_atomic(&self.state_dir.join(FILE), &bytes, false, false);
        }
    }
}

fn read_rows(repo: &Repo, range: &str) -> Result<Option<Vec<Row>>> {
    let log = repo.checked(&[
        "log",
        "-z",
        "--topo-order",
        "--no-patch",
        AUTHOR_FORMAT,
        range,
        "--",
    ])?;
    // 提交用 NUL 分隔。多行署名等特殊输出沿用整段查询的解析规则。
    let mut rows = Vec::new();
    for record in log.records() {
        let (id, change, merge) = author(&record);
        if !valid_oid(id) || record.contains('\n') {
            return Ok(None);
        }
        rows.push(Row {
            id: id.to_owned(),
            change,
            merge,
        });
    }
    Ok(Some(rows))
}

impl Index {
    pub(super) fn lookup(
        &mut self,
        repo: &Repo,
        from: &str,
        to: &str,
        pattern: &str,
        me: &str,
    ) -> Result<Option<MainWho>> {
        let range = format!("{from}..{to}");
        let rows = match self.ranges.entry(range) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let rows = read_rows(repo, entry.key())?;
                entry.insert(rows)
            }
        };
        let Some(rows) = rows.as_ref() else {
            return repo.who_on_main_except_raw(from, to, Some(pattern), true, None, me);
        };
        let old = self.old.facts.get(pattern);
        let used = self.used.entry(pattern.into()).or_default();
        let fact = |row: &Row| used.get(&row.id).or_else(|| old?.get(&row.id)).copied();
        // 他人的命中取拓扑顺序第一条。自己只要有一次命中即可，
        // 已知有时连其他自己的提交和无改动号的合并都不必问。
        let mut order = Vec::with_capacity(rows.len());
        let mut mine = Vec::new();
        let mut merges = Vec::new();
        let mut known_self = None;
        for row in rows {
            match &row.change {
                Some(c) if c == me => {
                    if fact(row) == Some(true) {
                        known_self = Some(row);
                    } else {
                        mine.push(row);
                    }
                }
                None if row.merge => merges.push(row),
                _ => order.push(row),
            }
        }
        if let Some(row) = known_self {
            order.push(row);
        } else {
            order.extend(mine);
            order.extend(merges);
        }
        let mut pending = Vec::new();
        let mut known = None;
        for &row in &order {
            match fact(row) {
                Some(true) => {
                    known = Some(row);
                    break;
                }
                Some(false) => {}
                None => pending.push(row),
            }
        }
        let hit = first_match(repo, pattern, &pending)?.or(known);
        // 这轮可能更早就找到了，旧答案前面的未命中也只留到新位置。
        for row in order {
            let matched = hit.is_some_and(|winner| winner.id == row.id);
            used.insert(row.id.clone(), matched);
            if matched {
                return Ok((row.change.as_deref() != Some(me)).then(|| MainWho {
                    commit: Some(row.id.clone()),
                    change: row.change.clone(),
                }));
            }
        }
        Ok(Some(MainWho::default()))
    }
}

fn first_match<'a>(repo: &Repo, pattern: &str, rows: &[&'a Row]) -> Result<Option<&'a Row>> {
    if rows.is_empty() {
        return Ok(None);
    }
    let mut input = Vec::new();
    for row in rows {
        writeln!(input, "{}", row.id)?;
    }
    // -1 放在 --no-walk 前。反过来 Git 会重新打开父链遍历，查到输入之外。
    let out = repo
        .run_input(
            &[
                "log",
                "-1",
                "--no-walk=unsorted",
                "--no-patch",
                "--format=%H",
                "--pickaxe-regex",
                &format!("-S{pattern}"),
                "--stdin",
            ],
            Some(&input),
        )?
        .checked(|| "按名字查主干提交".into())?;
    let hit = out.text();
    for row in rows {
        if row.id == hit {
            return Ok(Some(row));
        }
    }
    if !hit.is_empty() {
        return err("git", format!("按名字查主干时收到范围外的提交 {hit}"));
    }
    Ok(None)
}
