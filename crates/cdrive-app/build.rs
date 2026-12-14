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
        "assets/app.ico",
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
    let icon_res = out.join("app-icon.res");
    write_icon_res(&root.join("assets/app.ico"), &icon_res);
    println!(
        "cargo:rustc-link-arg-bin=win-cdrive-migrator={}",
        icon_res.display()
    );
    println!(
        "cargo:rustc-link-arg-bin=cdrive-ui-lab={}",
        icon_res.display()
    );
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

fn write_icon_res(ico_path: &std::path::Path, res_path: &std::path::Path) {
    let ico = std::fs::read(ico_path).expect("read app.ico");
    assert!(ico.len() >= 6, "invalid ico header");
    let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
    assert!(
        count > 0 && ico.len() >= 6 + count * 16,
        "invalid ico directory"
    );

    let mut res = Vec::new();
    // Standard 32-byte Win32 .res empty header.
    res.extend_from_slice(&0u32.to_le_bytes()); // DataSize = 0
    res.extend_from_slice(&32u32.to_le_bytes()); // HeaderSize = 32
    res.extend_from_slice(&[0xFF, 0xFF, 0x00, 0x00]); // Type = 0
    res.extend_from_slice(&[0xFF, 0xFF, 0x00, 0x00]); // Name = 0
    res.extend_from_slice(&[0u8; 16]); // DataVersion, MemoryFlags, LanguageId, Version, Characteristics

    let mut group = Vec::with_capacity(6 + count * 14);
    group.extend_from_slice(&ico[0..6]);

    for i in 0..count {
        let entry = &ico[6 + i * 16..6 + (i + 1) * 16];
        let size = u32::from_le_bytes([entry[8], entry[9], entry[10], entry[11]]) as usize;
        let offset = u32::from_le_bytes([entry[12], entry[13], entry[14], entry[15]]) as usize;
        let image = &ico[offset..offset + size];
        let id = (i + 1) as u16;
        push_res_entry(&mut res, 3, id, image); // RT_ICON = 3
        group.extend_from_slice(&entry[0..12]);
        group.extend_from_slice(&id.to_le_bytes());
    }
    push_res_entry(&mut res, 14, 1, &group); // RT_GROUP_ICON = 14, ID = 1
    std::fs::write(res_path, res).expect("write app-icon.res");
}

fn push_res_entry(out: &mut Vec<u8>, res_type: u16, res_id: u16, data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_le_bytes()); // DataSize
    out.extend_from_slice(&32u32.to_le_bytes()); // HeaderSize = 32
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(&res_type.to_le_bytes());
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(&res_id.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // DataVersion
    out.extend_from_slice(&0x1030u16.to_le_bytes()); // MemoryFlags (MOVEABLE | PURE | DISCARDABLE)
    out.extend_from_slice(&0x0409u16.to_le_bytes()); // LanguageId (en-US)
    out.extend_from_slice(&0u32.to_le_bytes()); // Version
    out.extend_from_slice(&0u32.to_le_bytes()); // Characteristics
    out.extend_from_slice(data);
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
}
