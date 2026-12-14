//! Frozen local v8 BAT policy. Additional exclusions can only strengthen it.
pub const BASELINE_SHA256: &str =
    "ca893dfc67df7b371821d50dfae327b43d69ce1bce4502d50d8d1a987e63ad92";
pub const FOLDERS: &[&str] = &[
    ".codex",
    "Codex",
    ".gemini",
    ".claude",
    ".cc-switch",
    ".cursor",
    ".windsurf",
    "OpenAI",
    "Anthropic",
    "Claude",
    "Cursor",
    "Windsurf",
    "ollama",
    ".ollama",
    ".ssh",
    ".gnupg",
    ".aws",
    ".kube",
    ".azure",
    ".docker",
    ".config",
    ".vscode",
    "AppData",
    "Desktop",
    "Documents",
    "Downloads",
    "Favorites",
    "Links",
    "Music",
    "Pictures",
    "Videos",
    "Saved Games",
    "Searches",
    "Contacts",
    "3D Objects",
    "Tracing",
    "Intel",
    "AMD",
    "NVIDIA",
    "Microsoft",
    "Packages",
    "Temp",
    "Programs",
    "ConnectedDevicesPlatform",
    "D3DSCache",
    "PeerDistRepub",
    "PlaceholderTileLogoFolder",
    "Publishers",
    "VirtualStore",
    "CrashDumps",
    "ElevatedDiagnostics",
    "Diagnostics",
    "Comms",
    "ToastNotificationManager",
    "Windows",
    "SystemApps",
    "Docker",
    "wsl",
    "lxss",
];
pub const PATTERNS: &[&str] = &[
    "OneDrive*",
    "Dropbox*",
    "Google Drive*",
    "iCloud*",
    "Box Sync*",
    "*-updater",
    "SquirrelTemp",
    "*.__migrating_bak",
    "*.__restoring_tmp",
];
fn wildcard(pattern: &str, name: &str) -> bool {
    let pattern = pattern.to_lowercase();
    let name = name.to_lowercase();
    if let Some(suffix) = pattern.strip_prefix('*') {
        name.ends_with(suffix)
    } else if let Some(prefix) = pattern.strip_suffix('*') {
        name.starts_with(prefix)
    } else {
        pattern == name
    }
}
pub fn builtin_summary() -> String {
    format!(
        "内置保护目录（{} 项）：{}\n内置通配符（{} 项）：{}",
        FOLDERS.len(),
        FOLDERS.join("、"),
        PATTERNS.len(),
        PATTERNS.join("、")
    )
}
pub fn excluded(name: &str, additional: &[String]) -> bool {
    name.eq_ignore_ascii_case(".cdrive-operations")
        || name.to_ascii_lowercase().ends_with(".__restoring_src")
        || name
            .to_ascii_lowercase()
            .contains(".__restoring_tmp.previous-")
        || name.to_ascii_lowercase().contains(".__incomplete-")
        || FOLDERS.iter().any(|p| p.eq_ignore_ascii_case(name))
        || PATTERNS.iter().any(|p| wildcard(p, name))
        || additional.iter().any(|p| wildcard(p, name))
}
