//! agy 没有结构化的停止记录，只在自己的 CLI 日志里写一行结束本轮的报错。认其中的错误码
//! `RESOURCE_EXHAUSTED (code 429)` 和 `Resets in <时长>`，两样齐全才算额度用完。
//!
//! 日志是 glog 格式，时间是本机时区、不带年份：
//! `E1231 21:28:03.123456  253 errorreport.go:282] agent executor error: … Resets in 1h34m5s.: …`

use aigit_host_kit::{
    files::scan_dir_sorted,
    launch::{LaunchError, is_session_uuid},
    quota::{StopReason, TurnSelector, TurnStop},
};
use jiff::{Timestamp, civil::DateTime, tz::TimeZone};
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

const MAX_LOGS: usize = 50;
/// 请求记录的开始秒数和 agy 写日志的时刻允许差这么多。
const START_TOLERANCE_SECS: u64 = 5;

pub(super) fn query(session: &str, selector: &TurnSelector) -> Result<TurnStop, LaunchError> {
    let home = aigit_plugin_kit::platform::home_dir()
        .ok_or_else(|| LaunchError::new("config_unavailable", "找不到用户主目录"))?;
    let logs = home.join(".gemini").join("antigravity-cli").join("log");
    Ok(read(&logs, session, selector, &TimeZone::system()))
}

fn read(logs: &Path, session: &str, selector: &TurnSelector, zone: &TimeZone) -> TurnStop {
    let reset_at = match selector {
        TurnSelector::Start(start) if is_session_uuid(session) => find(logs, session, *start, zone),
        // agy 没有回合号。
        _ => None,
    };
    TurnStop {
        reason: match reset_at {
            Some(_) => StopReason::Quota,
            None => StopReason::Unknown,
        },
        reset_at,
    }
}

fn find(logs: &Path, session: &str, start: u64, zone: &TimeZone) -> Option<u64> {
    let since = start.saturating_sub(START_TOLERANCE_SECS);
    let oldest = UNIX_EPOCH.checked_add(Duration::from_secs(since))?;
    scan_dir_sorted(logs, true, Some(MAX_LOGS), |name, meta| {
        name.starts_with("cli-")
            && name.ends_with(".log")
            && meta.modified().is_ok_and(|at| at >= oldest)
    })
    .ok()?
    .into_iter()
    .find_map(|path| scan(&path, session, since, zone))
}

/// 这份日志属于指定会话时，给出本轮开始以后最后一次额度报错的重置时间。
fn scan(path: &Path, session: &str, since: u64, zone: &TimeZone) -> Option<u64> {
    let mut reader = BufReader::new(File::open(path).ok()?);
    let mut bytes = Vec::new();
    let (mut mentioned, mut reset) = (false, None);
    while reader.read_until(b'\n', &mut bytes).ok()? != 0 {
        let line = String::from_utf8_lossy(&bytes);
        mentioned |= line.contains(session);
        if let Some((at, wait)) = refusal(&line, since, zone)
            && at >= since
        {
            reset = Some(at + wait);
        }
        bytes.clear();
    }
    reset.filter(|_| mentioned)
}

/// 结束本轮的额度报错：发生时刻和还要等多少秒。生成标题等旁支请求的报错不算。
fn refusal(line: &str, near: u64, zone: &TimeZone) -> Option<(u64, u64)> {
    let (_, error) = line.split_once("] agent executor error:")?;
    if !error.contains("RESOURCE_EXHAUSTED (code 429)") {
        return None;
    }
    let wait = seconds(error.split_once("Resets in ")?.1)?;
    Some((stamp(line, near, zone)?, wait))
}

/// `1h34m5s` 一类的时长，不足一秒的部分进位。
fn seconds(text: &str) -> Option<u64> {
    let mut rest = text
        .split(|c: char| !c.is_ascii_digit() && !"hms.".contains(c))
        .next()?
        .trim_end_matches('.');
    let mut total = 0.0;
    for (unit, size) in [('h', 3600.0), ('m', 60.0), ('s', 1.0)] {
        if let Some((number, tail)) = rest.split_once(unit) {
            total += number.parse::<f64>().ok()? * size;
            rest = tail;
        }
    }
    (rest.is_empty() && total > 0.0).then(|| total.ceil() as u64)
}

/// glog 行首的 `E1231 21:28:03`。年份取离 `near` 最近的那一年。
fn stamp(line: &str, near: u64, zone: &TimeZone) -> Option<u64> {
    let text = line.strip_prefix(['I', 'W', 'E', 'F'])?;
    let part = |range: std::ops::Range<usize>| text.get(range)?.parse::<i8>().ok();
    let (month, day) = (part(0..2)?, part(2..4)?);
    let (hour, minute, second) = (part(5..7)?, part(8..10)?, part(11..13)?);
    let near_time = Timestamp::from_second(i64::try_from(near).ok()?).ok()?;
    let year = zone.to_datetime(near_time).year();
    [year - 1, year, year + 1]
        .into_iter()
        .filter_map(|year| {
            let local = DateTime::new(year, month, day, hour, minute, second, 0).ok()?;
            let at = zone.to_timestamp(local).ok()?.as_second();
            u64::try_from(at).ok()
        })
        .min_by_key(|at| at.abs_diff(near))
}

#[cfg(test)]
mod tests;
