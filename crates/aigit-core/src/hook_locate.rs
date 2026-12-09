//! Unified plugin program lookup (`aigit.<name>.program`, `aigit.pluginPath`, `PATH`).
use crate::git::Git;
use crate::hook::{InfraKind, Missing};
use crate::platform;
use std::path::PathBuf;

/// Multi-valued git config key listing extra absolute directories searched for
/// plugin programs (`aigit-<name>`) in order before `PATH`.
pub const PLUGIN_PATH_KEY: &str = "aigit.pluginPath";

/// Why an entry in `aigit.pluginPath` was ignored.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PluginPathProblem {
    /// Entry is not an absolute path.
    Relative,
    /// Directory does not exist or is not a directory.
    NotDir,
    /// Reading `aigit.pluginPath` from git config failed.
    Config,
}

impl PluginPathProblem {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Relative => "relative",
            Self::NotDir => "not_dir",
            Self::Config => "config",
        }
    }
}

/// One ignored entry in `aigit.pluginPath`, surfaced once by `aigit status`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginPathWarning {
    pub path: String,
    pub reason: PluginPathProblem,
    pub message: String,
}

/// Valid search directories and ignored-entry warnings parsed from `aigit.pluginPath`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PluginPaths {
    pub dirs: Vec<PathBuf>,
    pub warnings: Vec<PluginPathWarning>,
}

/// The configuration key under which plugin `name`'s program is written
/// down when it is registered (`aigit plugin add`): `aigit.<name>.program`.
pub fn program_key(name: &str) -> String {
    format!("aigit.{name}.program")
}

/// The multi-valued configuration key listing which event kinds plugin `name`
/// subscribes to (`aigit.<name>.events`). Absent means all event kinds.
pub fn events_key(name: &str) -> String {
    format!("aigit.{name}.events")
}

/// Unified message when `aigit-<name>` cannot be found in `aigit.pluginPath` or `PATH`.
pub(crate) fn not_found_message(program: &str) -> String {
    format!(
        "没有找到程序 {program}；若它不在 PATH 里，可把所在目录加进 {PLUGIN_PATH_KEY}：git config --add {PLUGIN_PATH_KEY} <目录>"
    )
}

/// Parse raw `aigit.pluginPath` values into usable absolute directories and
/// deduplicated warnings for relative or missing/non-directory entries.
pub(crate) fn parse_plugin_paths(raw: &[String]) -> PluginPaths {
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
/// relative or missing directories; invalid entries are ignored and returned in `warnings`.
pub fn plugin_paths(git: &Git) -> PluginPaths {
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

/// Search `aigit.pluginPath` (in order) then `PATH` for `aigit-<name>`,
/// bypassing any previously recorded `aigit.<name>.program` (used by `plugin add`).
pub fn find_plugin(git: &Git, name: &str) -> Option<PathBuf> {
    let dirs = plugin_paths(git).dirs;
    platform::find_program_with(&dirs, &format!("aigit-{name}"))
}

/// Single lookup implementation shared by `locate` and `hook::programs`:
/// 1. `aigit.<name>.program` if recorded (missing file is reported, never falls back);
/// 2. `aigit.pluginPath` valid absolute directories in order;
/// 3. `PATH` (absolute directories only).
pub(crate) fn locate_with_dirs(
    git: Option<&Git>,
    name: &str,
    dirs: &[PathBuf],
) -> std::result::Result<PathBuf, Missing> {
    let program = format!("aigit-{name}");
    if let Some(git) = git {
        let key = program_key(name);
        match git.config(&key) {
            Ok(Some(path)) => {
                let path = PathBuf::from(path);
                if path.is_file() {
                    return Ok(path);
                }
                return Err(Missing {
                    kind: InfraKind::NotFound,
                    message: format!(
                        "登记时记下的程序 {} 不在了（配置 {key}）：重新运行 aigit plugin add {name}，或者去掉这个配置",
                        path.display()
                    ),
                });
            }
            Ok(None) => {}
            Err(e) => {
                return Err(Missing {
                    kind: InfraKind::BadConfig,
                    message: format!("读不出配置 {key}：{}", e.message),
                });
            }
        }
    }
    platform::find_program_with(dirs, &program).ok_or_else(|| Missing {
        kind: InfraKind::NotFound,
        message: not_found_message(&program),
    })
}

/// Where plugin `name`'s program `aigit-<name>` is: the one written down for it
/// when it was registered (`aigit.<name>.program`), else the first match in
/// `aigit.pluginPath` (in order), else the first match on `PATH`.
pub fn locate(git: Option<&Git>, name: &str) -> std::result::Result<PathBuf, Missing> {
    let dirs = git.map(|g| plugin_paths(g).dirs).unwrap_or_default();
    locate_with_dirs(git, name, &dirs)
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
}
