//! `--help`: every command of `aigit-agent` prints its usage and does
//! nothing else when asked for help (`--help` or `-h` where an option may
//! stand, or `help` as the command).

/// The usage of `command`, or of the whole program for `None` or a command
/// it does not have.
pub fn text(command: Option<&str>) -> String {
    let line = match command {
        Some("hook") => {
            "aigit-agent hook <宿主> [<hook 名>]：宿主的 hook 调用，标准输入是宿主给的 JSON"
        }
        Some("hosts") => "aigit-agent hosts：列出认得的宿主",
        Some("tell") => crate::core::TELL_USAGE,
        Some("status") => {
            "用法：aigit agent status [--json] [--path <路径>]...：每个目录没送的话、警报、读过和改过的路径；--path 只列读过或改过这些路径的目录"
        }
        Some("wake-token") => "用法：aigit agent wake-token [--json]：打印叫醒用的令牌，没有就新建",
        Some("install") => {
            "用法：aigit agent install [--json]：登记到 aigit.onEvent 和 aigit.status"
        }
        Some("uninstall") => {
            "用法：aigit agent uninstall [--json]：从 aigit.onEvent 和 aigit.status 撤掉登记"
        }
        Some("on-event") => "aigit-agent on-event：由 aigit 调用，标准输入一行一个事件",
        _ => {
            "usage: aigit-agent hook <host> [<hook>] | hosts | tell | status | wake-token | install | uninstall | on-event"
        }
    };
    line.to_string()
}

/// Whether `args` (the command and what follows it) ask for help rather
/// than for the command to run. A `--help` given as the value of an option
/// (`tell --text --help`) is a value, not a request for help.
pub fn asked(args: &[String]) -> bool {
    let Some(first) = args.first() else {
        return false;
    };
    if matches!(first.as_str(), "--help" | "-h" | "help") {
        return true;
    }
    let mut rest = args[1..].iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--help" | "-h" => return true,
            "--key" | "--text" | "--path" | "--paths-from" | "--version" | "--main" => {
                rest.next();
            }
            _ => {}
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::asked;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn help_where_an_option_stands() {
        assert!(asked(&args(&["install", "--help"])));
        assert!(asked(&args(&["status", "--json", "-h"])));
        assert!(asked(&args(&["--help"])));
        assert!(asked(&args(&["help"])));
        assert!(!asked(&[]));
        assert!(!asked(&args(&["install"])));
        assert!(!asked(&args(&["tell", "--key", "k", "--text", "--help"])));
        assert!(!asked(&args(&["status", "--path", "-h"])));
    }
}
