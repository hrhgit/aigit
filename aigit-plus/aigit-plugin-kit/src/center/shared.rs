//! 同一插件进程里，每个目录、程序和身份共用一条请求流。
use super::{Refused, Stream};
use crate::{Error, Result, aigit};
use serde_json::Value;
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

#[derive(Clone, Eq, Hash, PartialEq)]
struct Key {
    dir: PathBuf,
    exe: OsString,
    agent: Option<OsString>,
}

type Slot = Arc<Mutex<Option<Stream>>>;
static STREAMS: LazyLock<Mutex<HashMap<Key, Slot>>> = LazyLock::new(|| {
    crate::platform::at_exit(close_streams);
    Mutex::new(HashMap::new())
});

extern "C" fn close_streams() {
    // process::exit 也会走到这里。先一起关输入，再等子进程处理完最后一句。
    let mut children = Vec::new();
    if let Ok(mut streams) = STREAMS.try_lock() {
        for (_, slot) in streams.drain() {
            if let Ok(mut guard) = slot.try_lock()
                && let Some(mut stream) = guard.take()
            {
                stream.end_input();
                children.push(stream);
            }
        }
    }
    for mut stream in children {
        stream.wait();
    }
}

pub(super) fn answer_with(
    cwd: &Path,
    agent: Option<&str>,
    req: &Value,
) -> Result<std::result::Result<Value, Refused>> {
    let key = Key {
        dir: std::path::absolute(cwd).map_err(|e| Error::new("aigit", e.to_string()))?,
        exe: aigit::exe(),
        agent: agent
            .map(OsString::from)
            .or_else(|| std::env::var_os("AIGIT_AGENT")),
    };
    // 锁表只为取到这一条流。写入到读回之间只锁这一条，免得并发调用拿错回答。
    let mut streams = STREAMS.lock().unwrap_or_else(|e| e.into_inner());
    let slot = Arc::clone(streams.entry(key.clone()).or_default());
    drop(streams);
    let mut stream = slot.lock().unwrap_or_else(|e| e.into_inner());
    Stream::answer_retry(
        &mut stream,
        req,
        || {
            let mut cmd = aigit::command_with(&key.dir, Some(&key.exe));
            cmd.args(["request", "--stream"]);
            if let Some(agent) = &key.agent {
                cmd.env("AIGIT_AGENT", agent);
            } else {
                cmd.env_remove("AIGIT_AGENT");
            }
            Stream::open_command(cmd)
        },
        super::stream::Retry::ReadOnly,
    )
}
