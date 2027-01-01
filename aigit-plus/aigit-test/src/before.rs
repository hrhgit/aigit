//! `aigit-run` 的登记点。排队前缩小测试范围，跑之前和跑完看一遍文件找重复，
//! 最外层编译完清旧结果。通知的写法见 `docs/plus/run.md`。

use crate::narrow::{self, Plan};
use crate::{Error, Result, shadow, state, trim};
use aigit_plugin_kit::{fsutil, git, note};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// `aigit-run.before.test = v1`
pub const POINT: &str = "aigit-run.before.test";

/// 被打断的不会有第三次通知，留下的记录过这么久再删。
const STALE: Duration = Duration::from_secs(7 * 86_400);

#[derive(Deserialize)]
pub struct Notice {
    when: When,
    id: String,
    directory: PathBuf,
    source: String,
    command: Vec<String>,
    full: Option<String>,
    nested: bool,
    resources: Vec<String>,
    command_key: Option<String>,
    exit_code: Option<i32>,
    run_ms: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum When {
    Queued,
    Starting,
    Finished,
}

/// 三次通知是三个进程，要接着用的放在用户目录里。
#[derive(Default, Serialize, Deserialize)]
struct Kept {
    /// 缩小过范围的，通过和没通过各说什么。
    after: Option<[String; 2]>,
    shadow: Option<shadow::Run>,
}

pub fn answer(notice: Notice) -> Result<Value> {
    // 别的来源是插件交来的，要跑什么已经想好了。
    if notice.source == "run" || notice.source == crate::compare::SOURCE {
        match notice.when {
            When::Queued if notice.source == "run" => return queued(&notice),
            When::Queued => {}
            When::Starting => starting(&notice)?,
            When::Finished => finished(&notice)?,
        }
    }
    Ok(json!({"ok": true, "do": "run", "note": null}))
}

fn queued(notice: &Notice) -> Result<Value> {
    let asked: Vec<OsString> = notice.command.iter().map(OsString::from).collect();
    let plan = if notice.nested {
        Plan::AsAsked // 最外层的替里面的都定好了
    } else {
        narrow::plan(&notice.directory, &asked, notice.full.as_deref())?
    };
    let (command, cut) = match plan {
        Plan::Nothing(cut) => {
            return Ok(json!({"ok": true, "do": "skip", "note": cut.before(), "narrowed": cut}));
        }
        Plan::AsAsked => (notice.command.clone(), None),
        Plan::Instead(argv, cut) => {
            let argv = argv.iter().map(|arg| arg.to_string_lossy().into_owned());
            (argv.collect(), Some(cut))
        }
    };
    let warm = warm(notice, &command);
    if cut.is_none() && warm.is_none() {
        return Ok(json!({"ok": true, "do": "run", "note": null}));
    }
    let mut said = json!({"ok": true, "do": "replace", "note": ""});
    said["command"] = json!(warm.unwrap_or(command));
    if let Some(cut) = cut {
        let after = Some([cut.after(true), cut.after(false)]);
        notice.keep(&Kept {
            after,
            shadow: None,
        })?;
        said["note"] = json!(cut.before());
        said["narrowed"] = json!(cut);
    }
    Ok(said)
}

/// macOS 上仓库带着 `.aigit/warm` 时，测试经它编译。
fn warm(notice: &Notice, command: &[String]) -> Option<Vec<String>> {
    let words: Vec<&str> = command.iter().map(String::as_str).collect();
    let tests = matches!(
        words[..],
        ["cargo", "test" | "nextest", ..] | ["cargo-nextest", ..] | ["go", "test", ..]
    );
    (cfg!(target_os = "macos")
        && !notice.nested
        && tests
        && notice.directory.join(".aigit/warm").is_file())
    .then(|| [&["sh".to_owned(), ".aigit/warm".to_owned()], command].concat())
}

fn starting(notice: &Notice) -> Result<()> {
    let Some(key) = notice.command_key.as_deref().filter(|_| !notice.nested) else {
        return Ok(());
    };
    if let Some(run) = shadow::before(&notice.directory, &notice.command, key)? {
        let mut kept = notice.kept()?;
        kept.shadow = Some(run);
        notice.keep(&kept)?;
    }
    Ok(())
}

fn finished(notice: &Notice) -> Result<()> {
    let kept = notice.kept()?;
    let _ = fs::remove_file(notice.file()?);
    let code = notice.exit_code.unwrap_or_default();
    if let Some(run) = kept.shadow
        && let Err(e) = shadow::after(run, &notice.directory, code, notice.run_ms.unwrap_or(0))
    {
        shadow::failed(&e);
    }
    // 外层还在跑时，它的程序可能正要用，留给外层去清。
    if !notice.nested
        && let Some((root, target)) = own_target(notice)
    {
        trim::after_build(&root, &target);
    }
    if let Some([passed, failed]) = kept.after {
        eprintln!("{}", if code == 0 { passed } else { failed });
    }
    Ok(())
}

/// 这条命令编到哪：工作目录根和它自己的 `target`。编到别处的不算，
/// 那里可能还有别的工作目录的结果。
fn own_target(notice: &Notice) -> Option<(PathBuf, PathBuf)> {
    let root = git::discover_dirs(&notice.directory, false)
        .ok()?
        .worktree?;
    let target = root.join("target");
    let name = format!("build:{}", fsutil::dir_key(&target).display());
    (target.is_dir() && notice.resources.contains(&name)).then_some((root, target))
}

impl Notice {
    fn file(&self) -> Result<PathBuf> {
        Ok(state::user_dir()?.join("runs").join(&self.id))
    }

    fn kept(&self) -> Result<Kept> {
        match fs::read(self.file()?) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Kept::default()),
            Err(e) => Err(e.into()),
        }
    }

    fn keep(&self, kept: &Kept) -> Result<()> {
        let file = self.file()?;
        fsutil::write_private_atomic(&file, &serde_json::to_vec(kept)?, false, false)?;
        if let Err(e) = drop_stale(file.parent().unwrap_or(Path::new(""))) {
            note!("runs", "没删掉以前留下的运行记录：{e}");
        }
        Ok(())
    }
}

fn drop_stale(dir: &Path) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let age = entry.metadata()?.modified()?.elapsed().unwrap_or_default();
        if age > STALE {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

/// 登记或撤掉，给出有没有变。
pub fn register(git: &git::Git, enabled: bool) -> Result<bool> {
    if !enabled {
        return git.unset_local_config(POINT);
    }
    if git.config_local(POINT)?.as_deref() == Some("v1") {
        return Ok(false);
    }
    git.set_local_config(POINT, "v1")?;
    Ok(true)
}

pub fn read(input: impl io::Read) -> Result<Notice> {
    serde_json::from_reader(input).map_err(|e| Error::new("json", e.to_string()))
}
