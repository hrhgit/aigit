fn main() {
    println!(
        "cargo:rustc-env=AIGIT_PLUGIN_TARGET={}",
        std::env::var("TARGET").expect("Cargo supplies TARGET")
    );
}
