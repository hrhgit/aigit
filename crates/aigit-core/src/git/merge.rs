//! Three-way tree merge and git version probing for older git fallbacks.
use super::exec::names;
use super::{Git, Ident};
use crate::error::{Error, Result, err};
use std::collections::BTreeMap;
use std::sync::OnceLock;

/// Result of a three-way merge of trees. With conflicts, `tree` holds conflict markers.
#[derive(Clone, Debug)]
pub struct Merge {
    pub tree: String,
    pub conflicts: Vec<String>,
}

impl Merge {
    pub fn clean(&self) -> bool {
        self.conflicts.is_empty()
    }
}

impl Git {
    /// Three-way merge of trees: the one merge the kernel knows.
    pub fn merge3(&self, base: &str, ours: &str, theirs: &str) -> Result<Merge> {
        let common = [
            "merge-tree",
            "--write-tree",
            "--name-only",
            "--no-messages",
            "-z",
        ];
        // How a file is merged (merge=union, say) is what the .gitattributes
        // of the side merged in says, and not what those of the directory the
        // command runs in say: the same three trees give the same result
        // wherever they are merged, and that result is remembered.
        let attrs = format!("--attr-source={theirs}");
        // `git --attr-source` came with 2.41, and `merge-tree` crashed with
        // it until 2.43.
        let told = version(self)? >= (2, 43);
        let mut args: Vec<&str> = if told { vec![attrs.as_str()] } else { vec![] };
        args.extend(common);
        let mb;
        let (o, t);
        if version(self)? >= (2, 45) {
            mb = format!("--merge-base={base}");
            args.extend([mb.as_str(), ours, theirs]);
        } else {
            // Older git merges commits only: wrap the three trees in throwaway commits.
            let b = self.synthetic(base, None)?;
            o = self.synthetic(ours, Some(&b))?;
            t = self.synthetic(theirs, Some(&b))?;
            args.extend([o.as_str(), t.as_str()]);
        }
        let out = if told {
            self.exec(&args, &[], None)?
        } else {
            // Git before 2.43 cannot be told where to read them. Run inside
            // the git directory it has no work tree, so it reads none but
            // info/attributes, which is the same from wherever it is run.
            self.at(&self.common).exec(&args, &[], None)?
        };
        if out.code != 0 && out.code != 1 {
            return err("git", format!("合并失败：{}", out.stderr.trim()));
        }
        names(&out)?;
        let mut parts = out.stdout.split('\0').filter(|p| !p.is_empty());
        let tree = parts
            .next()
            .map(|t| t.trim().to_string())
            .ok_or_else(|| Error::new("git", "合并没有输出"))?;
        let mut conflicts: Vec<String> = parts.map(str::to_string).collect();
        conflicts.sort();
        conflicts.dedup();
        if out.code == 1 && conflicts.is_empty() {
            return err("git", "合并报告冲突但没有给出文件");
        }
        Ok(Merge { tree, conflicts })
    }

    /// What decides how files are merged besides the three trees: `merge.*`,
    /// `diff.renames`, `diff.renameLimit`, `diff.algorithm`, `core.autocrlf`,
    /// `core.eol`, `core.attributesFile`, the repository's `info/attributes`,
    /// and the active global attributes file, in a single canonical format
    /// identical across `gix` and `git` CLI. Remembered merges hold while it
    /// is the same (`merges.rs`). `None`: the library cannot say, and `ask` is
    /// false, so no git is started for it.
    pub fn merge_rules(&self, ask: bool) -> Result<Option<String>> {
        if let Some(cached) = self.lib.lock().unwrap().merge_rules.get(&self.work) {
            return Ok(Some(cached.clone()));
        }
        const PATTERN: &str = r"^(merge\.|diff\.(renames|renamelimit|algorithm)$|core\.(autocrlf|eol|attributesfile)$)";
        let entries = match self.inside(|lib| lib.merge_rule_config()) {
            Some(entries) => entries,
            None if ask => {
                let out = self.exec(&["config", "--null", "--get-regexp", PATTERN], &[], None)?;
                match out.code {
                    0 => parse_null_config(&out.stdout),
                    1 => vec![],
                    _ => {
                        return err(
                            "git",
                            format!("git config --get-regexp 失败：{}", out.stderr.trim()),
                        );
                    }
                }
            }
            None => return Ok(None),
        };
        let mut effective = BTreeMap::new();
        for (k, v) in entries {
            effective.insert(k, v);
        }
        let Some(global_attrs) =
            resolve_global_attributes(self, effective.get("core.attributesfile"), ask)?
        else {
            return Ok(None);
        };
        let mut rules = String::new();
        for (k, v) in effective {
            rules.push_str(&k);
            if let Some(v) = v {
                rules.push('\n');
                rules.push_str(&v);
            }
            rules.push('\0');
        }
        rules.push_str("\n--\n");
        if let Ok(bytes) = std::fs::read(self.common.join("info").join("attributes")) {
            rules.push_str(&String::from_utf8_lossy(&bytes));
        }
        rules.push_str("\n--global--\n");
        if let Some(path) = global_attrs
            && let Ok(bytes) = std::fs::read(path)
        {
            rules.push_str(&String::from_utf8_lossy(&bytes));
        }
        self.lib
            .lock()
            .unwrap()
            .merge_rules
            .insert(self.work.clone(), rules.clone());
        Ok(Some(rules))
    }

