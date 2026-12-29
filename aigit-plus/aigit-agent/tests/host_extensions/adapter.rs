//! Standalone fake host. Every invocation records its actual input and consumes
//! one scripted reply next to the executable. No dependency on the agent.

use std::env;
use std::fs;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

fn main() {
    let mut args = env::args_os();
    let program = PathBuf::from(args.next().unwrap());
    let arg = args.next().unwrap();
    if arg == "native" {
        assert!(env::var_os("AIGIT_AGENT").is_none());
        assert!(env::var_os("OUTER_SESSION_ID").is_none());
        let argv: Vec<_> = args.map(|arg| arg.into_string().unwrap()).collect();
        fs::write("native.argv", argv.join("\0")).unwrap();
        let mut input = Vec::new();
        io::stdin().read_to_end(&mut input).unwrap();
        fs::write("native.stdin", input).unwrap();
        return;
    }
    assert!(args.next().is_none());
    if arg == "current-session" {
        // Asked of every registered host, so it stays out of the scripted exchange.
        let name = program.file_stem().unwrap().to_str().unwrap();
        let id = name.strip_prefix("aigit-agent-").unwrap();
        println!(
            r#"{{"version":1,"id":"{id}","current_session":null,"session_env":["OUTER_SESSION_ID"]}}"#
        );
        return;
    }
    if arg == "sleep" {
        std::thread::sleep(Duration::from_secs(30));
        return;
    }
    assert!(
        arg == "setup"
            || arg == "wake"
            || arg == "metadata"
            || arg == "launch"
            || arg == "models"
            || arg == "quota"
            || arg == "stop-reason"
            || arg == "recent"
            || arg == "recent-batch"
            || arg == "steer"
    );
    let n = (0..)
        .find(|n| !program.with_extension(format!("{n}.in")).exists())
        .unwrap();
    let file = |suffix: &str| program.with_extension(format!("{n}.{suffix}"));
    if arg == "quota" || arg == "stop-reason" || arg == "recent-batch" {
        fs::write(file("op"), arg.to_str().unwrap()).unwrap();
    }
    let mode = fs::read_to_string(file("mode")).unwrap_or_default();
    if mode == "early" {
        eprintln!("cannot read settings");
        std::process::exit(24);
    }
    if mode == "hold-stdin" {
        let child = Command::new(&program)
            .arg("sleep")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        fs::write(file("pid"), child.id().to_string()).unwrap();
        return;
    }
    if mode == "pipes" {
        io::stdout().write_all(&vec![b' '; 1024 * 1024]).unwrap();
        io::stderr().write_all(&vec![b'x'; 1024 * 1024]).unwrap();
    }
    let mut input = Vec::new();
    io::stdin().read_to_end(&mut input).unwrap();
    fs::write(file("in"), input).unwrap();
    match mode.as_str() {
        "recurse" => {
            let mut child = Command::new(env::var_os("TEST_AGENT").unwrap())
                .args(["host", "setup"])
                .stdin(Stdio::piped())
                .spawn()
                .unwrap();
            let mut pipe = child.stdin.take().unwrap();
            let _ = pipe.write_all(&fs::read(file("out")).unwrap());
            drop(pipe);
            std::process::exit(child.wait().unwrap().code().unwrap());
        }
        "stall" => {
            fs::write(file("pid"), std::process::id().to_string()).unwrap();
            std::thread::sleep(Duration::from_secs(30));
        }
        "slow" => std::thread::sleep(Duration::from_secs(6)),
        "pause" => {
            fs::write(file("ready"), b"").unwrap();
            while !file("go").exists() {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        "wait-for-peer" => {
            let peer = program.with_file_name("aigit-agent-good.0.in");
            while !peer.is_file() {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        _ => {}
    }
    io::stdout()
        .write_all(&fs::read(file("out")).unwrap())
        .unwrap();
    io::stdout().flush().unwrap();
    if mode == "error" {
        std::process::exit(23);
    }
}
