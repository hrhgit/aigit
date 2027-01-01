//! What decides how `git merge-tree` merges besides the three trees, read in
//! one place (docs/core/merge-check.md). Remembered merges are keyed by it,
//! and every shortcut that skips a merge asks it first.
use super::{Git, parse_bool};
use crate::error::{Result, err};
use crate::platform::{self, TildePath};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

/// Config sections whose every entry can change what `git merge-tree` gives.
/// Shared with `inside/config.rs::merge_policy_config` so the library and
/// `git config --get-regexp` paths always read the exact same keys.
pub(crate) const POLICY_SECTIONS: &[&str] = &["merge", "diff", "filter"];

/// Individual `core.*` keys (lowercase) that can change what `git merge-tree` gives.
pub(crate) const POLICY_CORE_KEYS: &[&str] = &[
    "core.autocrlf",
    "core.eol",
    "core.ignorecase",
    "core.attributesfile",
];

fn policy_pattern() -> String {
    let sections = POLICY_SECTIONS.join("|");
    let core: Vec<&str> = POLICY_CORE_KEYS
        .iter()
        .map(|k| k.strip_prefix("core.").unwrap_or(k))
        .collect();
    format!(r"^({sections})\.|^core\.({})$", core.join("|"))
}

/// One reading of everything that can change a merge's result.
#[derive(Debug)]
pub(crate) struct MergePolicy {
    /// All of it, as one canonical text: the same under the library and git.
    pub(crate) rules: String,
    /// 16 hex digits of the part of `rules` that changes merge results and
    /// does not come with an installation or disk (`Portable`): what
    /// `status` shows, and machines compare.
    pub fingerprint: String,
    /// What remembered merges are kept under: the rules and the git program.
    pub(crate) key: String,
    /// Every input was read and understood. When not, merges are not
    /// remembered and nothing is skipped: each one is asked of git.
    pub(crate) clear: bool,
    /// A merge driver of one's own is set up (`merge.<name>.driver`): it
    /// may give another answer with the two sides swapped.
    pub(crate) custom_driver: bool,
}

