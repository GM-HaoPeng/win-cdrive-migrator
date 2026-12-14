use crate::Result;
use std::path::{Path, PathBuf};

/// Conservative Win32 spelling. Extended paths are generated internally only.
pub fn normalize(value: &str) -> Result<String> {
    let value = value.replace('/', "\\");
    let bytes = value.as_bytes();
    if bytes.len() < 3 || !bytes[0].is_ascii_alphabetic() || &bytes[1..3] != b":\\" {
        return Err("路径必须是本地盘符开头的绝对路径".into());
    }
    let mut parts = Vec::new();
    for part in value[3..].split('\\') {
        if part.is_empty() {
            continue;
        }
        valid_leaf(part)?;
        parts.push(part);
    }
    Ok(format!(
        "{}:\\{}",
        (bytes[0] as char).to_ascii_uppercase(),
        parts.join("\\")
    ))
}

pub fn valid_leaf(value: &str) -> Result<()> {
    let stem = value
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    if value.is_empty()
        || value.ends_with([' ', '.'])
        || value.chars().any(|c| c < ' ' || "<>:\"/\\|?*".contains(c))
        || matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.len() == 4
            && matches!(stem.as_bytes()[3], b'1'..=b'9'))
    {
        return Err(format!("不支持的路径名称：{value}"));
    }
    Ok(())
}

pub fn key(value: &str) -> Result<String> {
    Ok(normalize(value)?.to_lowercase())
}

pub fn contains(parent: &str, child: &str) -> Result<bool> {
    let parent = key(parent)?;
    let child = key(child)?;
    Ok(child == parent || child.starts_with(&format!("{}\\", parent.trim_end_matches('\\'))))
}

pub fn extended(path: &Path) -> PathBuf {
    let text = path.as_os_str().to_string_lossy().replace('/', "\\");
    if text.starts_with("\\\\?\\") {
        path.into()
    } else {
        PathBuf::from(format!("\\\\?\\{text}"))
    }
}

/// Inspect every existing ancestor without following a reparse point.
pub fn check_ancestors(value: &str, allow_missing: bool) -> Result<()> {
    let normalized = normalize(value)?;
    let mut current = PathBuf::from(&normalized[..3]);
    let mut parts: Vec<&str> = vec![""];
    parts.extend(normalized[3..].split('\\').filter(|p| !p.is_empty()));
    for part in parts {
        current.push(part);
        match std::fs::symlink_metadata(extended(&current)) {
            Ok(metadata) => {
                if is_reparse(&metadata) {
                    return Err(format!("路径包含重解析点：{}", current.display()));
                }
                if !metadata.is_dir() {
                    return Err(format!("祖先不是目录：{}", current.display()));
                }
            }
            Err(e) if allow_missing && e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(format!("无法核对 {}：{e}", current.display())),
        }
    }
    Ok(())
}

pub fn is_reparse(metadata: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    metadata.file_attributes() & 0x400 != 0
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_ambiguous_and_outside_paths() {
        for p in [
            "relative",
            "\\\\server\\share",
            "\\\\?\\C:\\x",
            "C:\\x\\..\\y",
            "C:\\x:stream",
            "C:\\NUL.txt",
            "C:\\CON .txt",
            "C:\\name.",
        ] {
            assert!(normalize(p).is_err(), "{p}");
        }
        assert!(!contains("C:\\Users\\pc", "C:\\Users\\pc-other").unwrap());
        assert!(contains("c:/Users/PC/", "C:\\Users\\pc\\App").unwrap());
    }
}
