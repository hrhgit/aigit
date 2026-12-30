//! Git 库只回答几个可逐条核对的历史查询。
use super::{open, read::resolve};
use crate::git::split_log_records;
use gix::{ObjectId, bstr::ByteSlice};
use std::path::Path;

pub(in crate::git) fn records(dir: &Path, args: &[&str]) -> Option<Vec<String>> {
    let ["log", "--first-parent", rest @ ..] = args else {
        return None;
    };
    let (reverse, format, tip) = match rest {
        [format, tip] => (false, *format, *tip),
        ["--reverse", format, tip] => (true, *format, *tip),
        _ => return None,
    };
    let subject = match format {
        "--format=%H%x1f%P%x1f%ct%x1f%B%x1e" => false,
        "--format=%H%x1f%P%x1f%s%x1f%B%x1e" => true,
        _ => return None,
    };
    let repo = open(dir)?;
    let config = repo.config_snapshot();
    if config.string("i18n.logOutputEncoding").is_some()
        || config.boolean("log.showSignature") == Some(true)
    {
        return None;
    }
    let (stop, tip) = if let Some((start, tip)) = tip.split_once("..") {
        (Some(ObjectId::from_hex(start.as_bytes()).ok()?), tip)
    } else {
        (None, tip)
    };
    let mut id = resolve(&repo, tip)?;
    let mut text = String::new();
    loop {
        if Some(id) == stop {
            break;
        }
        let commit = repo.find_commit(id).ok()?;
        let decoded = commit.decode().ok()?;
        let message = decoded.message.to_str().ok()?;
        if message.contains(['\0', '\x1e'])
            || decoded.encoding.is_some()
            || !message.ends_with('\n')
        {
            return None;
        }
        let title = if subject {
            let (line, rest) = message.split_once('\n')?;
            if line.is_empty()
                || line != line.trim()
                || !(rest.is_empty() || rest.starts_with('\n'))
            {
                return None;
            }
            line.to_owned()
        } else {
            commit.time().ok()?.seconds.to_string()
        };
        let parents = commit
            .parent_ids()
            .map(|id| id.to_string())
            .collect::<Vec<_>>()
            .join(" ");
        use std::fmt::Write;
        writeln!(text, "{id}\x1f{parents}\x1f{title}\x1f{message}\x1e").ok()?;
        let Some(parent) = commit.parent_ids().next() else {
            if stop.is_some() {
                return None;
            }
            break;
        };
        id = parent.detach();
    }
    let mut records = split_log_records(&text)
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if reverse {
        records.reverse();
    }
    Some(records)
}
