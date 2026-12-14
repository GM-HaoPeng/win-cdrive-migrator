//! Production policy around the shared, retained-copy transaction engine.
use crate::settings::{Capacity, Policy};
use crate::{
    exclusion,
    lab::{Lab, Phase, RunOptions, Summary},
    manifest,
    native::{self, DirectoryIdentity, OperationLock, UserContext, Volume},
    path,
    preflight::{self, Preview},
    scanner::Candidate,
    verifier::{self, Inventory},
    Result,
};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Contract {
    pub source: String,
    pub destination: String,
    pub ledger: String,
    pub name: String,
    pub bucket: String,
    pub created_at: String,
    pub source_id: DirectoryIdentity,
    pub parent_id: DirectoryIdentity,
    pub baseline: Inventory,
    pub ledger_fingerprint: Option<[u8; 32]>,
    #[serde(default = "Capacity::legacy")]
    pub capacity: Capacity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_base: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legacy_record: Option<serde_json::Value>,
}
pub(crate) fn destination_base(volume: &Volume) -> PathBuf {
    #[cfg(test)]
    if native::test_user_active() {
        return Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .expect("workspace root")
            .join("artifacts/production-dest");
    }
    Path::new(&volume.root).join("CDriveMigrated")
}
impl Contract {
    pub(crate) fn validate(
        &self,
        root: &Path,
        target_root: &Path,
        id: &str,
        marker_bytes: Option<usize>,
    ) -> Result<()> {
        self.capacity.validate()?;
        if self.baseline.entries.len() > self.capacity.max_entries as usize
            || (marker_bytes.is_none_or(|n| n > self.capacity.baseline_bytes())
                && verifier::encoded_size(&self.baseline)? > self.capacity.baseline_bytes())
        {
            return Err("事务基线超出固定容量".into());
        }
        let user = native::user_context()?;
        if !user.session_matches
            || id.is_empty()
            || !id.chars().all(|c| c.is_ascii_digit() || c == '-')
        {
            return Err("账户或事务 ID 无效".into());
        }
        path::valid_leaf(&self.name)?;
        if exclusion::excluded(&self.name, &[]) {
            return Err("目录命中保护规则".into());
        }
        let parent = match self.bucket.as_str() {
            "UserRoot" => &user.profile,
            "Local" => &user.local,
            "Roaming" => &user.roaming,
            _ => return Err("源类别未知".into()),
        };
        let expected_source = Path::new(parent).join(&self.name);
        let expected_root = Path::new(&user.profile).join(".cdrive-operations").join(id);
        let ledger = Path::new(&user.profile).join(".cdrive_migration_manifest.json");
        let volume = native::volume(&self.destination)?;
        let base = match &self.target_base {
            Some(base) => {
                PathBuf::from(crate::settings::validate_target(base, Some(&volume))?.base)
            }
            None => destination_base(&volume),
        };
        let destination = base.join(&self.bucket).join(&self.name);
        if let Some(value) = &self.legacy_record {
            let record = manifest::MigrationRecord::from_value(value.clone())?;
            if !record.known_states()
                || !record.text("RustOperationId").is_empty()
                || path::key(record.text("SrcPath"))? != path::key(&self.source)?
                || path::key(record.text("DstPath"))? != path::key(&self.destination)?
                || record.has_extra_action()
            {
                return Err("历史事务契约与记录不一致或包含额外配置动作".into());
            }
        }
        for (a, b) in [
            (root, expected_root.as_path()),
            (Path::new(&self.source), expected_source.as_path()),
            (Path::new(&self.destination), destination.as_path()),
            (Path::new(&self.ledger), ledger.as_path()),
            (target_root, destination.parent().ok_or("目标父目录缺失")?),
        ] {
            if path::key(&a.to_string_lossy())? != path::key(&b.to_string_lossy())? {
                return Err("事务路径与用户范围不匹配".into());
            }
        }
        if !path::normalize(&self.source)?.starts_with("C:\\")
            || volume.root.eq_ignore_ascii_case("C:\\")
            || volume.guid == native::volume(parent)?.guid
            || !volume.fixed
            || volume.filesystem != "NTFS"
        {
            return Err("事务卷范围不支持".into());
        }
        if native::directory_identity(parent)? != self.parent_id {
            return Err("源父目录身份改变".into());
        }
        Ok(())
    }
}
pub struct Operation {
    engine: Lab,
}
/// Read a single candidate without widening production Known Folder policy.
pub fn inspect_candidate(
    user: &UserContext,
    source: &str,
    cancel: &AtomicBool,
) -> Result<Candidate> {
    let source = path::normalize(source)?;
    let name = Path::new(&source)
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("缺少目录名")?
        .to_owned();
    if exclusion::excluded(&name, &[]) {
        return Err("目录命中保护规则".into());
    }
    let parent = Path::new(&source).parent().ok_or("缺少父目录")?;
    let root = crate::scanner::roots(user)
        .into_iter()
        .find(|r| path::key(&r.path).ok() == path::key(&parent.to_string_lossy()).ok())
        .ok_or("必须是当前用户 Known Folder 的直接子目录")?;
    if !source.starts_with("C:\\") {
        return Err("只支持 C 盘候选目录".into());
    }
    let identity = native::directory_identity(&source)?;
    let (stats, issues) = crate::scanner::directory_stats(&source, cancel, |_| {})?;
    Ok(Candidate {
        name,
        source,
        kind: root.kind,
        identity: Some(identity),
        stats,
        issues,
    })
}
#[derive(Clone, Debug)]
pub struct Pending {
    pub root: String,
    pub summary: Result<Summary>,
}
pub fn directory(user: &UserContext) -> PathBuf {
    Path::new(&user.profile).join(".cdrive-operations")
}
pub fn discover(user: &UserContext) -> Result<Vec<Pending>> {
    discover_with_progress(user, &AtomicBool::new(false), |_| {})
}
pub fn discover_with_progress(
    user: &UserContext,
    cancel: &AtomicBool,
    mut progress: impl FnMut(u64),
) -> Result<Vec<Pending>> {
    let base = directory(user);
    path::check_ancestors(&base.to_string_lossy(), true)?;
    let entries = match fs::read_dir(&base) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e.to_string()),
    };
    let mut result = vec![];
    for entry in entries {
        if cancel.load(std::sync::atomic::Ordering::Acquire) {
            return Err("预检已停止".into());
        }
        let entry = entry.map_err(|e| e.to_string())?;
        if result.len() >= 1000 {
            return Err("事务记录过多，需人工核对".into());
        }
        let root = entry.path();
        result.push(Pending {
            root: root.to_string_lossy().into(),
            summary: Operation::open(&root).and_then(|op| op.summary()),
        });
        progress(result.len() as u64);
    }
    result.sort_by(|a, b| a.root.cmp(&b.root));
    Ok(result)
}
pub fn preview(
    user: &UserContext,
    candidate: &Candidate,
    target: &Volume,
    cancel: &AtomicBool,
) -> Result<Preview> {
    check_pending(user, cancel, |_| {})?;
    preview_item(user, candidate, target, cancel, &Policy::default(), |_| {})
}
/// Shared transaction-state check once per selected batch; no filesystem mutation.
/// Progress: selected index, phase, entries (or transaction records) examined.
pub fn preview_batch(
    user: &UserContext,
    candidates: &[Candidate],
    target: &Volume,
    cancel: &AtomicBool,
    progress: impl FnMut(usize, &'static str, u64),
) -> Vec<(String, Result<Preview>)> {
    preview_batch_with_policy(
        user,
        candidates,
        target,
        cancel,
        &Policy::default(),
        progress,
    )
}
pub fn preview_batch_with_policy(
    user: &UserContext,
    candidates: &[Candidate],
    target: &Volume,
    cancel: &AtomicBool,
    policy: &Policy,
    mut progress: impl FnMut(usize, &'static str, u64),
) -> Vec<(String, Result<Preview>)> {
    progress(0, "核对事务状态", 0);
    if let Err(error) = check_pending(user, cancel, |n| progress(0, "核对事务状态", n)) {
        return candidates
            .iter()
            .map(|c| (c.source.clone(), Err(error.clone())))
            .collect();
    }
    candidates
        .iter()
        .enumerate()
        .map(|(i, candidate)| {
            progress(i, "核对路径、卷与空间", 0);
            let result = preview_item(user, candidate, target, cancel, policy, |n| {
                progress(i, "重新统计目录", n)
            });
            progress(
                i,
                "完成当前预检",
                candidate.stats.files + candidate.stats.directories,
            );
            (candidate.source.clone(), result)
        })
        .collect()
}
fn check_pending(user: &UserContext, cancel: &AtomicBool, progress: impl FnMut(u64)) -> Result<()> {
    for pending in discover_with_progress(user, cancel, progress)? {
        let summary = pending.summary?;
        if !matches!(
            summary.phase,
            None | Some(
                Phase::Migrated | Phase::Restored | Phase::RolledBack | Phase::RestoreRolledBack
            )
        ) {
            return Err(format!("存在未完成事务，先检查并恢复：{}", pending.root));
        }
    }
    Ok(())
}
fn preview_item(
    user: &UserContext,
    candidate: &Candidate,
    target: &Volume,
    cancel: &AtomicBool,
    policy: &Policy,
    progress: impl FnMut(u64),
) -> Result<Preview> {
    let mut result =
        preflight::preview_with_policy(user, candidate, target, cancel, policy, progress)?;
    #[cfg(test)]
    if native::test_user_active() && policy.target_base.is_none() {
        let destination = destination_base(target)
            .join(candidate.kind.bucket())
            .join(&candidate.name);
        result.destination = path::normalize(&destination.to_string_lossy())?;
        path::check_ancestors(&result.destination, true)?;
        if fs::symlink_metadata(&result.destination).is_ok() {
            return Err("测试目标已存在".into());
        }
    }
    let total = result
        .bytes
        .checked_add(1024 * 1024 * 1024)
        .ok_or("容量溢出")?;
    if target.available < total {
        return Err("空间不足，须额外预留 1 GiB".into());
    }
    result.notes = vec![
        "请先退出相关软件；确认后会再次逐项预检，失败即暂停后续项目。".into(),
        "默认保留原始备份，不会立即释放 C 盘空间；还原使用目标的当前数据。".into(),
        "沿用源访问权限，并固定目标权限以避免混入目标父目录授权；不会随目标父目录权限变化自动继承。请勿同时运行 BAT 或其他迁移工具。".into(),
        "本页是基础预检；确认后、任何改名或复制之前，逐文件建立完整元数据/ADS/硬链接/Owner/Group/DACL 基线。不支持的对象或容量超限会在原目录保持不动时停止；不宣称内容哈希一致。"
            .into(),
    ];
    Ok(result)
}
pub fn check_batch(plans: &[Preview]) -> Result<()> {
    let mut bytes = 0u64;
    for (i, plan) in plans.iter().enumerate() {
        bytes = bytes.checked_add(plan.bytes).ok_or("批次容量溢出")?;
        for previous in &plans[..i] {
            if plan.target.guid != previous.target.guid
                || path::contains(&plan.source, &previous.source)?
                || path::contains(&previous.source, &plan.source)?
                || path::contains(&plan.destination, &previous.destination)?
                || path::contains(&previous.destination, &plan.destination)?
            {
                return Err("批次路径重叠或目标卷不一致".into());
            }
        }
    }
    if plans
        .iter()
        .any(|p| p.target.available < bytes.saturating_add(1024 * 1024 * 1024))
    {
        return Err("整批空间不足，须保留 1 GiB 余量".into());
    }
    Ok(())
}
impl Operation {
    pub fn preview_restore(&self, cancel: &AtomicBool) -> Result<Summary> {
        self.engine.preview_restore(cancel)
    }
    pub fn prepare(
        user: &UserContext,
        candidate: &Candidate,
        target: &Volume,
        cancel: &AtomicBool,
    ) -> Result<Self> {
        Self::prepare_with_progress(user, candidate, target, cancel, |_| {})
    }
    pub fn prepare_with_progress(
        user: &UserContext,
        candidate: &Candidate,
        target: &Volume,
        cancel: &AtomicBool,
        progress: impl FnMut(u64),
    ) -> Result<Self> {
        Self::prepare_with_policy_progress(
            user,
            candidate,
            target,
            cancel,
            &Policy::default(),
            progress,
        )
    }
    pub fn prepare_with_policy_progress(
        user: &UserContext,
        candidate: &Candidate,
        target: &Volume,
        cancel: &AtomicBool,
        policy: &Policy,
        progress: impl FnMut(u64),
    ) -> Result<Self> {
        let _lock = OperationLock::acquire()?;
        check_pending(user, cancel, |_| {})?;
        let checked = preview_item(user, candidate, target, cancel, policy, |_| {})?;
        let source_parent = Path::new(&checked.source).parent().ok_or("缺少源父目录")?;
        let ledger = Path::new(&user.profile).join(".cdrive_migration_manifest.json");
        let ledger_before = manifest::load(&ledger)?.fingerprint;
        let baseline = verifier::inventory_with_capacity(
            Path::new(&checked.source),
            cancel,
            true,
            &policy.capacity,
            progress,
        )?;
        if baseline.bytes != checked.bytes
            || baseline.files != candidate.stats.files
            || baseline.directories != candidate.stats.directories
            || baseline.links != 0
        {
            return Err("完整基线统计与预检不一致；请关闭软件后重新扫描，未执行迁移".into());
        }
        // Recheck the cheap policy after the long inventory, before creating any
        // transaction/control directory. Never reuse a preview as an execution grant.
        let final_check =
            preflight::preview_with_policy(user, candidate, target, cancel, policy, |_| {})?;
        if final_check.target.available < baseline.bytes.saturating_add(1024 * 1024 * 1024)
            || manifest::load(&ledger)?.fingerprint != ledger_before
        {
            return Err("建立完整基线期间账本或剩余空间改变；未执行迁移，请重新预检".into());
        }
        let contract = Contract {
            source: checked.source.clone(),
            destination: checked.destination,
            ledger: ledger.to_string_lossy().into(),
            name: candidate.name.clone(),
            bucket: candidate.kind.bucket().into(),
            created_at: native::utc_now(),
            source_id: native::directory_identity(&checked.source)?,
            parent_id: native::directory_identity(&source_parent.to_string_lossy())?,
            baseline,
            ledger_fingerprint: ledger_before,
            capacity: policy.capacity.clone(),
            target_base: policy.target_base.clone(),
            legacy_record: None,
        };
        Ok(Self {
            engine: Lab::create_real(contract)?,
        })
    }
    pub fn open(root: &Path) -> Result<Self> {
        Ok(Self {
            engine: Lab::open_real(root)?,
        })
    }
    pub fn from_record(record: &manifest::MigrationRecord) -> Result<Self> {
        let user = native::user_context()?;
        let id = record.text("RustOperationId");
        if id.is_empty() {
            return Self::find_imported(record)?
                .ok_or_else(|| "历史记录尚未建立还原事务，请检查历史还原方案".into());
        }
        if !id.chars().all(|c| c.is_ascii_digit() || c == '-') {
            return Err("该历史记录没有 Rust 事务，暂只读，不能猜测还原".into());
        }
        let op = Self::open(&directory(&user).join(id))?;
        if path::key(record.text("SrcPath"))? != path::key(&op.engine.source().to_string_lossy())?
            || path::key(record.text("DstPath"))?
                != path::key(&op.engine.target().to_string_lossy())?
        {
            return Err("记录与事务路径不一致".into());
        }
        Ok(op)
    }
    pub(crate) fn find_imported(record: &manifest::MigrationRecord) -> Result<Option<Self>> {
        let user = native::user_context()?;
        let mut found = None;
        for entry in discover(&user)? {
            let op = Self::open(Path::new(&entry.root))?;
            if op
                .engine
                .imported_record()
                .is_some_and(|r| r == record.value())
            {
                if found.is_some() {
                    return Err("历史记录存在重复还原事务，请人工核对".into());
                }
                found = Some(op);
            }
        }
        Ok(found)
    }
    pub(crate) fn initialize_imported(
        &self,
        backup: DirectoryIdentity,
        target: DirectoryIdentity,
        link: DirectoryIdentity,
    ) -> Result<()> {
        self.engine.initialize_imported(backup, target, link)
    }
    pub fn root(&self) -> &Path {
        self.engine.root()
    }
    pub fn summary(&self) -> Result<Summary> {
        self.engine.summary()
    }
    pub(crate) fn backup_identity(&self) -> Result<DirectoryIdentity> {
        self.engine.backup_identity()
    }
    pub fn retained_backup_record(&self) -> Result<manifest::MigrationRecord> {
        self.engine.retained_backup_record()
    }
    pub fn migrate(&self, options: &RunOptions<'_>) -> Result<Summary> {
        self.engine.migrate(options)
    }
    pub fn restore(&self, options: &RunOptions<'_>) -> Result<Summary> {
        self.engine.restore(options)
    }
    pub fn recover(&self, options: &RunOptions<'_>) -> Result<Summary> {
        self.engine.recover(options)
    }
}
#[cfg(test)]
#[path = "transaction_tests.rs"]
mod tests;
