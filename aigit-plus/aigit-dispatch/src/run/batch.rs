//! 按卡持锁，整轮复查共用额度查询，放行的卡并行做。
use super::{remove, run};
use crate::{Files, quota};
use aigit_plugin_kit::{
    Result, center,
    fsutil::{self, DirMap},
    git::Git,
};
use serde_json::Value;
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
    thread,
};

pub(super) struct State {
    pub card: Value,
    pub claimed: Arc<DirMap<()>>,
}

struct Batch {
    cards: Value,
    claimed: Arc<DirMap<()>>,
}

impl Batch {
    fn read(cwd: &Path, ids: &[&str]) -> Result<Self> {
        let args = [&["card", "dispatch-state"][..], ids].concat();
        let mut reply = center::command_json(cwd, &args)?;
        let claimed: Vec<PathBuf> = serde_json::from_value(reply["claimed"].take())?;
        Ok(Self {
            cards: reply["cards"].take(),
            claimed: Arc::new(claimed.into_iter().map(|path| (path, ())).collect()),
        })
    }

    fn take(&mut self, id: &str) -> Result<State> {
        let card = center::checked(self.cards[id].take(), "aigit card dispatch-state", &[])?;
        Ok(State {
            card,
            claimed: Arc::clone(&self.claimed),
        })
    }
}

pub(super) fn read(cwd: &Path, id: &str) -> Result<State> {
    Batch::read(cwd, &[id])?.take(id)
}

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
    if locked.is_empty() {
        return Ok(());
    }
    let ids: Vec<_> = locked.iter().map(|(id, _)| id.as_str()).collect();
    let mut batch = Batch::read(cwd, &ids)?;
    let mut round = quota::Round::default();
    thread::scope(|scope| {
        let mut jobs = Vec::new();
        let mut result = Ok(());
        for (id, running) in locked {
            let state = match batch.take(id) {
                Ok(state) => state,
                Err(error) => {
                    writeln!(files.open_log(id)?, "任务卡 {id}：{error}")?;
                    result = Err(error);
                    continue;
                }
            };
            if state.card["wanted"] != true {
                continue;
            }
            let Some(wait) = round.recheck(git, files, &state.card)? else {
                continue;
            };
            if ids.len() == 1 {
                return run(git, cwd, files, id, &running, state, wait);
            }
            jobs.push(scope.spawn(move || run(git, cwd, files, id, &running, state, wait)));
        }
        for job in jobs {
            result = result.and(job.join().unwrap());
        }
        result
    })
}
