//! The explicit local way out of a write step whose outcome cannot be proven
//! (`step_verdict::Verdict::Unknown`): `aigit sync --recover` previews,
//! `aigit sync --recover <code>` executes. A CLI option only; it sends no
//! kernel request and moves no file, index entry or ref.
//!
//! The preview lists the record, original and current position, affected
//! paths, what the next publish would carry relative to the base, and a
//! confirmation code fingerprinting directory identity, HEAD, the recorded
//! ref, the record, the worktree tree and the whole real index. Executing
//! recomputes the code (any change: preview again), refuses when the next
//! publish would send a peer's change back reversed, copies the record, the
//! real index and the affected files into `<gitdir>/aigit-recover/<when>-<code>/`,
//! reads the copies back, and only then drops a stale `merging`, the private
//! index trust and the record. Running it again with the same code reports the
//! earlier backup.
use super::super::WorkDir;
use super::index_undo::{diff_tree_entries, path_to_utf8};
use super::recover_files::{MAIN_JOURNAL, WriteStep};
use super::step_verdict::{Position, STEP_FORMAT, Verdict};
use crate::center::Center;
use crate::mirror::branch::branch_lock;
use aigit_core::error::{Error, Result, err};
use aigit_core::platform::now;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

const BACKUPS: &str = "aigit-recover";

struct Scene {
    path: PathBuf,
    step: WriteStep,
    bytes: Vec<u8>,
    pos: Position,
    at: Option<String>,
    why: String,
    base: String,
    tree: String,
    affected: Vec<String>,
    publish: Vec<String>,
    reverts: Vec<String>,
    code: String,
}

/// `aigit sync --recover [<code>]`: `code` empty previews.
pub fn sync_recover(center: &Center, wd: &mut WorkDir, code: &str) -> Result<(Value, String)> {
    let Some((path, main)) = wd.pending_journal(center)? else {
        return match (!code.is_empty())
            .then(|| earlier_backup(wd, code))
            .flatten()
        {
            Some(done) => Ok(executed(done, true)),
            None => err("nothing", "这个目录没有没做完的写盘记录，不用恢复"),
        };
    };
    let _turn = if main {
        match branch_lock(center, false)? {
            Some(lock) => Some(lock),
            None => return err("busy", "branch.lock 被别的命令占用，稍后再试"),
        }
    } else {
        None
    };
    let outer = wd.in_step.replace(true);
    let scene = look(center, wd, path);
    let result = scene.and_then(|scene| {
        if code.is_empty() {
            return Ok(preview(&scene));
        }
        execute(center, wd, &scene, code)
    });
    wd.in_step.set(outer);
    result
}

impl WorkDir {
    /// The interrupted write record of this directory, if any, and whether it
    /// is the main checkout's `mainhook.json`.
    fn pending_journal(&self, center: &Center) -> Result<Option<(PathBuf, bool)>> {
        let own = self.pending_write();
        if own.exists() {
            return Ok(Some((own, false)));
        }
        let main = center.dir.join(MAIN_JOURNAL);
        Ok((main.exists() && self.main_journal_here(center)?).then_some((main, true)))
    }
}

impl WorkDir {
    /// Read-only: what the pending record can prove, for `status`. Writes
    /// nothing (the worktree is read through a scratch index).
    pub(in crate::workdir) fn pending_diagnosis(&mut self, center: &Center) -> Value {
        let Ok(Some((path, _))) = self.pending_journal(center) else {
            return Value::Null;
        };
        let outer = self.in_step.replace(true);
        let step = fs::read(&path)
            .ok()
            .and_then(|b| super::super::compat::parse_write_step(&b).ok());
        let mut found = match step.map(|s| (s.verdict(center, self), s)) {
            None => json!({"verdict": "unreadable"}),
            Some((Ok(Verdict::Unknown { why, at }), s)) => s.diagnosis(center, &why, at.as_deref()),
            Some((Ok(v), _)) => json!({"verdict": match v {
                Verdict::Done => "done",
                Verdict::NotStarted => "not_started",
                _ => "undone",
            }}),
            Some((Err(e), _)) => json!({"verdict": "error", "why": e.message}),
        };
        self.in_step.set(outer);
        found["journal"] = path.to_string_lossy().into();
        found
    }
}

