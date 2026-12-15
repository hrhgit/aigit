mod setup;

use aigit_host_codex::Codex;

fn main() {
    aigit_plugin_kit::version::handle(env!("CARGO_BIN_NAME"), env!("CARGO_PKG_VERSION"));
    std::process::exit(
        aigit_host_kit::adapter::run_with_hook(
            &Codex,
            setup::run,
            Some(aigit_agent::run_bundled_hook),
        )
        .unwrap_or_else(|e| {
            eprintln!("codex: {e}");
            1
        }),
    );
}
