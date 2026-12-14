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
    let mut encoded_entries = 512usize;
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
        let approx_entry = 128usize
            .saturating_add(relative.len())
            .saturating_add(sec.as_deref().map_or(0, str::len));
        result.entries.push(Entry {
            relative: relative.clone(),
            directory: metadata.is_dir(),
            bytes,
            modified_100ns: metadata.last_write_time(),
            attributes: attrs & 0x37,
            security: sec,
        });
        encoded_entries = encoded_entries.saturating_add(approx_entry);
        if security && encoded_entries > capacity.baseline_bytes().saturating_add(64 * 1024) {
            // Re-check exact JSON size only when the fast estimate approaches the cap.
            if encoded_size(&result)? > capacity.baseline_bytes() {
                return Err(format!(
                    "完整元数据超过 {} MiB 基线上限；可在设置中调整，原目录保持不动",
                    capacity.baseline_mib
                ));
            }
        }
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