    /// In-process `(renormalize, dir_renames_true)` flags from `merge.*` config,
    /// used to guard tree-entry fast paths (`dropped.rs`). `None` when the
    /// library cannot read a single worktree-independent configuration.
    pub(crate) fn quick_merge_flags(&self) -> Option<(bool, bool)> {
        let entries = self.inside(|lib| lib.config_entries("merge"))?;
        let mut renormalize = false;
        let mut dir_renames_true = false;
        for (k, v) in entries {
            if k == "merge.renormalize" {
                renormalize = match v {
                    None => true,
                    Some(s) => !matches!(
                        s.trim().to_ascii_lowercase().as_str(),
                        "false" | "no" | "off" | "0" | ""
                    ),
                };
            } else if k == "merge.directoryrenames" {
                dir_renames_true = match v {
                    None => true,
                    Some(s) => !matches!(
                        s.trim().to_ascii_lowercase().as_str(),
                        "false" | "no" | "off" | "0" | "conflict" | ""
                    ),
                };
            }
        }
        Some((renormalize, dir_renames_true))
    }

    /// True only when in-process config proves standard built-in 3-way text
    /// merge applies with no custom merge default, no renormalization, no
    /// `core.autocrlf`, and no non-empty repo/global attributes files.
    pub(crate) fn plain_text_merge_only(&self) -> bool {
        let Some(entries) = self.inside(|lib| lib.merge_rule_config()) else {
            return false;
        };
        let mut effective = BTreeMap::new();
        for (k, v) in entries {
            effective.insert(k, v);
        }
        let non_false = |v: Option<&Option<String>>| -> bool {
            match v {
                None => false,
                Some(None) => true,
                Some(Some(s)) => !matches!(
                    s.trim().to_ascii_lowercase().as_str(),
                    "false" | "no" | "off" | "0" | ""
                ),
            }
        };
        if effective
            .get("merge.default")
            .is_some_and(|v| v.as_deref().is_none_or(|s| !s.trim().is_empty()))
            || non_false(effective.get("merge.renormalize"))
            || non_false(effective.get("core.autocrlf"))
        {
            return false;
        }
        let has_attr_rules = |path: &std::path::Path| -> bool {
            match std::fs::read(path) {
                Ok(bytes) => bytes.split(|&b| b == b'\n').any(|line| {
                    let t = line.trim_ascii();
                    !t.is_empty() && !t.starts_with(b"#")
                }),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
                Err(_) => true,
            }
        };
        if has_attr_rules(&self.common.join("info").join("attributes")) {
            return false;
        }
        let Ok(Some(global)) =
            resolve_global_attributes(self, effective.get("core.attributesfile"), false)
        else {
            return false;
        };
        !global.as_deref().is_some_and(has_attr_rules)
    }

    /// Whether any custom `merge.<name>.driver` may be active (conservatively
    /// `true` when in-process config is unavailable).
    pub(crate) fn has_custom_merge_driver(&self) -> bool {
        let Some(entries) = self.inside(|lib| lib.config_entries("merge")) else {
            return true;
        };
        entries.iter().any(|(k, v)| {
            k.starts_with("merge.")
                && k.ends_with(".driver")
                && k.len() > "merge..driver".len()
                && v.as_deref().is_none_or(|s| !s.trim().is_empty())
        })
    }

