use crate::{native::OperationLock, path, Result};
use serde::{
    de::{MapAccess, SeqAccess, Visitor},
    Deserialize, Deserializer,
};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fmt,
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const STRINGS: &[&str] = &[
    "Name",
    "Tag",
    "SrcPath",
    "DstPath",
    "BakPath",
    "BackupState",
    "VerifyState",
    "MigratedAt",
    "ExtraAction",
    "PrevConfigVal",
    "ToolVersion",
];
const NUMBERS: &[&str] = &["Files", "Bytes", "Links"];

#[derive(Clone, Debug, PartialEq)]
pub struct MigrationRecord {
    fields: Map<String, Value>,
}
impl MigrationRecord {
    pub fn from_value(value: Value) -> Result<Self> {
        let fields = value.as_object().ok_or("每条记录必须是 JSON 对象")?.clone();
        for key in fields.keys() {
            for canonical in STRINGS
                .iter()
                .chain(NUMBERS.iter())
                .copied()
                .chain(["SizeGB"])
            {
                if key.eq_ignore_ascii_case(canonical) && key != canonical {
                    return Err(format!("字段大小写错误：{key}，应为 {canonical}"));
                }
            }
        }
        for key in STRINGS {
            if let Some(value) = fields.get(*key) {
                if !value.is_string() {
                    return Err(format!("{key} 必须是字符串"));
                }
            }
        }
        for key in NUMBERS {
            if let Some(value) = fields.get(*key) {
                if value.as_u64().is_none() {
                    return Err(format!("{key} 必须是非负整数"));
                }
            }
        }
        if let Some(value) = fields.get("SizeGB") {
            if !value.as_f64().is_some_and(|n| n.is_finite() && n >= 0.0) {
                return Err("SizeGB 必须是有限非负数".into());
            }
        }
        let record = Self { fields };
        for key in ["Name", "Tag", "SrcPath", "DstPath"] {
            if record.text(key).is_empty() {
                return Err(format!("缺少必要字段：{key}"));
            }
        }
        path::valid_leaf(record.text("Name"))?;
        let source = path::normalize(record.text("SrcPath"))?;
        path::normalize(record.text("DstPath"))?;
        if !source
            .rsplit('\\')
            .next()
            .unwrap_or("")
            .eq_ignore_ascii_case(record.text("Name"))
        {
            return Err("Name 与源目录名称不一致".into());
        }
        if !record.text("BakPath").is_empty() {
            path::normalize(record.text("BakPath"))?;
        }
        Ok(record)
    }
    pub fn text(&self, key: &str) -> &str {
        self.fields.get(key).and_then(Value::as_str).unwrap_or("")
    }
    pub fn value(&self) -> Value {
        Value::Object(self.fields.clone())
    }
    pub(crate) fn has_extra_action(&self) -> bool {
        let action = self.text("ExtraAction").trim();
        !action.is_empty() && !action.eq_ignore_ascii_case("none")
    }
    pub fn known_states(&self) -> bool {
        matches!(
            self.text("BackupState"),
            "" | "kept" | "deleted" | "missing"
        ) && matches!(self.text("VerifyState"), "" | "full" | "size" | "metadata")
    }
    /// A successful backup disposal changes only these three bookkeeping fields.
    /// Keep all migration identity, verification and unknown extension fields exact.
    pub fn matches_after_backup_cleanup(&self, current: &Self) -> bool {
        if self == current {
            return true;
        }
        if self.text("BakPath").is_empty()
            || current.text("BackupState") != "deleted"
            || !current.text("BakPath").is_empty()
            || current.text("BackupDeletedAt").is_empty()
        {
            return false;
        }
        let mut adjusted = current.fields.clone();
        for key in ["BakPath", "BackupState", "BackupDeletedAt"] {
            adjusted.remove(key);
            if let Some(value) = self.fields.get(key) {
                adjusted.insert(key.into(), value.clone());
            }
        }
        adjusted == self.fields
    }
}

