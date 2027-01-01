//! Classify command-scope Git settings identically in the CLI and plugins.
//! Never change the environment inherited by real Git commands.
use std::env;

/// Whether temporary configuration leaves local repository settings alone.
/// Other environment variables, including AIGIT_NO_LIB, are independent.
pub fn local_config_unchanged() -> bool {
    transport_settings().is_some()
}

/// Check the environment before opening a local repository in process. Return
/// command-scope transport entries in Git's order, or ask Git on any ambiguity.
#[cfg(feature = "read")]
pub(crate) fn for_library() -> Option<Vec<(String, String)>> {
    if [
        "AIGIT_NO_LIB",
        "GIT_NAMESPACE",
        "GIT_SHALLOW_FILE",
        "GIT_GRAFT_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_REPLACE_REF_BASE",
    ]
    .iter()
    .any(|name| env::var_os(name).is_some())
    {
        return None;
    }
    transport_settings()
}

fn transport_settings() -> Option<Vec<(String, String)>> {
    if env::var_os("GIT_CONFIG").is_some() || env::var_os("GIT_CONFIG_PARAMETERS").is_some() {
        return None;
    }
    let count = match env::var("GIT_CONFIG_COUNT") {
        Err(env::VarError::NotPresent) => return Some(Vec::new()),
        Ok(count) if count.is_empty() => return Some(Vec::new()),
        count => count.ok()?.parse::<i32>().ok()?,
    };
    if count < 0 {
        return None;
    }
    let mut entries = Vec::new();
    for index in 0..count {
        let mut key = env::var(format!("GIT_CONFIG_KEY_{index}")).ok()?;
        let (section, rest) = key.split_once('.')?;
        if !section.eq_ignore_ascii_case("credential") && !section.eq_ignore_ascii_case("http") {
            return None;
        }
        // Git folds section and variable names but preserves URL case, dots
        // and punctuation in subsections. A command-line value may be empty.
        let name = rest.rsplit('.').next()?;
        if key.contains(['\r', '\n'])
            || !name.as_bytes().first()?.is_ascii_alphabetic()
            || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return None;
        }
        let section_len = section.len();
        let name_start = key.len() - name.len();
        key[..section_len].make_ascii_lowercase();
        key[name_start..].make_ascii_lowercase();
        let value = env::var(format!("GIT_CONFIG_VALUE_{index}")).ok()?;
        entries.push((key, value));
    }
    Some(entries)
}
