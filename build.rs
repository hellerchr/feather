fn main() {
    // Removing the optional module should also remove its headless tests.
    println!("cargo::rustc-check-cfg=cfg(has_shell_compact)");
    println!("cargo::rerun-if-changed=src/shell");
    if std::path::Path::new("src/shell/compact/mod.rs").is_file() {
        println!("cargo::rustc-cfg=has_shell_compact");
    }
}
