//! 标准输出接到已关掉的管道时安静退出（退出码 141，不 panic）。

use crate::common;
use crate::common::Lab;
use std::process::Stdio;

#[test]
fn output_into_closed_pipe_exits_quietly_with_141() {
    let lab = Lab::new("closed-pipe");
    for args in [&["status"][..], &["status", "--json"]] {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let out = lab
            .command(common::AIGIT_TEST, &lab.repo())
            .args(args)
            .stdin(Stdio::null())
            .stdout(writer)
            .stderr(Stdio::piped())
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!err.contains("panicked"), "{args:?}: {err}");
        assert!(err.is_empty(), "{args:?}: {err}");
        assert_eq!(out.status.code(), Some(141), "{args:?}");
    }
}
