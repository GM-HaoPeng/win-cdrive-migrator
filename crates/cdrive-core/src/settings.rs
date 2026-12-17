//! Bounded preferences and immutable per-operation migration policy.
use crate::{
    native::{self, OperationLock, Volume},
    path, Result,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
pub const MIB: usize = 1024 * 1024;
pub const MAX_MARKER_BYTES: usize = 136 * MIB;
pub const DEFAULT_SCAN_THRESHOLD_MIB: u64 = 500;
pub const MIN_SCAN_THRESHOLD_MIB: u64 = 1;
pub const MAX_SCAN_THRESHOLD_MIB: u64 = 102_400;
fn default_scan_threshold_mib() -> u64 {
    DEFAULT_SCAN_THRESHOLD_MIB
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Capacity {
    pub baseline_mib: u32,
    pub max_entries: u32,
}
impl Default for Capacity {
    fn default() -> Self {
        Self {
            baseline_mib: 64,
            max_entries: 500_000,
        }
    }
}
impl Capacity {
    pub fn legacy() -> Self {
        Self {
            baseline_mib: 4,
            max_entries: 100_000,
        }
    }
    pub fn validate(&self) -> Result<()> {
        if !(4..=128).contains(&self.baseline_mib)
            || !(1_000..=1_000_000).contains(&self.max_entries)
        {
            return Err("基线容量须为 4～128 MiB，条目上限须为 1000～1000000".into());
        }
        Ok(())
    }
    pub fn baseline_bytes(&self) -> usize {
        self.baseline_mib as usize * MIB
    }
    pub fn state_bytes(&self) -> usize {
        self.baseline_bytes() * 4
    }
}
#[derive(Clone, Debug, Default)]
pub struct Policy {
    pub capacity: Capacity,
    pub target_base: Option<String>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Destination {
    pub base: String,
    pub volume_guid: String,
    pub volume_serial: u32,
}
pub fn validate_target(base: &str, selected: Option<&Volume>) -> Result<Destination> {
    let base = path::normalize(base)?;
    path::check_ancestors(&base, true)?;
    let volume = native::volume(&base)?;
    if !volume.fixed
        || volume.filesystem != "NTFS"
        || volume.root.eq_ignore_ascii_case("C:\\")
        || path::key(&base)? == path::key(&volume.root)?
    {
        return Err("目标须为非 C 盘固定 NTFS 卷内的专用目录，例如 D:\\CDriveMigrated".into());
    }
    if selected.is_some_and(|v| v.guid != volume.guid || v.serial != volume.serial) {
        return Err("目标目录与所选磁盘身份不一致".into());
    }
    Ok(Destination {
        base,
        volume_guid: volume.guid,
        volume_serial: volume.serial,
    })
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub version: u32,
    pub capacity: Capacity,
    pub destination: Option<Destination>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub additional_exclusions: Vec<String>,
    #[serde(default = "default_scan_threshold_mib")]
    pub scan_threshold_mib: u64,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            version: 1,
            capacity: Capacity::default(),
            destination: None,
            additional_exclusions: Vec::new(),
            scan_threshold_mib: DEFAULT_SCAN_THRESHOLD_MIB,
        }
    }
}
pub fn parse_exclusions(raw: &str) -> Result<Vec<String>> {
    let mut items = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for part in raw.split([',', '，', ';', '；', '\n', '\r']) {
        let item = part.trim();
        if item.is_empty() {
            continue;
        }
        validate_exclusion(item)?;
        if seen.insert(item.to_lowercase()) {
            items.push(item.to_owned());
        }
    }
    if items.len() > 64 {
        return Err("额外排除规则最多支持 64 项".into());
    }
    Ok(items)
}
fn validate_exclusion(pattern: &str) -> Result<()> {
    if pattern.is_empty() || pattern.len() > 128 {
        return Err(format!("排除规则长度无效：{pattern}"));
    }
    if pattern.chars().any(|c| c < ' ' || "<>:\"/\\|?".contains(c)) {
        return Err(format!("排除规则不能包含路径分隔符或非法字符：{pattern}"));
    }
    let stars = pattern.matches('*').count();
    if stars > 1
        || (stars == 1
            && (pattern == "*" || (!pattern.starts_with('*') && !pattern.ends_with('*'))))
    {
        return Err(format!(
            "排除规则仅支持精确名称、*后缀 或 前缀* 通配符：{pattern}"
        ));
    }
    Ok(())
}
impl Settings {
    pub fn scan_threshold_bytes(&self) -> u64 {
        self.scan_threshold_mib.saturating_mul(MIB as u64)
    }
    pub fn validate(&self) -> Result<()> {
        if self.version != 1 {
            return Err("设置版本不受支持，原文件保留".into());
        }
        self.capacity.validate()?;
        if !(MIN_SCAN_THRESHOLD_MIB..=MAX_SCAN_THRESHOLD_MIB).contains(&self.scan_threshold_mib) {
            return Err("扫描大目录阈值须为 1～102400 MiB".into());
        }
        if self.additional_exclusions.len() > 64 {
            return Err("额外排除规则最多支持 64 项".into());
        }
        for pattern in &self.additional_exclusions {
            validate_exclusion(pattern)?;
        }
        if let Some(d) = &self.destination {
            let base = path::normalize(&d.base)?;
            if base.starts_with("C:\\") || base.len() <= 3 {
                return Err("默认目标须为非 C 盘内的专用目录".into());
            }
            if d.volume_guid.is_empty() {
                return Err("默认目标缺少卷身份".into());
            }
        }
        Ok(())
    }
}
pub fn file(user: &native::UserContext) -> PathBuf {
    Path::new(&user.profile).join(".cdrive-settings.json")
}
fn raw(file: &Path) -> Result<Option<Vec<u8>>> {
    path::check_ancestors(
        &file.parent().ok_or("设置无父目录")?.to_string_lossy(),
        false,
    )?;
    match fs::symlink_metadata(file) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
        Ok(m) if !m.is_file() || path::is_reparse(&m) || m.len() > 64 * 1024 => {
            Err("设置文件类型或大小异常，原文件保留".into())
        }
        Ok(_) => {
            let mut bytes = Vec::new();
            fs::File::open(file)
                .map_err(|e| e.to_string())?
                .take(64 * 1024 + 1)
                .read_to_end(&mut bytes)
                .map_err(|e| e.to_string())?;
            if bytes.len() > 64 * 1024 {
                return Err("设置读取期间超出大小上限".into());
            }
            Ok(Some(bytes))
        }
    }
}
pub fn fingerprint(file: &Path) -> Result<Option<[u8; 32]>> {
    Ok(raw(file)?.map(|b| Sha256::digest(b).into()))
}
pub fn load(file: &Path) -> Result<Settings> {
    load_snapshot(file).map(|(settings, _)| settings)
}
pub fn load_snapshot(file: &Path) -> Result<(Settings, Option<[u8; 32]>)> {
    let bytes = raw(file)?;
    let fingerprint = bytes.as_ref().map(|b| Sha256::digest(b).into());
    let settings = match bytes {
        None => Settings::default(),
        Some(bytes) => {
            serde_json::from_slice(&bytes).map_err(|e| format!("设置损坏，未覆盖：{e}"))?
        }
    };
    settings.validate()?;
    Ok((settings, fingerprint))
}
pub fn save(file: &Path, settings: &Settings, expected: Option<[u8; 32]>) -> Result<()> {
    let _lock = OperationLock::acquire()?;
    settings.validate()?;
    if let Some(d) = &settings.destination {
        if validate_target(&d.base, None)? != *d {
            return Err("默认目标卷已改变，未保存".into());
        }
    }
    if fingerprint(file)? != expected {
        return Err("设置被另一实例修改，请重新打开设置页".into());
    }
    let id = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_nanos();
    let parent = file.parent().ok_or("设置无父目录")?;
    let _pins = native::pin_directories(parent)?;
    let temp = parent.join(format!(".cdrive-settings-{id}.tmp"));
    let backup = expected.map(|_| parent.join(format!(".cdrive-settings-{id}.bak")));
    let mut out = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
        .map_err(|e| e.to_string())?;
    out.write_all(&serde_json::to_vec_pretty(settings).map_err(|e| e.to_string())?)
        .and_then(|_| out.sync_all())
        .map_err(|e| e.to_string())?;
    drop(out);
    if fingerprint(file)? != expected {
        return Err("设置在保存时变化，临时文件保留".into());
    }
    native::atomic_replace(&temp, file, backup.as_deref())?;
    load(file)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn settings_validate_persist_conflicts_and_preserve_corrupt_input() {
        let _serial = native::serialize_operation_test();
        let root = std::env::temp_dir().join(format!(
            "cdrive-settings-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        let file = root.join("settings.json");
        let mut value = Settings::default();
        assert_eq!(load(&file).unwrap().capacity.baseline_mib, 64);
        assert!(Capacity {
            baseline_mib: 129,
            max_entries: 500000
        }
        .validate()
        .is_err());
        assert!(Capacity {
            baseline_mib: 64,
            max_entries: 1000001
        }
        .validate()
        .is_err());
        assert!(validate_target("C:\\migration", None).is_err());
        assert!(validate_target("D:\\", None).is_err());
        value.destination = Some(validate_target("D:\\CDriveSettingsTest", None).unwrap());
        save(&file, &value, None).unwrap();
        assert_eq!(load(&file).unwrap().destination, value.destination);
        assert!(save(&file, &value, None).is_err());
        fs::write(&file, b"not json").unwrap();
        assert!(load(&file).is_err());
        let previous = fingerprint(&file).unwrap();
        save(&file, &value, previous).unwrap();
        assert!(fs::read_dir(&root)
            .unwrap()
            .filter_map(|e| e.ok())
            .any(|e| e.path().extension().is_some_and(|x| x == "bak")
                && fs::read(e.path()).unwrap() == b"not json"));
        assert!(load(&file).is_ok());
    }
    #[test]
    fn additional_exclusions_validate_deduplicate_and_stay_backward_compatible() {
        let _serial = native::serialize_operation_test();
        let parsed = parse_exclusions(" MyGames , *Cache; Temp*，mygames \n ").unwrap();
        assert_eq!(parsed, vec!["MyGames", "*Cache", "Temp*"]);
        for bad in ["*", "*mid*", "a\\b", "a/b", "a:b", "a*b*"] {
            assert!(parse_exclusions(bad).is_err(), "{bad}");
        }
        assert!(crate::exclusion::excluded("MyGames", &parsed));
        assert!(crate::exclusion::excluded("ShaderCache", &parsed));
        assert!(crate::exclusion::excluded("TempDir", &parsed));
        assert!(!crate::exclusion::excluded("OtherApp", &parsed));

        let root = std::env::temp_dir().join(format!(
            "cdrive-settings-excl-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        let file = root.join("settings.json");
        // Legacy settings JSON without additional_exclusions still loads cleanly.
        fs::write(
            &file,
            br#"{"version":1,"capacity":{"baseline_mib":64,"max_entries":500000},"destination":null}"#,
        )
        .unwrap();
        let (mut loaded, fp) = load_snapshot(&file).unwrap();
        assert!(loaded.additional_exclusions.is_empty());
        assert_eq!(loaded.scan_threshold_mib, DEFAULT_SCAN_THRESHOLD_MIB);
        assert_eq!(
            loaded.scan_threshold_bytes(),
            DEFAULT_SCAN_THRESHOLD_MIB * MIB as u64
        );
        loaded.scan_threshold_mib = 0;
        assert!(loaded.validate().is_err());
        loaded.scan_threshold_mib = MAX_SCAN_THRESHOLD_MIB + 1;
        assert!(loaded.validate().is_err());
        loaded.scan_threshold_mib = 100;
        loaded.additional_exclusions = parsed.clone();
        save(&file, &loaded, fp).unwrap();
        let reloaded = load(&file).unwrap();
        assert_eq!(reloaded.additional_exclusions, parsed);
        assert_eq!(reloaded.scan_threshold_mib, 100);
    }
}
