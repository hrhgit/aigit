mod setup;

use aigit_host_dsh::Dsh;

fn main() {
    aigit_plugin_kit::version::handle(env!("CARGO_BIN_NAME"), env!("CARGO_PKG_VERSION"));
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() == Some(aigit_host_dsh::launch::RUN_COMMAND) {
        let result = args
            .next()
            .ok_or_else(|| "缺少 DSH 启动参数".to_owned())
            .and_then(|payload| aigit_host_dsh::launch::run(&payload));
        std::process::exit(result.unwrap_or_else(|error| {
            aigit_plugin_kit::warn!("dsh: {error}");
            1
        }));
    }
    std::process::exit(
        aigit_host_kit::adapter::run_with_hook(
            &Dsh,
            setup::run,
            Some(aigit_agent::run_bundled_hook),
        )
        .unwrap_or_else(|error| {
            aigit_plugin_kit::warn!("dsh: {error}");
            1
        }),
    );
}
