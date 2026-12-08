//! What the session working in a directory has read: the paths reading,
//! listing and searching tools looked in (`Tool::looks`), relative to the
//! work directory. Only recorded, for `aigit agent status` (`read`); never
//! used to say anything.
//!
//! One file per work directory, `<data>/agent/reads/<key>.log`, next to
//! the state file and changed under the same lock. The first line names
//! the session (`#session <id>`); each other line is one path. A step only
//! appends the paths it read, so a session that reads thousands of files
//! does not rewrite them at every step. Paths read again are appended
//! again; the file is rewritten without repeats only when it has grown to
//! twice its size after the last rewrite (`DirState::read_log`), so the
//! cost per step stays constant on average.
//!
//! A new session starts the file again. A power cut may lose the last few
//! lines or cut the last one short: a line not ended is not read, and the
//! next append starts on a new line. These are hints for whoever hands out
//! work; losing a few costs nothing more.

use super::state::{self, DirState};
use crate::platform;
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

const HEADER: &str = "#session ";

/// Below this size the file is never rewritten to drop repeats.
const SMALL: u64 = 64 * 1024;

fn path(data: &Path, dir: &str) -> PathBuf {
    state::home(data)
        .join("reads")
        .join(format!("{}.log", state::key(dir)))
}

/// Append `paths` read in the session `state.session`. Returns whether the
/// file was rewritten (a new session, or dropping repeats).
pub fn record(data: &Path, state: &mut DirState, paths: &[String]) -> Result<bool, String> {
    let paths: Vec<&String> = paths.iter().filter(|p| usable(p)).collect();
    if paths.is_empty() {
        return Ok(false);
    }
    let file = path(data, &state.dir);
    let session = state.session.id.as_deref().unwrap_or("");
    let header = format!("{HEADER}{}\n", session.replace(['\n', '\r'], " "));
    let mut text = String::new();
    for p in &paths {
        text.push_str(p);
        text.push('\n');
    }
    if first_line(&file)?.as_deref() != header.strip_suffix('\n') {
        write_whole(&file, &format!("{header}{text}"))?;
        state.session.read_log = (header.len() + text.len()) as u64;
        return Ok(true);
    }
    let size = append(&file, &text)?;
    if size <= SMALL.max(state.session.read_log * 2) {
        return Ok(false);
    }
    let read = load_file(&file)?;
    let mut whole = header;
    for p in &read {
        whole.push_str(p);
        whole.push('\n');
    }
    write_whole(&file, &whole)?;
    state.session.read_log = whole.len() as u64;
    Ok(true)
}

/// The paths read in `session` in `dir`, each once, in the order first
/// read. Nothing recorded, or recorded for another session: none.
pub fn load(data: &Path, dir: &str, session: Option<&str>) -> Result<Vec<String>, String> {
    let file = path(data, dir);
    let header = format!(
        "{HEADER}{}",
        session.unwrap_or("").replace(['\n', '\r'], " ")
    );
    if first_line(&file)?.as_deref() != Some(header.as_str()) {
        return Ok(Vec::new());
    }
    load_file(&file)
}

/// A path that fits on one line of the file.
fn usable(path: &str) -> bool {
    !path.is_empty() && !path.contains(['\n', '\r'])
}

fn first_line(file: &Path) -> Result<Option<String>, String> {
    let f = match File::open(file) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("没能读 {}：{e}", file.display())),
    };
    let mut line = String::new();
    BufReader::new(f)
        .read_line(&mut line)
        .map_err(|e| format!("没能读 {}：{e}", file.display()))?;
    Ok(line
        .strip_suffix('\n')
        .map(|l| l.trim_end_matches('\r').to_string()))
}

/// Every whole line after the header, each once.
fn load_file(file: &Path) -> Result<Vec<String>, String> {
    let mut bytes = Vec::new();
    match File::open(file) {
        Ok(mut f) => f
            .read_to_end(&mut bytes)
            .map_err(|e| format!("没能读 {}：{e}", file.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("没能读 {}：{e}", file.display())),
    };
    Ok(distinct(&String::from_utf8_lossy(&bytes)))
}

/// The paths in the text of a file, each once, in the order first seen;
/// the header (the first line) and a last line not ended are left out.
fn distinct(text: &str) -> Vec<String> {
    let whole = match text.rfind('\n') {
        Some(end) => &text[..end],
        None => "",
    };
    let mut seen = HashSet::new();
    whole
        .lines()
        .skip(1)
        .filter(|l| usable(l))
        .filter(|l| seen.insert(*l))
        .map(str::to_string)
        .collect()
}

/// Add `text` at the end, on a line of its own. Returns the new size.
fn append(file: &Path, text: &str) -> Result<u64, String> {
    let err = |e: std::io::Error| format!("没能写 {}：{e}", file.display());
    let mut f = OpenOptions::new()
        .read(true)
        .append(true)
        .open(file)
        .map_err(err)?;
    let size = f.seek(SeekFrom::End(0)).map_err(err)?;
    let mut last = [0u8; 1];
    let cut = size > 0
        && f.seek(SeekFrom::End(-1)).is_ok()
        && f.read_exact(&mut last).is_ok()
        && last[0] != b'\n';
    let text = if cut {
        format!("\n{text}")
    } else {
        text.to_string()
    };
    f.write_all(text.as_bytes()).map_err(err)?;
    Ok(size + text.len() as u64)
}

/// Write the whole file the way the state is written: a new private file
/// (0600 on Unix), then a rename, so readers see the old or the new one.
fn write_whole(file: &Path, text: &str) -> Result<(), String> {
    let err = |e: std::io::Error| format!("没能写 {}：{e}", file.display());
    if let Some(parent) = file.parent() {
        fs::create_dir_all(parent).map_err(err)?;
    }
    let tmp = state::temp_path(file);
    let mut out = platform::create_private_file(&tmp).map_err(err)?;
    let write_res = out.write_all(text.as_bytes());
    drop(out);
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err(e));
    }
    if let Err(e) = fs::rename(&tmp, file) {
        let _ = fs::remove_file(&tmp);
        return Err(err(e));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinct_keeps_first_order_and_drops_cut_line() {
        let text = "#session s\na.rs\nsrc\na.rs\n#b.rs\nc.r";
        assert_eq!(distinct(text), vec!["a.rs", "src", "#b.rs"]);
        assert!(distinct("#session s").is_empty());
    }

    #[test]
    fn lines_that_do_not_fit_are_not_paths() {
        assert!(usable("src/a.rs"));
        assert!(!usable(""));
        assert!(!usable("a\nb"));
    }
}
