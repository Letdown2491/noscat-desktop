//! `cfg(freedesktop)`: Linux and the BSDs, where the tray (StatusNotifierItem)
//! and the keyring (Secret Service) run over D-Bus. Cargo.toml's target
//! table spells the same list out, since Cargo cannot use this cfg.
//!
//! On Linux, also the C half of sharing the screen (`native/`): the capture
//! over PipeWire, whose library is loaded only when a capture starts, and
//! libvpx, built from source with nothing but VP8, since every
//! distribution has another version of it.

fn main() {
    println!("cargo::rustc-check-cfg=cfg(freedesktop)");
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if matches!(os.as_str(), "linux" | "freebsd" | "openbsd" | "netbsd" | "dragonfly") {
        println!("cargo::rustc-cfg=freedesktop");
    }
    println!("cargo::rerun-if-changed=build.rs");
    #[cfg(target_os = "linux")]
    if os == "linux" {
        screen::build();
    }
}

#[cfg(target_os = "linux")]
mod screen {
    use std::path::{Path, PathBuf};
    use std::process::Command;

    pub fn build() {
        println!("cargo::rerun-if-changed=native");
        let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
        let source = hwcodec_libvpx_src::source_dir();
        let vpx = libvpx(&source, &out.join("libvpx-vp8"));

        let pipewire = pkg_config::Config::new()
            .cargo_metadata(false) // loaded at run time, never linked
            .probe("libpipewire-0.3")
            .expect("the PipeWire headers (libpipewire-0.3-dev, pipewire-devel) are needed to build");
        cc::Build::new()
            .file("native/capture.c")
            .includes(&pipewire.include_paths)
            .flag_if_supported("-Wno-missing-field-initializers")
            .flag_if_supported("-Wno-unused-parameter")
            .compile("noscat_capture");
        cc::Build::new()
            .file("native/encode.c")
            .file("native/decode.c")
            .include(&source)
            .include(&vpx)
            .compile("noscat_vp8");
        println!("cargo::rustc-link-search=native={}", vpx.display());
        println!("cargo::rustc-link-lib=static=vpx");
        println!("cargo::rustc-link-lib=pthread");
        println!("cargo::rustc-link-lib=dl");
        println!("cargo::rustc-link-lib=m");
    }

    /// Build libvpx in `dir`, once per build folder.
    fn libvpx(source: &Path, dir: &Path) -> PathBuf {
        if dir.join("libvpx.a").exists() {
            return dir.to_path_buf();
        }
        let _ = std::fs::remove_dir_all(dir);
        std::fs::create_dir_all(dir).expect("create the libvpx build folder");
        let mut configure = Command::new("sh");
        configure.arg(source.join("configure")).current_dir(dir).args([
            "--enable-static",
            "--disable-shared",
            "--enable-pic",
            "--enable-realtime-only",
            "--enable-runtime-cpu-detect",
            "--enable-vp8-encoder",
            "--enable-vp8-decoder",
            "--disable-vp9",
            "--disable-examples",
            "--disable-tools",
            "--disable-docs",
            "--disable-unit-tests",
            "--disable-install-bins",
            "--disable-webm-io",
            "--disable-libyuv",
        ]);
        // Named, since configure looks for it with `which`, not always there.
        if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("x86_64") {
            configure.arg("--as=nasm");
        }
        run(&mut configure);
        let jobs = std::env::var("NUM_JOBS").unwrap_or_else(|_| "1".into());
        // Cargo's own make flags are not for this make.
        run(Command::new("make")
            .arg(format!("-j{jobs}"))
            .arg("libvpx.a")
            .env_remove("MAKEFLAGS")
            .env_remove("CARGO_MAKEFLAGS")
            .current_dir(dir));
        dir.to_path_buf()
    }

    fn run(cmd: &mut Command) {
        let out = cmd.output().unwrap_or_else(|e| panic!("{cmd:?}: {e} (libvpx needs make, perl and nasm)"));
        assert!(
            out.status.success(),
            "{cmd:?} failed:\n{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
