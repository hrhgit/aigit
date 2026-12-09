//! 往标准输出写给人或程序看的东西。读的一头先关掉了（`aigit agent status |
//! head`），照 git 的做法安静退出：不报错、不 panic，退出码是 141（git 被
//! SIGPIPE 杀掉时 shell 看到的数）。`println!` 这时会 panic。

use std::fmt::Display;
use std::io::{ErrorKind, Write};

/// 读的一头关掉时的退出码，和 git 一样。
pub const BROKEN_PIPE: i32 = 141;

/// 写一行到标准输出。读的一头关掉了就安静退出；别的写错误写到标准错误。
pub fn line(text: impl Display) {
    line_or(text, || {});
}

/// 同 [`line`]，但遇到 `BrokenPipe` 时先调用 `on_broken_pipe`（例如卸载挂载点）再以 141 退出。
pub fn line_or(text: impl Display, on_broken_pipe: impl FnOnce()) {
    let mut out = std::io::stdout().lock();
    let wrote = writeln!(out, "{text}").and_then(|()| out.flush());
    match wrote {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::BrokenPipe => {
            drop(out);
            on_broken_pipe();
            std::process::exit(BROKEN_PIPE);
        }
        Err(e) => eprintln!("写标准输出出错：{e}"),
    }
}
