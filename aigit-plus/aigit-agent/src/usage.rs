//! `--help`: every command of `aigit-agent` prints its usage and does
//! nothing else when asked for help (`--help` or `-h` where an option may
//! stand, or `help` as the command).

use aigit_plugin_kit::aigit::format_point_keys;

fn program_help() -> String {
    let keys = format!(
        "{}、aigit.daemon.agent",
        format_point_keys(crate::core::REGISTER_POINTS)
    );
    format!(
        "\
接各家 agent 宿主：按时机记版本、送话、落地与叫醒

用法：aigit-agent [选项] <子命令>

子命令：
  install     登记到 {keys}
  uninstall   从 {keys} 撤掉登记
  status      查看各目录没送的话、警报、读过和改过的路径
  settings    列出可以设置的项（供 aigit settings 调用）
  steer       停下指定会话正在做的一步，带着消息在原会话继续
  queue       给指定会话排一条下一轮处理的消息
  note        给工作目录里的 agent 挂话、确认前提或撤回（也可用 tell）
  context     读写同一中心各 agent 共用的上下文
  wake-token  打印叫醒口令（默认缺少时新建，--if-exists 只读）
  whoami      查看本机与当前会话身份
  sessions    查看本机或各机器上的会话
  turns       查看本机请求记录
  recent      看一个或多个会话最近说了什么、调了什么工具
  quota       查宿主对指定模型的可用额度
  stop-reason 查指定会话这一轮停下的原因
  models      列出宿主能用的模型和思考强度
  start       指定宿主启动新会话或续开已有会话
  who         查看文件记录到的修改者
  hosts       列出随包宿主或输出工具匹配表
  host        独立宿主适配器的安装和事件入口
  hook        旧入口已停用，请使用宿主包提供的 hook 命令
  on-event    由 aigit 调用：标准输入一行一个事件
  help        显示帮助信息或指定子命令的用法

选项：
      --json     输出 JSON
  -h, --help     显示帮助信息
  -V, --version  显示版本号（可加 --json）"
    )
}

/// The subcommand whose help is being asked, or `None` for the whole program.
pub fn help_target(args: &[String]) -> Option<&str> {
    let first = args.first()?.as_str();
    if first == "help" {
        args.get(1).map(String::as_str)
    } else {
        Some(first)
    }
}

/// The usage of `command`, or of the whole program for `None` or a command
/// it does not have.
pub fn text(command: Option<&str>) -> String {
    match command {
        Some("hook") => {
            "aigit-agent hook 已迁入各宿主适配器，请使用宿主包提供的 hook 入口".into()
        }
        Some("host") => {
            "aigit-agent host setup、aigit-agent host queue、aigit-agent host steer 或 aigit-agent host hook <宿主名> <登记的绝对路径>，标准输入和输出使用 v1 JSON".into()
        }
        Some("hosts") => {
            "aigit-agent hosts [--emit-matchers] [--json]：列出随包宿主或输出其工具匹配表"
                .into()
        }
        Some("steer") => "用法：aigit agent steer <宿主名> <会话号> --text <正文> [--turn <预期回合号>] [--json]\n先停下当前回合，再用这条消息在原会话开始新回合。--turn 指定要停下的宿主回合号。无法停下时报告原因。要等对方做完请用 queue。".into(),
        Some("queue") => "用法：aigit agent queue <宿主名> <会话号> --text <正文> [--json]\n给指定会话排一条下一轮处理的消息。".into(),
        Some("note") => crate::core::TELL_USAGE.replace("agent tell", "agent note"),
        Some("tell") => crate::core::TELL_USAGE.into(),
        Some("context") => crate::core::CONTEXT_USAGE.into(),
        Some("status") => {
            "用法：aigit agent status [--json] [--live | --summary | --path <路径>...]\n\
             查看会话状态、没送的话、警报和读写路径。--live 只查各目录当前会话和忙闲。--summary 只查状态摘要。--path 只列读过或改过这些路径的目录。"
                .into()
        }
        Some("wake-token") => {
            "用法：aigit agent wake-token [--if-exists] [--json]：默认缺少时新建口令；--if-exists 只读，缺少时 token 为 null".into()
        }
        Some("whoami") => "用法：aigit agent whoami [--json]".into(),
        Some("sessions") => "用法：aigit agent sessions [--all-machines | --on <机器>] [--json]，默认读本机，也可以按机器名、短号或机器号查看已同步的会话".into(),
        Some("turns") => crate::core::TURNS_USAGE.into(),
        Some("recent") => crate::core::RECENT_USAGE.into(),
        Some("quota") => crate::core::QUOTA_USAGE.into(),
        Some("stop-reason") => crate::core::STOP_REASON_USAGE.into(),
        Some("models") => crate::core::MODELS_USAGE.into(),
        Some("start") => crate::core::START_USAGE.into(),
        Some("who") => crate::core::WHO_USAGE.into(),
        Some("install") => format!(
            "用法：aigit agent install [--repair] [--json]：登记到 {}、aigit.daemon.agent。--repair 将本仓库格式不兼容的目录状态移到 agent/incompatible，下次使用时重新记录",
            format_point_keys(crate::core::REGISTER_POINTS)
        ),
        Some("uninstall") => format!(
            "用法：aigit agent uninstall [--json]：从 {}、aigit.daemon.agent 撤掉登记",
            format_point_keys(crate::core::REGISTER_POINTS)
        ),
        Some("on-event") => "aigit-agent on-event：由 aigit 调用，标准输入一行一个事件".into(),
        _ => program_help(),
    }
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
            "--key" | "--text" | "--turn" | "--expect" | "--path" | "--paths-from"
            | "--version" | "--main" | "--resume" | "--model" | "--effort" | "--prompt" => {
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
