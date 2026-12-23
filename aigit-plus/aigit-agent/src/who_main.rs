//! Standalone entry point so the command is available as `aigit who`.

use aigit_agent::core;
use std::process::ExitCode;

fn main() -> ExitCode {
    aigit_plugin_kit::version::handle(env!("CARGO_BIN_NAME"), env!("CARGO_PKG_VERSION"));
    let mut args = vec!["who".to_string()];
    args.extend(std::env::args().skip(1));
    if args
        .iter()
        .any(|arg| matches!(arg.as_str(), "-h" | "--help"))
    {
        println!("{}", aigit_agent::core::WHO_USAGE);
        return ExitCode::SUCCESS;
    }
    let json = args.iter().any(|arg| arg == "--json");
    match core::command_with_json(&args, json) {
        Some(0) => ExitCode::SUCCESS,
        Some(_) => ExitCode::FAILURE,
        None => ExitCode::from(2),
    }
}
