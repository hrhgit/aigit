//! Submission times are comparable across processes. Measure elapsed intervals
//! with a monotonic clock, independently of the wall clock used for display.

use super::{Job, history};
use crate::hash::push_field;
use aigit_plugin_kit::{git, hash::sha256_hex};
use serde::{Deserialize, Serialize};
use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// Use the common repository and relative working directory so another agent
/// running the same command in a sibling checkout can use its measurements.
fn test_key(dir: &Path, source: &str, args: &[OsString]) -> String {
    let dir = git::normalize_repo_path(dir.to_owned());
    let repo = git::discover_dirs(&dir, false).ok();
    let project = repo.as_ref().map_or(dir.as_path(), |r| &r.common_dir);
    let relative = repo
        .as_ref()
        .and_then(|r| r.worktree.as_deref())
        .and_then(|root| dir.strip_prefix(root).ok())
        .unwrap_or(Path::new(""));
    let mut bytes = (args.len() as u64).to_be_bytes().to_vec();
    let fields = [
        project.as_os_str(),
        relative.as_os_str(),
        OsStr::new(source),
    ];
    for field in fields
        .into_iter()
        .chain(args.iter().map(OsString::as_os_str))
    {
        let raw = field.as_encoded_bytes();
        bytes.extend_from_slice(&(raw.len() as u64).to_be_bytes());
        bytes.extend_from_slice(raw);
    }
    // These switches change the tests selected or the amount of work even
    // when the full argument vector is identical. Never key on the session.
    if source == "exec" {
        for key in [
            "AIGIT_TEST_LONG",
            "AIGIT_NO_LIB",
            "PROPTEST_CASES",
            "NEXTEST_PROFILE",
        ] {
            if let Some(value) = std::env::var_os(key) {
                push_field(&mut bytes, key);
                push_field(&mut bytes, &value.to_string_lossy());
            }
        }
    }
    sha256_hex(&bytes)
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Timing {
    pub(super) test_key: String,
    pub(super) started_at_ms: Option<u64>,
    pub(super) wait_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    waiting_since_ms: Option<u64>,
    #[serde(skip)]
    waiting_since: Option<Instant>,
    #[serde(skip)]
    program: Option<String>,
    #[serde(skip)]
    runtime: Option<Duration>,
    #[serde(skip)]
    incomplete: bool,
}

impl Timing {
    pub(super) fn new(dir: &Path, source: &str, args: &[OsString]) -> Self {
        let program = match (source, args.first()) {
            ("exec", Some(arg)) => Path::new(arg)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned()),
            _ => None,
        };
        Self {
            test_key: test_key(dir, source, args),
            program,
            ..Self::default()
        }
    }

    pub(super) fn select<'a>(&mut self, parts: impl Iterator<Item = &'a str>) {
        let mut bytes = self.test_key.as_bytes().to_vec();
        for part in parts {
            push_field(&mut bytes, part);
        }
        self.test_key = sha256_hex(&bytes);
    }

    pub(super) fn estimate(&self, home: &Path) -> Option<u64> {
        history::estimate(home, &self.test_key).unwrap_or_else(|error| {
            aigit_plugin_kit::warn!(code = error.code, "aigit-test：读取调度用时失败：{error}");
            None
        })
    }

    pub(super) fn begin_wait(&mut self) {
        self.waiting_since_ms = Some(now_ms());
        self.waiting_since = Some(Instant::now());
    }

    pub(super) fn end_wait(&mut self) {
        if let Some(start) = self.waiting_since.take() {
            self.wait_ms += start.elapsed().as_millis() as u64;
            self.waiting_since_ms = None;
        }
    }

    /// Update a read-only snapshot, never the worker's own counters.
    pub(super) fn include_current_wait(&mut self, now: u64) {
        if let Some(since) = self.waiting_since_ms.take() {
            self.wait_ms += now.saturating_sub(since);
        }
    }

    pub(super) fn observe(&mut self, duration: Option<Duration>) {
        match duration {
            Some(elapsed) => *self.runtime.get_or_insert(Duration::ZERO) += elapsed,
            None => self.incomplete = true,
        }
    }
}

impl Job {
    pub(super) fn record(self, home: &Path) {
        let mut timing = self.timing;
        // An automatic wakeup can find no work. Avoid a write on every tick.
        if timing.started_at_ms.is_none() && self.source.starts_with('_') {
            return;
        }
        timing.end_wait();
        let run_ms = timing
            .runtime
            .filter(|_| !timing.incomplete)
            .map(|elapsed| {
                // A very quick process is still a real sample, distinct from a cache hit.
                elapsed.as_millis().max(1) as u64
            });
        let sample = history::Sample {
            test_key: timing.test_key,
            source: self.source,
            program: timing.program,
            agent: self.agent,
            submitted_at_ms: self.submitted_at_ms,
            started_at_ms: timing.started_at_ms,
            finished_at_ms: now_ms(),
            wait_ms: timing.wait_ms,
            run_ms,
            estimated_ms: self.estimated_ms,
        };
        if let Err(error) = history::record(home, &sample) {
            aigit_plugin_kit::warn!(code = error.code, "aigit-test：保存调度用时失败：{error}");
        }
    }
}
