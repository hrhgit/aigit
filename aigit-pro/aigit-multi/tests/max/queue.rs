//! Stand-in for the native Codex CLI. Record every argument of every invocation.
use std::io::Write;

fn main() {
    let home = std::path::PathBuf::from(std::env::var_os("CODEX_HOME").unwrap());
    let mut log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(home.join("queue.log"))
        .unwrap();
    for arg in std::env::args().skip(1) {
        writeln!(log, "{arg}").unwrap();
    }
}
