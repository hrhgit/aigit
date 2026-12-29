//! Read the limits of the route Codex would use in this working directory.
mod direct;
mod magpie;
mod routes;
#[cfg(test)]
mod tests;

use aigit_host_kit::quota::{Quota, QuotaState, QuotaWindow};
use aigit_plugin_kit::platform;
use serde_json::Value;
use std::{fs, io, path::Path};
use toml_edit::{DocumentMut, Item};

pub(super) fn read(model: Option<&str>) -> Quota {
    let now = aigit_plugin_kit::now() as u64;
    let Some(home) = super::history::resolve_home().ok() else {
        return unknown("none", "config", now);
    };
    let Some(config) = config(&home) else {
        return unknown("none", "config", now);
    };
    let gateway = platform::home_dir().map(|p| p.join(".config/magpie"));
    let addr = gateway
        .as_ref()
        .and_then(|dir| json_file(&dir.join("gateway.json")));
    let env_url = std::env::var("OPENAI_BASE_URL").ok();
    let Some(route) = route(
        &config,
        env_url.as_deref(),
        addr.as_ref().and_then(|v| v["addr"].as_str()),
    ) else {
        return unknown("none", "route_unknown", now);
    };
    let model = model.or_else(|| setting(&config, "model")?.as_str());
    match route {
        Route::Direct => {
            direct::query(model).unwrap_or_else(|| unknown("direct", "unreadable", now))
        }
        Route::Magpie { addr, provider } => {
            let Some((dir, model)) = gateway.as_deref().zip(model) else {
                return unknown("magpie", "route_unknown", now);
            };
            magpie::query(&home, dir, addr, provider, model, now)
                .unwrap_or_else(|| unknown("magpie", "unreadable", now))
        }
    }
}

fn json_file(path: &Path) -> Option<Value> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

fn config(home: &Path) -> Option<DocumentMut> {
    let mut config = match fs::read_to_string(home.join("config.toml")) {
        Ok(text) => text.parse::<DocumentMut>().ok()?,
        Err(err) if err.kind() == io::ErrorKind::NotFound => DocumentMut::new(),
        Err(_) => return None,
    };
    let cwd = std::env::current_dir().ok()?;
    let mut dirs = Vec::new();
    for dir in cwd.ancestors() {
        dirs.push(dir);
        if dir.join(".git").exists() {
            break;
        }
    }
    for dir in dirs.into_iter().rev() {
        let file = dir.join(".codex/config.toml");
        if !file.exists() || file == home.join("config.toml") {
            continue;
        }
        let layer = fs::read_to_string(file).ok()?.parse::<DocumentMut>().ok()?;
        for (key, value) in layer.iter() {
            config[key] = value.clone();
        }
    }
    Some(config)
}

fn setting<'a>(config: &'a DocumentMut, key: &str) -> Option<&'a Item> {
    let profile = config.get("profile").and_then(Item::as_str);
    profile
        .and_then(|name| config.get("profiles")?.get(name)?.get(key))
        .or_else(|| config.get(key))
}

enum Route<'a> {
    Direct,
    Magpie {
        addr: &'a str,
        provider: Option<&'a Item>,
    },
}

fn route<'a>(
    config: &'a DocumentMut,
    env_url: Option<&str>,
    addr: Option<&'a str>,
) -> Option<Route<'a>> {
    if let Some(profile) = config.get("profile") {
        config.get("profiles")?.get(profile.as_str()?)?;
    }
    let name = match setting(config, "model_provider") {
        Some(item) => item.as_str()?,
        None => "openai",
    };
    let provider = config
        .get("model_providers")
        .and_then(|providers| providers.get(name));
    let url = if name == "openai" && provider.is_none() {
        setting(config, "openai_base_url")
            .and_then(Item::as_str)
            .or(env_url)
    } else {
        Some(provider?.get("base_url")?.as_str()?)
    };
    if name == "openai"
        && url.is_none_or(|s| s.trim_end_matches('/') == "https://api.openai.com/v1")
    {
        return Some(Route::Direct);
    }
    let addr = addr?;
    if !addr
        .parse::<std::net::SocketAddr>()
        .ok()?
        .ip()
        .is_loopback()
    {
        return None;
    }
    let base = url?.strip_prefix("http://")?.split('/').next()?;
    (base == addr).then_some(Route::Magpie { addr, provider })
}

fn unknown(source: &str, reason: &str, read_at: u64) -> Quota {
    Quota {
        source: source.into(),
        reason: reason.into(),
        read_at,
        state: QuotaState::Unknown,
        complete: false,
        windows: vec![],
        reset_at: None,
    }
}

/// Windows within an account are simultaneous constraints. An expired cached
/// reading cannot tell us what happened after the reset.
fn subscription(
    source: &str,
    read_at: u64,
    now: u64,
    windows: Vec<QuotaWindow>,
    credits: bool,
) -> Quota {
    let mut quota = unknown(source, "partial", read_at);
    quota.windows = windows;
    if quota.windows.is_empty()
        || quota
            .windows
            .iter()
            .any(|w| w.remaining_percent.is_none() || w.reset_at.is_some_and(|at| at <= now))
    {
        return quota;
    }
    let blocked: Vec<_> = quota
        .windows
        .iter()
        .filter(|w| w.remaining_percent == Some(0.0))
        .collect();
    quota.complete = true;
    if blocked.is_empty() || credits {
        quota.state = QuotaState::Available;
        quota.reason = "ok".into();
    } else {
        quota.state = QuotaState::Exhausted;
        quota.reason = "window_limit".into();
        if blocked.iter().all(|w| w.reset_at.is_some()) {
            quota.reset_at = blocked.iter().filter_map(|w| w.reset_at).max();
        }
    }
    quota
}

fn percent(value: &Value) -> Option<f64> {
    value.as_f64().filter(|p| (0.0..=100.0).contains(p))
}

fn remaining(used: &Value) -> Option<f64> {
    used.as_f64()
        .filter(|p| *p >= 0.0)
        .map(|p| (100.0 - p).max(0.0))
}
