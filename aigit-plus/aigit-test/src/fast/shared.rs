//! The same Cargo check can be reused by independently initialized centers.
//! Each center keeps its own observation and an ordinary local copy of the log.

use super::Observation;
use crate::bisect::EvalCtx;
use crate::config::TestUnit;
use crate::hash::{push_field, sha256_hex};
use crate::{Result, platform, schedule};
use aigit_plugin_kit::fsutil::{self, FileLock};
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

const RETAIN: Duration = Duration::from_secs(30 * 24 * 60 * 60);

pub(super) struct CheckRun {
    bucket: PathBuf,
    key: String,
    state: PathBuf,
    definition: String,
}

impl CheckRun {
    pub(super) fn for_unit(
        ctx: &EvalCtx<'_>,
        unit: &TestUnit,
        commit: &str,
    ) -> Result<Option<Self>> {
        let Some(environment) = &ctx.fast_environment else {
            return Ok(None);
        };
        if !ctx.config.share_fast || ctx.fresh || ctx.clean {
            return Ok(None);
        }
        let Some(home) = schedule::home() else {
            return Ok(None);
        };
        let Some(cargo) = external_cargo_config(ctx, unit)? else {
            return Ok(None);
        };
        let mut bytes = Vec::new();
        for field in [
            "local-cargo-check-v1",
            env!("CARGO_PKG_VERSION"),
            commit,
            &unit.key,
            &unit.cmd,
            environment,
            &cargo,
            &ctx.config.timeout_secs.to_string(),
        ] {
            push_field(&mut bytes, field);
        }
        let key = sha256_hex(&bytes);
        Ok(Some(Self {
            bucket: home.join("fast/v1").join(&key[..2]),
            key,
            state: ctx.repo.state_dir.clone(),
            definition: ctx.config.fingerprint.clone(),
        }))
    }

    pub(super) fn observe(
        self,
        run: impl FnOnce() -> Result<Observation>,
    ) -> Result<(Observation, bool)> {
        let _lock = self.lock()?;
        let path = self.bucket.join(&self.key);
        if let Some(mut observation) = self.read(&path)? {
            observation.definition = self.definition;
            return Ok((observation, true));
        }
        let observation = run()?;
        // A complete compiler diagnostic is reusable. A bare failure can be a
        // filesystem or dependency error specific to this checkout.
        if !observation.not_run
            && !observation.timed_out
            && (observation.check.passed || !observation.check.diagnostics.is_empty())
        {
            self.write(&path, &observation)?;
        }
        Ok((observation, false))
    }

    fn lock(&self) -> Result<FileLock> {
        let path = self.bucket.join(format!("{}.lock", self.key));
        let interrupts = platform::Interrupts::install()?;
        let wait = || {
            loop {
                if let Some(signal) = interrupts.received() {
                    return Err(schedule::interrupted(signal));
                }
                if let Some(lock) = fsutil::try_lock_exclusive(&path)? {
                    return Ok(lock);
                }
                schedule::wait_for_change();
            }
        };
        if let Some(lock) = fsutil::try_lock_exclusive(&path)? {
            return Ok(lock);
        }
        schedule::waiting_for_check(true)?;
        let lock = wait();
        schedule::waiting_for_check(false)?;
        lock
    }

    fn read(&self, path: &Path) -> Result<Option<Observation>> {
        let summary = path.join("observation.json");
        let file = match File::open(&summary) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let observation: Observation = serde_json::from_reader(file)?;
        if let Some(attempt) = &observation.attempt {
            let dest = self.state.join("attempts").join(&attempt.id);
            if !dest.try_exists()? {
                copy_attempt(&path.join("output.log"), &dest, attempt)?;
            }
        }
        Ok(Some(observation))
    }

    fn write(&self, path: &Path, observation: &Observation) -> Result<()> {
        let staged = self.bucket.join(format!(".{}.new", self.key));
        if staged.try_exists()? {
            fs::remove_dir_all(&staged)?;
        }
        fs::create_dir(&staged)?;
        if let Some(attempt) = &observation.attempt {
            let log = self
                .state
                .join("attempts")
                .join(&attempt.id)
                .join("output.log");
            save_log(&log, &staged.join("output.log"))?;
        }
        fsutil::write_private_atomic(
            &staged.join("observation.json"),
            &serde_json::to_vec(observation)?,
            false,
            false,
        )?;
        fsutil::rename_with_retry(&staged, path)?;
        self.prune();
        Ok(())
    }

