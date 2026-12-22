//! 本机共享状态与 Git 事实引用的读写。
use aigit_max_kit::SharedState;
use aigit_plugin_kit::{Error, Result, err, fsutil, git::Git};
use std::path::PathBuf;

const REF: &str = "refs/aigit/facts/max";
const LOCK_KEY: &str = "aigit-max-state";

fn state_path(git: &Git) -> PathBuf {
    git.data_dir.join("max").join("state.json")
}

fn lock(git: &Git) -> Result<aigit_plugin_kit::fsutil::FileLock> {
    let path = fsutil::common_file_lock_path(&git.common_dir, LOCK_KEY)
        .map_err(|error| Error::new("io", error.to_string()))?;
    fsutil::lock_exclusive_checked(&path).map_err(|error| Error::new("io", error.to_string()))
}

fn read_file(git: &Git) -> Result<SharedState> {
    let path = state_path(git);
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(SharedState::default());
        }
        Err(error) => return Err(Error::new("io", error.to_string())),
    };
    let state: SharedState = serde_json::from_slice(&bytes)?;
    state.validate().map_err(|message| Error::new("format", message))?;
    Ok(state)
}

pub fn read(git: &Git) -> Result<SharedState> {
    read_file(git)
}

pub fn update<T>(git: &Git, change: &mut impl FnMut(&mut SharedState) -> Result<T>) -> Result<T> {
    let _lock = lock(git)?;
    let mut state = read_file(git)?;
    let result = change(&mut state)?;
    persist(git, &state)?;
    publish(git, &state)?;
    Ok(result)
}

pub fn merge_sources(git: &Git, sources: &[(String, String)]) -> Result<usize> {
    let _lock = lock(git)?;
    let mut state = read_file(git)?;
    let mut merged = 0;
    for (_, oid) in sources {
        if !valid_oid(oid) {
            return err("protocol", "共享数据引用不是有效的 Git 对象号");
        }
        let output = git.checked(&["cat-file", "blob", oid])?;
        let remote: SharedState = serde_json::from_slice(&output.stdout)?;
        state
            .merge(remote)
            .map_err(|message| Error::new("format", message))?;
        merged += 1;
    }
    persist(git, &state)?;
    publish(git, &state)?;
    Ok(merged)
}

fn valid_oid(oid: &str) -> bool {
    matches!(oid.len(), 40 | 64) && oid.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn persist(git: &Git, state: &SharedState) -> Result<()> {
    let path = state_path(git);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| Error::new("io", error.to_string()))?;
    }
    let bytes = serde_json::to_vec(state)?;
    fsutil::write_atomic(&path, &bytes, false, false)
        .map_err(|error| Error::new("io", error.to_string()))
}

fn publish(git: &Git, state: &SharedState) -> Result<()> {
    let bytes = serde_json::to_vec(state)?;
    let output = git.run_input(&["hash-object", "-w", "--stdin"], Some(&bytes))?.checked(|| {
        "写入共享黑板事实".into()
    })?;
    let oid = output.text();
    if oid.is_empty() {
        return err("git", "Git 没有返回共享事实对象号");
    }
    git.checked(&["update-ref", REF, &oid])?;
    Ok(())
}
