use std::{env, path::PathBuf, process::Command};

fn main() {
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("manifest directory"));
    let sdk = PathBuf::from(env::var_os("ONEUI_SDK_DIR").expect(
        "ONEUI_SDK_DIR is missing. Run Cargo from the repository root to load .cargo/config.toml, or use scripts/build-m1.ps1",
    ));
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo output directory"));
    for input in [
        "ui/app.one",
        "ui/dialog.one",
        "ui/app.oneschema",
        "ui/theme.css",
        "assets/app.manifest",
        "ui/desk.one",
        "ui/desk.oneschema",
        "ui/desk.css",
    ] {
        println!("cargo:rerun-if-changed={input}");
    }
    println!("cargo:rerun-if-env-changed=ONEUI_SDK_DIR");
    let status = Command::new(sdk.join("bin/oneui-viewc.exe"))
        .args(["--emit", "rust", "--input"])
        .arg(root.join("ui/app.one"))
        .arg("--schema")
        .arg(root.join("ui/app.oneschema"))
        .arg("--output")
        .arg(out.join("app.rs"))
        .arg("--ir-output")
        .arg(out.join("app.oneview"))
        .status()
        .expect("run SDK oneui-viewc");
    assert!(status.success(), "OneUI view compilation failed");
    let status = Command::new(sdk.join("bin/oneui-viewc.exe"))
        .args(["--emit", "ir", "--input"])
        .arg(root.join("ui/dialog.one"))
        .arg("--schema")
        .arg(root.join("ui/app.oneschema"))
        .arg("--output")
        .arg(out.join("dialog.oneview"))
        .status()
        .expect("compile modal view");
    assert!(status.success(), "OneUI modal compilation failed");
    let status = Command::new(sdk.join("bin/oneui-viewc.exe"))
        .args(["--emit", "rust", "--input"])
        .arg(root.join("ui/desk.one"))
        .arg("--schema")
        .arg(root.join("ui/desk.oneschema"))
        .arg("--output")
        .arg(out.join("desk.rs"))
        .arg("--ir-output")
        .arg(out.join("desk.oneview"))
        .status()
        .expect("compile product view");
    assert!(status.success(), "OneUI product compilation failed");
    let runtime = sdk.join("bin/oneui.dll");
    println!("cargo:rerun-if-changed={}", runtime.display());
    let bytes = std::fs::read(&runtime).expect("SDK runtime missing");
    // Cargo 1.100 inserts a package directory under build/. Do not assume depth.
    let profile = out
        .ancestors()
        .find(|path| path.file_name() == Some(std::ffi::OsStr::new("build")))
        .and_then(std::path::Path::parent)
        .expect("Cargo profile directory");
    for folder in [profile.to_path_buf(), profile.join("deps"), out.clone()] {
        std::fs::create_dir_all(&folder).expect("create runtime destination");
        let destination = folder.join("oneui.dll");
        if std::fs::read(&destination).ok().as_deref() != Some(bytes.as_slice()) {
            std::fs::write(destination, &bytes).expect("copy OneUI runtime");
        }
    }
    println!("cargo:rustc-link-arg-bin=cdrive-ui-lab=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg-bin=win-cdrive-migrator=/MANIFEST:EMBED");
    println!(
        "cargo:rustc-link-arg-bin=win-cdrive-migrator=/MANIFESTINPUT:{}",
        root.join("assets/app.manifest").display()
    );
    println!(
        "cargo:rustc-link-arg-bin=cdrive-ui-lab=/MANIFESTINPUT:{}",
        root.join("assets/app.manifest").display()
    );
}