fn look(center: &Center, wd: &mut WorkDir, path: PathBuf) -> Result<Scene> {
    let bytes = fs::read(&path)?;
    let step = super::super::compat::parse_write_step(&bytes).map_err(|_| {
        Error::new(
            "unfinished_write",
            format!(
                "读不懂记录 {}，多半是更新版本的 aigit 写的：用那个版本处理",
                path.display()
            ),
        )
    })?;
    if step.format > STEP_FORMAT {
        return err(
            "unfinished_write",
            "记录来自更新版本的 aigit，请用能读取该记录的版本恢复",
        );
    }
    let (why, at) = match step.verdict(center, wd)? {
        Verdict::Unknown { why, at } => (why, at),
        _ => return err("nothing", "这一步能自动处理，直接运行 aigit sync"),
    };
    let pos = wd.position()?;
    let main = center.main_info(true)?.main;
    let base = wd.base_against(center, &main)?;
    let tree = wd.peek_tree(center)?;
    let base_tree = center.git.tree_of(&base)?;
    // Preserve exact paths, including both ends of a rename. Two file-level
    // diffs suffice to detect a publish reversing the interrupted write.
    let mut changes = BTreeMap::new();
    for entry in diff_tree_entries(&center.git, &step.files.from, &step.files.to)? {
        changes.insert(path_to_utf8(entry.path)?, (entry.src, entry.dst));
    }
    let mut publish = Vec::new();
    let mut reverts = Vec::new();
    for entry in diff_tree_entries(&center.git, &base_tree, &tree)? {
        let path = path_to_utf8(entry.path)?;
        if let Some((from, to)) = changes.get(&path)
            && entry.src == *to
            && entry.dst == *from
        {
            reverts.push(path.clone());
        }
        publish.push(path);
    }
    let affected = changes.into_keys().collect();
    let mut scene = Scene {
        path,
        step,
        bytes,
        pos,
        at,
        why,
        base,
        tree,
        affected,
        publish,
        reverts,
        code: String::new(),
    };
    scene.code = fingerprint(wd, &scene)?;
    Ok(scene)
}

