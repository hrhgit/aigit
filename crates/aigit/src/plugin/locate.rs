//! Unified plugin program lookup (`aigit.<name>.program`, `aigit.<name>.registered`, `aigit.pluginPath`, `PATH`).
use super::exec::{self, InfraKind, Missing};
use aigit_core::git::Git;
use aigit_core::platform;
use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::PathBuf;

/// Multi-valued git config key listing extra absolute directories searched for
/// plugin programs (`aigit-<name>`) in order before `PATH`.
pub(super) const PLUGIN_PATH_KEY: &str = "aigit.pluginPath";

/// Why an entry in `aigit.pluginPath` was ignored.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum PluginPathProblem {
    /// Entry is not an absolute path.
    Relative,
    /// Directory does not exist or is not a directory.
    NotDir,
    /// Reading `aigit.pluginPath` from git config failed.
    Config,
}

impl PluginPathProblem {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Relative => "relative",
            Self::NotDir => "not_dir",
            Self::Config => "config",
        }
    }
}

/// One ignored entry in `aigit.pluginPath`, surfaced once by `aigit status`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PluginPathWarning {
    pub(crate) path: String,
    pub(crate) reason: PluginPathProblem,
    pub(crate) message: String,
}

/// Valid search directories and ignored-entry warnings parsed from `aigit.pluginPath`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PluginPaths {
    dirs: Vec<PathBuf>,
    pub(crate) warnings: Vec<PluginPathWarning>,
}

/// Explicit program selection and automatic registration have separate owners.
pub(super) fn program_key(name: &str) -> String {
    format!("aigit.{name}.program")
}

pub(super) fn registered_key(name: &str) -> String {
    format!("aigit.{name}.registered")
}

/// The multi-valued configuration key listing which event kinds plugin `name`
/// subscribes to (`aigit.<name>.events`). Absent means all event kinds.
pub(super) fn events_key(name: &str) -> String {
    format!("aigit.{name}.events")
}

/// Unified message when `aigit-<name>` cannot be found in `aigit.pluginPath` or `PATH`.
fn not_found_message(program: &str) -> String {
    format!(
        "没有找到程序 {program}；若它不在 PATH 里，可把所在目录加进 {PLUGIN_PATH_KEY}：git config --add {PLUGIN_PATH_KEY} <目录>"
    )
}

/// Parse raw `aigit.pluginPath` values into usable absolute directories and
/// deduplicated warnings for relative or missing/non-directory entries.
fn parse_plugin_paths(raw: &[String]) -> PluginPaths {
    let mut dirs = Vec::new();
    let mut warnings = Vec::new();
    let mut warned = Vec::new();
    for item in raw {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        let path = PathBuf::from(trimmed);
        if !path.is_absolute() {
            if !warned.iter().any(|w| w == trimmed) {
                warned.push(trimmed.to_string());
                warnings.push(PluginPathWarning {
                    path: trimmed.to_string(),
                    reason: PluginPathProblem::Relative,
                    message: format!(
                        "配置 {PLUGIN_PATH_KEY} 里的 {trimmed:?} 不是绝对路径，已忽略"
                    ),
                });
            }
            continue;
        }
        if !path.is_dir() {
            if !warned.iter().any(|w| w == trimmed) {
                warned.push(trimmed.to_string());
                let detail = if path.exists() {
                    "不是目录"
                } else {
                    "找不到目录"
                };
                warnings.push(PluginPathWarning {
                    path: trimmed.to_string(),
                    reason: PluginPathProblem::NotDir,
                    message: format!("配置 {PLUGIN_PATH_KEY} 里的 {trimmed:?} {detail}，已忽略"),
                });
            }
            continue;
        }
        if !dirs.contains(&path) {
            dirs.push(path);
        }
    }
    PluginPaths { dirs, warnings }
}

/// Read `aigit.pluginPath` (multi-valued, default empty) without failing on
/// relative or missing directories; invalid entries are returned in `warnings`.
pub(crate) fn plugin_paths(git: &Git) -> PluginPaths {
    match git.config_all(PLUGIN_PATH_KEY) {
        Ok(raw) => parse_plugin_paths(&raw),
        Err(e) => PluginPaths {
            dirs: vec![],
            warnings: vec![PluginPathWarning {
                path: String::new(),
                reason: PluginPathProblem::Config,
                message: format!("读不出配置 {PLUGIN_PATH_KEY}：{}，已忽略", e.message),
            }],
        },
    }
}

