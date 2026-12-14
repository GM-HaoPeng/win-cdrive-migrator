//! Explicit, resumable backup disposal and stale-ledger removal. No content baseline
//! comparison: applications may legitimately change their migrated data after use.
use crate::{
    exclusion,
    manifest::{self, MigrationRecord, Store},
    native::{self, DirectoryIdentity, OperationLock, UserContext},
    path, scanner, Result,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum Kind {
    Backup,
    Record,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
enum Step {
    Prepared,
    Deleting,
    Deleted,
    Committed,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    kind: Kind,
    record_present: bool,
    remove_link: bool,
    record: serde_json::Value,
    fingerprint: Option<[u8; 32]>,
    source_volume: String,
    target_volume: String,
    source_id: Option<DirectoryIdentity>,
    target_id: Option<DirectoryIdentity>,
    parent_id: DirectoryIdentity,
    backup_id: Option<DirectoryIdentity>,
    journal: String,
    stage: String,
    step: Step,
}
impl Plan {
    pub fn kind(&self) -> Kind {
        self.kind
    }
    pub fn description(&self) -> String {
        let r = MigrationRecord::from_value(self.record.clone()).expect("validated plan");
        match self.kind {
            Kind::Backup => format!("目录：{}\n迁移时间：{}\n原位置：{}\n迁移目标：{}\n备份：{}\n隔离清理位置：{}\n\n{}\n只删除迁移时的旧备份，不删除当前有效数据或还原隔离副本。删除不可撤销；停止仅保留尚未删除的部分。\n已核对卷 ID、目录身份、当前数据可读且非空和账本指纹。不会要求当前缓存覆盖原始基线。\n请先打开软件验证运行正常，再勾选确认。未完成清理可从同一记录重新预检继续。", r.text("Name"), r.text("MigratedAt"), r.text("SrcPath"), r.text("DstPath"), r.text("BakPath"), self.stage, if self.record_present { "C 盘联接已核对，指向账本目标。" } else { "此目录已还原；当前原位置实体目录及还原隔离副本均已核对。原账本记录已自动移除，不会重新添加。" }),
            Kind::Record => format!("目录：{}\n原位置：{}\n目标位置：{}\n备份位置：{}\n\n移除这一条过时账本记录；不删除任何实体数据目录。{}正在使用的正常映射、有待恢复数据和未完成事务禁止移除。\n提交前保存原账本副本，并再次核对状态和账本指纹。", r.text("Name"), r.text("SrcPath"), r.text("DstPath"), r.text("BakPath"), if self.remove_link { "同时仅删除已核对指向且目标/备份均缺失的失效联接外壳。" } else { "联接保持不动。" }),
        }
    }
}
fn exists(p: &Path) -> Result<bool> {
    match fs::symlink_metadata(path::extended(p)) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("路径状态不明 {}：{e}", p.display())),
    }
}
fn ledger(user: &UserContext) -> PathBuf {
    Path::new(&user.profile).join(".cdrive_migration_manifest.json")
}
fn scope(user: &UserContext, r: &MigrationRecord) -> Result<()> {
    let current = native::user_context()?;
    if !user.session_matches
        || !current.session_matches
        || path::key(&user.profile)? != path::key(&current.profile)?
    {
        return Err("会话账户不一致，禁止清理".into());
    }
    if !r.known_states() || exclusion::excluded(r.text("Name"), &[]) {
        return Err("未知状态或受保护目录，禁止清理".into());
    }
    let source = path::normalize(r.text("SrcPath"))?;
    let parent = Path::new(&source).parent().ok_or("源父目录缺失")?;
    let root = scanner::roots(&current)
        .into_iter()
        .find(|s| path::key(&s.path).ok() == path::key(&parent.to_string_lossy()).ok())
        .ok_or("记录不属于当前用户 Known Folder 直接子目录")?;
    if !source.starts_with("C:\\") {
        return Err("只允许清理当前用户 C 盘迁移记录".into());
    }
    path::check_ancestors(&parent.to_string_lossy(), false)?;
    let volume = native::volume(r.text("DstPath"))?;
    if !volume.fixed
        || volume.filesystem != "NTFS"
        || volume.guid == native::volume(&parent.to_string_lossy())?.guid
    {
        return Err("目标卷不是独立固定 NTFS 卷".into());
    }
    let base = crate::transaction::destination_base(&volume);
    let expected = base.join(root.kind.bucket()).join(r.text("Name"));
    if r.text("RustOperationId").is_empty()
        && path::key(&expected.to_string_lossy())? != path::key(r.text("DstPath"))?
    {
        return Err("目标不在标准迁移目录中".into());
    }
    if !r.text("BakPath").is_empty()
        && path::key(r.text("BakPath"))? != path::key(&format!("{source}.__migrating_bak"))?
    {
        return Err("备份不是原目录的标准同级备份，拒绝删除".into());
    }
    // Pending Rust transactions must be recovered before any ledger removal.
    if !r.text("RustOperationId").is_empty() {
        let phase = crate::transaction::Operation::from_record(r)?
            .summary()?
            .phase;
        if !matches!(
            phase,
            Some(
                crate::lab::Phase::Migrated
                    | crate::lab::Phase::RestoreRolledBack
                    | crate::lab::Phase::Restored
            )
        ) {
            return Err("事务未完成，请先恢复".into());
        }
    }
    Ok(())
}
fn healthy(r: &MigrationRecord) -> Result<(DirectoryIdentity, DirectoryIdentity)> {
    let source = Path::new(r.text("SrcPath"));
    let (link, attributes, _) = native::entry_info(source)?;
    if attributes & 0x400 == 0
        || path::key(&native::junction_target(source)?)? != path::key(r.text("DstPath"))?
    {
        return Err("C 盘联接未指向账本目标，禁止清理备份".into());
    }
    let target = native::directory_identity(r.text("DstPath"))?;
    let mut entries = fs::read_dir(path::extended(Path::new(r.text("DstPath"))))
        .map_err(|e| format!("目标不可读：{e}"))?;
    entries
        .next()
        .ok_or("目标为空，保留备份")?
        .map_err(|e| e.to_string())?;
    Ok((link, target))
}
fn live_target(record: &MigrationRecord, present: bool) -> PathBuf {
    if present {
        PathBuf::from(record.text("DstPath"))
    } else {
        PathBuf::from(format!("{}.__restoring_src", record.text("DstPath")))
    }
}
fn backup_health(
    record: &MigrationRecord,
    present: bool,
) -> Result<(DirectoryIdentity, DirectoryIdentity)> {
    if present {
        return healthy(record);
    }
    let expected = crate::transaction::Operation::from_record(record)?.retained_backup_record()?;
    if expected != *record {
        return Err("保留备份与已还原事务不一致".into());
    }
    let mut entries = fs::read_dir(path::extended(Path::new(record.text("SrcPath"))))
        .map_err(|e| e.to_string())?;
    entries
        .next()
        .ok_or("已还原目录为空，保留旧备份")?
        .map_err(|e| e.to_string())?;
    Ok((
        native::directory_identity(record.text("SrcPath"))?,
        native::directory_identity(&live_target(record, false).to_string_lossy())?,
    ))
}
pub fn backup_pending(record: &MigrationRecord) -> Result<bool> {
    if !record.text("BakPath").is_empty() && exists(Path::new(record.text("BakPath")))? {
        return Ok(true);
    }
    let file = journal_path(&native::user_context()?, record)?;
    if !exists(&file)? {
        return Ok(false);
    }
    let saved = read_journal(&file)?;
    // A final log-seal failure must not resurrect a disposed backup after restore.
    Ok(!journal_finished(
        &saved,
        &manifest::load(&ledger(&native::user_context()?))?.records,
    )?)
}
fn stale(r: &MigrationRecord) -> Result<(Option<DirectoryIdentity>, bool)> {
    let source = Path::new(r.text("SrcPath"));
    if exists(source)? {
        if let Ok(id) = native::directory_identity(r.text("SrcPath")) {
            return Ok((Some(id), false));
        }
        let (id, _, _) = native::entry_info(source)?;
        if path::key(&native::junction_target(source)?)? != path::key(r.text("DstPath"))? {
            return Err("联接指向与记录不一致，禁止清理".into());
        }
        if exists(Path::new(r.text("DstPath")))?
            || (!r.text("BakPath").is_empty() && exists(Path::new(r.text("BakPath")))?)
        {
            return Err("映射仍在使用，或存在可恢复备份；先还原，禁止移除记录".into());
        }
        return Ok((Some(id), true));
    }
    if exists(Path::new(r.text("DstPath")))?
        || (!r.text("BakPath").is_empty() && exists(Path::new(r.text("BakPath")))?)
    {
        return Err("源位置缺失但仍有目标或备份，先恢复，禁止移除记录".into());
    }
    Ok((None, false))
}
fn journal_path(user: &UserContext, r: &MigrationRecord) -> Result<PathBuf> {
    let hash = Sha256::digest(path::key(r.text("SrcPath"))?.as_bytes());
    Ok(Path::new(&user.profile)
        .join(".cdrive-cleanups")
        .join(format!("{hash:x}.json")))
}
fn read_journal(file: &Path) -> Result<Plan> {
    path::check_ancestors(
        &file.parent().ok_or("清理日志无父目录")?.to_string_lossy(),
        false,
    )?;
    let meta = fs::symlink_metadata(file).map_err(|e| e.to_string())?;
    if path::is_reparse(&meta) || !meta.is_file() || meta.len() > 1024 * 1024 {
        return Err("清理日志类型或大小异常".into());
    }
    serde_json::from_slice(&fs::read(file).map_err(|e| e.to_string())?)
        .map_err(|e| format!("清理日志损坏，保留现场：{e}"))
}
fn journal_finished(saved: &Plan, records: &[MigrationRecord]) -> Result<bool> {
    if saved.step == Step::Committed {
        return Ok(true);
    }
    let original = MigrationRecord::from_value(saved.record.clone())?;
    validate_stage(&original, &saved.stage)?;
    Ok(saved.step == Step::Deleted
        && !exists(Path::new(&saved.stage))?
        && !records.contains(&original))
}
pub(crate) fn ensure_not_pending(record: &MigrationRecord) -> Result<()> {
    let user = native::user_context()?;
    let file = journal_path(&user, record)?;
    if !exists(&file)? {
        return Ok(());
    }
    let saved = read_journal(&file)?;
    if journal_finished(&saved, &manifest::load(&ledger(&user))?.records)? {
        return Ok(());
    }
    let original = MigrationRecord::from_value(saved.record)?;
    validate_stage(&original, &saved.stage)?;
    if saved.step == Step::Deleted
        && original.matches_after_backup_cleanup(record)
        && !exists(Path::new(&saved.stage))?
        && !exists(Path::new(original.text("BakPath")))?
    {
        return Ok(());
    }
    Err("存在未完成备份清理，请从同一条迁移记录重新预检并完成清理，再还原".into())
}
pub fn preview(user: &UserContext, record: &MigrationRecord, kind: Kind) -> Result<Plan> {
    let _lock = OperationLock::acquire()?;
    scope(user, record)?;
    let snapshot = manifest::load(&ledger(user))?;
    if snapshot.records.iter().any(|r| !r.known_states()) {
        return Err("账本包含未知状态记录，拒绝改写或删除备份".into());
    }
    let record_present = snapshot.records.contains(record);
    if !record_present {
        if kind != Kind::Backup
            || snapshot.records.iter().any(|r| {
                path::key(r.text("SrcPath")).ok() == path::key(record.text("SrcPath")).ok()
            })
        {
            return Err("记录已改变或已移除，请刷新迁移记录".into());
        }
        backup_health(record, false)?;
    }
    let source = Path::new(record.text("SrcPath"));
    let parent_id =
        native::directory_identity(&source.parent().ok_or("缺少父目录")?.to_string_lossy())?;
    let file = journal_path(user, record)?;
    let mut plan = Plan {
        kind,
        record_present,
        remove_link: false,
        record: record.value(),
        fingerprint: snapshot.fingerprint,
        source_volume: native::volume(&source.parent().ok_or("源父目录缺失")?.to_string_lossy())?
            .guid,
        target_volume: native::volume(record.text("DstPath"))?.guid,
        source_id: None,
        target_id: None,
        parent_id,
        backup_id: None,
        journal: file.to_string_lossy().into(),
        stage: String::new(),
        step: Step::Prepared,
    };
    if kind == Kind::Record {
        if exists(&file)? && !journal_finished(&read_journal(&file)?, &snapshot.records)? {
            return Err("存在未完成备份清理，请先继续清理".into());
        }
        (plan.source_id, plan.remove_link) = stale(record)?;
        return Ok(plan);
    }
    if record.text("BakPath").is_empty() || record.text("BackupState") == "deleted" {
        return Err("该记录没有待清理备份".into());
    }
    let expected_backup = if record.text("RustOperationId").is_empty() {
        None
    } else {
        Some(crate::transaction::Operation::from_record(record)?.backup_identity()?)
    };
    let (link, target) = backup_health(record, record_present)?;
    plan.source_id = Some(link);
    plan.target_id = Some(target);
    if exists(&file)? {
        let saved = read_journal(&file)?;
        if !journal_finished(&saved, &snapshot.records)? {
            if saved.kind != Kind::Backup
                || saved.record_present != plan.record_present
                || saved.record != plan.record
                || saved.journal != plan.journal
                || saved.source_volume != plan.source_volume
                || saved.target_volume != plan.target_volume
                || saved.source_id != plan.source_id
                || saved.target_id != plan.target_id
                || saved.parent_id != plan.parent_id
            {
                return Err("未完成清理的身份与当前记录不符，需人工核对".into());
            }
            validate_stage(record, &saved.stage)?;
            plan.stage = saved.stage;
            plan.backup_id = saved.backup_id;
            if expected_backup.is_some() && expected_backup != plan.backup_id {
                return Err("清理备份与事务原始身份不一致".into());
            }
            plan.step = saved.step;
            check_backup_location(record, &plan)?;
            return Ok(plan);
        }
    }
    plan.backup_id = Some(native::directory_identity(record.text("BakPath"))?);
    if expected_backup.is_some() && expected_backup != plan.backup_id {
        return Err("备份已被替换，禁止清理".into());
    }
    let id = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_nanos();
    plan.stage = format!(
        "{}.__cleaning-{}-{id}",
        record.text("BakPath"),
        std::process::id()
    );
    validate_stage(record, &plan.stage)?;
    if exists(Path::new(&plan.stage))? {
        return Err("清理隔离位置已存在".into());
    }
    Ok(plan)
}
fn validate_stage(record: &MigrationRecord, stage: &str) -> Result<()> {
    let prefix = format!("{}.__cleaning-", record.text("BakPath"));
    let suffix = stage.strip_prefix(&prefix).ok_or("清理隔离路径不匹配")?;
    if suffix.is_empty() || !suffix.chars().all(|c| c.is_ascii_digit() || c == '-') {
        return Err("清理隔离名称无效".into());
    }
    path::normalize(stage)?;
    Ok(())
}
fn check_backup_location(record: &MigrationRecord, plan: &Plan) -> Result<()> {
    let backup = Path::new(record.text("BakPath"));
    let stage = Path::new(&plan.stage);
    let (a, b) = (exists(backup)?, exists(stage)?);
    if a && b {
        return Err("备份与隔离副本同时存在，拒绝猜测".into());
    }
    if !a && !b {
        if matches!(plan.step, Step::Deleting | Step::Deleted) {
            return Ok(());
        }
        return Err("备份与隔离副本均缺失，状态无法确认".into());
    }
    let current = native::directory_identity(&if a { backup } else { stage }.to_string_lossy())?;
    if Some(current) != plan.backup_id {
        return Err("备份目录身份已改变，禁止清理".into());
    }
    Ok(())
}
fn save(plan: &Plan) -> Result<()> {
    let file = Path::new(&plan.journal);
    let parent = file.parent().ok_or("日志无父目录")?;
    path::check_ancestors(&parent.to_string_lossy(), true)?;
    if !exists(parent)? {
        fs::create_dir(parent).map_err(|e| e.to_string())?;
    }
    let _pins = native::pin_directories(parent)?;
    let previous = if exists(file)? {
        read_journal(file)?;
        Some(parent.join(format!(
                ".previous-{}-{}.json",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_err(|e| e.to_string())?
                    .as_nanos()
            )))
    } else {
        None
    };
    let temp = parent.join(format!(
        ".cleanup-{}-{}.tmp",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_nanos()
    ));
    let mut out = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
        .map_err(|e| e.to_string())?;
    out.write_all(&serde_json::to_vec_pretty(plan).map_err(|e| e.to_string())?)
        .and_then(|_| out.sync_all())
        .map_err(|e| e.to_string())?;
    drop(out);
    native::atomic_replace(&temp, file, previous.as_deref())
}
/// The UI must explicitly confirm the preview. Revalidation happens under both
/// operation and ledger locks; cancelled/failed disposal never claims success.
pub fn execute(
    user: &UserContext,
    plan: &Plan,
    cancel: &AtomicBool,
    progress: &dyn Fn(u64),
) -> Result<String> {
    let _lock = OperationLock::acquire()?;
    scope(user, &MigrationRecord::from_value(plan.record.clone())?)?;
    let record = MigrationRecord::from_value(plan.record.clone())?;
    if journal_path(user, &record)?.to_string_lossy() != plan.journal {
        return Err("清理日志位置不匹配".into());
    }
    let store = Store::open(&ledger(user))?;
    if store.snapshot().records.iter().any(|r| !r.known_states()) {
        return Err("账本包含未知状态，禁止清理".into());
    }
    if store.snapshot().fingerprint != plan.fingerprint
        || store.snapshot().records.contains(&record) != plan.record_present
    {
        return Err("确认后账本已改变，停止清理，请重新预检".into());
    }
    if !plan.record_present
        && store
            .snapshot()
            .records
            .iter()
            .any(|r| path::key(r.text("SrcPath")).ok() == path::key(record.text("SrcPath")).ok())
    {
        return Err("该路径已出现新的迁移记录".into());
    }
    let source = Path::new(record.text("SrcPath"));
    let parent = source.parent().ok_or("源父目录缺失")?;
    if native::volume(&parent.to_string_lossy())?.guid != plan.source_volume
        || native::volume(record.text("DstPath"))?.guid != plan.target_volume
    {
        return Err("卷 ID 改变，禁止清理".into());
    }
    let _pins = native::pin_directories(parent)?;
    if native::directory_identity(&parent.to_string_lossy())? != plan.parent_id {
        return Err("源父目录身份改变".into());
    }
    if cancel.load(Ordering::Acquire) {
        return Err("已取消，尚未清理".into());
    }
    let mut records = store.snapshot().records.clone();
    let index = records.iter().position(|r| r == &record);
    if plan.kind == Kind::Record {
        if stale(&record)? != (plan.source_id.clone(), plan.remove_link) {
            return Err("原位置在确认后改变".into());
        }
        if plan.remove_link {
            native::unlink_junction(
                source,
                Path::new(record.text("DstPath")),
                plan.source_id.as_ref().ok_or("失效联接身份缺失")?,
            )?;
        }
        records.remove(index.ok_or("记录消失")?);
        let backup = store.commit(&records)?;
        return Ok(format!(
            "已移除 1 条过时记录{}，所有实体数据目录保持原样。\n原账本副本：{}",
            if plan.remove_link {
                "及已核对的失效联接外壳"
            } else {
                ""
            },
            backup.map_or_else(|| "无".into(), |p| p.display().to_string())
        ));
    }
    validate_stage(&record, &plan.stage)?;
    let _link_pin = native::pin_entry(source, plan.source_id.as_ref().ok_or("缺少联接身份")?)?;
    let target = live_target(&record, plan.record_present);
    let _target_pins = native::pin_directories(&target)?;
    let _target_pin = native::pin_entry(&target, plan.target_id.as_ref().ok_or("缺少目标身份")?)?;
    let (source_id, target_id) = backup_health(&record, plan.record_present)?;
    if Some(source_id) != plan.source_id || Some(target_id) != plan.target_id {
        return Err("联接或目标身份改变".into());
    }
    check_backup_location(&record, plan)?;
    let mut intent = plan.clone();
    save(&intent)?; // durable intent before rename or first deletion
    if exists(Path::new(record.text("BakPath")))? {
        native::rename_unique(Path::new(record.text("BakPath")), Path::new(&intent.stage))?;
    }
    intent.step = Step::Deleting;
    save(&intent)?;
    if exists(Path::new(&intent.stage))? {
        native::delete_tree_no_follow(
            Path::new(&intent.stage),
            intent.backup_id.as_ref().ok_or("备份身份缺失")?,
            cancel,
            progress,
        )?;
    }
    intent.step = Step::Deleted;
    save(&intent)?;
    if exists(Path::new(record.text("BakPath")))? || exists(Path::new(&intent.stage))? {
        return Err("备份尚未清理完成，状态保留".into());
    }
    if let Some(index) = index {
        let mut value = record.value();
        let fields = value.as_object_mut().ok_or("记录对象无效")?;
        fields.insert("BakPath".into(), "".into());
        fields.insert("BackupState".into(), "deleted".into());
        fields.insert("BackupDeletedAt".into(), native::utc_now().into());
        records[index] = MigrationRecord::from_value(value)?;
        store
            .commit(&records)
            .map_err(|e| format!("备份已删完，但账本未提交：{e}。请从同一记录重新预检完成记账。"))?;
    }
    intent.step = Step::Committed;
    save(&intent).map_err(|e| format!("备份与账本已完成，清理日志收尾失败：{e}"))?;
    Ok(if plan.record_present { "旧备份已清理，当前目标数据和 C 盘联接保持不变；账本已标记备份删除，仍可从目标当前数据还原。" } else { "已还原目录的旧备份已清理，当前原位置数据与还原隔离副本保持不变；未重新添加迁移账本记录。" }.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        lab::{no_checkpoint, Phase, RunOptions},
        transaction::{self, Operation},
    };
    #[test]
    fn disposal_resume_no_follow_ledger_conflict_and_restore_current_data() {
        let _serial = native::serialize_operation_test();
        let unique = format!(
            "{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let root = std::env::temp_dir().join(format!("cdrive-cleanup-{unique}"));
        fs::create_dir(&root).unwrap();
        let mut user = native::user_context().unwrap();
        user.profile = root.to_string_lossy().into();
        user.local = root.join("Local").to_string_lossy().into();
        user.roaming = root.join("Roaming").to_string_lossy().into();
        fs::create_dir(&user.local).unwrap();
        fs::create_dir(&user.roaming).unwrap();
        let _user_guard = native::use_test_user(user.clone());
        let source = root.join(format!("CDriveCleanup-{unique}"));
        fs::create_dir(&source).unwrap();
        fs::create_dir(source.join("空目录")).unwrap();
        fs::write(source.join("中文.txt"), b"original").unwrap();
        let cancel = AtomicBool::new(false);
        let options = RunOptions {
            cancel: &cancel,
            progress: &|_| {},
            checkpoint: &no_checkpoint,
        };
        let candidate =
            transaction::inspect_candidate(&user, &source.to_string_lossy(), &cancel).unwrap();
        let target = native::volume("D:\\").unwrap();
        let op = Operation::prepare(&user, &candidate, &target, &cancel).unwrap();
        let summary = op.migrate(&options).unwrap();
        assert_eq!(summary.phase, Some(Phase::Migrated));
        let before = manifest::load(&ledger(&user)).unwrap().records;
        let r = before[0].clone();
        let original_ledger = fs::read(ledger(&user)).unwrap();
        let mut unknown = r.value();
        unknown["BackupState"] = "future-state".into();
        let unknown_bytes = serde_json::to_vec(&vec![unknown]).unwrap();
        fs::write(ledger(&user), &unknown_bytes).unwrap();
        assert!(preview(&user, &r, Kind::Backup).is_err());
        assert_eq!(fs::read(ledger(&user)).unwrap(), unknown_bytes);
        fs::write(ledger(&user), &original_ledger).unwrap();
        assert!(preview(&user, &r, Kind::Record).is_err());
        let first = preview(&user, &r, Kind::Backup).unwrap();
        // Confirming an old preview cannot start deletion after a ledger edit.
        OpenOptions::new()
            .append(true)
            .open(ledger(&user))
            .unwrap()
            .write_all(b"\n")
            .unwrap();
        assert!(execute(&user, &first, &cancel, &|_| {}).is_err());
        assert!(Path::new(r.text("BakPath")).exists());
        let plan = preview(&user, &r, Kind::Backup).unwrap();
        let mut bad_volume = plan.clone();
        bad_volume.target_volume = "changed".into();
        assert!(execute(&user, &bad_volume, &cancel, &|_| {}).is_err());
        let mut bad_stage = plan.clone();
        bad_stage.stage = root.join("unrelated").to_string_lossy().into();
        assert!(execute(&user, &bad_stage, &cancel, &|_| {}).is_err());
        let mut forged = r.value();
        forged["BakPath"] = root
            .join("foreign-data")
            .to_string_lossy()
            .to_string()
            .into();
        assert!(preview(
            &user,
            &MigrationRecord::from_value(forged).unwrap(),
            Kind::Backup
        )
        .is_err());
        cancel.store(true, Ordering::Release);
        assert!(execute(&user, &plan, &cancel, &|_| {}).is_err());
        assert!(!Path::new(&plan.journal).exists());
        cancel.store(false, Ordering::Release);
        // A changed live cache is normal; cleanup must not compare old contents.
        fs::remove_file(Path::new(r.text("DstPath")).join("中文.txt")).unwrap();
        fs::write(Path::new(r.text("DstPath")).join("最新缓存.txt"), b"latest").unwrap();
        let sentinel = root.join("外部数据-不得删除");
        fs::create_dir(&sentinel).unwrap();
        fs::write(sentinel.join("keep.txt"), b"sentinel").unwrap();
        native::create_junction(&Path::new(r.text("BakPath")).join("外部联接"), &sentinel).unwrap();
        let original = Path::new(r.text("BakPath")).join("中文.txt");
        let mut permissions = fs::metadata(&original).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&original, permissions).unwrap();
        assert!(execute(&user, &plan, &cancel, &|count| {
            if count == 1 {
                cancel.store(true, Ordering::Release);
            }
        })
        .is_err());
        assert!(!Path::new(r.text("BakPath")).exists());
        assert!(Path::new(&plan.stage).exists());
        assert!(op.preview_restore(&cancel).is_err());
        assert_eq!(manifest::load(&ledger(&user)).unwrap().records, before);
        cancel.store(false, Ordering::Release);
        let resume = preview(&user, &r, Kind::Backup).unwrap();
        assert_eq!(resume.stage, plan.stage);
        // Simulate interruption between final deletion and ledger commit.
        let interruption = execute(&user, &resume, &cancel, &|_| {
            if !Path::new(&resume.stage).exists() {
                OpenOptions::new()
                    .append(true)
                    .open(ledger(&user))
                    .unwrap()
                    .write_all(b"\n")
                    .unwrap();
            }
        });
        assert!(interruption.is_err());
        assert!(!Path::new(&resume.stage).exists(), "{interruption:?}");
        let finalize = preview(&user, &r, Kind::Backup).unwrap();
        execute(&user, &finalize, &cancel, &|_| {}).unwrap();
        assert_eq!(fs::read(sentinel.join("keep.txt")).unwrap(), b"sentinel");
        let cleaned = manifest::load(&ledger(&user)).unwrap().records[0].clone();
        assert_eq!(cleaned.text("BackupState"), "deleted");
        assert!(cleaned.text("BakPath").is_empty());
        assert!(r.matches_after_backup_cleanup(&cleaned));
        let mut changed = cleaned.value();
        changed["Bytes"] = 999999u64.into();
        assert!(!r.matches_after_backup_cleanup(&MigrationRecord::from_value(changed).unwrap()));
        assert!(preview(&user, &cleaned, Kind::Backup).is_err());
        op.preview_restore(&cancel).unwrap();
        op.restore(&options).unwrap();
        assert_eq!(fs::read(source.join("最新缓存.txt")).unwrap(), b"latest");
        assert!(manifest::load(&ledger(&user)).unwrap().records.is_empty());
        // Never clear readonly metadata shared with an outside hardlink.
        let hard_root = root.join("hardlink-backup");
        fs::create_dir(&hard_root).unwrap();
        let shared = root.join("shared-keep.txt");
        fs::write(&shared, b"shared").unwrap();
        fs::hard_link(&shared, hard_root.join("linked.txt")).unwrap();
        let mut permissions = fs::metadata(&shared).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&shared, permissions).unwrap();
        let identity = native::directory_identity(&hard_root.to_string_lossy()).unwrap();
        assert!(native::delete_tree_no_follow(&hard_root, &identity, &cancel, &|_| {}).is_err());
        assert!(fs::metadata(&shared).unwrap().permissions().readonly());
        assert_eq!(fs::read(&shared).unwrap(), b"shared");
        // Historical BAT records in the same scope can be removed when stale.
        let mut legacy = cleaned.value();
        legacy.as_object_mut().unwrap().remove("RustOperationId");
        legacy["FutureField"] = "retained".into();
        let legacy = MigrationRecord::from_value(legacy).unwrap();
        Store::open(&ledger(&user))
            .unwrap()
            .commit(std::slice::from_ref(&legacy))
            .unwrap();
        let stale_plan = preview(&user, &legacy, Kind::Record).unwrap();
        execute(&user, &stale_plan, &cancel, &|_| {}).unwrap();
        assert!(source.join("最新缓存.txt").exists());
        assert!(sentinel.join("keep.txt").exists());
        assert!(manifest::load(&ledger(&user)).unwrap().records.is_empty());
        assert!(!Path::new(r.text("DstPath")).exists()); // still held by restore, never deleted by cleanup
                                                         // A known broken junction is removed as a shell only, as in the BAT restore menu.
        let moved = root.join("还原数据-保留");
        native::rename_unique(&source, &moved).unwrap();
        let wrong = native::create_junction(&source, &sentinel).unwrap();
        Store::open(&ledger(&user))
            .unwrap()
            .commit(std::slice::from_ref(&legacy))
            .unwrap();
        assert!(preview(&user, &legacy, Kind::Record).is_err());
        native::unlink_junction(&source, &sentinel, &wrong).unwrap();
        let absent_target = Path::new(legacy.text("DstPath"));
        fs::create_dir(absent_target).unwrap();
        native::create_junction(&source, absent_target).unwrap();
        native::rename_unique(
            absent_target,
            &PathBuf::from(format!("{}.__test_empty", absent_target.display())),
        )
        .unwrap();
        let broken = preview(&user, &legacy, Kind::Record).unwrap();
        assert!(broken.remove_link);
        execute(&user, &broken, &cancel, &|_| {}).unwrap();
        assert!(!exists(&source).unwrap());
        assert!(moved.join("最新缓存.txt").exists());
        assert!(sentinel.join("keep.txt").exists());
        // Restore first, then dispose its retained old backup without re-adding a ledger row.
        let source2 = root.join(format!("CDriveCleanup-{unique}-retained"));
        fs::create_dir(&source2).unwrap();
        fs::write(source2.join("data.txt"), b"retained").unwrap();
        let candidate2 =
            transaction::inspect_candidate(&user, &source2.to_string_lossy(), &cancel).unwrap();
        let op2 = Operation::prepare(&user, &candidate2, &target, &cancel).unwrap();
        op2.migrate(&options).unwrap();
        op2.restore(&options).unwrap();
        let retained = op2.retained_backup_record().unwrap();
        assert!(backup_pending(&retained).unwrap());
        assert!(preview(&user, &retained, Kind::Record).is_err());
        let dispose = preview(&user, &retained, Kind::Backup).unwrap();
        assert!(!dispose.record_present);
        execute(&user, &dispose, &cancel, &|_| {}).unwrap();
        assert!(!backup_pending(&retained).unwrap());
        let mut unsealed = read_journal(Path::new(&dispose.journal)).unwrap();
        unsealed.step = Step::Deleted;
        save(&unsealed).unwrap();
        assert!(!backup_pending(&retained).unwrap());
        assert!(
            journal_finished(&unsealed, &manifest::load(&ledger(&user)).unwrap().records).unwrap()
        );
        assert!(!Path::new(retained.text("BakPath")).exists());
        assert_eq!(fs::read(source2.join("data.txt")).unwrap(), b"retained");
        assert!(live_target(&retained, false).join("data.txt").exists());
        assert!(manifest::load(&ledger(&user)).unwrap().records.is_empty());
    }
}
