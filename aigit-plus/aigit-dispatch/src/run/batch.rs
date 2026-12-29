//! 按卡持锁，整轮复查共用额度查询，放行的卡并行做。
use super::{remove, run, show, wanted};
use crate::{Files, quota};
use aigit_plugin_kit::{Result, fsutil, git::Git};
use std::{fs, path::Path, thread};

impl Files {
    pub(super) fn open_log(&self, id: &str) -> Result<fs::File> {
        Ok(fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.log(id))?)
    }
}

pub fn cards(git: &Git, cwd: &Path, files: &Files, ids: &[String]) -> Result<()> {
    fs::create_dir_all(&files.0)?;
    // 写一张卡会再次通知所有到点的卡。先拿到本轮各卡原有的锁，再查询、续延或开工。
    let mut locked = Vec::new();
    for id in ids {
        if let Some(running) = fsutil::try_lock_exclusive(&files.card(id))? {
            remove(&files.stop(id))?;
            locked.push((id, running));
        }
    }
    let mut round = quota::Round::default();
    thread::scope(|scope| {
        let mut jobs = Vec::new();
        for (id, running) in locked {
            let card = show(cwd, id)?;
            if !wanted(&card) {
                continue;
            }
            let Some(wait) = round.recheck(git, files, &card)? else {
                continue;
            };
            if ids.len() == 1 {
                return run(git, cwd, files, id, &running, card, wait);
            }
            jobs.push(scope.spawn(move || run(git, cwd, files, id, &running, card, wait)));
        }
        for job in jobs {
            job.join().unwrap()?;
        }
        Ok(())
    })
}
