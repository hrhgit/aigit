//! Hooks fired by a Windows host whose working directory is on a WSL share.
//! The share has no file locks, so the program registered inside the
//! distribution handles the event with every path spelled the Linux way.

use crate::contract::{HookEvent, Host};
use aigit_plugin_kit::platform;
use serde_json::Value;
use std::io::{ErrorKind, Write};
use std::path::Path;
use std::process::Stdio;
use std::time::SystemTime;

/// Runs in the event's directory as `sh -c SCRIPT sh <host> [event]`. A
/// directory without an aigit center stays silent, as it does natively. The
/// file it stamps is what [`last_forwarded`] reads.
const SCRIPT: &str = r#"host=$1; shift
common=$(git rev-parse --git-common-dir 2>/dev/null) && [ -d "$common/aigit" ] || exit 0
program=$(git config --local --get "aigit-agent.host.$host.path" 2>/dev/null)
if [ -z "$program" ]; then
  echo "aigit-agent: 本仓库没有登记 $host，请在 WSL 里运行 aigit setup --host $host" >&2
  exit 1
fi
{ mkdir -p "$common/aigit/agent" && echo > "$common/aigit/agent/windows-$host"; } 2>/dev/null
PATH="${program%/*}:$PATH"; export PATH
exec "$program" hook "$@""#;

/// When the Windows build of `host` last handed an event to the repository
/// whose aigit data directory is `data`.
pub fn last_forwarded(data: &Path, host: &str) -> Option<SystemTime> {
    let stamp = data.join("agent").join(format!("windows-{host}"));
    std::fs::metadata(stamp).ok()?.modified().ok()
}

/// Handle the event inside WSL and return its exit code. `None` means the
/// event is not on a share and takes the native path.
pub(crate) fn forward(
    host: &dyn Host,
    hook: Option<&str>,
    event: &HookEvent,
    raw: &[u8],
) -> Result<Option<i32>, String> {
    let keys = host.wsl_path_fields();
    let Some(share) = event
        .cwd
        .as_deref()
        .filter(|_| !keys.is_empty())
        .and_then(|cwd| platform::wsl_share(cwd.to_str()?))
    else {
        return Ok(None);
    };
    let mut payload: Value = serde_json::from_slice(raw).map_err(|e| e.to_string())?;
    translate(&mut payload, keys, &share.distro);
    let mut child = platform::wsl_command(&share)
        .ok_or("目录在 WSL 里，但 PATH 上找不到 wsl.exe")?
        .args(["/bin/sh", "-c", SCRIPT, "sh", host.name()])
        .args(hook)
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|e| format!("启动 wsl.exe 失败：{e}"))?;
    let written = child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes());
    let status = child.wait().map_err(|e| e.to_string())?;
    match written {
        // A directory without a center exits before reading its input.
        Err(e) if e.kind() != ErrorKind::BrokenPipe => Err(format!("向 WSL 转交事件失败：{e}")),
        _ => Ok(Some(status.code().unwrap_or(1))),
    }
}

/// Respell the paths under `keys` at any depth. Commands, prompts and file
/// contents are the agent's own words and stay as they are.
fn translate(value: &mut Value, keys: &[&str], distro: &str) {
    match value {
        Value::Object(map) => {
            for (key, value) in map {
                match value {
                    Value::String(text) if keys.contains(&key.as_str()) => {
                        if let Some(path) = platform::path_in_wsl(text, distro) {
                            *text = path;
                        }
                    }
                    _ => translate(value, keys, distro),
                }
            }
        }
        Value::Array(items) => items
            .iter_mut()
            .for_each(|item| translate(item, keys, distro)),
        _ => {}
    }
}
