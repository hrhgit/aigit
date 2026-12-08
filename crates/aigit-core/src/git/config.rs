//! Reading git configuration values and resolving author identity.
use super::{Git, Ident};
use crate::error::{Result, err};
use crate::inside::Inside;
use crate::platform;

impl Git {
    pub fn config(&self, key: &str) -> Result<Option<String>> {
        if let Some(values) = self.inside(|lib| lib.config(key)) {
            let last = values.last().map(|value| value.trim().to_string());
            return Ok(last.filter(|value| !value.is_empty()));
        }
        let out = self.exec(&["config", "--get", key], &[], None)?;
        match out.code {
            0 => Ok(Some(out.stdout.trim().to_string()).filter(|v| !v.is_empty())),
            1 => Ok(None),
            _ => err(
                "git",
                format!("git config --get {key} 失败：{}", out.stderr.trim()),
            ),
        }
    }

    /// The raw last value of `key` without trimming whitespace or line breaks,
    /// so callers that forbid line breaks see them as configured.
    pub fn config_raw(&self, key: &str) -> Result<Option<String>> {
        if let Some(values) = self.inside(|lib| lib.config(key)) {
            return Ok(values.into_iter().last());
        }
        let out = self.exec(&["config", "--get", "-z", key], &[], None)?;
        match out.code {
            0 => Ok(Some(
                out.stdout
                    .strip_suffix('\0')
                    .unwrap_or(&out.stdout)
                    .to_string(),
            )),
            1 => Ok(None),
            _ => err(
                "git",
                format!("git config --get {key} 失败：{}", out.stderr.trim()),
            ),
        }
    }

    /// Every value of a key that may be set several times, in the order git reads them.
    pub fn config_all(&self, key: &str) -> Result<Vec<String>> {
        let tidy = |values: Vec<String>| {
            let values = values.into_iter().map(|value| value.trim().to_string());
            values.filter(|value| !value.is_empty()).collect()
        };
        if let Some(values) = self.inside(|lib| lib.config(key)) {
            return Ok(tidy(values));
        }
        let out = self.exec(&["config", "--get-all", "-z", key], &[], None)?;
        match out.code {
            0 => Ok(tidy(out.stdout.split('\0').map(str::to_string).collect())),
            1 => Ok(vec![]),
            _ => err(
                "git",
                format!("git config --get-all {key} 失败：{}", out.stderr.trim()),
            ),
        }
    }

    /// The name recorded on versions: configured, or the login name. Never verified.
    pub fn ident(&self) -> Ident {
        const KEYS: [&str; 4] = ["aigit.name", "aigit.email", "user.name", "user.email"];
        let inside = |lib: &Inside| {
            let mut found = vec![];
            for key in KEYS {
                let values = lib.config(key)?;
                found.extend(values.into_iter().map(|value| (key.to_string(), value)));
            }
            Some(found)
        };
        // Every value of the four, with its key, in the order git reads them.
        let found = self.inside(inside).unwrap_or_else(|| {
            let wanted = r"^(aigit|user)\.(name|email)$";
            let out = self.exec(&["config", "--get-regexp", wanted], &[], None);
            let printed = out.map(|out| out.stdout).unwrap_or_default();
            // One "key value" per line.
            let lines = printed.lines().filter_map(|line| line.split_once(' '));
            lines.map(|(k, v)| (k.to_string(), v.to_string())).collect()
        });
        let get = |key: &str| {
            // Where a key is set more than once the last one counts.
            found
                .iter()
                .filter(|(k, v)| k.eq_ignore_ascii_case(key) && !v.trim().is_empty())
                .map(|(_, v)| v.trim().to_string())
                .next_back()
        };
        let name = get("aigit.name")
            .or_else(|| get("user.name"))
            .or_else(platform::username)
            .unwrap_or_else(|| "unknown".to_string());
        let email = get("aigit.email")
            .or_else(|| get("user.email"))
            .unwrap_or_else(|| {
                let local: String = name
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric() || "-_.".contains(*c))
                    .collect();
                format!(
                    "{}@aigit.local",
                    if local.is_empty() { "unknown" } else { &local }
                )
            });
        Ident { name, email }
    }
}
