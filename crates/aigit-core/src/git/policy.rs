//! What decides how `git merge-tree` merges besides the three trees, read in
//! one place (docs/core/merge-check.md). Remembered merges are keyed by it,
//! and every shortcut that skips a merge asks it first.
use super::Git;
use crate::error::{Result, err};
use crate::platform::{self, TildePath};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

/// The config keys read (`git config --get-regexp` form).
const PATTERN: &str = r"^(merge|diff|filter)\.|^core\.(autocrlf|eol|ignorecase|attributesfile)$";

/// One reading of everything that can change a merge's result.
#[derive(Debug)]
pub struct MergePolicy {
    /// All of it, as one canonical text: the same under the library and git.
    pub rules: String,
    /// 16 hex digits of `rules`: what `status` shows, and machines compare.
    pub fingerprint: String,
    /// What remembered merges are kept under: the rules and the git program.
    pub key: String,
    /// Every input was read and understood. When not, merges are not
    /// remembered and nothing is skipped: each one is asked of git.
    pub clear: bool,
    /// A merge driver of one's own is set up (`merge.<name>.driver`): it
    /// may give another answer with the two sides swapped.
    pub custom_driver: bool,
    /// `merge.renormalize`.
    pub renormalize: bool,
    /// `merge.directoryRenames=true`: added files follow renamed directories
    /// without a conflict.
    pub dir_renames: bool,
    /// The global attributes file git reads, if any (for git before 2.43,
    /// `merge_old.rs`).
    pub(crate) global_attributes: Option<PathBuf>,
}

impl Git {
    /// What merges are made under now. `None`: the library cannot read the
    /// configuration, and `ask` is false, so no git is started for it.
    /// Read once until `rest()`.
    pub fn merge_policy(&self, ask: bool) -> Result<Option<Arc<MergePolicy>>> {
        if let Some(known) = self.lib.lock().unwrap().policy.get(&self.work) {
            return Ok(Some(known.clone()));
        }
        let entries = match self.inside(|lib| lib.merge_policy_config()) {
            Some(entries) => entries,
            None if ask => self.config_regexp(PATTERN)?,
            None => return Ok(None),
        };
        let Some(policy) = read_policy(self, entries, ask)? else {
            return Ok(None);
        };
        let policy = Arc::new(policy);
        let mut lib = self.lib.lock().unwrap();
        lib.policy.insert(self.work.clone(), policy.clone());
        Ok(Some(policy))
    }

    /// The canonical text of the rules (`MergePolicy::rules`).
    pub fn merge_rules(&self, ask: bool) -> Result<Option<String>> {
        Ok(self.merge_policy(ask)?.map(|p| p.rules.clone()))
    }
}

/// Builds the canonical text piece by piece. Each piece carries its length,
/// so no two different readings give the same text.
#[derive(Default)]
struct Rules {
    text: String,
    clear: bool,
}

impl Rules {
    fn piece(&mut self, name: &str, value: Option<&str>) {
        self.text.push_str(&format!("{}:{name}", name.len()));
        match value {
            Some(v) => self.text.push_str(&format!("={}:{v}\n", v.len())),
            None => self.text.push('\n'),
        }
    }

    /// An attributes file: its content, that there is none, or that it
    /// cannot be read (and then the reading is not clear).
    fn file(&mut self, name: &str, path: Option<PathBuf>) {
        let Some(path) = path else {
            return self.piece(name, Some("<none>"));
        };
        match std::fs::read(&path) {
            Ok(bytes) => self.piece(name, Some(&String::from_utf8_lossy(&bytes))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => self.piece(name, Some("<none>")),
            Err(e) => {
                self.clear = false;
                self.piece(name, Some(&format!("<unreadable: {e}>")));
            }
        }
    }
}

fn read_policy(
    git: &Git,
    entries: Vec<(String, Option<String>)>,
    ask: bool,
) -> Result<Option<MergePolicy>> {
    // Where a key is set more than once, the last one counts.
    let effective: BTreeMap<String, Option<String>> = entries.into_iter().collect();
    let mut rules = Rules {
        clear: true,
        ..Rules::default()
    };
    for (k, v) in &effective {
        rules.piece(k, v.as_deref());
    }
    let mut understood = |v: Option<bool>| {
        if v.is_none() {
            rules.clear = false;
        }
        v.unwrap_or(false)
    };
    let renormalize = match effective.get("merge.renormalize") {
        None => false,
        Some(v) => understood(git_bool(v.as_deref())),
    };
    let dir_renames = match effective.get("merge.directoryrenames") {
        None => false,
        // Git refuses a key with no value here.
        Some(None) => understood(None),
        Some(Some(v)) if v.eq_ignore_ascii_case("conflict") => false,
        Some(Some(v)) => understood(git_bool(Some(v))),
    };
    let custom_driver = effective.keys().any(|k| {
        k.strip_prefix("merge.")
            .and_then(|k| k.strip_suffix(".driver"))
            .is_some()
    });

    let info = git.common.join("info").join("attributes");
    rules.file("info/attributes", Some(info));
    let global = match global_attributes(git, effective.get("core.attributesfile"), ask)? {
        Some(Ok(path)) => path,
        Some(Err(())) => {
            rules.clear = false;
            None
        }
        None => return Ok(None),
    };
    rules.file("global attributes", global.clone());
    match system_attributes() {
        Ok(path) => rules.file("system attributes", path),
        Err(()) => {
            rules.clear = false;
            rules.piece("system attributes", Some("<unknown>"));
        }
    }

    let text = rules.text;
    let fingerprint = format!("{:016x}", crate::store::fnv(text.as_bytes()));
    let program = platform::git_program();
    let identity = platform::program_identity(program);
    let clear = rules.clear && identity.is_some();
    let simulated = std::env::var("AIGIT_TEST_GIT_VERSION").unwrap_or_default();
    let identity = identity.unwrap_or_default();
    let key_text = format!("{text}\0{identity}\0{simulated}\0{clear}");
    let key = format!("{:016x}", crate::store::fnv(key_text.as_bytes()));
    Ok(Some(MergePolicy {
        rules: text,
        fingerprint,
        key,
        clear,
        custom_driver,
        renormalize,
        dir_renames,
        global_attributes: global,
    }))
}

/// A value as git reads a boolean: `None` when git would not take it.
fn git_bool(value: Option<&str>) -> Option<bool> {
    let Some(v) = value else {
        return Some(true); // a key with no value is true
    };
    match v.to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" => Some(true),
        "false" | "no" | "off" | "" => Some(false),
        n => n.parse::<i64>().ok().map(|n| n != 0),
    }
}