// serde_json::Value silently accepts duplicate keys. This recursive visitor rejects them.
struct Strict(Value);
impl<'de> Deserialize<'de> for Strict {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        struct StrictVisitor;
        impl<'de> Visitor<'de> for StrictVisitor {
            type Value = Strict;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("JSON without duplicate fields")
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut input: A,
            ) -> std::result::Result<Strict, A::Error> {
                let mut map = Map::new();
                while let Some((key, Strict(value))) = input.next_entry::<String, Strict>()? {
                    if map.insert(key.clone(), value).is_some() {
                        return Err(serde::de::Error::custom(format!("重复字段：{key}")));
                    }
                }
                Ok(Strict(Value::Object(map)))
            }
            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut input: A,
            ) -> std::result::Result<Strict, A::Error> {
                let mut out = Vec::new();
                while let Some(Strict(value)) = input.next_element()? {
                    out.push(value);
                }
                Ok(Strict(Value::Array(out)))
            }
            fn visit_bool<E: serde::de::Error>(self, v: bool) -> std::result::Result<Strict, E> {
                Ok(Strict(v.into()))
            }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> std::result::Result<Strict, E> {
                Ok(Strict(v.into()))
            }
            fn visit_string<E: serde::de::Error>(
                self,
                v: String,
            ) -> std::result::Result<Strict, E> {
                Ok(Strict(v.into()))
            }
            fn visit_i64<E: serde::de::Error>(self, v: i64) -> std::result::Result<Strict, E> {
                Ok(Strict(v.into()))
            }
            fn visit_u64<E: serde::de::Error>(self, v: u64) -> std::result::Result<Strict, E> {
                Ok(Strict(v.into()))
            }
            fn visit_f64<E: serde::de::Error>(self, v: f64) -> std::result::Result<Strict, E> {
                serde_json::Number::from_f64(v)
                    .map(|n| Strict(Value::Number(n)))
                    .ok_or_else(|| E::custom("非有限数字"))
            }
            fn visit_unit<E: serde::de::Error>(self) -> std::result::Result<Strict, E> {
                Ok(Strict(Value::Null))
            }
        }
        d.deserialize_any(StrictVisitor)
    }
}

pub fn decode(bytes: &[u8]) -> Result<Vec<MigrationRecord>> {
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
    let raw = std::str::from_utf8(bytes).map_err(|e| format!("账本不是 UTF-8：{e}"))?;
    if raw.trim().is_empty() {
        return Ok(Vec::new());
    }
    let Strict(value) =
        serde_json::from_str(raw).map_err(|e| format!("账本解析失败，原件未修改：{e}"))?;
    let values = match value {
        Value::Array(v) => v,
        Value::Object(_) => vec![value],
        _ => return Err("账本必须是数组或历史单对象，不能是 null".into()),
    };
    let records = values
        .into_iter()
        .map(MigrationRecord::from_value)
        .collect::<Result<Vec<_>>>()?;
    validate_records(&records)?;
    Ok(records)
}
fn validate_records(records: &[MigrationRecord]) -> Result<()> {
    let mut sources = HashSet::new();
    for record in records {
        MigrationRecord::from_value(record.value())?;
        if !sources.insert(path::key(record.text("SrcPath"))?) {
            return Err("账本中存在重复源路径".into());
        }
    }
    Ok(())
}
pub fn encode(records: &[MigrationRecord]) -> Result<Vec<u8>> {
    validate_records(records)?;
    serde_json::to_vec_pretty(
        &records
            .iter()
            .map(MigrationRecord::value)
            .collect::<Vec<_>>(),
    )
    .map_err(|e| e.to_string())
}
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub records: Vec<MigrationRecord>,
    pub fingerprint: Option<[u8; 32]>,
}
fn read_raw(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("账本属性不可读：{e}")),
        Ok(metadata) if path::is_reparse(&metadata) || !metadata.is_file() => {
            Err("账本必须是普通文件".into())
        }
        Ok(metadata) if metadata.len() > 16 * 1024 * 1024 => {
            Err("账本超过 16 MiB，需先人工核对".into())
        }
        Ok(_) => fs::read(path)
            .map(Some)
            .map_err(|e| format!("账本不可读：{e}")),
    }
}
fn fingerprint(bytes: Option<&[u8]>) -> Option<[u8; 32]> {
    bytes.map(|b| Sha256::digest(b).into())
}
pub fn load(path: &Path) -> Result<Snapshot> {
    let parent = path.parent().ok_or("账本没有父目录")?;
    path::check_ancestors(&parent.to_string_lossy(), false)?;
    let raw = read_raw(path)?;
    Ok(Snapshot {
        records: decode(raw.as_deref().unwrap_or_default())?,
        fingerprint: fingerprint(raw.as_deref()),
    })
}

