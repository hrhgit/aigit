//! What the session working in a directory has read: the paths reading,
//! listing and searching tools looked in (`Tool::looks`), relative to the
//! work directory. Only recorded, for `aigit agent status` (`read`); never
//! used to say anything.
//!
//! One file per work directory, `<data>/agent/reads/<key>.log`, next to
//! the state file and changed under the same lock. The first line names
//! the session generation and id (`#session <gen> <id>`); each other line is
//! one path. A step only appends the paths it read, so a session that reads
//! thousands of files does not rewrite them at every step. Paths read again
//! are appended again; the file is rewritten without repeats only when it has
//! grown to twice its size after the last rewrite (`Session::look_log`), so
//! the cost per step stays constant on average.
//!
//! A new session starts the file again. A power cut may lose the last few
//! lines or cut the last one short: a line not ended is not read, and the
//! next append starts on a new line. These are hints for whoever hands out
//! work; losing a few costs nothing more.

use super::state::{self, DirState};
use aigit_plugin_kit::fsutil;
use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

const HEADER: &str = "#session ";

/// Below this size the file is never rewritten to drop repeats.
const SMALL: u64 = 64 * 1024;

fn path(data: &Path, dir: &str) -> PathBuf {
    state::home(data)
        .join("reads")
        .join(format!("{}.log", state::key(dir)))
}

/// Path to `reads/<key>.log` derived from `<data>/agent/dirs/<key>.json`.
pub fn log_path_for_state(state_path: &Path) -> Option<PathBuf> {
    let stem = state_path.file_stem()?.to_str()?;
    let agent_home = state_path.parent()?.parent()?;
    Some(agent_home.join("reads").join(format!("{stem}.log")))
}

/// Remove `reads/<key>.log` paired with `state_path` (ignores `NotFound`).
pub fn remove_for_state(state_path: &Path) -> Result<(), String> {
    let Some(file) = log_path_for_state(state_path) else {
        return Ok(());
    };
    fsutil::remove_file_with_retry(&file).map_err(|e| format!("没能删 {}：{e}", file.display()))
}

fn header_line(session_gen: u64, session: Option<&str>) -> String {
    format!(
        "{HEADER}{session_gen} {}",
        session.unwrap_or("").replace(['\n', '\r'], " ")
    )
}

/// Update the session id on line 1 when a standalone subagent directory attaches
/// to a main session without bumping `session_gen` (keeps existing reads intact).
pub fn retag(
    data: &Path,
    state: &mut DirState,
    old_session: Option<&str>,
    new_session: Option<&str>,
) -> Result<(), String> {
    let file = path(data, &state.dir);
    let mut bytes = Vec::new();
    match File::open(&file) {
        Ok(mut f) => f
            .read_to_end(&mut bytes)
            .map_err(|e| format!("没能读 {}：{e}", file.display()))?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("没能读 {}：{e}", file.display())),
    };
    let Some(nl) = bytes.iter().position(|&b| b == b'\n') else {
        return Ok(());
    };
    let first = bytes[..nl].strip_suffix(b"\r").unwrap_or(&bytes[..nl]);
    let old_header = header_line(state.session.session_gen, old_session);
    if first != old_header.as_bytes() {
        return Ok(());
    }
    let read = distinct(&String::from_utf8_lossy(&bytes));
    let mut whole = format!("{}\n", header_line(state.session.session_gen, new_session));
    for p in &read {
        whole.push_str(p);
        whole.push('\n');
    }
    write_whole(&file, &whole)?;
    state.session.look_log = whole.len() as u64;
    Ok(())
}

/// Append `paths` read in the session `state.session`. Returns whether the
/// file was rewritten (a new session, corrupted header, or dropping repeats).
pub fn record(data: &Path, state: &mut DirState, paths: &[String]) -> Result<bool, String> {
    let paths: Vec<&String> = paths.iter().filter(|p| usable(p)).collect();
    if paths.is_empty() {
        return Ok(false);
    }
    let file = path(data, &state.dir);
    let tag = state.session.log_owner();
    let expected = header_line(state.session.session_gen, tag.as_deref());
    let header = format!("{expected}\n");
    let mut text = String::new();
    for p in &paths {
        if state.session.slot != 0 || state.session.generation != 0 {
            text.push_str(&format!(
                "\0{}:{}\0",
                state.session.slot, state.session.generation
            ));
        }
        text.push_str(p);
        text.push('\n');
    }
    let read_err = |e: io::Error| format!("没能读 {}：{e}", file.display());
    let write_err = |e: io::Error| format!("没能写 {}：{e}", file.display());
    let mut f = match OpenOptions::new().read(true).append(true).open(&file) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let whole = format!("{header}{text}");
            write_whole(&file, &whole)?;
            state.session.look_log = whole.len() as u64;
            state.session.looklog_reset = false;
            return Ok(true);
        }
        Err(e) => return Err(read_err(e)),
    };

    if first_line_bytes(&mut f).map_err(read_err)?.as_deref() != Some(expected.as_bytes()) {
        drop(f);
        let whole = format!("{header}{text}");
        write_whole(&file, &whole)?;
        state.session.look_log = whole.len() as u64;
        state.session.looklog_reset = false;
        return Ok(true);
    }

    state.session.looklog_reset = false;
    let size = append_open(&mut f, &text).map_err(write_err)?;
    if size <= SMALL.max(state.session.look_log * 2) {
        return Ok(false);
    }
    f.seek(SeekFrom::Start(0)).map_err(read_err)?;
    let mut bytes = Vec::new();
    f.read_to_end(&mut bytes).map_err(read_err)?;
    drop(f);
    let read = distinct(&String::from_utf8_lossy(&bytes));
    let mut whole = header;
    for p in &read {
        whole.push_str(p);
        whole.push('\n');
    }
    write_whole(&file, &whole)?;
    state.session.look_log = whole.len() as u64;
    Ok(true)
}