    fn prune(&self) {
        // A reader holds the same key lock while importing a log. Keep that
        // lock file in place even when dropping the cached output.
        let Ok(entries) = fs::read_dir(&self.bucket) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let key = name.to_string_lossy();
            if key.len() != 64 || key == self.key || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
                continue;
            }
            let old = || {
                fs::symlink_metadata(entry.path()).is_ok_and(|meta| {
                    meta.is_dir()
                        && meta
                            .modified()
                            .ok()
                            .and_then(|time| time.elapsed().ok())
                            .is_some_and(|age| age > RETAIN)
                })
            };
            if old()
                && let Ok(Some(_lock)) =
                    fsutil::try_lock_exclusive(&self.bucket.join(format!("{key}.lock")))
                && old()
            {
                let _ = fs::remove_dir_all(entry.path());
            }
        }
    }
}

fn copy_attempt(log: &Path, path: &Path, attempt: &crate::records::Attempt) -> Result<()> {
    let parent = path.parent().expect("attempt is inside its log directory");
    fs::create_dir_all(parent)?;
    let staged = tempfile::Builder::new()
        .prefix(".shared-")
        .tempdir_in(parent)?;
    save_log(log, &staged.path().join("output.log"))?;
    fsutil::write_private_atomic(
        &staged.path().join("record.json"),
        &serde_json::to_vec(attempt)?,
        false,
        false,
    )?;
    fsutil::rename_with_retry(staged.path(), path)?;
    Ok(())
}

fn save_log(source: &Path, dest: &Path) -> io::Result<()> {
    match fs::hard_link(source, dest) {
        Ok(()) => Ok(()),
        Err(_) => fs::copy(source, dest).map(|_| ()),
    }
}

pub(super) fn plain_cargo_check(command: &str) -> bool {
    let mut words = command.split_ascii_whitespace();
    let Some("cargo") = words.next() else {
        return false;
    };
    let operation = match words.next() {
        Some(toolchain) if toolchain.starts_with('+') => words.next(),
        operation => operation,
    };
    operation == Some("check")
        && command
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b" ._-=+:/,@\t".contains(&c))
        && !words.any(|word| {
            ["--config", "--manifest-path", "--target-dir", "-C"]
                .iter()
                .any(|flag| word == *flag || word.starts_with(&format!("{flag}=")))
        })
}

pub(crate) fn external_cargo_config(ctx: &EvalCtx<'_>, unit: &TestUnit) -> Result<Option<String>> {
    if let Some(cargo) = ctx.cargo_env {
        return Ok(cargo.external.clone());
    }
    if !plain_cargo_check(&unit.cmd) {
        return Ok(None);
    }
    let var = |name: &str| {
        ctx.config
            .env
            .iter()
            .rev()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.into())
            .or_else(|| std::env::var_os(name))
    };
    let dir = &ctx.config.dir;
    let home = var("CARGO_HOME").map_or_else(
        || aigit_plugin_kit::platform::home_dir().map(|h| h.join(".cargo")),
        |home| Some(dir.join(home)),
    );
    cargo_config(dir, home)
}

pub(super) fn cargo_config(dir: &Path, home: Option<PathBuf>) -> Result<Option<String>> {
    let Some(home) = home else { return Ok(None) };
    let mut bytes = Vec::new();
    // The commit identifies its own .cargo files. Check external configs in
    // search order and keep their paths, since Cargo resolves relative values
    // from the containing directory.
    for root in dir
        .ancestors()
        .skip(1)
        .map(|p| p.join(".cargo"))
        .chain([home])
    {
        for name in ["config", "config.toml"] {
            let file = root.join(name);
            match fs::read(&file) {
                Ok(contents) => {
                    push_field(&mut bytes, &file.to_string_lossy());
                    push_field(&mut bytes, &sha256_hex(&contents));
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
    }
    Ok(Some(sha256_hex(&bytes)))
}