impl Git {
    /// What merges are made under now. `None`: the library cannot read the
    /// configuration, and `ask` is false, so no git is started for it.
    /// Read once until `rest()`.
    pub(crate) fn merge_policy(&self, ask: bool) -> Result<Option<Arc<MergePolicy>>> {
        if let Some(known) = self.lib.lock().unwrap().policy.get(&self.work) {
            return Ok(Some(known.clone()));
        }
        let entries = match self.inside(|lib| lib.merge_policy_config()) {
            Some(entries) => entries,
            None if ask => self.config_regexp(&policy_pattern())?,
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
    /// cannot be read (and then the reading is not clear). Gives back what
    /// it read: `Ok(None)` for no file, `Err` for unreadable.
    fn file(
        &mut self,
        name: &str,
        path: Option<PathBuf>,
    ) -> std::result::Result<Option<String>, ()> {
        let Some(path) = path else {
            self.piece(name, Some("<none>"));
            return Ok(None);
        };
        match std::fs::read(&path) {
            Ok(bytes) => {
                let text = String::from_utf8_lossy(&bytes).into_owned();
                self.piece(name, Some(&text));
                Ok(Some(text))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.piece(name, Some("<none>"));
                Ok(None)
            }
            Err(e) => {
                self.clear = false;
                self.piece(name, Some(&format!("<unreadable: {e}>")));
                Err(())
            }
        }
    }
}

/// What machines compare (`MergePolicy::fingerprint`): only what changes
/// what `git merge-tree` gives for the same trees, and not what an
/// installation or file system sets up on its own (Git for Windows ships
/// `core.autocrlf`, LFS filters and `diff=astextplain` attributes; a
/// case-insensitive disk gets `core.ignoreCase`). Line endings and filters
/// count only under `merge.renormalize`; diff drivers and textconv never do.
#[derive(Default)]
struct Portable {
    rules: Rules,
    renormalize: bool,
}

/// Attributes that decide how a path merges; `binary` is git's built-in
/// macro for `-diff -merge -text`.
const MERGE_ATTRS: &[&str] = &["merge", "binary", "conflict-marker-size"];
/// Attributes that change a merge only when both sides are renormalized.
const RENORMALIZE_ATTRS: &[&str] = &[
    "text",
    "eol",
    "crlf",
    "filter",
    "ident",
    "working-tree-encoding",
];

impl Portable {
    fn new(effective: &BTreeMap<String, Option<String>>) -> Self {
        let renormalize = effective
            .get("merge.renormalize")
            .and_then(|v| parse_bool(v.as_deref()))
            == Some(true);
        let mut p = Portable {
            renormalize,
            ..Portable::default()
        };
        for (k, v) in effective {
            if p.counts_key(k) {
                p.rules.piece(k, v.as_deref());
            }
        }
        p
    }

    fn counts_key(&self, key: &str) -> bool {
        if key.starts_with("merge.") {
            return true;
        }
        // `diff.renames`, `diff.renameLimit`, `diff.algorithm` feed merges;
        // `diff.<driver>.*` only shapes diffs shown to people.
        if let Some(rest) = key.strip_prefix("diff.") {
            return !rest.contains('.');
        }
        self.renormalize
            && (key.starts_with("filter.") || key == "core.autocrlf" || key == "core.eol")
    }

    fn counts_attr(&self, attr: &str, macros: &[String]) -> bool {
        let name = attr.trim_start_matches(['-', '!']);
        let name = name.split('=').next().unwrap_or(name);
        MERGE_ATTRS.contains(&name)
            || (self.renormalize && RENORMALIZE_ATTRS.contains(&name))
            || macros.iter().any(|m| m == name)
    }

    /// The lines of an attributes file that touch merges, macros that set
    /// such attributes included (followed until no new one is found).
    fn file(&mut self, name: &str, read: std::result::Result<Option<String>, ()>) {
        let text = match read {
            Ok(Some(text)) => text,
            Ok(None) => String::new(),
            Err(()) => return self.rules.piece(name, Some("<unreadable>")),
        };
        let lines: Vec<(&str, Vec<&str>)> = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .filter_map(|l| {
                let mut parts = l.split_whitespace();
                Some((parts.next()?, parts.collect()))
            })
            .collect();
        let mut macros: Vec<String> = Vec::new();
        loop {
            let before = macros.len();
            for (head, attrs) in &lines {
                if let Some(m) = head.strip_prefix("[attr]")
                    && !macros.iter().any(|x| x == m)
                    && attrs.iter().any(|a| self.counts_attr(a, &macros))
                {
                    macros.push(m.to_string());
                }
            }
            if macros.len() == before {
                break;
            }
        }
        let mut kept = String::new();
        for (head, attrs) in &lines {
            if attrs.iter().any(|a| self.counts_attr(a, &macros)) {
                kept.push_str(head);
                for a in attrs {
                    kept.push(' ');
                    kept.push_str(a);
                }
                kept.push('\n');
            }
        }
        self.rules.piece(name, Some(&kept));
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
    let mut check_understood = |v: Option<bool>| {
        if v.is_none() {
            rules.clear = false;
        }
    };
    if let Some(v) = effective.get("merge.renormalize") {
        check_understood(parse_bool(v.as_deref()));
    }
    match effective.get("merge.directoryrenames") {
        None => {}
        // Git refuses a key with no value here.
        Some(None) => check_understood(None),
        Some(Some(v)) if v.trim().eq_ignore_ascii_case("conflict") => {}
        Some(Some(v)) => check_understood(parse_bool(Some(v))),
    }
    let custom_driver = effective.keys().any(|k| {
        k.strip_prefix("merge.")
            .and_then(|k| k.strip_suffix(".driver"))
            .is_some()
    });

    let mut portable = Portable::new(&effective);
    let info = git.common.join("info").join("attributes");
    portable.file("info/attributes", rules.file("info/attributes", Some(info)));
    let global = match global_attributes(git, effective.get("core.attributesfile"), ask)? {
        Some(Ok(path)) => path,
        Some(Err(())) => {
            rules.clear = false;
            None
        }
        None => return Ok(None),
    };
    portable.file("global attributes", rules.file("global attributes", global));
    match system_attributes() {
        Ok(path) => portable.file("system attributes", rules.file("system attributes", path)),
        Err(()) => {
            rules.clear = false;
            rules.piece("system attributes", Some("<unknown>"));
            portable.file("system attributes", Err(()));
        }
    }

    let text = rules.text;
    let fingerprint = format!("{:016x}", crate::store::fnv(portable.rules.text.as_bytes()));
    let program = platform::git_program();
    let identity = platform::program_identity(program);
    let clear = rules.clear && identity.is_some();
    let simulated = std::env::var("AIGIT_TEST_GIT_VERSION").unwrap_or_default();
    let identity = identity.unwrap_or_default();
    // Merges remembered before drivers were checked (`merge_verify.rs`) may
    // hold a file nobody merged: the mark in front leaves them behind.
    let key_text = format!("drivers-checked\0{text}\0{identity}\0{simulated}\0{clear}");
    let key = format!("{:016x}", crate::store::fnv(key_text.as_bytes()));
    Ok(Some(MergePolicy {
        rules: text,
        fingerprint,
        key,
        clear,
        custom_driver,
    }))
}

type Found = std::result::Result<Option<PathBuf>, ()>;

/// A plain byte comparison is only conclusive in the absence of external
/// attribute rules. The caller checks per-directory files and configuration.
pub(super) fn no_external_attributes(git: &Git) -> Option<()> {
    if std::env::var_os("GIT_ATTR_SOURCE").is_some() {
        return None;
    }
    let global = global_attributes(git, None, false).ok()??.ok()?;
    for path in [
        Some(git.common.join("info/attributes")),
        global,
        system_attributes().ok()?,
    ]
    .into_iter()
    .flatten()
    {
        if !path.is_absolute()
            || !matches!(path.symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
        {
            return None;
        }
    }
    Some(())
}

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
        match v.to_str().and_then(|s| parse_bool(Some(s))) {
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
