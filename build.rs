use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/logo.ico");

    let target = env::var("TARGET").unwrap_or_default();
    if !target.contains("windows") {
        return;
    }

    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let ico = manifest.join("assets").join("logo.ico");
    if !ico.is_file() {
        return;
    }

    let rc_path = out.join("acctvault_icon.rc");
    let rc = format!(
        "1 ICON \"{}\"\n",
        ico.display().to_string().replace('\\', "\\\\")
    );
    if std::fs::write(&rc_path, rc).is_err() {
        return;
    }

    let obj = out.join("acctvault_icon.o");
    let status = Command::new("windres")
        .arg("--input")
        .arg(&rc_path)
        .arg("--output")
        .arg(&obj)
        .arg("--output-format=coff")
        .status();

    match status {
        Ok(status) if status.success() => {
            println!("cargo:rustc-link-arg-bin=acctvault={}", obj.display());
        }
        _ => {
            println!("cargo:warning=windres not found; skipping exe icon resource");
        }
    }
}