/// Exclusive read-modify-write transaction with fingerprint conflict detection.
pub struct Store {
    path: PathBuf,
    snapshot: Snapshot,
    _lock: OperationLock,
}
impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        let lock = OperationLock::acquire()?;
        Ok(Self {
            path: path.into(),
            snapshot: load(path)?,
            _lock: lock,
        })
    }
    pub fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }
    pub fn commit(self, records: &[MigrationRecord]) -> Result<Option<PathBuf>> {
        if self
            .snapshot
            .records
            .iter()
            .chain(records)
            .any(|r| !r.known_states())
        {
            return Err("未知状态记录只读，拒绝改写".into());
        }
        let bytes = encode(records)?;
        let parent = self.path.parent().ok_or("账本没有父目录")?;
        path::check_ancestors(&parent.to_string_lossy(), false)?;
        let id = format!(
            "{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(|e| e.to_string())?
                .as_nanos()
        );
        let temp = parent.join(format!(".cdrive-manifest-{id}.tmp"));
        let backup = self
            .snapshot
            .fingerprint
            .map(|_| parent.join(format!(".cdrive-manifest-{id}.bak")));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .map_err(|e| format!("临时账本创建失败：{e}"))?;
        file.write_all(&bytes)
            .and_then(|()| file.sync_all())
            .map_err(|e| format!("账本落盘失败（保留 {}）：{e}", temp.display()))?;
        drop(file);
        if fingerprint(read_raw(&self.path)?.as_deref()) != self.snapshot.fingerprint {
            return Err(format!("账本被外部修改，拒绝覆盖；保留 {}", temp.display()));
        }
        crate::native::atomic_replace(&temp, &self.path, backup.as_deref())?;
        let saved = load(&self.path)?;
        if saved.records != records {
            return Err("账本提交后的回读不同，请保留现场".into());
        }
        Ok(backup)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordHealth {
    Healthy,
    BackupRetained,
    RestoredBackupRetained,
    TargetMissing,
    LinkTargetChanged(String),
    LinkReplaced,
    SourceMissing,
    InvalidRecord,
}

impl RecordHealth {
    pub fn badge(&self) -> &'static str {
        match self {
            Self::Healthy => "正常",
            Self::BackupRetained => "待清理旧备份",
            Self::RestoredBackupRetained => "已搬回 · 待清理旧备份",
            Self::TargetMissing => "目标缺失",
            Self::LinkTargetChanged(_) => "联接已变更",
            Self::LinkReplaced => "联接被覆盖",
            Self::SourceMissing => "原位置缺失",
            Self::InvalidRecord => "记录异常",
        }
    }

    pub fn summary(&self) -> String {
        match self {
            Self::Healthy => "核检正常：C 盘联接指向正确，目标目录完好，旧备份已清理。".into(),
            Self::BackupRetained => {
                "核检正常：联接与目标目录完好，旧备份仍保留在 C 盘，确认软件正常后可清理释放空间。"
                    .into()
            }
            Self::RestoredBackupRetained => {
                "已搬回 C 盘，但旧备份仍保留在磁盘上，确认软件正常后可清理释放空间。".into()
            }
            Self::TargetMissing => {
                "异常：C 盘联接存在，但目标目录不存在或目标磁盘未挂载。".into()
            }
            Self::LinkTargetChanged(actual) => {
                format!("异常：C 盘联接已指向其他位置（{actual}），与账本记录不一致。")
            }
            Self::LinkReplaced => {
                "异常：C 盘原位置现在是普通目录（非联接），可能被软件更新覆盖。".into()
            }
            Self::SourceMissing => "异常：C 盘原位置已不存在，可能已被手动移动或删除。".into(),
            Self::InvalidRecord => "异常：账本记录缺少有效的源路径或目标路径。".into(),
        }
    }

    pub fn is_issue(&self) -> bool {
        matches!(
            self,
            Self::TargetMissing
                | Self::LinkTargetChanged(_)
                | Self::LinkReplaced
                | Self::SourceMissing
                | Self::InvalidRecord
        )
    }
}

/// Pure read-only health inspection for a single migration record.
pub fn inspect_record_health(record: &MigrationRecord, retained_only: bool) -> RecordHealth {
    let bak = record.text("BakPath");
    let bak_exists = !bak.is_empty()
        && record.text("BackupState") != "deleted"
        && path::normalize(bak)
            .ok()
            .is_some_and(|p| fs::symlink_metadata(path::extended(Path::new(&p))).is_ok());

    if retained_only {
        return if bak_exists {
            RecordHealth::RestoredBackupRetained
        } else {
            RecordHealth::Healthy
        };
    }

    let Ok(src) = path::normalize(record.text("SrcPath")) else {
        return RecordHealth::InvalidRecord;
    };
    let Ok(dst) = path::normalize(record.text("DstPath")) else {
        return RecordHealth::InvalidRecord;
    };
    let src_ext = path::extended(Path::new(&src));
    let Ok(meta) = fs::symlink_metadata(&src_ext) else {
        return RecordHealth::SourceMissing;
    };
    let is_reparse = meta.file_type().is_symlink() || crate::native::junction_target(Path::new(&src)).is_ok();
    if !is_reparse {
        return RecordHealth::LinkReplaced;
    }
    let Ok(actual_target) = crate::native::junction_target(Path::new(&src)) else {
        return RecordHealth::LinkReplaced;
    };
    let expected_key = path::key(&dst).ok();
    let actual_key = path::key(&actual_target).ok();
    if expected_key.is_none() || expected_key != actual_key {
        return RecordHealth::LinkTargetChanged(actual_target);
    }
    let dst_ext = path::extended(Path::new(&dst));
    if fs::metadata(&dst_ext).is_err() {
        return RecordHealth::TargetMissing;
    }
    if bak_exists {
        RecordHealth::BackupRetained
    } else {
        RecordHealth::Healthy
    }
}