/// The paths read in `(session_gen, session)` in `dir`, each once, in the order
/// first read. Nothing recorded, corrupt header, or recorded for another session
/// or generation: none.
pub fn load(
    data: &Path,
    dir: &str,
    session_gen: u64,
    session: Option<&str>,
) -> Result<Vec<String>, String> {
    let file = path(data, dir);
    let expected = header_line(session_gen, session);
    let mut bytes = Vec::new();
    match File::open(&file) {
        Ok(mut f) => f
            .read_to_end(&mut bytes)
            .map_err(|e| format!("没能读 {}：{e}", file.display()))?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("没能读 {}：{e}", file.display())),
    };
    let Some(nl) = bytes.iter().position(|&b| b == b'\n') else {
        return Ok(Vec::new());
    };
    let first = bytes[..nl].strip_suffix(b"\r").unwrap_or(&bytes[..nl]);
    if first != expected.as_bytes() {
        return Ok(Vec::new());
    }
    Ok(distinct(&String::from_utf8_lossy(&bytes)))
}

pub fn active_reads(data: &Path, state: &DirState) -> Result<Vec<String>, String> {
    let roster = &state.session;
    let lines = load(
        data,
        &state.dir,
        roster.session_gen,
        roster.log_owner().as_deref(),
    )?;
    let mut paths = Vec::new();
    let mut seen = HashSet::new();
    for line in lines {
        let (slot, generation, path) =
            if let Some((tag, path)) = line.strip_prefix('\0').and_then(|s| s.split_once('\0')) {
                let Some((slot, generation)) = tag.split_once(':') else {
                    continue;
                };
                let (Ok(slot), Ok(generation)) = (slot.parse::<u64>(), generation.parse::<u64>())
                else {
                    continue;
                };
                (slot, generation, path)
            } else {
                (0, 0, line.as_str())
            };
        if roster
            .roots()
            .any(|r| r.ended.is_none() && r.slot == slot && r.generation == generation)
            && seen.insert(path.to_owned())
        {
            paths.push(path.to_owned());
        }
    }
    Ok(paths)
}

/// A path that fits on one line of the file.
fn usable(path: &str) -> bool {
    !path.is_empty() && !path.contains(['\n', '\r'])
}

/// Read the first `\n`-terminated line as raw bytes (so invalid UTF-8 in line 1
/// never causes a permanent error; caller rewrites on header mismatch, M-13).
fn first_line_bytes(f: &mut File) -> io::Result<Option<Vec<u8>>> {
    let mut buf = Vec::new();
    BufReader::new(f).read_until(b'\n', &mut buf)?;
    if buf.pop_if(|b| *b == b'\n').is_none() {
        return Ok(None);
    }
    buf.pop_if(|b| *b == b'\r');
    Ok(Some(buf))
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

/// Add `text` at the end of an already-open `read+append` file, on a line of
/// its own. Returns the new size.
fn append_open(f: &mut File, text: &str) -> io::Result<u64> {
    let size = f.seek(SeekFrom::End(0))?;
    let mut last = [0u8; 1];
    let cut = size > 0
        && f.seek(SeekFrom::End(-1)).is_ok()
        && f.read_exact(&mut last).is_ok()
        && last[0] != b'\n';
    let written = if cut {
        f.write_all(b"\n")?;
        f.write_all(text.as_bytes())?;
        1 + text.len() as u64
    } else {
        f.write_all(text.as_bytes())?;
        text.len() as u64
    };
    Ok(size + written)
}

/// Write the whole file atomically via `fsutil::write_private_atomic` (0600 on
/// Unix, unique `.tmp`, retry rename).
fn write_whole(file: &Path, text: &str) -> Result<(), String> {
    fsutil::write_private_atomic(file, text.as_bytes(), false, false)
        .map_err(|e| format!("没能写 {}：{e}", file.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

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

    #[test]
    fn invalid_utf8_header_does_not_permanently_break_looklog() {
        let root =
            std::env::temp_dir().join(format!("aigit-agent-looklog-utf8-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let data = root.join("data");
        let dir = "/tmp/demo-looklog";
        let log_path = path(&data, dir);
        fs::create_dir_all(log_path.parent().unwrap()).unwrap();
        // Corrupt line 1 with invalid UTF-8 bytes.
        fs::write(&log_path, b"\xff\xfe#session bad\nsrc/old.rs\n").unwrap();

        assert_eq!(
            load(&data, dir, 0, Some("s1")).unwrap(),
            Vec::<String>::new()
        );

        let mut st = DirState::fresh(dir);
        st.session.id = Some("s1".into());
        assert!(record(&data, &mut st, &["src/lib.rs".into()]).unwrap());
        assert_eq!(load(&data, dir, 0, Some("s1")).unwrap(), vec!["src/lib.rs"]);
        // Bumping session_gen invalidates old generation even with the same session id.
        assert_eq!(
            load(&data, dir, 1, Some("s1")).unwrap(),
            Vec::<String>::new()
        );

        let _ = fs::remove_dir_all(&root);
    }
}
