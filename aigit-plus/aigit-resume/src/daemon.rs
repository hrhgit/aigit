//! 每个用户一个的常驻进程，隔一阵把登记过的仓库各核对一次。
use crate::{check, repos};
use aigit_plugin_kit::{Error, Result, fsutil, git::Git, now, platform, resume};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// 锁和核对结果放这里，按用户一份。
pub fn home() -> Result<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| platform::home_dir().map(|h| h.join(".local/state")))
        .ok_or_else(|| Error::new("home", "找不到用户目录"))?;
    Ok(base.join("aigit/resume"))
}

pub fn running(home: &Path) -> Result<bool> {
    let lock = home.join("lock");
    Ok(lock.exists() && fsutil::try_lock_exclusive(&lock)?.is_none())
}

/// 上次各仓库核对得怎样。没跑过是 `null`。
pub fn last(home: &Path) -> Value {
    std::fs::read(home.join("state.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn visit(dir: &Path) -> Value {
    let (at, start) = (now(), Instant::now());
    let error = Git::discover(dir, false)
        .and_then(|git| check::tick(&git))
        .err();
    if let Some(error) = &error {
        eprintln!("{}：{error}", dir.display());
    }
    json!({"at":at,"ms":start.elapsed().as_millis() as u64,"error":error.map(|e| e.message)})
}

/// 已经有一个在跑时答 `false`。换了新版就沿原来的路径交接，不返回。
pub fn run(home: &Path) -> Result<bool> {
    std::fs::create_dir_all(home)?;
    let Some(lock) = fsutil::try_lock_exclusive(&home.join("lock"))? else {
        return Ok(false);
    };
    let watch = platform::ExeWatch::for_current_exe();
    let mut busy: HashMap<PathBuf, JoinHandle<Value>> = HashMap::new();
    let mut done: BTreeMap<PathBuf, Value> = BTreeMap::new();
    let (mut next, started) = (Instant::now(), now());
    loop {
        let leaving = watch.as_ref().filter(|w| w.has_changed());
        if leaving.is_none() && Instant::now() >= next {
            next = Instant::now() + Duration::from_secs(repos::interval().unwrap_or(60));
            match repos::list() {
                // 一个仓库慢，不耽误别的。上一次还没完的这次不再叫。
                Ok(dirs) => {
                    done.retain(|dir, _| dirs.contains(dir));
                    for dir in dirs {
                        busy.entry(dir.clone())
                            .or_insert_with(|| thread::spawn(move || visit(&dir)));
                    }
                }
                Err(e) => eprintln!("{e}"),
            }
        }
        let ready: Vec<_> = busy
            .iter()
            .filter(|(_, job)| job.is_finished())
            .map(|(dir, _)| dir.clone())
            .collect();
        for dir in &ready {
            let said = busy.remove(dir).unwrap().join();
            let said = said.unwrap_or_else(|_| json!({"at":now(),"error":"核对时程序出错"}));
            done.insert(dir.clone(), said);
        }
        if !ready.is_empty() {
            let state = json!({"pid":std::process::id(),"started":started,"repos":done});
            fsutil::write_atomic(
                &home.join("state.json"),
                state.to_string().as_bytes(),
                false,
                false,
            )?;
        }
        if let Some(watch) = leaving.filter(|_| busy.is_empty()) {
            drop(lock);
            return resume::handoff(watch).map(|()| true);
        }
        thread::sleep(Duration::from_millis(500));
    }
}
