fn main() {
    // A few hundred KB less to read: relocations are most of what a position-independent program has besides its code.
    // Needs glibc 2.36
    println!("cargo::rustc-link-arg-bins=-Wl,-z,pack-relative-relocs");
    println!("cargo::rerun-if-changed=build.rs");
}
