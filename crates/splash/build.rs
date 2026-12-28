//! Sets `GREETLOCK_VERSION`: the package version plus `GREETLOCK_VERSION_SUFFIX` (e.g. `-dev.205+abc1234` for builds of
//! main: the commits up to it, and the commit), so `greetlock --version` tells which build it is.

fn main() {
    println!("cargo::rerun-if-env-changed=GREETLOCK_VERSION_SUFFIX");
    println!(
        "cargo::rustc-env=GREETLOCK_VERSION={}{}",
        std::env::var("CARGO_PKG_VERSION").unwrap_or_default(),
        std::env::var("GREETLOCK_VERSION_SUFFIX").unwrap_or_default()
    );
    // A few hundred KB less to read: relocations are most of what a position-independent program has besides its code.
    // Needs glibc 2.36
    println!("cargo::rustc-link-arg-bins=-Wl,-z,pack-relative-relocs");
    // What it falls back to, with nothing to parse it
    let built_in = greetlock_scene::config::Config::built_in().compile();
    let out = std::env::var_os("OUT_DIR").map(std::path::PathBuf::from);
    if let (Ok(built_in), Some(out)) = (built_in, out) {
        let _ = std::fs::write(out.join("built_in"), built_in);
    }
    println!("cargo::rerun-if-changed=build.rs");
}
