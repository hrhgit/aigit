mod setup;

use aigit_host_codex::Codex;

fn main() {
    aigit_plugin_kit::version::handle(env!("CARGO_BIN_NAME"), env!("CARGO_PKG_VERSION"));
    if std::env::args().nth(1).as_deref() == Some("launch-turn") {
        if let Err(error) = aigit_host_codex::run_launch_turn() {
            aigit_plugin_kit::warn!(
                code = error.code,
                "codex [{}] {}",
                error.code,
                error.message
            );
            std::process::exit(1);
        }
        return;
    }
    std::process::exit(
        aigit_host_kit::adapter::run_with_hook(
            &Codex,
            setup::run,
            Some(aigit_agent::run_bundled_hook),
        )
        .unwrap_or_else(|e| {
            aigit_plugin_kit::warn!("codex: {e}");
            1
        }),
    );
}
