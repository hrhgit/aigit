use crate::paths::{self, Label};
use crate::status::{self, Exposed};
use aigit_plugin_kit::fileclass::{Class, Declarations, Matcher, Rules};
use aigit_plugin_kit::{Error, Result, git, owned};
use serde::Serialize;
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

const SIGNATURE: &[u8; 43] = b"Signature: 8a477f597d28d172789f06886806bc55";

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Category {
    Private,
    Cache,
    Generated,
    Unclassified,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Basis {
    Declared,
    Tag,
    Config,
    Manifest,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
struct Classification {
    class: Category,
    by: Option<Basis>,
}

const UNCLASSIFIED: Classification = Classification {
    class: Category::Unclassified,
    by: None,
};

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    File,
    Dir,
}

#[derive(Serialize)]
pub struct Item {
    #[serde(flatten)]
    label: Label<'static>,
    kind: Kind,
    #[serde(flatten)]
    classification: Classification,
}

impl Item {
    fn new(path: &[u8], classification: Classification) -> Self {
        let (raw, kind) = match path.strip_suffix(b"/") {
            Some(dir) => (dir, Kind::Dir),
            None => (path, Kind::File),
        };
        Self {
            label: Label::new(raw).into_owned(),
            kind,
            classification,
        }
    }

    fn text(&self) -> String {
        let mut text = self.label.text();
        if matches!(self.kind, Kind::Dir) {
            text.push('/');
        }
        text
    }
}

pub fn scan(dir: &Path, declarations: &Declarations, matcher: &mut Matcher) -> Result<Vec<Item>> {
    let args = ["--others", "--ignored", "--exclude-standard"];
    let full = paths::ls_files(dir, &args)?;
    let folded = paths::ls_files(dir, &[&args[..], &["--directory"]].concat())?;
    let directories: Vec<&[u8]> = git::filter_leaf_entries(paths::records(&folded).collect())
        .into_iter()
        .filter(|p| p.ends_with(b"/"))
        .collect();
    let mut paths: Vec<_> = paths::records(&full)
        .chain(directories.iter().copied())
        .collect();
    paths.sort_unstable();
    paths.dedup();
    let classes = classify(dir, declarations, matcher, &paths, &directories)?;
    Ok(fold(&paths, &classes, &directories)
        .into_iter()
        .map(|(path, class)| Item::new(path, class))
        .collect())
}

fn classify(
    dir: &Path,
    declarations: &Declarations,
    matcher: &mut Matcher,
    paths: &[&[u8]],
    directories: &[&[u8]],
) -> Result<Vec<Classification>> {
    let mut classes: Vec<_> = declarations
        .classify(matcher, paths)?
        .into_iter()
        .map(|class| match class {
            Class::Private => Classification {
                class: Category::Private,
                by: Some(Basis::Declared),
            },
            Class::Cache => Classification {
                class: Category::Cache,
                by: Some(Basis::Declared),
            },
            Class::Unclassified => UNCLASSIFIED,
        })
        .collect();
    for &prefix in directories {
        let first = paths.partition_point(|p| *p < prefix);
        if paths::relative_path(prefix).is_some_and(|rel| has_tag(&dir.join(rel))) {
            for (&path, class) in paths[first..].iter().zip(&mut classes[first..]) {
                if !path.starts_with(prefix) {
                    break;
                }
                if *class == UNCLASSIFIED {
                    *class = Classification {
                        class: Category::Cache,
                        by: Some(Basis::Tag),
                    };
                }
            }
        }
    }

    let (cache, generated) = config_rules(dir)?;
    for (rules, class) in [(cache, Category::Cache), (generated, Category::Generated)] {
        let pending: Vec<_> = paths
            .iter()
            .zip(&mut classes)
            .filter(|(_, result)| **result == UNCLASSIFIED)
            .collect();
        let candidates: Vec<_> = pending.iter().map(|(path, _)| **path).collect();
        for ((_, result), matched) in pending
            .into_iter()
            .zip(matcher.matches(&rules, &candidates)?)
        {
            if matched {
                *result = Classification {
                    class,
                    by: Some(Basis::Config),
                };
            }
        }
    }
    mark_manifest(dir, paths, &mut classes);
    Ok(classes)
}

fn config_rules(dir: &Path) -> Result<(Rules, Rules)> {
    let out = git::output(
        git::command(dir).args([
            "config",
            "--null",
            "--get-regexp",
            "^aigit-disk\\.cache$|^aigit\\.generated$",
        ]),
        None,
    )?;
    if out.code == 1 {
        return Ok((Rules::default(), Rules::default()));
    }
    if out.code != 0 {
        return Err(Error::new(
            "config",
            format!("读取文件分类配置失败：{}", out.stderr.trim()),
        ));
    }
    let mut cache = Vec::new();
    let mut generated = Vec::new();
    for record in paths::records(&out.stdout) {
        if let Some(value) = record.strip_prefix(b"aigit-disk.cache\n") {
            cache.push(value);
        } else if let Some(value) = record.strip_prefix(b"aigit.generated\n") {
            generated.push(value);
        }
    }
    Ok((Rules::from_patterns(cache), Rules::from_patterns(generated)))
}

fn mark_manifest(dir: &Path, paths: &[&[u8]], classes: &mut [Classification]) {
    let Some(manifest) = owned::load_bound(dir) else {
        return;
    };
    let roots = manifest.roots();
    let roots: HashSet<_> = roots
        .iter()
        .map(|root| root.trim_end_matches('/'))
        .filter(|root| {
            !root.contains('\\')
                && root.split('/').all(|part| !matches!(part, "" | "." | ".."))
                && owned::parents_real(dir, root)
        })
        .map(str::as_bytes)
        .collect();
    for (&raw, class) in paths.iter().zip(classes) {
        if *class != UNCLASSIFIED {
            continue;
        }
        let path = raw.strip_suffix(b"/").unwrap_or(raw);
        if roots.contains(path)
            || path
                .iter()
                .enumerate()
                .any(|(i, b)| *b == b'/' && roots.contains(&path[..i]))
        {
            *class = Classification {
                class: Category::Generated,
                by: Some(Basis::Manifest),
            };
        }
    }
}

fn has_tag(dir: &Path) -> bool {
    let tag = dir.join("CACHEDIR.TAG");
    if !fs::symlink_metadata(&tag).is_ok_and(|meta| meta.is_file()) {
        return false;
    }
    let mut buf = [0; SIGNATURE.len()];
    File::open(tag)
        .and_then(|mut file| file.read_exact(&mut buf))
        .is_ok()
        && &buf == SIGNATURE
}

// 目录项概括同类别、同依据的其余文件。不同的项单列，私密文件始终单列。
fn fold<'a>(
    paths: &[&'a [u8]],
    classes: &[Classification],
    directories: &[&[u8]],
) -> Vec<(&'a [u8], Classification)> {
    let mut items = Vec::new();
    let mut cursor = 0;
    for &directory in directories {
        let root = cursor + paths[cursor..].partition_point(|p| *p < directory);
        let end = root + paths[root..].partition_point(|p| p.starts_with(directory));
        items.extend(
            paths[cursor..root]
                .iter()
                .copied()
                .zip(classes[cursor..root].iter().copied()),
        );
        let children = &classes[root + 1..end];
        let base = classes[root];
        let summary = children
            .first()
            .filter(|first| children.iter().all(|other| *first == other))
            .copied()
            .unwrap_or(base);
        let collapse = children.is_empty()
            || (summary.class != Category::Private && children.contains(&summary));
        if collapse {
            items.push((paths[root], summary));
        }
        items.extend(
            paths[root + 1..end]
                .iter()
                .copied()
                .zip(children.iter().copied())
                .filter(|(_, class)| !collapse || *class != summary),
        );
        cursor = end;
    }
    items.extend(
        paths[cursor..]
            .iter()
            .copied()
            .zip(classes[cursor..].iter().copied()),
    );
    items
}

pub fn render(items: &[Item], exposed: &[Exposed]) -> String {
    let mut lines = Vec::new();
    if items.is_empty() {
        lines.push("这个工作目录没有被忽略的文件。".into());
    }
    for (class, name, summary) in [
        (Category::Private, "私密", false),
        (Category::Unclassified, "未分类", false),
        (Category::Cache, "缓存", true),
        (Category::Generated, "生成物", true),
    ] {
        let paths: Vec<_> = items
            .iter()
            .filter(|item| item.classification.class == class)
            .map(Item::text)
            .collect();
        if !paths.is_empty() {
            if summary {
                lines.push(format!(
                    "{name}（{} 项）  {}",
                    paths.len(),
                    paths.join("、")
                ));
            } else {
                lines.extend(paths.into_iter().map(|path| format!("{name}  {path}")));
            }
        }
    }
    if !exposed.is_empty() {
        lines.push(status::warning(exposed));
    }
    if items.iter().any(|item| item.classification == UNCLASSIFIED) {
        lines.push("可将未分类路径写进 .aigit/files/private 或 .aigit/files/cache。".into());
    }
    lines.join("\n")
}