    fn synthetic(&self, tree: &str, parent: Option<&str>) -> Result<String> {
        let who = Ident {
            name: "aigit".into(),
            email: "aigit@aigit.local".into(),
        };
        let parents: Vec<&str> = parent.into_iter().collect();
        self.commit_tree(tree, &parents, "aigit merge input\n", &who, 1_000_000_000)
    }
}

/// Resolve the active global attributes file path the same way git does:
/// `core.attributesFile` (with `~` expansion; empty string disables it), or
/// `$XDG_CONFIG_HOME/git/attributes`, or `$HOME/.config/git/attributes`.
/// Outer `None` means `~user/` needs `git config --path` and `ask` is false.
fn resolve_global_attributes(
    git: &Git,
    configured: Option<&Option<String>>,
    ask: bool,
) -> Result<Option<Option<std::path::PathBuf>>> {
    match configured {
        Some(Some(raw)) => {
            if raw.is_empty() {
                return Ok(Some(None));
            }
            match crate::platform::expand_tilde(raw) {
                crate::platform::TildePath::Home(expanded) => Ok(Some(expanded)),
                crate::platform::TildePath::Plain => {
                    let path = std::path::PathBuf::from(raw);
                    if path.is_absolute() {
                        Ok(Some(Some(path)))
                    } else {
                        Ok(Some(Some(
                            git.work.as_deref().unwrap_or(&git.common).join(path),
                        )))
                    }
                }
                crate::platform::TildePath::OtherUser => {
                    if !ask {
                        return Ok(None);
                    }
                    let out = git.exec(
                        &["config", "--path", "--get", "core.attributesFile"],
                        &[],
                        None,
                    )?;
                    match out.code {
                        0 => {
                            let s = out.stdout.trim_end_matches(['\n', '\r']);
                            Ok(Some((!s.is_empty()).then(|| std::path::PathBuf::from(s))))
                        }
                        1 => Ok(Some(None)),
                        _ => err(
                            "git",
                            format!(
                                "git config --path core.attributesFile 失败：{}",
                                out.stderr.trim()
                            ),
                        ),
                    }
                }
            }
        }
        Some(None) => Ok(Some(None)),
        None => {
            if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
                return Ok(Some(Some(
                    std::path::PathBuf::from(xdg).join("git").join("attributes"),
                )));
            }
            Ok(Some(
                crate::platform::home_dir()
                    .map(|h| h.join(".config").join("git").join("attributes")),
            ))
        }
    }
}

fn parse_null_config(stdout: &str) -> Vec<(String, Option<String>)> {
    let trimmed = stdout.strip_suffix('\0').unwrap_or(stdout);
    if trimmed.is_empty() {
        return vec![];
    }
    trimmed
        .split('\0')
        .map(|entry| match entry.split_once('\n') {
            Some((k, v)) => (k.to_string(), Some(v.to_string())),
            None => (entry.to_string(), None),
        })
        .collect()
}

/// The version of the git program, as (major, minor). Two things are done
/// another way for an older git, in this file, and go when the newer git
/// can be asked for everywhere (`merge3`): before 2.45, `merge-tree
/// --merge-base` does not take plain trees; before 2.43, there is no
/// `--attr-source` that `merge-tree` can use.
fn version(git: &Git) -> Result<(u32, u32)> {
    static VERSION: OnceLock<(u32, u32)> = OnceLock::new();
    if let Some(v) = VERSION.get() {
        return Ok(*v);
    }
    // Test hook: behave as with that version.
    let text = match std::env::var("AIGIT_TEST_GIT_VERSION") {
        Ok(text) => text,
        Err(_) => git.run(&["version"])?,
    };
    let mut nums = text
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .map(|s| s.parse::<u32>().unwrap_or(0));
    let v = (nums.next().unwrap_or(0), nums.next().unwrap_or(0));
    if v < (2, 38) {
        return err("git", format!("需要 git 2.38 以上，现在是 {text}"));
    }
    Ok(*VERSION.get_or_init(|| v))
}
