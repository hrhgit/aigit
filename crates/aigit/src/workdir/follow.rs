//! Main brought into a directory's files by a program from outside
//! (`aigit.followCommand`), for a directory whose files aigit should not
//! write itself: a copy-on-write directory that changes its lower layer, one
//! whose files are on another machine or in a container.
//!
//! When and whether are decided here, as for any directory (`catch_up`):
//! nobody at work there, and main writes no file the directory changed
//! itself. Only the writing is the program's. It is told, on its standard
//! input, the directory, main before and after, and the paths to change;
//! what HEAD, git's index and the record of the catch-up say is ours.
//!
//! Whether it did is not taken from it, but looked at: the files on those
//! paths hold what main has now, or they do not. That one look is the end
//! of every run: the program said yes, said no, failed, ran out of time, or
//! the command that ran it was killed half way (the record of the run is
//! still there, and the next command looks).
use super::WorkDir;
use super::state::Merging;
use aigit_core::error::{Result, err};
use aigit_core::hook::{self, Called, Places};
use aigit_core::platform;
use aigit_core::store::{Store, failpoint};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashSet;
use std::time::Duration;

/// The program, a command line run as git runs `core.editor`. Read from the
/// work tree's own configuration (`git config --worktree`) as from any other.
pub const KEY: &str = "aigit.followCommand";
/// How long it may take.
const TIMEOUT_KEY: &str = "aigit.followTimeout";
const DEFAULT_TIMEOUT_SECS: u64 = 120;

/// A program was asked to bring `main` in. Written before it is run, so a
/// command killed while it ran is found out by the next one.
#[derive(Serialize, Deserialize, Clone)]
pub struct Following {
    /// The main it was to bring in, and the one the files were based on.
    pub main: String,
    pub base: String,
    /// HEAD when it was asked.
    pub head: String,
    /// The files' tree then, and the tree they are to have.
    pub from: String,
    pub to: String,
}

impl WorkDir {
    /// `aigit.followCommand` as git reads it here, worktree configuration
    /// included (which the repository's own reading leaves out).
    pub(crate) fn follow_command(&self) -> Result<Option<String>> {
        let out = self.git.exec(&["config", "--get", KEY], &[], None)?;
        match out.code {
            0 => Ok(Some(out.stdout.trim().to_string()).filter(|line| !line.is_empty())),
            1 => Ok(None),
            _ => err(
                "git",
                format!("git config --get {KEY} 失败：{}", out.stderr.trim()),
            ),
        }
    }

    /// Have `line` bring main in (see the top of this file). Returns whether
    /// it was brought in; HEAD and the rest are done by `taken_in`.
    pub(super) fn follow_by(
        &mut self,
        store: &Store,
        line: &str,
        run: Following,
        note_main_branch: bool,
    ) -> Result<bool> {
        let paths = store.git.changed_paths(&run.from, &run.to)?;
        let input = json!({
            "dir": self.root.to_string_lossy(),
            "git_dir": self.gitdir.to_string_lossy(),
            "head": run.head,
            "old_main": run.base,
            "new_main": run.main,
            "tree": run.to,
            "paths": paths,
        });
        self.state.following = Some(run);
        self.save()?;
        let limit = store.config_secs(TIMEOUT_KEY, DEFAULT_TIMEOUT_SECS);
        hook::sweep(
            &store.dir,
            "follow-",
            Duration::from_secs(3600).max(limit * 2),
        );
        let mut cmd = platform::shell_command(line);
        cmd.current_dir(&self.root);
        Called::Follow.prepare(&mut cmd, &Places::of(store));
        let scratch = hook::scratch(&store.dir, &format!("follow-{}", std::process::id()))?;
        let ran = hook::run(cmd, &scratch, &format!("{input}\n"), limit, &|| Ok(false))?;
        failpoint("follow_ran");
        let said = ran.failure(limit, 400);
        // Only `paths` were for it to write: only they are read again.
        let done = self.settle(store, note_main_branch, Some(&paths))?;
        let shown = self.root.display();
        match (said, done) {
            (Some(why), false) => eprintln!("aigit: {KEY} 没有把主干并进 {shown}：{why}"),
            (Some(why), true) => {
                eprintln!("aigit: {KEY} 报错，但 {shown} 的文件已经是主干的样子，照并上算：{why}")
            }
            (None, false) => {
                eprintln!("aigit: {KEY} 说做完了，但 {shown} 的文件不是主干的样子，这次不算并上")
            }
            (None, true) => {}
        }
        Ok(done)
    }

    /// A program was asked to bring main in (`following`): look whether it
    /// did. The files on the paths main changes hold what main has now: then
    /// HEAD and the index follow, as after the files are written by us.
    /// Otherwise the record goes and nothing else is done: what the files
    /// hold is theirs, as after any edit, and the next catch-up or `sync`
    /// takes it from there (paths already written count as the same edit on
    /// both sides). Returns whether main was brought in.
    pub(super) fn settle_follow(&mut self, store: &Store, note_main_branch: bool) -> Result<bool> {
        self.settle(store, note_main_branch, None)
    }

    /// `settle_follow`; `named`: the files were read in full just before the
    /// program ran, and only these can have changed since.
    fn settle(
        &mut self,
        store: &Store,
        note_main_branch: bool,
        named: Option<&[String]>,
    ) -> Result<bool> {
        let Some(run) = self.state.following.clone() else {
            return Ok(false);
        };
        let now = match named {
            Some(paths) => self.snapshot_named(paths)?,
            None => self.snapshot()?,
        };
        let paths: HashSet<String> = store
            .git
            .changed_paths(&run.from, &run.to)?
            .into_iter()
            .collect();
        let left = store.git.changed_paths(&now, &run.to)?;
        let done = !left.iter().any(|path| paths.contains(path));
        self.state.following = None;
        if !done {
            self.save()?;
            return Ok(false);
        }
        self.state.merging = Some(Merging {
            main: run.main.clone(),
            head: run.head,
        });
        self.taken_in(store, &now, &run.main, &run.base, note_main_branch)?;
        Ok(true)
    }
}