type Found = std::result::Result<Option<PathBuf>, ()>;

/// The global attributes file, where git looks for it: `core.attributesFile`
/// (`~` and `~/` against the home directory; a relative path against where
/// merges run, the shared git directory), or else
/// `$XDG_CONFIG_HOME/git/attributes` or `$HOME/.config/git/attributes`.
/// `Some(Err)`: git would not take the setting. `None`: `~user/` needs git,
/// and `ask` is false.
fn global_attributes(
    git: &Git,
    configured: Option<&Option<String>>,
    ask: bool,
) -> Result<Option<Found>> {
    let relative = |path: PathBuf| {
        if path.is_absolute() {
            path
        } else {
            git.common.join(path)
        }
    };
    let raw = match configured {
        None => {
            if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
                let path = relative(PathBuf::from(xdg));
                return Ok(Some(Ok(Some(path.join("git").join("attributes")))));
            }
            let home = platform::home_dir();
            return Ok(Some(Ok(
                home.map(|h| h.join(".config").join("git").join("attributes"))
            )));
        }
        // Git refuses a path with no value.
        Some(None) => return Ok(Some(Err(()))),
        Some(Some(raw)) => raw,
    };
    if raw.is_empty() {
        return Ok(Some(Ok(None)));
    }
    match platform::expand_tilde(raw) {
        TildePath::Plain => Ok(Some(Ok(Some(relative(PathBuf::from(raw)))))),
        TildePath::Home(Some(path)) => Ok(Some(Ok(Some(path)))),
        // No home directory to put in: git refuses it.
        TildePath::Home(None) => Ok(Some(Err(()))),
        TildePath::OtherUser if !ask => Ok(None),
        TildePath::OtherUser => {
            let args = ["config", "--path", "--get", "core.attributesFile"];
            let out = git.exec(&args, &[], None)?;
            match out.code {
                0 => {
                    let s = out.stdout.trim_end_matches(['\n', '\r']);
                    Ok(Some(
                        Ok((!s.is_empty()).then(|| relative(PathBuf::from(s)))),
                    ))
                }
                1 => Ok(Some(Ok(None))),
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

/// The system attributes file: next to the system configuration of the git
/// installation, as git puts both under one `etc`. None when
/// `GIT_ATTR_NOSYSTEM` says not to read it. `Err`: not known.
fn system_attributes() -> Found {
    if let Some(v) = std::env::var_os("GIT_ATTR_NOSYSTEM") {
        match git_bool(v.to_str()) {
            Some(true) => return Ok(None),
            Some(false) => {}
            None => return Err(()),
        }
    }
    let dir = gix::path::env::installation_config_prefix()
        .or_else(|| gix::path::env::system_config().and_then(|p| p.parent()))
        .ok_or(())?;
    Ok(Some(dir.join("gitattributes")))
}

#[cfg(test)]
mod tests {
    use super::git_bool;

    #[test]
    fn booleans_read_as_git_reads_them() {
        assert_eq!(git_bool(None), Some(true));
        assert_eq!(git_bool(Some("Yes")), Some(true));
        assert_eq!(git_bool(Some("")), Some(false));
        assert_eq!(git_bool(Some("0")), Some(false));
        assert_eq!(git_bool(Some("2")), Some(true));
        // Git does not trim: this is no boolean, and git stops on it.
        assert_eq!(git_bool(Some(" false ")), None);
    }
}