/// Complete ordered list of absolute existing directories searched for
/// `aigit-<name>` programs: unified bin/, then pluginPath, then `PATH`.
/// Single directory source shared by external command dispatch and `aigit --help`.
fn search_dirs(extra: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(bin) = crate::pkg::store::default_root()
        .and_then(|r| std::path::absolute(r).ok())
        .map(|r| r.join("bin"))
        && bin.is_absolute()
        && bin.is_dir()
        && !out.contains(&bin)
    {
        out.push(bin);
    }
    for dir in extra {
        if dir.is_absolute() && dir.is_dir() && !out.contains(dir) {
            out.push(dir.clone());
        }
    }
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            if dir.is_absolute() && dir.is_dir() && !out.contains(&dir) {
                out.push(dir);
            }
        }
    }
    out
}

/// Ordered search directories for `git` (`aigit.pluginPath` after bin/, then `PATH`).
pub(super) fn search_dirs_for(git: Option<&Git>) -> Vec<PathBuf> {
    let extra = git.map(|g| plugin_paths(g).dirs).unwrap_or_default();
    search_dirs(&extra)
}

fn find_in_dirs(dirs: &[PathBuf], program: &str) -> Option<PathBuf> {
    dirs.iter()
        .find_map(|dir| platform::find_hook(dir, program))
}

/// Search `aigit.pluginPath` (in order) then `PATH` for `aigit-<name>`,
/// bypassing any previously recorded `aigit.<name>.registered` (used by `plugin add`).
pub(super) fn find_plugin(git: &Git, name: &str) -> Option<PathBuf> {
    let dirs = search_dirs_for(Some(git));
    find_in_dirs(&dirs, &format!("aigit-{name}"))
}

/// Single lookup implementation shared by `locate` and `exec::programs`:
/// 1. `aigit.<name>.program` or `aigit.<name>.registered` if set (missing file is reported, never falls back);
/// 2. `dirs` (from `search_dirs_for`: `aigit.pluginPath` after bin/, then `PATH`).
pub(super) fn locate_with_dirs(
    git: Option<&Git>,
    name: &str,
    dirs: &[PathBuf],
) -> std::result::Result<PathBuf, Missing> {
    let program = format!("aigit-{name}");
    if let Some(git) = git {
        for (key, explicit) in [(program_key(name), true), (registered_key(name), false)] {
            match git.config(&key) {
                Ok(Some(path)) => {
                    let path = PathBuf::from(path);
                    if path.is_file() {
                        return Ok(path);
                    }
                    return Err(Missing {
                        kind: InfraKind::NotFound,
                        configured: true,
                        message: if explicit {
                            format!(
                                "配置 {key} 的程序 {} 不在了，请修复路径或移除该配置",
                                path.display()
                            )
                        } else {
                            format!(
                                "登记时记下的程序 {} 不在了（配置 {key}）：重新运行 aigit plugin add {name}，或者去掉这个配置",
                                path.display()
                            )
                        },
                    });
                }
                Ok(None) => {}
                Err(e) => {
                    return Err(Missing {
                        kind: InfraKind::BadConfig,
                        configured: true,
                        message: format!("读不出配置 {key}：{}", e.message),
                    });
                }
            }
        }
    }
    find_in_dirs(dirs, &program).ok_or_else(|| Missing {
        kind: InfraKind::NotFound,
        configured: false,
        message: not_found_message(&program),
    })
}

/// Where plugin `name`'s program `aigit-<name>` is: `aigit.<name>.program`, `aigit.<name>.registered`,
/// else stable bin/, then `aigit.pluginPath`, else first match on `PATH`.
pub(super) fn locate(git: Option<&Git>, name: &str) -> std::result::Result<PathBuf, Missing> {
    let dirs = search_dirs_for(git);
    locate_with_dirs(git, name, &dirs)
}

