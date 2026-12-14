mod setup;

use aigit_host_dsh::Dsh;

fn main() {
    aigit_plugin_kit::version::handle(env!("CARGO_BIN_NAME"), env!("CARGO_PKG_VERSION"));
    std::process::exit(
        aigit_host_kit::adapter::run(&Dsh, setup::run).unwrap_or_else(|error| {
            eprintln!("dsh: {error}");
            1
        }),
    );
}