fn fingerprint(wd: &WorkDir, s: &Scene) -> Result<String> {
    let index = match fs::read(wd.gitdir.join("index")) {
        Ok(bytes) => Some(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    let mut input = Vec::new();
    for part in [
        super::super::origin::dir_id(&wd.gitdir).unwrap_or_default(),
        wd.gitdir.to_string_lossy().into_owned(),
        wd.root.to_string_lossy().into_owned(),
        s.pos.0.clone(),
        s.pos.1.clone().unwrap_or_default(),
        s.at.clone().unwrap_or_default(),
        s.base.clone(),
        s.tree.clone(),
    ] {
        input.extend_from_slice(part.as_bytes());
        input.push(0);
    }
    input.extend_from_slice(&s.bytes);
    input.push(0);
    input.push(u8::from(index.is_some()));
    input.extend_from_slice(index.as_deref().unwrap_or_default());
    let out = wd
        .git
        .exec_input(&["hash-object", "--stdin"], &[], Some(&input))?;
    if out.code != 0 {
        return err(
            "git",
            format!("git hash-object 失败：{}", out.stderr.trim()),
        );
    }
    Ok(out.stdout.trim()[..16.min(out.stdout.trim().len())].to_string())
}

fn short(c: &str) -> &str {
    &c[..c.len().min(12)]
}

fn scene_json(s: &Scene) -> Value {
    json!({
        "journal": s.path.to_string_lossy(),
        "why": s.why,
        "branch": s.step.branch,
        "expected": s.step.ref_to.as_deref().unwrap_or(&s.step.to),
        "actual": s.at,
        "head": s.pos.0,
        "head_branch": s.pos.1,
        "base": s.base,
        "paths": s.affected,
        "publish": s.publish,
        "reverts": s.reverts,
        "code": s.code,
    })
}

fn reverts_why(s: &Scene) -> String {
    format!(
        "这些文件现在是这一步写之前的样子，而基线里已经是同伴的内容，照现在发布会把同伴的改动反向发出去：{}。先用 git restore --source={} --worktree -- <文件> 取回基线里的内容，再运行 aigit sync --recover 预演",
        s.reverts.join("、"),
        short(&s.base)
    )
}

fn preview(s: &Scene) -> (Value, String) {
    let mut text = vec![
        format!("没做完的写盘记录：{}", s.path.display()),
        format!("判断不了做完没有：{}", s.why),
        format!(
            "原来的引用 {}：要写到 {}，现在在 {}；HEAD 在 {}（{}）",
            s.step.branch.as_deref().unwrap_or("分离的 HEAD"),
            short(s.step.ref_to.as_deref().unwrap_or(&s.step.to)),
            s.at.as_deref().map_or("（不存在）", short),
            short(&s.pos.0),
            s.pos.1.as_deref().unwrap_or("分离"),
        ),
        format!("这一步涉及的文件：{}", s.affected.join("、")),
        format!(
            "之后发布相对基线 {} 会带上的文件：{}",
            short(&s.base),
            s.publish.join("、")
        ),
    ];
    if s.reverts.is_empty() {
        text.push(format!(
            "执行只保全并归档这一步，不动文件、暂存区和分支：核对无误后运行 aigit sync --recover {}",
            s.code
        ));
    } else {
        text.push(reverts_why(s));
    }
    (
        json!({"recover": scene_json(s), "executed": false}),
        text.join("\n"),
    )
}

fn execute(center: &Center, wd: &mut WorkDir, s: &Scene, code: &str) -> Result<(Value, String)> {
    if code != s.code {
        return err(
            "changed",
            "现场在预演之后变了（文件、暂存区、分支或记录有改动），重新运行 aigit sync --recover 预演",
        );
    }
    if !s.reverts.is_empty() {
        return Err(Error::new("blocked", reverts_why(s)).with(json!({"reverts": s.reverts})));
    }
    let dir = wd
        .gitdir
        .join(BACKUPS)
        .join(format!("{}-{}", now(), s.code));
    backup(wd, s, &dir)?;
    // Backing up large files can take time. A normal Git command need not
    // respect our workdir lock. Validate the captured scene a second time.
    wd.clear_position();
    if look(center, wd, s.path.clone())?.code != code {
        return err(
            "changed",
            "备份期间现场有改动，已保留原记录，请重新运行 aigit sync --recover 预演",
        );
    }
    s.step.drop_stale_merging(wd)?;
    wd.state.index.clear();
    wd.save()?;
    wd.recover_index_lock()?;
    WriteStep::clear_for(center, wd, &s.path)?;
    let mut done = scene_json(s);
    done["backup"] = dir.to_string_lossy().into();
    Ok(executed(done, false))
}

fn executed(done: Value, already: bool) -> (Value, String) {
    let text = format!(
        "{}这一步的记录已归档，原来的记录、暂存区和涉及的文件保全在 {}。文件、暂存区和分支都没动；之后照常运行 aigit sync。",
        if already {
            "之前已经执行过："
        } else {
            ""
        },
        done["backup"].as_str().unwrap_or_default()
    );
    (
        json!({"recover": done, "executed": true, "already": already}),
        text,
    )
}

/// Copy the record, the real index and the affected files, then read every
/// copy back before anything is dropped.
fn backup(wd: &WorkDir, s: &Scene, dir: &Path) -> Result<()> {
    let parent = wd.gitdir.join(BACKUPS);
    fs::create_dir_all(&parent)?;
    if !fs::symlink_metadata(&parent)?.file_type().is_dir() {
        return err("blocked", "恢复备份目录必须是真实目录");
    }
    fs::create_dir(dir)?;
    fs::create_dir(dir.join("files"))?;
    let mut copies: Vec<(PathBuf, PathBuf)> = vec![(s.path.clone(), dir.join("step.json"))];
    let index = wd.gitdir.join("index");
    if index.try_exists()? {
        copies.push((index, dir.join("index")));
    }
    let mut listed = Vec::new();
    for p in &s.affected {
        let src = wd.root.join(p);
        // A path that was a directory during the write may now be a
        // symlink. Never copy a target from outside the working tree.
        for parent in src.ancestors().skip(1).take_while(|d| *d != wd.root) {
            if let Ok(metadata) = fs::symlink_metadata(parent)
                && metadata.file_type().is_symlink()
            {
                return err(
                    "blocked",
                    format!("备份路径 {p} 的上级目录已换成符号链接，请先核对"),
                );
            }
        }
        let kind = match fs::symlink_metadata(&src) {
            Ok(m) if m.file_type().is_symlink() => {
                let link = fs::read_link(&src)?;
                listed.push(json!({"path": p, "kind": "symlink", "link": link.to_string_lossy()}));
                continue;
            }
            Ok(m) if m.is_file() => "file",
            Ok(_) => "dir",
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                "missing"
            }
            Err(e) => return Err(e.into()),
        };
        if kind == "file" {
            copies.push((src, dir.join("files").join(p)));
        }
        listed.push(json!({"path": p, "kind": kind}));
    }
    for (src, dst) in &copies {
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        if !fs::symlink_metadata(src)?.file_type().is_file() {
            return err(
                "blocked",
                format!("备份来源 {} 已不是普通文件", src.display()),
            );
        }
        fs::copy(src, dst)?;
        if fs::read(src)? != fs::read(dst)? {
            return err(
                "busy",
                format!("备份 {} 后读回对不上，什么都没改", src.display()),
            );
        }
    }
    let mut manifest = scene_json(s);
    manifest["files"] = json!(listed);
    let bytes = serde_json::to_vec_pretty(&manifest)?;
    fs::write(dir.join("manifest.json"), &bytes)?;
    if fs::read(dir.join("manifest.json"))? != bytes {
        return err("busy", "备份清单读回对不上，什么都没改");
    }
    Ok(())
}

/// An earlier execution with `code` (the record is already archived).
fn earlier_backup(wd: &WorkDir, code: &str) -> Option<Value> {
    let suffix = format!("-{code}");
    let found = fs::read_dir(wd.gitdir.join(BACKUPS))
        .ok()?
        .flatten()
        .find(|e| {
            e.file_name().to_string_lossy().ends_with(&suffix)
                && e.path().join("manifest.json").is_file()
        })?;
    let bytes = fs::read(found.path().join("manifest.json")).ok()?;
    let mut done: Value = serde_json::from_slice(&bytes).ok()?;
    done["backup"] = found.path().to_string_lossy().into();
    Some(done)
}
