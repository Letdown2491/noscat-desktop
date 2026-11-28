//! `cfg(freedesktop)`: Linux and the BSDs, where the tray (StatusNotifierItem)
//! and the keyring (Secret Service) run over D-Bus. Cargo.toml's target
//! table spells the same list out, since Cargo cannot use this cfg.

fn main() {
    println!("cargo::rustc-check-cfg=cfg(freedesktop)");
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if matches!(os.as_str(), "linux" | "freebsd" | "openbsd" | "netbsd" | "dragonfly") {
        println!("cargo::rustc-cfg=freedesktop");
    }
}
