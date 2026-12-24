use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/app.rc");
    println!("cargo:rerun-if-changed=assets/divine_orb.ico");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR not set"));
    let obj_path = out_dir.join("app_icon.o");

    let status = Command::new("windres")
        .args([
            "--include-dir=assets",
            "-i",
            "assets/app.rc",
            "-o",
            obj_path.to_str().expect("valid utf-8 OUT_DIR"),
            "-O",
            "coff",
        ])
        .status()
        .expect("Failed to run windres to embed application icon");

    assert!(status.success(), "windres exited with status {}", status);
    println!("cargo:rustc-link-arg={}", obj_path.display());
}
