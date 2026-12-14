//! Shared transaction engine. Public Lab entry points remain test-only.
use crate::{
    manifest::{self, MigrationRecord, Store},
    native::{self, DirectoryIdentity, OperationLock, Volume},
    path,
    verifier::{self, Inventory},
    Result,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io::{Read, Write},
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Phase {
    Prepared,
    IsolateIntent,
    SourceIsolated,
    CopyIntent,
    Copied,
    Verified,
    PublishIntent,
    Published,
    LedgerIntent,
    Migrated,
    RestoreIsolateIntent,
    RestoreSourceIsolated,
    RestoreCopyIntent,
    RestoreVerified,
    RestoreUnlinkIntent,
    RestoreLinkRemoved,
    RestorePublishIntent,
    RestorePublished,
    RestoreLedgerIntent,
    Restored,
    RolledBack,
    RestoreRolledBack,
}
impl Phase {
    pub fn label(self) -> &'static str {
        match self {
            Self::Migrated => "迁移已完成 · 原始备份保留",
            Self::Restored => "还原已完成 · 当前数据已保留",
            Self::RolledBack => "原位置已恢复 · 中断副本保留",
            Self::RestoreRolledBack => "还原前映射已恢复 · 可重新检查还原",
            Self::LedgerIntent | Self::Published => "迁移账本待提交 · 请检查并恢复",
            Self::RestoreLedgerIntent | Self::RestorePublished => "还原账本待提交 · 请检查并恢复",
            _ => "路径操作尚未完成 · 请检查并恢复",
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Marker {
    version: u32,
    purpose: String,
    id: String,
    sid: String,
    root: String,
    root_id: DirectoryIdentity,
    control_id: DirectoryIdentity,
    target_root: String,
    target_root_id: DirectoryIdentity,
    source_volume: Volume,
    target_volume: Volume,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    production: Option<crate::transaction::Contract>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TargetOwner {
    version: u32,
    id: String,
    sid: String,
    source_root: String,
    target_id: DirectoryIdentity,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct State {
    version: u32,
    id: String,
    revision: u64,
    phase: Phase,
    original_id: DirectoryIdentity,
    target_id: Option<DirectoryIdentity>,
    link_id: Option<DirectoryIdentity>,
    stage_id: Option<DirectoryIdentity>,
    baseline: Inventory,
    restore_baseline: Option<Inventory>,
    ledger_before: Option<[u8; 32]>,
    ledger_after: Option<[u8; 32]>,
    may_have_published: bool,
    restore_may_have_published: bool,
    last_error: Option<String>,
    #[serde(default)]
    retained_copies: Vec<String>,
}
#[derive(Clone, Debug)]
pub struct Summary {
    pub root: String,
    pub target_root: String,
    pub phase: Option<Phase>,
    pub details: String,
}
pub struct Lab {
    root: PathBuf,
    target_root: PathBuf,
    marker: Marker,
    marker_bytes: Option<usize>,
}
pub struct RunOptions<'a> {
    pub cancel: &'a AtomicBool,
    pub progress: &'a dyn Fn(&str),
    /// Test-only boundary hook, never sourced from transaction JSON.
    pub checkpoint: &'a dyn Fn(&str) -> Result<()>,
}
#[derive(Clone, Copy)]
enum FailedAction {
    Migrate,
    Restore,
}
pub fn no_checkpoint(_: &str) -> Result<()> {
    Ok(())
}
fn now_id() -> Result<String> {
    Ok(format!(
        "{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_nanos()
    ))
}
fn digest(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}
fn read_json<T: for<'de> Deserialize<'de>>(value: &Path) -> Result<T> {
    read_json_limit(value, 16 * 1024 * 1024)
}
fn read_json_limit<T: for<'de> Deserialize<'de>>(value: &Path, limit: usize) -> Result<T> {
    serde_json::from_slice(&read_bytes_limit(value, limit)?)
        .map_err(|e| format!("状态损坏，禁止猜测恢复：{e}"))
}
fn read_bytes_limit(value: &Path, limit: usize) -> Result<Vec<u8>> {
    let metadata =
        fs::symlink_metadata(value).map_err(|e| format!("状态不可读 {}：{e}", value.display()))?;
    if !metadata.is_file() || path::is_reparse(&metadata) || metadata.len() > limit as u64 {
        return Err("状态文件类型/大小异常；保留现场人工核对".into());
    }
    let mut bytes = Vec::new();
    fs::File::open(value)
        .map_err(|e| e.to_string())?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > limit {
        return Err("读取期间状态超过事务固定容量，原件保留".into());
    }
    Ok(bytes)
}
fn write_new<T: Serialize>(value: &Path, data: &T) -> Result<()> {
    if verifier::encoded_size(data)? > crate::settings::MAX_MARKER_BYTES {
        return Err("控制文件超过硬上限，未写入".into());
    }
    let bytes = serde_json::to_vec(data).map_err(|e| e.to_string())?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(value)
        .map_err(|e| e.to_string())?;
    file.write_all(&bytes)
        .and_then(|()| file.sync_all())
        .map_err(|e| e.to_string())
}
fn missing(value: &Path) -> Result<bool> {
    match fs::symlink_metadata(path::extended(value)) {
        Ok(_) => Ok(false),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(e) => Err(format!("路径状态不明 {}：{e}", value.display())),
    }
}
fn require_missing(value: &Path) -> Result<()> {
    if missing(value)? {
        Ok(())
    } else {
        Err(format!("路径已存在，拒绝覆盖：{}", value.display()))
    }
}
fn require_directory(value: &Path, expected: &DirectoryIdentity) -> Result<()> {
    if &native::directory_identity(&value.to_string_lossy())? == expected {
        Ok(())
    } else {
        Err(format!("目录身份改变：{}", value.display()))
    }
}
fn move_unique(from: &Path, to: &Path) -> Result<()> {
    path::check_ancestors(&from.parent().ok_or("无父目录")?.to_string_lossy(), false)?;
    path::check_ancestors(&to.parent().ok_or("无父目录")?.to_string_lossy(), false)?;
    require_missing(to)?;
    native::rename_unique(from, to)
}
fn same_volume(saved: &Volume, value: &Path) -> Result<()> {
    let current = native::volume(&value.to_string_lossy())?;
    if current.guid != saved.guid
        || current.serial != saved.serial
        || current.filesystem != "NTFS"
        || !current.fixed
    {
        return Err(format!("卷离线、换卷或类型变化：{}", value.display()));
    }
    Ok(())
}
impl Lab {
    fn owner_file(&self) -> PathBuf {
        self.target_root.join(if self.marker.production.is_some() {
            format!(".cdrive-owner-{}.json", self.marker.id)
        } else {
            "target-owner.json".into()
        })
    }
    fn inventory(&self, value: &Path, cancel: &AtomicBool) -> Result<Inventory> {
        verifier::inventory_with_capacity(
            value,
            cancel,
            self.marker.production.is_some(),
            &self.capacity(),
            |_| {},
        )
    }
    fn capacity(&self) -> crate::settings::Capacity {
        self.marker
            .production
            .as_ref()
            .map_or_else(crate::settings::Capacity::legacy, |p| p.capacity.clone())
    }
    pub(crate) fn create_real(contract: crate::transaction::Contract) -> Result<Self> {
        let _lock = OperationLock::acquire()?;
        let user = native::user_context()?;
        let id = now_id()?;
        let base = Path::new(&user.profile).join(".cdrive-operations");
        path::check_ancestors(&base.to_string_lossy(), true)?;
        if missing(&base)? {
            fs::create_dir(&base).map_err(|e| e.to_string())?;
        }
        path::check_ancestors(&base.to_string_lossy(), false)?;
        let root = base.join(&id);
        let target_root = PathBuf::from(&contract.destination)
            .parent()
            .ok_or("缺少目标父目录")?
            .to_path_buf();
        contract.validate(&root, &target_root, &id, None)?;
        path::check_ancestors(&target_root.to_string_lossy(), true)?;
        fs::create_dir_all(&target_root).map_err(|e| e.to_string())?;
        path::check_ancestors(&target_root.to_string_lossy(), false)?;
        fs::create_dir(&root).map_err(|e| e.to_string())?;
        fs::create_dir(root.join("control")).map_err(|e| e.to_string())?;
        let marker = Marker {
            version: 1,
            purpose: "CDriveMigrator-Transaction-v1".into(),
            id: id.clone(),
            sid: user.sid.clone(),
            root: root.to_string_lossy().into(),
            root_id: native::directory_identity(&root.to_string_lossy())?,
            control_id: native::directory_identity(&root.join("control").to_string_lossy())?,
            target_root: target_root.to_string_lossy().into(),
            target_root_id: native::directory_identity(&target_root.to_string_lossy())?,
            source_volume: native::volume(
                &Path::new(&contract.source)
                    .parent()
                    .ok_or("缺少源父目录")?
                    .to_string_lossy(),
            )?,
            target_volume: native::volume(&contract.destination)?,
            production: Some(contract),
        };
        let operation = Self {
            root,
            target_root,
            marker,
            marker_bytes: None,
        };
        write_new(
            &operation.owner_file(),
            &TargetOwner {
                version: 1,
                id,
                sid: user.sid,
                source_root: operation.marker.root.clone(),
                target_id: operation.marker.target_root_id.clone(),
            },
        )?;
        write_new(&operation.root.join("transaction.json"), &operation.marker)?;
        operation.guard()?;
        Ok(operation)
    }
    pub(crate) fn imported_record(&self) -> Option<serde_json::Value> {
        self.marker.production.as_ref()?.legacy_record.clone()
    }
    pub(crate) fn initialize_imported(
        &self,
        original_id: DirectoryIdentity,
        target_id: DirectoryIdentity,
        link_id: DirectoryIdentity,
    ) -> Result<()> {
        let _lock = OperationLock::acquire()?;
        let contract = self.marker.production.as_ref().ok_or("缺少生产契约")?;
        if contract.legacy_record.is_none() {
            return Err("不是历史还原事务".into());
        }
        let mut state = State {
            version: 1,
            id: self.marker.id.clone(),
            revision: 0,
            phase: Phase::Migrated,
            original_id,
            target_id: Some(target_id),
            link_id: Some(link_id),
            stage_id: None,
            baseline: contract.baseline.clone(),
            restore_baseline: None,
            ledger_before: contract.ledger_fingerprint,
            ledger_after: contract.ledger_fingerprint,
            may_have_published: true,
            restore_may_have_published: false,
            last_error: None,
            retained_copies: vec![],
        };
        self.ensure_link(&state)?;
        state.link_id.as_ref().ok_or("缺少联接身份")?;
        require_directory(
            &self.target(),
            state.target_id.as_ref().ok_or("目标身份缺失")?,
        )?;
        if manifest::load(&self.ledger())?.fingerprint != contract.ledger_fingerprint {
            return Err("历史账本已变化".into());
        }
        self.save(&mut state, &mut None)
    }
    pub(crate) fn summary_real_fast(root: &Path) -> Result<Summary> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct LightContract {
            source: String,
            destination: String,
            #[allow(dead_code)]
            ledger: String,
            #[allow(dead_code)]
            name: String,
            #[allow(dead_code)]
            bucket: String,
            #[allow(dead_code)]
            created_at: String,
            #[allow(dead_code)]
            source_id: DirectoryIdentity,
            #[allow(dead_code)]
            parent_id: DirectoryIdentity,
            #[allow(dead_code)]
            baseline: verifier::InventoryCheck,
            #[allow(dead_code)]
            ledger_fingerprint: Option<[u8; 32]>,
            #[serde(default = "crate::settings::Capacity::legacy")]
            capacity: crate::settings::Capacity,
            #[serde(default)]
            #[allow(dead_code)]
            target_base: Option<String>,
            #[serde(default)]
            #[allow(dead_code)]
            legacy_record: Option<serde::de::IgnoredAny>,
        }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct LightMarker {
            version: u32,
            purpose: String,
            id: String,
            sid: String,
            root: String,
            root_id: DirectoryIdentity,
            control_id: DirectoryIdentity,
            target_root: String,
            target_root_id: DirectoryIdentity,
            source_volume: Volume,
            target_volume: Volume,
            #[serde(default)]
            production: Option<LightContract>,
        }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct LightState {
            version: u32,
            id: String,
            #[allow(dead_code)]
            revision: u64,
            phase: Phase,
            #[allow(dead_code)]
            original_id: DirectoryIdentity,
            #[allow(dead_code)]
            target_id: Option<DirectoryIdentity>,
            #[allow(dead_code)]
            link_id: Option<DirectoryIdentity>,
            #[allow(dead_code)]
            stage_id: Option<DirectoryIdentity>,
            #[allow(dead_code)]
            baseline: verifier::InventoryCheck,
            #[serde(default)]
            #[allow(dead_code)]
            restore_baseline: Option<verifier::InventoryCheck>,
            #[allow(dead_code)]
            ledger_before: Option<[u8; 32]>,
            #[allow(dead_code)]
            ledger_after: Option<[u8; 32]>,
            may_have_published: bool,
            restore_may_have_published: bool,
            last_error: Option<String>,
            #[serde(default)]
            retained_copies: Vec<String>,
        }

        path::check_ancestors(&root.to_string_lossy(), false)?;
        let raw = read_bytes_limit(
            &root.join("transaction.json"),
            crate::settings::MAX_MARKER_BYTES,
        )?;
        let marker: LightMarker =
            serde_json::from_slice(&raw).map_err(|e| format!("状态损坏，禁止猜测恢复：{e}"))?;
        let contract = marker.production.as_ref().ok_or("真实事务归属不符")?;
        contract.capacity.validate()?;
        contract.baseline.validate(&contract.capacity)?;
        if marker.version != 1
            || marker.purpose != "CDriveMigrator-Transaction-v1"
            || marker.sid != native::user_context()?.sid
            || path::key(&marker.root)? != path::key(&root.to_string_lossy())?
        {
            return Err("真实事务归属不符".into());
        }
        let target_root = PathBuf::from(&marker.target_root);
        require_directory(root, &marker.root_id)?;
        require_directory(&root.join("control"), &marker.control_id)?;
        require_directory(&target_root, &marker.target_root_id)?;
        same_volume(&marker.source_volume, root)?;
        same_volume(&marker.target_volume, &target_root)?;
        let owner: TargetOwner =
            read_json(&target_root.join(format!(".cdrive-owner-{}.json", marker.id)))?;
        if owner.version != 1
            || owner.id != marker.id
            || owner.sid != marker.sid
            || owner.source_root != marker.root
            || owner.target_id != marker.target_root_id
        {
            return Err("目标实验室归属不匹配".into());
        }

        let state_file = root.join("control/state.json");
        let state = if missing(&state_file)? {
            if !missing(&root.join("control/execution-started.json"))? {
                return Err("执行标记存在但状态文件缺失，请保留现场人工核对".into());
            }
            None
        } else {
            let bytes = read_bytes_limit(&state_file, contract.capacity.state_bytes())?;
            let state: LightState = serde_json::from_slice(&bytes)
                .map_err(|e| format!("状态损坏，禁止猜测恢复：{e}"))?;
            state.baseline.validate(&contract.capacity)?;
            if let Some(baseline) = &state.restore_baseline {
                baseline.validate(&contract.capacity)?;
            }
            if state.version != 1 || state.id != marker.id {
                return Err("状态版本或操作 ID 不匹配".into());
            }
            if state.may_have_published
                && matches!(
                    state.phase,
                    Phase::Prepared
                        | Phase::IsolateIntent
                        | Phase::SourceIsolated
                        | Phase::CopyIntent
                        | Phase::Copied
                        | Phase::Verified
                        | Phase::RolledBack
                )
            {
                return Err("公开标志与阶段冲突，需人工核对".into());
            }
            if state.restore_may_have_published
                && !matches!(
                    state.phase,
                    Phase::RestorePublishIntent
                        | Phase::RestorePublished
                        | Phase::RestoreLedgerIntent
                        | Phase::Restored
                )
            {
                return Err("还原公开标志与阶段冲突".into());
            }
            Some(state)
        };
        let phase = state.as_ref().map(|s| s.phase);
        let retained = state
            .as_ref()
            .map(|s| s.retained_copies.join("\n"))
            .unwrap_or_default();
        let source = PathBuf::from(&contract.source);
        let target = PathBuf::from(&contract.destination);
        let backup = PathBuf::from(format!("{}.__migrating_bak", source.display()));
        let stage = PathBuf::from(format!("{}.__restoring_tmp", source.display()));
        let isolated = PathBuf::from(format!("{}.__restoring_src", target.display()));
        let details = format!(
            "真实目录事务 · 原始备份默认保留\n\n原位置\n{}\n\n目标\n{}\n\n原始备份（默认保留）\n{}\n\n还原暂存\n{}\n\n还原隔离源（保留）\n{}\n\n状态文件\n{}\n\n阶段：{}\n最后错误：{}\n\n此事务不删除目录树。已公开数据不会被旧备份覆盖。\n\n保留的中断副本\n{}",
            source.display(),
            target.display(),
            backup.display(),
            stage.display(),
            isolated.display(),
            state_file.display(),
            phase.map(Phase::label).unwrap_or("仅准备，尚未开始"),
            state.and_then(|s| s.last_error).unwrap_or_else(|| "无".into()),
            retained
        );
        Ok(Summary {
            root: marker.root,
            target_root: marker.target_root,
            phase,
            details,
        })
    }
    pub(crate) fn completed_state_fingerprint(root: &Path) -> Result<[u8; 32]> {
        // Cleanup authorization always uses the full contract and state reader.
        let engine = Self::open_real(root)?;
        let (state, hash) = engine.state()?;
        if !matches!(
            state.phase,
            Phase::Migrated | Phase::Restored | Phase::RolledBack | Phase::RestoreRolledBack
        ) {
            return Err("事务尚未完成，保留历史状态快照".into());
        }
        Ok(hash)
    }
    pub(crate) fn open_real(root: &Path) -> Result<Self> {
        path::check_ancestors(&root.to_string_lossy(), false)?;
        let raw = read_bytes_limit(
            &root.join("transaction.json"),
            crate::settings::MAX_MARKER_BYTES,
        )?;
        let marker_bytes = raw.len();
        let marker: Marker =
            serde_json::from_slice(&raw).map_err(|e| format!("状态损坏，禁止猜测恢复：{e}"))?;
        if marker.version != 1
            || marker.purpose != "CDriveMigrator-Transaction-v1"
            || marker.production.is_none()
            || marker.sid != native::user_context()?.sid
            || path::key(&marker.root)? != path::key(&root.to_string_lossy())?
        {
            return Err("真实事务归属不符".into());
        }
        let operation = Self {
            root: root.to_path_buf(),
            target_root: PathBuf::from(&marker.target_root),
            marker,
            marker_bytes: Some(marker_bytes),
        };
        operation.guard()?;
        Ok(operation)
    }
    pub fn create(source_base: &Path, target_base: &Path) -> Result<Self> {
        let _lock = OperationLock::acquire()?;
        for base in [source_base, target_base] {
            path::check_ancestors(&base.to_string_lossy(), false)?;
        }
        let user = native::user_context()?;
        if !user.session_matches {
            return Err("交互账户不一致，拒绝创建实验室".into());
        }
        let id = now_id()?;
        let root = source_base.join(format!("cdrive-lab-{id}"));
        let target_root = target_base.join(format!("cdrive-lab-target-{id}"));
        require_missing(&root)?;
        require_missing(&target_root)?;
        fs::create_dir(&root).map_err(|e| e.to_string())?;
        fs::create_dir(&target_root).map_err(|e| e.to_string())?;
        fs::create_dir(root.join("control")).map_err(|e| e.to_string())?;
        let source = root.join("Data");
        fs::create_dir(&source).map_err(|e| e.to_string())?;
        fs::create_dir(source.join("中文与空格")).map_err(|e| e.to_string())?;
        fs::create_dir(source.join("empty")).map_err(|e| e.to_string())?;
        fs::write(
            source.join("说明.txt"),
            "这些是新建的测试数据，不是用户原有文件。\n",
        )
        .map_err(|e| e.to_string())?;
        fs::write(source.join("zero.bin"), []).map_err(|e| e.to_string())?;
        fs::write(
            source.join("中文与空格").join("payload.bin"),
            vec![73u8; 512 * 1024],
        )
        .map_err(|e| e.to_string())?;
        let marker = Marker {
            version: 1,
            purpose: "CDriveMigrator-TestLab-v1".into(),
            id: id.clone(),
            sid: user.sid.clone(),
            root: path::normalize(&root.to_string_lossy())?,
            root_id: native::directory_identity(&root.to_string_lossy())?,
            control_id: native::directory_identity(&root.join("control").to_string_lossy())?,
            target_root: path::normalize(&target_root.to_string_lossy())?,
            target_root_id: native::directory_identity(&target_root.to_string_lossy())?,
            source_volume: native::volume(&root.to_string_lossy())?,
            target_volume: native::volume(&target_root.to_string_lossy())?,
            production: None,
        };
        same_volume(&marker.source_volume, &root)?;
        same_volume(&marker.target_volume, &target_root)?;
        write_new(
            &target_root.join("target-owner.json"),
            &TargetOwner {
                version: 1,
                id,
                sid: user.sid,
                source_root: marker.root.clone(),
                target_id: marker.target_root_id.clone(),
            },
        )?;
        write_new(&root.join("lab.json"), &marker)?;
        Self::open(&root)
    }
    pub fn open(root: &Path) -> Result<Self> {
        let root = PathBuf::from(path::normalize(&root.to_string_lossy())?);
        path::check_ancestors(&root.to_string_lossy(), false)?;
        let marker: Marker = read_json(&root.join("lab.json"))?;
        if marker.production.is_some()
            || marker.version != 1
            || marker.purpose != "CDriveMigrator-TestLab-v1"
            || marker.id.is_empty()
            || !marker.id.chars().all(|c| c.is_ascii_digit() || c == '-')
            || root.file_name().and_then(|s| s.to_str())
                != Some(&format!("cdrive-lab-{}", marker.id))
            || path::key(&marker.root)? != path::key(&root.to_string_lossy())?
            || native::user_context()?.sid != marker.sid
        {
            return Err("不是当前账户的新建测试实验室，拒绝操作".into());
        }
        let target_root = PathBuf::from(path::normalize(&marker.target_root)?);
        if target_root.file_name().and_then(|s| s.to_str())
            != Some(&format!("cdrive-lab-target-{}", marker.id))
            || path::contains(&marker.root, &marker.target_root)?
            || path::contains(&marker.target_root, &marker.root)?
        {
            return Err("实验室目标范围异常".into());
        }
        let lab = Self {
            root,
            target_root,
            marker,
            marker_bytes: None,
        };
        lab.guard()?;
        Ok(lab)
    }
    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn source(&self) -> PathBuf {
        self.marker
            .production
            .as_ref()
            .map_or_else(|| self.root.join("Data"), |p| PathBuf::from(&p.source))
    }
    pub fn target(&self) -> PathBuf {
        self.marker.production.as_ref().map_or_else(
            || self.target_root.join("Data"),
            |p| PathBuf::from(&p.destination),
        )
    }
    pub fn backup(&self) -> PathBuf {
        PathBuf::from(format!("{}.__migrating_bak", self.source().display()))
    }
    pub fn stage(&self) -> PathBuf {
        PathBuf::from(format!("{}.__restoring_tmp", self.source().display()))
    }
    pub fn isolated_target(&self) -> PathBuf {
        PathBuf::from(format!("{}.__restoring_src", self.target().display()))
    }
    pub fn state_file(&self) -> PathBuf {
        self.root.join("control/state.json")
    }
    pub fn ledger(&self) -> PathBuf {
        self.marker.production.as_ref().map_or_else(
            || self.root.join("control/manifest.json"),
            |p| PathBuf::from(&p.ledger),
        )
    }
    fn guard(&self) -> Result<()> {
        if let Some(contract) = &self.marker.production {
            contract.validate(
                &self.root,
                &self.target_root,
                &self.marker.id,
                self.marker_bytes,
            )?;
        }
        require_directory(&self.root, &self.marker.root_id)?;
        require_directory(&self.root.join("control"), &self.marker.control_id)?;
        require_directory(&self.target_root, &self.marker.target_root_id)?;
        same_volume(&self.marker.source_volume, &self.root)?;
        same_volume(&self.marker.target_volume, &self.target_root)?;
        let owner: TargetOwner = read_json(&self.owner_file())?;
        if owner.version != 1
            || owner.id != self.marker.id
            || owner.sid != self.marker.sid
            || owner.source_root != self.marker.root
            || owner.target_id != self.marker.target_root_id
        {
            return Err("目标实验室归属不匹配".into());
        }
        Ok(())
    }
    fn state(&self) -> Result<(State, [u8; 32])> {
        self.guard()?;
        let bytes = read_bytes_limit(&self.state_file(), self.capacity().state_bytes())?;
        let state: State =
            serde_json::from_slice(&bytes).map_err(|e| format!("状态损坏，禁止猜测恢复：{e}"))?;
        for inventory in std::iter::once(&state.baseline).chain(state.restore_baseline.iter()) {
            if inventory.entries.len() > self.capacity().max_entries as usize
                || (bytes.len() > self.capacity().baseline_bytes()
                    && verifier::encoded_size(inventory)? > self.capacity().baseline_bytes())
            {
                return Err("状态基线超出事务固定容量，保留现场".into());
            }
        }
        if state.version != 1 || state.id != self.marker.id {
            return Err("状态版本或操作 ID 不匹配".into());
        }
        if state.may_have_published
            && matches!(
                state.phase,
                Phase::Prepared
                    | Phase::IsolateIntent
                    | Phase::SourceIsolated
                    | Phase::CopyIntent
                    | Phase::Copied
                    | Phase::Verified
                    | Phase::RolledBack
            )
        {
            return Err("公开标志与阶段冲突，需人工核对".into());
        }
        if state.restore_may_have_published
            && !matches!(
                state.phase,
                Phase::RestorePublishIntent
                    | Phase::RestorePublished
                    | Phase::RestoreLedgerIntent
                    | Phase::Restored
            )
        {
            return Err("还原公开标志与阶段冲突".into());
        }
        Ok((state, digest(&bytes)))
    }
    fn save(&self, state: &mut State, previous: &mut Option<[u8; 32]>) -> Result<()> {
        self.guard()?;
        let actual = if missing(&self.state_file())? {
            None
        } else {
            Some(digest(&read_bytes_limit(
                &self.state_file(),
                self.capacity().state_bytes(),
            )?))
        };
        if actual != *previous {
            return Err("事务状态被外部修改，拒绝覆盖".into());
        }
        state.revision += 1;
        if verifier::encoded_size(state)? > self.capacity().state_bytes() {
            return Err("事务状态超过安全大小".into());
        }
        let bytes = serde_json::to_vec(state).map_err(|e| e.to_string())?;
        let id = now_id()?;
        let temp = self.root.join(format!("control/state-{id}.tmp"));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .map_err(|e| e.to_string())?;
        file.write_all(&bytes)
            .and_then(|()| file.sync_all())
            .map_err(|e| e.to_string())?;
        drop(file);
        let backup = previous.map(|_| self.root.join(format!("control/state-{id}.previous.json")));
        native::atomic_replace(&temp, &self.state_file(), backup.as_deref())?;
        if read_bytes_limit(&self.state_file(), self.capacity().state_bytes())? != bytes {
            return Err("状态提交回读不同".into());
        }
        *previous = Some(digest(&bytes));
        Ok(())
    }
    fn phase(
        &self,
        state: &mut State,
        previous: &mut Option<[u8; 32]>,
        phase: Phase,
        options: &RunOptions<'_>,
    ) -> Result<()> {
        state.phase = phase;
        state.last_error = None;
        self.save(state, previous)?;
        (options.progress)(&format!("{phase:?}"));
        (options.checkpoint)(&format!("{phase:?}"))
    }
    fn ensure_link(&self, state: &State) -> Result<()> {
        let (id, attrs, _) = native::entry_info(&self.source())?;
        if attrs & 0x400 == 0
            || state
                .link_id
                .as_ref()
                .is_some_and(|expected| expected != &id)
            || path::key(&native::junction_target(&self.source())?)?
                != path::key(&self.target().to_string_lossy())?
        {
            return Err("原位置不再是预期联接，保留所有副本".into());
        }
        Ok(())
    }
    fn compare_at(
        &self,
        baseline: &Inventory,
        value: &Path,
        options: &RunOptions<'_>,
    ) -> Result<()> {
        verifier::compare(baseline, &self.inventory(value, options.cancel)?)
    }
    fn record(&self, state: &State) -> Result<MigrationRecord> {
        if let Some(value) = self.imported_record() {
            return MigrationRecord::from_value(value);
        }
        let mut record = serde_json::json!({
            "Name":"Data", "Tag":"测试目录", "SrcPath":self.source().to_string_lossy(), "DstPath":self.target().to_string_lossy(),
            "BakPath":self.backup().to_string_lossy(), "BackupState":"kept", "VerifyState":"metadata",
            "Files":state.baseline.files,"Bytes":state.baseline.bytes,"Links":0,"SizeGB":state.baseline.bytes as f64/1073741824.0,
            "MigratedAt":self.marker.id,"ToolVersion":"rust-lab-0.2","LabOperationId":self.marker.id
        });
        if let Some(p) = &self.marker.production {
            let object = record.as_object_mut().ok_or("记录对象无效")?;
            object.remove("LabOperationId");
            object.insert("RustOperationId".into(), self.marker.id.clone().into());
            object.insert("Name".into(), p.name.clone().into());
            object.insert("Tag".into(), p.bucket.clone().into());
            object.insert("MigratedAt".into(), p.created_at.clone().into());
            object.insert("ToolVersion".into(), "rust-0.3".into());
        }
        MigrationRecord::from_value(record)
    }
    pub(crate) fn backup_identity(&self) -> Result<DirectoryIdentity> {
        let (state, _) = self.state()?;
        if !matches!(
            state.phase,
            Phase::Migrated | Phase::RestoreRolledBack | Phase::Restored
        ) {
            return Err("事务未完成，禁止清理备份".into());
        }
        Ok(state.original_id)
    }
    pub(crate) fn retained_backup_record(&self) -> Result<MigrationRecord> {
        let (state, _) = self.state()?;
        if self.marker.production.is_none() || state.phase != Phase::Restored {
            return Err("不是已还原的真实目录事务".into());
        }
        require_directory(
            &self.source(),
            state.stage_id.as_ref().ok_or("还原目录身份缺失")?,
        )?;
        require_directory(
            &self.isolated_target(),
            state.target_id.as_ref().ok_or("还原隔离副本身份缺失")?,
        )?;
        require_missing(&self.target())?;
        let record = self.record(&state)?;
        if self.imported_record().is_some() {
            let mut value = record.value();
            value["RustOperationId"] = self.marker.id.clone().into();
            return MigrationRecord::from_value(value);
        }
        Ok(record)
    }
    fn add_record(&self, state: &mut State) -> Result<()> {
        let store = Store::open(&self.ledger())?;
        let record = self.record(state)?;
        if store.snapshot().records.iter().any(|r| r == &record) {
            state.ledger_after = store.snapshot().fingerprint;
            return Ok(());
        }
        if store.snapshot().fingerprint != state.ledger_before {
            return Err("账本提交冲突：新目标保留，需要修复记录".into());
        }
        let mut records = store.snapshot().records.clone();
        if records.iter().any(|r| {
            path::key(r.text("SrcPath")).ok() == path::key(&self.source().to_string_lossy()).ok()
        }) {
            return Err("已有不同迁移记录，拒绝覆盖".into());
        }
        records.push(record);
        store.commit(&records)?;
        state.ledger_after = manifest::load(&self.ledger())?.fingerprint;
        Ok(())
    }
    fn remove_record(&self, state: &State) -> Result<()> {
        let store = Store::open(&self.ledger())?;
        let expected = self.record(state)?;
        if !store
            .snapshot()
            .records
            .iter()
            .any(|r| expected.matches_after_backup_cleanup(r))
        {
            if store.snapshot().records.iter().any(|r| {
                path::key(r.text("SrcPath")).ok() == path::key(expected.text("SrcPath")).ok()
            }) {
                return Err("账本记录变化，停止自动修复".into());
            }
            return Ok(());
        }
        if store.snapshot().fingerprint != state.ledger_after {
            return Err("还原账本冲突；已公开数据保持不动".into());
        }
        let records: Vec<_> = store
            .snapshot()
            .records
            .iter()
            .filter(|r| !expected.matches_after_backup_cleanup(r))
            .cloned()
            .collect();
        store.commit(&records)?;
        Ok(())
    }
    fn remember_error(
        &self,
        state: &mut State,
        previous: &mut Option<[u8; 32]>,
        error: &str,
    ) -> Result<()> {
        state.last_error = Some(error.into());
        self.save(state, previous)
    }
    fn failure_result(
        &self,
        error: &str,
        expected: Option<[u8; 32]>,
        action: FailedAction,
        options: &RunOptions<'_>,
    ) -> String {
        let location = format!("状态保留：{}", self.state_file().display());
        // Re-read the exact last committed state. Never act on an unsaved phase or
        // accept an external state edit as authority for automatic path changes.
        let (state,hash)=match self.state(){
            Ok(value)=>value,
            Err(e)=>return format!("{error}\n无法核对事务状态，未执行自动回滚：{e}\n请在恢复任务检查并保留现场。\n{location}"),
        };
        if Some(hash) != expected {
            return format!(
                "{error}\n事务状态已变化，未执行自动回滚；请在恢复任务检查。\n{location}"
            );
        }
        let eligible = match action {
            FailedAction::Migrate => {
                !state.may_have_published
                    && matches!(
                        state.phase,
                        Phase::Prepared
                            | Phase::IsolateIntent
                            | Phase::SourceIsolated
                            | Phase::CopyIntent
                            | Phase::Copied
                            | Phase::Verified
                    )
            }
            FailedAction::Restore => {
                !state.restore_may_have_published
                    && matches!(
                        state.phase,
                        Phase::Migrated
                            | Phase::RestoreRolledBack
                            | Phase::RestoreIsolateIntent
                            | Phase::RestoreSourceIsolated
                            | Phase::RestoreCopyIntent
                            | Phase::RestoreVerified
                            | Phase::RestoreUnlinkIntent
                            | Phase::RestoreLinkRemoved
                    )
            }
        };
        if !eligible {
            return format!("{error}\n已进入发布阶段或阶段不适合自动回滚；当前数据与副本保留，不用旧备份覆盖。请在恢复任务按事务状态收尾。\n{location}");
        }
        drop(state);
        (options.progress)("正在自动安全回滚，请等待原路径恢复；未删除副本");
        // A cancelled copy must not cancel the minimum work that restores its paths.
        // Recovery does not reuse the failing test checkpoint or retry copying.
        let rollback_cancel = AtomicBool::new(false);
        let rollback = RunOptions {
            cancel: &rollback_cancel,
            progress: options.progress,
            checkpoint: &no_checkpoint,
        };
        let recovered = self.recover(&rollback).and_then(|summary| {
            let valid = match action {
                FailedAction::Migrate => summary.phase == Some(Phase::RolledBack),
                FailedAction::Restore => matches!(
                    summary.phase,
                    Some(Phase::Migrated | Phase::RestoreRolledBack)
                ),
            };
            if valid {
                Ok(summary)
            } else {
                Err("恢复结果阶段与原操作不匹配".into())
            }
        });
        match recovered {
            Ok(summary)=>{
                let saved=self.state().and_then(|(mut state,hash)|self.remember_error(&mut state,&mut Some(hash),error));
                let note=match action {FailedAction::Migrate=>"已自动安全回滚，原目录已恢复；目标半成品保留。",FailedAction::Restore=>"已自动安全回滚，还原前映射与当前目标已恢复；还原暂存保留。"};
                let diagnostic=saved.err().map(|e|format!("\n回滚已完成，但错误诊断保存失败：{e}")).unwrap_or_default();
                format!("{error}\n{note}\n{}\n{location}{diagnostic}",summary.details)
            }
            Err(e)=>format!("{error}\n自动安全回滚未能完成：{e}\n保留原始备份及所有剩余副本；请在恢复任务检查，不要手动覆盖目录。\n{location}"),
        }
    }
    pub fn migrate(&self, options: &RunOptions<'_>) -> Result<Summary> {
        let _lock = OperationLock::acquire()?;
        self.guard()?;
        require_missing(&self.state_file())?;
        require_missing(&self.backup())?;
        require_missing(&self.target())?;
        require_missing(&self.stage())?;
        require_missing(&self.isolated_target())?;
        let baseline = self.inventory(&self.source(), options.cancel)?;
        if let Some(p) = &self.marker.production {
            require_directory(&self.source(), &p.source_id)?;
            verifier::compare(&p.baseline, &baseline)?;
            if manifest::load(&self.ledger())?.fingerprint != p.ledger_fingerprint {
                return Err("确认后账本已变化，请重新预检".into());
            }
        }
        self.space(&self.target_root, baseline.bytes)?;
        let mut state = State {
            version: 1,
            id: self.marker.id.clone(),
            revision: 0,
            phase: Phase::Prepared,
            original_id: native::directory_identity(&self.source().to_string_lossy())?,
            target_id: None,
            link_id: None,
            stage_id: None,
            baseline,
            restore_baseline: None,
            ledger_before: manifest::load(&self.ledger())?.fingerprint,
            ledger_after: None,
            may_have_published: false,
            restore_may_have_published: false,
            last_error: None,
            retained_copies: vec![],
        };
        let mut previous = None;
        let result = (|| {
            if self.marker.production.is_some() {
                write_new(
                    &self.root.join("control/execution-started.json"),
                    &self.marker.id,
                )?;
            }
            self.phase(&mut state, &mut previous, Phase::Prepared, options)?;
            if options.cancel.load(Ordering::Acquire) {
                return Err("任务已停止；请检查恢复状态".into());
            }
            self.phase(&mut state, &mut previous, Phase::IsolateIntent, options)?;
            require_directory(&self.source(), &state.original_id)?;
            move_unique(&self.source(), &self.backup())?;
            (options.checkpoint)("isolate_action")?;
            self.phase(&mut state, &mut previous, Phase::SourceIsolated, options)?;
            self.compare_at(&state.baseline, &self.backup(), options)?;
            self.phase(&mut state, &mut previous, Phase::CopyIntent, options)?;
            self.create_copy_root(&self.target(), &state.baseline)?;
            state.target_id = Some(native::directory_identity(
                &self.target().to_string_lossy(),
            )?);
            self.save(&mut state, &mut previous)?;
            self.copy(
                &self.backup(),
                &self.target(),
                "migrate",
                &state.baseline,
                options,
            )?;
            self.phase(&mut state, &mut previous, Phase::Copied, options)?;
            self.compare_at(&state.baseline, &self.backup(), options)?;
            self.compare_at(&state.baseline, &self.target(), options)?;
            require_missing(&self.source())?;
            self.phase(&mut state, &mut previous, Phase::Verified, options)?;
            if options.cancel.load(Ordering::Acquire) {
                return Err("公开前已停止；请检查并恢复测试目录".into());
            }
            self.publish_migration(&mut state, &mut previous, options)
        })();
        if let Err(error) = result {
            let _ = self.remember_error(&mut state, &mut previous, &error);
            drop(state);
            return Err(self.failure_result(&error, previous, FailedAction::Migrate, options));
        }
        self.summary()
    }
    fn publish_migration(
        &self,
        state: &mut State,
        previous: &mut Option<[u8; 32]>,
        options: &RunOptions<'_>,
    ) -> Result<()> {
        self.guard()?;
        require_directory(&self.backup(), &state.original_id)?;
        require_directory(
            &self.target(),
            state.target_id.as_ref().ok_or("缺少目标身份")?,
        )?;
        state.may_have_published = true;
        self.phase(state, previous, Phase::PublishIntent, options)?;
        require_missing(&self.source())?;
        state.link_id = Some(native::create_junction(&self.source(), &self.target())?);
        (options.checkpoint)("publish_action")?;
        self.phase(state, previous, Phase::Published, options)?;
        self.ensure_link(state)?;
        self.phase(state, previous, Phase::LedgerIntent, options)?;
        self.add_record(state)?;
        (options.checkpoint)("ledger_action")?;
        self.phase(state, previous, Phase::Migrated, options)
    }
    pub fn restore(&self, options: &RunOptions<'_>) -> Result<Summary> {
        let _lock = OperationLock::acquire()?;
        let (mut state, hash) = self.state()?;
        if state.phase != Phase::Migrated
            && !(self.marker.production.is_some() && state.phase == Phase::RestoreRolledBack)
        {
            return Err("不是已完成迁移；请先检查恢复状态".into());
        }
        if self.marker.production.is_some() {
            let ledger = manifest::load(&self.ledger())?;
            let expected = self.record(&state)?;
            if let Some(record) = ledger.records.iter().find(|r| {
                path::key(r.text("SrcPath")).ok() == path::key(expected.text("SrcPath")).ok()
            }) {
                crate::cleanup::ensure_not_pending(record)?;
            }
            if !ledger
                .records
                .iter()
                .any(|r| expected.matches_after_backup_cleanup(r))
            {
                return Err("原始迁移记录已改变，拒绝还原".into());
            }
            state.ledger_after = ledger.fingerprint;
        }
        self.ensure_link(&state)?;
        state.link_id.as_ref().ok_or("缺少联接身份")?;
        require_directory(
            &self.target(),
            state.target_id.as_ref().ok_or("缺少目标身份")?,
        )?;
        self.check_restore_stage(&state)?;
        require_missing(&self.isolated_target())?;
        let current = self.inventory(&self.target(), options.cancel)?;
        self.space(&self.root, current.bytes)?;
        state.restore_baseline = Some(current);
        let mut previous = Some(hash);
        if !missing(&self.stage())? {
            let retained = self.stage_archive(&state);
            move_unique(&self.stage(), &retained)?;
            state
                .retained_copies
                .push(retained.to_string_lossy().into());
        }
        let result = (|| {
            self.phase(
                &mut state,
                &mut previous,
                Phase::RestoreIsolateIntent,
                options,
            )?;
            move_unique(&self.target(), &self.isolated_target())?;
            (options.checkpoint)("restore_isolate_action")?;
            self.phase(
                &mut state,
                &mut previous,
                Phase::RestoreSourceIsolated,
                options,
            )?;
            self.compare_at(
                state.restore_baseline.as_ref().unwrap(),
                &self.isolated_target(),
                options,
            )?;
            self.phase(&mut state, &mut previous, Phase::RestoreCopyIntent, options)?;
            self.create_copy_root(
                &self.stage(),
                state.restore_baseline.as_ref().ok_or("还原基线缺失")?,
            )?;
            state.stage_id = Some(native::directory_identity(&self.stage().to_string_lossy())?);
            self.save(&mut state, &mut previous)?;
            self.copy(
                &self.isolated_target(),
                &self.stage(),
                "restore",
                state.restore_baseline.as_ref().ok_or("还原基线缺失")?,
                options,
            )?;
            self.compare_at(
                state.restore_baseline.as_ref().unwrap(),
                &self.isolated_target(),
                options,
            )?;
            self.compare_at(
                state.restore_baseline.as_ref().unwrap(),
                &self.stage(),
                options,
            )?;
            self.phase(&mut state, &mut previous, Phase::RestoreVerified, options)?;
            self.publish_restore(&mut state, &mut previous, options)
        })();
        if let Err(error) = result {
            let _ = self.remember_error(&mut state, &mut previous, &error);
            drop(state);
            return Err(self.failure_result(&error, previous, FailedAction::Restore, options));
        }
        self.summary()
    }
    pub(crate) fn preview_restore(&self, cancel: &AtomicBool) -> Result<Summary> {
        let _lock = OperationLock::acquire()?;
        let (state, _) = self.state()?;
        if self.marker.production.is_some() {
            let expected = self.record(&state)?;
            if let Some(record) = manifest::load(&self.ledger())?
                .records
                .iter()
                .find(|r| expected.matches_after_backup_cleanup(r))
            {
                crate::cleanup::ensure_not_pending(record)?;
            }
        }
        if state.phase != Phase::Migrated
            && !(self.marker.production.is_some() && state.phase == Phase::RestoreRolledBack)
        {
            return Err("请先检查并恢复未完成事务".into());
        }
        self.ensure_link(&state)?;
        state.link_id.as_ref().ok_or("缺少联接身份")?;
        require_directory(
            &self.target(),
            state.target_id.as_ref().ok_or("目标身份缺失")?,
        )?;
        self.check_restore_stage(&state)?;
        require_missing(&self.isolated_target())?;
        if !manifest::load(&self.ledger())?.records.iter().any(|r| {
            self.record(&state)
                .is_ok_and(|expected| expected.matches_after_backup_cleanup(r))
        }) {
            return Err("迁移账本记录已改变".into());
        }
        let current = self.inventory(&self.target(), cancel)?;
        self.space(&self.root, current.bytes)?;
        let mut summary = self.summary()?;
        summary.details = format!(
            "当前数据 {:.2} GiB · {} 个文件\n还原使用当前目标，原始备份及目标隔离副本保留。\n\n{}",
            current.bytes as f64 / 1073741824.0,
            current.files,
            summary.details
        );
        Ok(summary)
    }
    fn stage_archive(&self, state: &State) -> PathBuf {
        PathBuf::from(format!(
            "{}.previous-{}-{}",
            self.stage().display(),
            self.marker.id,
            state.revision
        ))
    }
    fn check_restore_stage(&self, state: &State) -> Result<()> {
        if missing(&self.stage())? {
            return Ok(());
        }
        if self.marker.production.is_none()
            || state.phase != Phase::RestoreRolledBack
            || state.retained_copies.len() >= 64
        {
            return Err("还原暂存已存在，需要人工核对".into());
        }
        require_directory(
            &self.stage(),
            state.stage_id.as_ref().ok_or("暂存身份缺失")?,
        )?;
        require_missing(&self.stage_archive(state))
    }
    fn publish_restore(
        &self,
        state: &mut State,
        previous: &mut Option<[u8; 32]>,
        options: &RunOptions<'_>,
    ) -> Result<()> {
        self.guard()?;
        if options.cancel.load(Ordering::Acquire) {
            return Err("还原公开前已停止；请检查并恢复".into());
        }
        require_directory(
            &self.stage(),
            state.stage_id.as_ref().ok_or("缺少暂存身份")?,
        )?;
        self.ensure_link(state)?;
        self.phase(state, previous, Phase::RestoreUnlinkIntent, options)?;
        native::unlink_junction(
            &self.source(),
            &self.target(),
            state.link_id.as_ref().ok_or("缺少联接身份")?,
        )?;
        (options.checkpoint)("unlink_action")?;
        self.phase(state, previous, Phase::RestoreLinkRemoved, options)?;
        state.restore_may_have_published = true;
        self.phase(state, previous, Phase::RestorePublishIntent, options)?;
        move_unique(&self.stage(), &self.source())?;
        (options.checkpoint)("restore_publish_action")?;
        self.finish_restore(state, previous, options)
    }
    fn finish_restore(
        &self,
        state: &mut State,
        previous: &mut Option<[u8; 32]>,
        options: &RunOptions<'_>,
    ) -> Result<()> {
        self.guard()?;
        require_directory(
            &self.source(),
            state.stage_id.as_ref().ok_or("缺少已公开目录身份")?,
        )?;
        self.phase(state, previous, Phase::RestorePublished, options)?;
        self.phase(state, previous, Phase::RestoreLedgerIntent, options)?;
        self.remove_record(state)?;
        (options.checkpoint)("restore_ledger_action")?;
        self.phase(state, previous, Phase::Restored, options)
    }
    pub fn recover(&self, options: &RunOptions<'_>) -> Result<Summary> {
        let _lock = OperationLock::for_recovery()?;
        if self.marker.production.is_some() && missing(&self.state_file())? {
            return self.summary();
        }
        let (mut state, hash) = self.state()?;
        let mut previous = Some(hash);
        let result = self.recover_inner(&mut state, &mut previous, options);
        if let Err(error) = result {
            let _ = self.remember_error(&mut state, &mut previous, &error);
            return Err(format!("需要人工核对，所有副本已保留：{error}"));
        }
        self.summary()
    }
    fn recover_inner(
        &self,
        state: &mut State,
        previous: &mut Option<[u8; 32]>,
        options: &RunOptions<'_>,
    ) -> Result<()> {
        self.guard()?;
        match state.phase {
            Phase::Migrated => {
                self.ensure_link(state)?;
                require_directory(
                    &self.target(),
                    state.target_id.as_ref().ok_or("目标身份缺失")?,
                )?;
                return Ok(());
            }
            Phase::Restored => {
                require_directory(
                    &self.source(),
                    state.stage_id.as_ref().ok_or("还原身份缺失")?,
                )?;
                return Ok(());
            }
            Phase::RolledBack => {
                require_directory(&self.source(), &state.original_id)?;
                return Ok(());
            }
            Phase::RestoreRolledBack => {
                self.ensure_link(state)?;
                require_directory(
                    &self.target(),
                    state.target_id.as_ref().ok_or("目标身份缺失")?,
                )?;
                return Ok(());
            }
            Phase::RestorePublishIntent | Phase::RestorePublished | Phase::RestoreLedgerIntent => {
                require_directory(
                    &self.isolated_target(),
                    state.target_id.as_ref().ok_or("隔离源身份缺失")?,
                )?;
                if missing(&self.source())? {
                    require_directory(
                        &self.stage(),
                        state.stage_id.as_ref().ok_or("暂存身份缺失")?,
                    )?;
                    self.compare_at(
                        state.restore_baseline.as_ref().ok_or("还原基线缺失")?,
                        &self.isolated_target(),
                        options,
                    )?;
                    self.compare_at(
                        state.restore_baseline.as_ref().unwrap(),
                        &self.stage(),
                        options,
                    )?;
                    move_unique(&self.stage(), &self.source())?;
                }
                return self.finish_restore(state, previous, options);
            }
            Phase::RestoreIsolateIntent
            | Phase::RestoreSourceIsolated
            | Phase::RestoreCopyIntent
            | Phase::RestoreVerified
            | Phase::RestoreUnlinkIntent
            | Phase::RestoreLinkRemoved => {
                if !missing(&self.source())? {
                    self.ensure_link(state)?;
                }
                if missing(&self.target())? {
                    require_directory(
                        &self.isolated_target(),
                        state.target_id.as_ref().ok_or("隔离源身份缺失")?,
                    )?;
                    move_unique(&self.isolated_target(), &self.target())?;
                } else {
                    require_directory(
                        &self.target(),
                        state.target_id.as_ref().ok_or("目标身份缺失")?,
                    )?;
                    require_missing(&self.isolated_target())?;
                }
                if missing(&self.source())? {
                    state.link_id = Some(native::create_junction(&self.source(), &self.target())?);
                }
                self.ensure_link(state)?;
                return self.phase(state, previous, Phase::RestoreRolledBack, options);
            }
            Phase::PublishIntent | Phase::Published | Phase::LedgerIntent => {
                require_directory(&self.backup(), &state.original_id)?;
                require_directory(
                    &self.target(),
                    state.target_id.as_ref().ok_or("目标身份缺失")?,
                )?;
                if missing(&self.source())? {
                    state.link_id = Some(native::create_junction(&self.source(), &self.target())?);
                }
                self.ensure_link(state)?;
                if state.link_id.is_none() {
                    state.link_id = Some(native::entry_info(&self.source())?.0);
                }
                self.phase(state, previous, Phase::LedgerIntent, options)?;
                self.add_record(state)?;
                return self.phase(state, previous, Phase::Migrated, options);
            }
            _ => (),
        }
        if !missing(&self.source())? {
            require_directory(&self.source(), &state.original_id)?;
            require_missing(&self.backup())?;
        } else {
            require_directory(&self.backup(), &state.original_id)?;
            move_unique(&self.backup(), &self.source())?;
        }
        if self.marker.production.is_some() {
            let archived = PathBuf::from(format!(
                "{}.__incomplete-{}",
                self.target().display(),
                self.marker.id
            ));
            if let Some(id) = &state.target_id {
                if !missing(&self.target())? {
                    require_directory(&self.target(), id)?;
                    move_unique(&self.target(), &archived)?;
                } else {
                    require_directory(&archived, id)?;
                }
                let archived = archived.to_string_lossy().to_string();
                if !state.retained_copies.contains(&archived) {
                    state.retained_copies.push(archived);
                }
            } else if !missing(&self.target())? {
                return Err("目标存在但身份尚未记录，需人工核对".into());
            }
        }
        self.phase(state, previous, Phase::RolledBack, options)
    }
    fn space(&self, location: &Path, bytes: u64) -> Result<()> {
        if native::volume(&location.to_string_lossy())?.available
            < bytes.saturating_add(1024 * 1024 * 1024)
        {
            return Err("实验室可用空间不足（预留 1 GiB）".into());
        }
        Ok(())
    }
    fn create_copy_root(&self, value: &Path, inventory: &Inventory) -> Result<()> {
        if self.marker.production.is_some() {
            let security = inventory
                .entries
                .iter()
                .find(|e| e.relative == "." && e.directory)
                .and_then(|e| e.security.as_deref())
                .ok_or("根权限基线缺失")?;
            native::create_secured(value, security, true)
        } else {
            fs::create_dir(value).map_err(|e| e.to_string())
        }
    }
    fn copy(
        &self,
        from: &Path,
        to: &Path,
        kind: &str,
        inventory: &Inventory,
        options: &RunOptions<'_>,
    ) -> Result<()> {
        if self.marker.production.is_some() {
            let mut entries: Vec<_> = inventory
                .entries
                .iter()
                .filter(|e| e.relative != ".")
                .collect();
            entries.sort_by_key(|e| (!e.directory, e.relative.matches('\\').count()));
            for entry in entries {
                if options.cancel.load(Ordering::Acquire) {
                    return Err("创建目标期间已停止".into());
                }
                for leaf in entry.relative.split('\\') {
                    path::valid_leaf(leaf)?;
                }
                native::create_secured(
                    &to.join(&entry.relative),
                    entry.security.as_deref().ok_or("条目权限基线缺失")?,
                    entry.directory,
                )?;
            }
        }
        self.guard()?;
        if options.cancel.load(Ordering::Acquire) {
            return Err("复制已停止，原始副本保留".into());
        }
        let log = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(
                self.root
                    .join(format!("control/copy-{kind}-{}.log", now_id()?)),
            )
            .map_err(|e| format!("复制日志创建失败：{e}"))?;
        let mut child = Command::new(native::robocopy_exe()?)
            .arg(from)
            .arg(to)
            .args([
                "/E",
                "/COPY:DAT",
                "/DCOPY:DAT",
                "/R:0",
                "/W:0",
                "/XJ",
                "/SL",
                "/MT:8",
                "/NP",
                "/NFL",
                "/NDL",
                "/IS",
                "/IT",
            ])
            .creation_flags(0x08000000)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log.try_clone().map_err(|e| e.to_string())?))
            .stderr(Stdio::from(log))
            .spawn()
            .map_err(|e| format!("robocopy 启动失败：{e}"))?;
        let job = match native::contain_child(&child) {
            Ok(job) => job,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
        };
        let checkpoint = (options.checkpoint)(if kind == "migrate" {
            "copy_started"
        } else {
            "restore_copy_started"
        });
        if let Err(e) = checkpoint {
            drop(job);
            let _ = child.kill();
            let _ = child.wait();
            return Err(e);
        }
        let started = Instant::now();
        let status = loop {
            if options.cancel.load(Ordering::Acquire) {
                let _ = child.kill();
                let _ = child.wait();
                return Err("复制已停止，需检查并恢复实验室".into());
            }
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => (),
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(e.to_string());
                }
            }
            (options.progress)(&format!(
                "正在复制 · 已用 {:.1} 秒（不解析 robocopy 本地化输出）",
                started.elapsed().as_secs_f64()
            ));
            std::thread::sleep(Duration::from_millis(100));
        };
        drop(job);
        match status.code() {
            Some(0..=7) => Ok(()),
            _ => Err(format!("robocopy 失败：{status}，日志和副本保留")),
        }
    }
    pub fn summary(&self) -> Result<Summary> {
        self.guard()?;
        let state = if missing(&self.state_file())? {
            if self.marker.production.is_some()
                && !missing(&self.root.join("control/execution-started.json"))?
            {
                return Err("执行标记存在但状态文件缺失，请保留现场人工核对".into());
            }
            None
        } else {
            Some(self.state()?.0)
        };
        let phase = state.as_ref().map(|s| s.phase);
        let retained = state
            .as_ref()
            .map(|s| s.retained_copies.join("\n"))
            .unwrap_or_default();
        let details = format!("仅限新建测试数据\n\n原位置\n{}\n\n目标\n{}\n\n原始备份（默认保留）\n{}\n\n还原暂存\n{}\n\n还原隔离源（保留）\n{}\n\n状态文件\n{}\n\n阶段：{:?}\n最后错误：{}\n\n此实验室不删除目录树。已公开数据不会被旧备份覆盖。", self.source().display(), self.target().display(), self.backup().display(), self.stage().display(), self.isolated_target().display(), self.state_file().display(), phase, state.and_then(|s| s.last_error).unwrap_or_else(|| "无".into()));
        let details = details.replace(
            &format!("阶段：{phase:?}"),
            &format!(
                "阶段：{}",
                phase.map(Phase::label).unwrap_or("仅准备，尚未开始")
            ),
        );
        Ok(Summary {
            root: self.marker.root.clone(),
            target_root: self.marker.target_root.clone(),
            phase,
            details: if self.marker.production.is_some() {
                format!("{details}\n\n保留的中断副本\n{retained}")
                    .replace("仅限新建测试数据", "真实目录事务 · 原始备份默认保留")
                    .replace("此实验室不删除目录树。", "此事务不删除目录树。")
            } else {
                details
            },
        })
    }
}
