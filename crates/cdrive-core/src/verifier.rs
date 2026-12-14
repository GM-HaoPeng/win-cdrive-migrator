//! Full metadata inventory of every supported entry. No content-hash claim.
use crate::settings::Capacity;
use crate::{native, path, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    os::windows::fs::MetadataExt,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub relative: String,
    pub directory: bool,
    pub bytes: u64,
    pub modified_100ns: u64,
    pub attributes: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub security: Option<String>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Inventory {
    pub entries: Vec<Entry>,
    pub directories: u64,
    pub files: u64,
    pub bytes: u64,
    pub links: u64,
}

/// Validate the full inventory schema without retaining every entry in list views.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct InventoryCheck {
    entries: EntrySizes,
    directories: u64,
    files: u64,
    bytes: u64,
    links: u64,
}
#[derive(Default)]
struct EntrySizes {
    count: usize,
    bytes: usize,
}
impl<'de> Deserialize<'de> for EntrySizes {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        struct EntriesVisitor;
        impl<'de> serde::de::Visitor<'de> for EntriesVisitor {
            type Value = EntrySizes;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a list of complete inventory entries")
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut sizes = EntrySizes::default();
                while let Some(entry) = seq.next_element::<Entry>()? {
                    sizes.push(&entry).map_err(serde::de::Error::custom)?;
                }
                Ok(sizes)
            }
        }
        deserializer.deserialize_seq(EntriesVisitor)
    }
}
impl EntrySizes {
    fn push(&mut self, entry: &Entry) -> Result<()> {
        self.bytes = self
            .bytes
            .checked_add(encoded_size(entry)?)
            .ok_or("JSON 大小溢出")?;
        self.count += 1;
        Ok(())
    }
    fn inventory_bytes(&self, empty: &Inventory) -> Result<usize> {
        encoded_size(empty)?
            .checked_add(self.bytes)
            .and_then(|n| n.checked_add(self.count.saturating_sub(1)))
            .ok_or_else(|| "JSON 大小溢出".into())
    }
}
impl InventoryCheck {
    pub(crate) fn validate(&self, capacity: &Capacity) -> Result<()> {
        let empty = Inventory {
            entries: vec![],
            directories: self.directories,
            files: self.files,
            bytes: self.bytes,
            links: self.links,
        };
        if self.entries.count > capacity.max_entries as usize
            || self.entries.inventory_bytes(&empty)? > capacity.baseline_bytes()
        {
            return Err("状态基线超出事务固定容量，保留现场".into());
        }
        Ok(())
    }
}
pub fn inventory(root: &Path, cancel: &AtomicBool) -> Result<Inventory> {
    inventory_with_security(root, cancel, false)
}
pub fn inventory_with_security(
    root: &Path,
    cancel: &AtomicBool,
    security: bool,
) -> Result<Inventory> {
    inventory_with_security_progress(root, cancel, security, |_| {})
}
pub fn inventory_with_security_progress(
    root: &Path,
    cancel: &AtomicBool,
    security: bool,
    progress: impl FnMut(u64),
) -> Result<Inventory> {
    inventory_with_capacity(root, cancel, security, &Capacity::legacy(), progress)
}
pub fn inventory_with_capacity(
    root: &Path,
    cancel: &AtomicBool,
    security: bool,
    capacity: &Capacity,
    mut progress: impl FnMut(u64),
) -> Result<Inventory> {
    capacity.validate()?;
    path::check_ancestors(&root.to_string_lossy(), false)?;
    let long_root = path::extended(root);
    let mut pending = vec![long_root.clone()];
    let mut result = Inventory {
        entries: Vec::new(),
        directories: 0,
        files: 0,
        bytes: 0,
        links: 0,
    };
    let mut encoded_entries = EntrySizes::default();
    while let Some(item) = pending.pop() {
        if cancel.load(Ordering::Acquire) {
            return Err("核验已停止，结果不完整".into());
        }
        let metadata = fs::symlink_metadata(&item)
            .map_err(|e| format!("incomplete: {}：{e}", item.display()))?;
        let attrs = metadata.file_attributes();
        if attrs & (0x400 | 0x200 | 0x800 | 0x1000 | 0x4000) != 0 {
            return Err(format!(
                "不支持重解析/稀疏/压缩/脱机/加密对象：{}",
                item.display()
            ));
        }
        native::reject_alternate_streams(&item)?;
        if !metadata.is_dir() && (!metadata.is_file() || native::entry_info_fast(&item)?.2 != 1) {
            return Err(format!("不支持硬链接或特殊文件：{}", item.display()));
        }
        let relative = item.strip_prefix(&long_root).map_err(|e| e.to_string())?;
        let relative = if relative.as_os_str().is_empty() {
            ".".into()
        } else {
            relative
                .to_str()
                .ok_or("文件名不是可表示的 Unicode")?
                .replace('/', "\\")
        };
        if result.entries.len() >= capacity.max_entries as usize {
            return Err(format!(
                "完整核验超过 {} 条目上限，未执行路径切换",
                capacity.max_entries
            ));
        }
        let bytes = if metadata.is_file() {
            metadata.len()
        } else {
            0
        };
        let sec = if security {
            Some(native::file_security(&item)?)
        } else {
            None
        };
        let entry = Entry {
            relative: relative.clone(),
            directory: metadata.is_dir(),
            bytes,
            modified_100ns: metadata.last_write_time(),
            attributes: attrs & 0x37,
            security: sec,
        };
        if security {
            encoded_entries.push(&entry)?;
            // Entries alone exceeding the cap is already conclusive. Check the
            // small inventory envelope once at the end, never re-walk this Vec.
            if encoded_entries.bytes > capacity.baseline_bytes() {
                return Err(format!(
                    "完整元数据超过 {} MiB 基线上限；可在设置中调整，原目录保持不动",
                    capacity.baseline_mib
                ));
            }
        }
        result.entries.push(entry);
        progress(result.entries.len() as u64);
        if metadata.is_dir() {
            if relative != "." {
                result.directories += 1;
            }
            for child in
                fs::read_dir(&item).map_err(|e| format!("incomplete: {}：{e}", item.display()))?
            {
                pending.push(child.map_err(|e| format!("incomplete: {e}"))?.path());
            }
        } else {
            result.files += 1;
            result.bytes = result.bytes.checked_add(bytes).ok_or("字节统计溢出")?;
        }
    }
    result.entries.sort_by(|a, b| a.relative.cmp(&b.relative));
    if security && encoded_size(&result)? > capacity.baseline_bytes() {
        return Err("完整基线超过设置容量，未执行迁移".into());
    }
    Ok(result)
}
#[cfg(test)]
thread_local! { static COUNTED_JSON_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
pub(crate) fn encoded_size(value: &impl Serialize) -> Result<usize> {
    struct Counter(usize);
    impl std::io::Write for Counter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 = self
                .0
                .checked_add(bytes.len())
                .ok_or_else(|| std::io::Error::other("JSON 大小溢出"))?;
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut counter = Counter(0);
    serde_json::to_writer(&mut counter, value).map_err(|e| e.to_string())?;
    #[cfg(test)]
    COUNTED_JSON_BYTES.with(|total| total.set(total.get().saturating_add(counter.0)));
    Ok(counter.0)
}
pub fn compare(expected: &Inventory, actual: &Inventory) -> Result<()> {
    if expected.entries.iter().any(|e| e.security.is_some()) {
        let mut expected = expected.clone();
        let mut actual = actual.clone();
        for inventory in [&mut expected, &mut actual] {
            for entry in &mut inventory.entries {
                if let Some(value) = &mut entry.security {
                    *value = effective_security(value);
                }
            }
        }
        return compare_exact(&expected, &actual);
    }
    compare_exact(expected, actual)
}
fn effective_security(value: &str) -> String {
    // Protected DACLs freeze the same ACEs at the destination. Inherited-origin
    // (ID) and DACL auto-inheritance/protection flags aren't access grants.
    let Some((identity, dacl)) = value.split_once("D:") else {
        return value.into();
    };
    let Some(start) = dacl.find('(') else {
        return value.into();
    };
    let aces = dacl[start..]
        .split('(')
        .filter(|s| !s.is_empty())
        .map(|ace| {
            let mut fields: Vec<String> = ace.split(';').map(str::to_owned).collect();
            if fields.len() > 1 {
                fields[1] = fields[1].replace("ID", "");
            }
            format!("({}", fields.join(";"))
        })
        .collect::<String>();
    format!("{identity}D:{aces}")
}
fn compare_exact(expected: &Inventory, actual: &Inventory) -> Result<()> {
    if expected == actual {
        return Ok(());
    }
    let difference = expected
        .entries
        .iter()
        .zip(&actual.entries)
        .find(|(a, b)| a != b)
        .map(|(a, b)| format!("{} / {}", a.relative, b.relative))
        .unwrap_or_else(|| "条目数量或四项统计不同".into());
    Err(format!(
        "mismatch：完整元数据核验不一致（{difference}），禁止公开或删除原始副本"
    ))
}
#[cfg(test)]
mod security_tests {
    use super::effective_security;
    #[test]
    fn freezing_acl_never_hides_new_grants_denies_or_propagation_changes() {
        let original = "O:SYG:SYD:AI(A;OICIID;FA;;;SY)";
        assert_eq!(
            effective_security(original),
            effective_security("O:SYG:SYD:PAI(A;OICI;FA;;;SY)")
        );
        for changed in [
            "O:SYG:SYD:P(A;OICI;FA;;;SY)(A;;FA;;;AU)",
            "O:SYG:SYD:P(D;OICI;FA;;;SY)",
            "O:SYG:SYD:P(A;OI;FA;;;SY)",
            "O:SYG:SYD:P(A;OICI;FR;;;SY)",
            "O:BAG:SYD:P(A;OICI;FA;;;SY)",
        ] {
            assert_ne!(effective_security(original), effective_security(changed));
        }
    }
}

#[cfg(test)]
mod inventory_regression_tests {
    use super::*;
    #[test]
    fn near_capacity_counting_is_linear_and_preserves_exact_json_limits() {
        let security = "O:S-1-5-21-1234567890-1234567890-1234567890-1001G:S-1-5-21-1234567890-1234567890-1234567890-1001D:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;S-1-5-21-1234567890-1234567890-1234567890-1001)";
        let mut inventory = Inventory {
            entries: vec![],
            directories: 0,
            files: 13_000,
            bytes: 13_000,
            links: 0,
        };
        let mut sizes = EntrySizes::default();
        COUNTED_JSON_BYTES.with(|total| total.set(0));
        for i in 0..13_000 {
            let entry = Entry {
                relative: format!("cache/file{i}.bin"),
                directory: false,
                bytes: 1,
                modified_100ns: 134100000000000000,
                attributes: 32,
                security: Some(security.into()),
            };
            sizes.push(&entry).unwrap();
            inventory.entries.push(entry);
        }
        let actual = encoded_size(&inventory).unwrap();
        assert!(actual < Capacity::legacy().baseline_bytes());
        // One pass per entry plus one final inventory pass; never O(n²).
        assert!(COUNTED_JSON_BYTES.with(|total| total.get()) <= actual * 2);
        let mut empty = inventory.clone();
        empty.entries.clear();
        assert_eq!(sizes.inventory_bytes(&empty).unwrap(), actual);
        let check: InventoryCheck =
            serde_json::from_slice(&serde_json::to_vec(&inventory).unwrap()).unwrap();
        check.validate(&Capacity::legacy()).unwrap();
        let mut limited = Capacity::legacy();
        limited.max_entries = 1000;
        assert!(check.validate(&limited).is_err());
        // JSON escaping is included in the count, and an oversized baseline fails.
        inventory.entries[0].security = Some("\n\"\\中文".repeat(20_000));
        let check: InventoryCheck =
            serde_json::from_slice(&serde_json::to_vec(&inventory).unwrap()).unwrap();
        assert!(check.validate(&Capacity::legacy()).is_err());
    }
    #[test]
    fn streaming_inventory_rejects_corrupt_types_missing_and_unknown_fields() {
        for raw in [
            r#""invalid inventory""#,
            r#"{"entries":[],"directories":0,"files":0,"bytes":0}"#,
            r#"{"entries":"wrong","directories":0,"files":0,"bytes":0,"links":0}"#,
            r#"{"entries":[{"relative":"x"}],"directories":0,"files":0,"bytes":0,"links":0}"#,
            r#"{"entries":[{"relative":"x","directory":false,"bytes":1,"modified_100ns":0,"attributes":0,"extra":1}],"directories":0,"files":1,"bytes":1,"links":0}"#,
            r#"{"entries":[],"entries":[],"directories":0,"files":0,"bytes":0,"links":0}"#,
        ] {
            assert!(
                serde_json::from_str::<InventoryCheck>(raw).is_err(),
                "{raw}"
            );
        }
    }
}