/// Strip the platform executable suffix (e.g. `.exe` on Windows, empty on Unix),
/// case-insensitively, without using platform-conditional code outside `platform.rs`.
fn strip_exe_suffix(name: &str) -> &str {
    strip_suffix_ci(name, std::env::consts::EXE_SUFFIX)
}

fn strip_suffix_ci<'a>(name: &'a str, suffix: &str) -> &'a str {
    if !suffix.is_empty() && name.len() >= suffix.len() {
        let split = name.len() - suffix.len();
        if name.is_char_boundary(split) && name[split..].eq_ignore_ascii_case(suffix) {
            return &name[..split];
        }
    }
    name
}

/// Discover installed `aigit-<name>` external commands in `search_dirs_for(git)`,
/// returning deduplicated, alphabetically sorted `<name>` entries excluding
/// `builtins`. Never executes any external program.
pub(super) fn discover_external_commands(
    git: Option<&Git>,
    builtins: &HashSet<&str>,
) -> Vec<String> {
    let mut found = BTreeSet::new();
    for dir in search_dirs_for(git) {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let file_name = entry.file_name();
            let Some(file_name) = file_name.to_str() else {
                continue;
            };
            let Some(rest) = file_name.strip_prefix("aigit-") else {
                continue;
            };
            let name = strip_exe_suffix(rest);
            if !exec::plain(name) || builtins.contains(name) {
                continue;
            }
            let Ok(meta) = fs::metadata(entry.path()) else {
                continue;
            };
            if !meta.is_file() || (platform::DEFAULT_FILE_MODE && !platform::is_executable(&meta)) {
                continue;
            }
            found.insert(name.to_string());
        }
    }
    found.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn parse_plugin_paths_keeps_valid_abs_dirs_and_warns_once_on_bad_entries() {
        let root = std::env::temp_dir().join(format!("aigit-plugin-path-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let d1 = root.join("d1");
        let d2 = root.join("d2");
        let missing = root.join("missing");
        let file = root.join("not-a-dir");
        fs::create_dir_all(&d1).unwrap();
        fs::create_dir_all(&d2).unwrap();
        fs::write(&file, "x").unwrap();

        let raw = vec![
            "  ".to_string(),
            "./rel".to_string(),
            "./rel".to_string(),
            d1.to_string_lossy().into_owned(),
            missing.to_string_lossy().into_owned(),
            missing.to_string_lossy().into_owned(),
            file.to_string_lossy().into_owned(),
            d2.to_string_lossy().into_owned(),
            d1.to_string_lossy().into_owned(),
        ];
        let parsed = parse_plugin_paths(&raw);
        let _ = fs::remove_dir_all(&root);

        assert_eq!(parsed.dirs, vec![d1, d2]);
        assert_eq!(parsed.warnings.len(), 3, "{:?}", parsed.warnings);
        assert_eq!(parsed.warnings[0].path, "./rel");
        assert_eq!(parsed.warnings[0].reason, PluginPathProblem::Relative);
        assert_eq!(parsed.warnings[1].reason, PluginPathProblem::NotDir);
        assert!(parsed.warnings[1].message.contains("找不到目录"));
        assert_eq!(parsed.warnings[2].reason, PluginPathProblem::NotDir);
        assert!(parsed.warnings[2].message.contains("不是目录"));
    }

    #[test]
    fn not_found_message_includes_plugin_path_hint() {
        let msg = not_found_message("aigit-gate");
        assert!(msg.contains("没有找到程序 aigit-gate"), "{msg}");
        assert!(
            msg.contains("git config --add aigit.pluginPath <目录>"),
            "{msg}"
        );
    }

    #[test]
    fn strip_suffix_ci_handles_windows_suffix_and_empty() {
        let suf = [".", "e", "x", "e"].concat();
        assert_eq!(strip_suffix_ci(&format!("foo{suf}"), &suf), "foo");
        assert_eq!(strip_suffix_ci("foo.EXE", &suf), "foo");
        assert_eq!(strip_suffix_ci("foo", &suf), "foo");
        assert_eq!(strip_suffix_ci("foo.bar", ""), "foo.bar");
    }
}
