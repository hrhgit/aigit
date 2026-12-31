//! Private, short-lived Codex app-server queries over stdio.
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};

pub(super) fn initialize(input: &mut impl Write, output: &mut impl BufRead) -> Option<()> {
    let init = json!({"clientInfo":{"name":"aigit-agent","version":env!("CARGO_PKG_VERSION")}});
    rpc(input, output, 1, "initialize", init)?;
    writeln!(input, "{}", json!({"method":"initialized"})).ok()
}

pub(super) fn rpc(
    input: &mut impl Write,
    output: &mut impl BufRead,
    id: u64,
    method: &str,
    params: Value,
) -> Option<Value> {
    writeln!(
        input,
        "{}",
        json!({"id":id,"method":method,"params":params})
    )
    .ok()?;
    input.flush().ok()?;
    for line in output.lines() {
        let mut msg: Value = serde_json::from_str(&line.ok()?).ok()?;
        if msg["id"] == id && msg.get("method").is_none() {
            return msg.get_mut("result").map(Value::take);
        }
    }
    None
}

/// Use a private home: even a read-only request can start Codex's state writers.
pub fn listed_hooks(cli: &Path, home: &Path) -> Result<Value, String> {
    let mut server = Command::new(cli)
        .arg("app-server")
        .current_dir(home)
        .env("CODEX_HOME", home)
        .env("HOME", home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("启动 codex app-server 失败：{e}"))?;
    let mut input = server.stdin.take().expect("piped stdin");
    let mut output = BufReader::new(server.stdout.take().expect("piped stdout"));
    let reply = initialize(&mut input, &mut output).and_then(|()| {
        rpc(
            &mut input,
            &mut output,
            2,
            "hooks/list",
            json!({"cwds":[home]}),
        )
    });
    let _ = server.kill();
    let _ = server.wait();
    reply.ok_or_else(|| "Codex 未返回 hooks/list，无法确认信任状态，请核对 Codex CLI 版本".into())
}
