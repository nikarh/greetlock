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
    println!("cargo::rerun-if-changed=build.rs");
}
