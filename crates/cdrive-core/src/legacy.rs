//! Adopt a BAT ledger into the existing restore engine only after fresh validation.
use crate::{
    cleanup, exclusion,
    lab::{Lab, Phase, Summary},
    manifest::{self, MigrationRecord},
    native::{self, DirectoryIdentity, OperationLock},
    path, scanner,
    settings::Capacity,
    transaction::{self, Contract, Operation},
    verifier, Result,
};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

struct Checked {
    contract: Contract,
    link: DirectoryIdentity,
    target: DirectoryIdentity,
    backup: DirectoryIdentity,
}
fn check(record: &MigrationRecord, capacity: &Capacity, cancel: &AtomicBool) -> Result<Checked> {
    capacity.validate()?;
    let user = native::user_context()?;
    if !user.session_matches
        || !record.known_states()
        || !record.text("RustOperationId").is_empty()
        || record.has_extra_action()
        || exclusion::excluded(record.text("Name"), &[])
    {
        return Err("账户、历史状态或额外配置动作不受支持，未修改目录".into());
    }
    cleanup::ensure_not_pending(record)?;
    let source = path::normalize(record.text("SrcPath"))?;
    let parent = Path::new(&source).parent().ok_or("缺少源父目录")?;
    let root = scanner::roots(&user)
        .into_iter()
        .find(|r| path::key(&r.path).ok() == path::key(&parent.to_string_lossy()).ok())
        .ok_or("历史源不属于当前用户直接子目录")?;
    if !source.starts_with("C:\\") {
        return Err("历史源必须位于当前用户 C 盘".into());
    }
    path::check_ancestors(&parent.to_string_lossy(), false)?;
    let destination = path::normalize(record.text("DstPath"))?;
    let volume = native::volume(&destination)?;
    if !volume.fixed || volume.filesystem != "NTFS" || volume.root.eq_ignore_ascii_case("C:\\") {
        return Err("历史目标卷不受支持".into());
    }
    let expected = transaction::destination_base(&volume)
        .join(root.kind.bucket())
        .join(record.text("Name"));
    if path::key(&expected.to_string_lossy())? != path::key(&destination)? {
        return Err("历史目标不在标准迁移路径".into());
    }
    path::check_ancestors(&destination, false)?;
    let (link, attributes, _) = native::entry_info(Path::new(&source))?;
    if attributes & 0x400 == 0
        || path::key(&native::junction_target(Path::new(&source))?)? != path::key(&destination)?
    {
        return Err("原位置不是指向历史目标的联接".into());
    }
    let backup_path = format!("{source}.__migrating_bak");
    if !record.text("BakPath").is_empty()
        && path::key(record.text("BakPath"))? != path::key(&backup_path)?
    {
        return Err("历史备份路径异常".into());
    }
    let backup = match fs::symlink_metadata(path::extended(Path::new(&backup_path))) {
        Ok(_) => native::directory_identity(&backup_path)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => link.clone(),
        Err(e) => return Err(e.to_string()),
    };
    for p in [
        format!("{source}.__restoring_tmp"),
        format!("{destination}.__restoring_src"),
    ] {
        match fs::symlink_metadata(path::extended(Path::new(&p))) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            _ => return Err("已有还原暂存或隔离副本，请先恢复旧任务".into()),
        }
    }
    let ledger = Path::new(&user.profile).join(".cdrive_migration_manifest.json");
    let snapshot = manifest::load(&ledger)?;
    if !snapshot.records.contains(record) {
        return Err("历史记录已经变化".into());
    }
    let target = native::directory_identity(&destination)?;
    let baseline =
        verifier::inventory_with_capacity(Path::new(&destination), cancel, true, capacity, |_| {})?;
    let source_volume = native::volume(&parent.to_string_lossy())?;
    let reserve = (baseline.bytes / 10).max(512 * 1024 * 1024);
    if source_volume.available < baseline.bytes.saturating_add(reserve) {
        return Err("C 盘还原空间不足，需保留至少 10% 或 512 MiB 余量".into());
    }
    if cancel.load(Ordering::Acquire) {
        return Err("历史还原检查已停止".into());
    }
    Ok(Checked {
        contract: Contract {
            source: source.clone(),
            destination,
            ledger: ledger.to_string_lossy().into(),
            name: record.text("Name").into(),
            bucket: root.kind.bucket().into(),
            created_at: record.text("MigratedAt").into(),
            source_id: link.clone(),
            parent_id: native::directory_identity(&parent.to_string_lossy())?,
            baseline,
            ledger_fingerprint: snapshot.fingerprint,
            capacity: capacity.clone(),
            target_base: None,
            legacy_record: Some(record.value()),
        },
        link,
        target,
        backup,
    })
}
pub fn preview(
    record: &MigrationRecord,
    capacity: &Capacity,
    cancel: &AtomicBool,
) -> Result<Summary> {
    let _lock = OperationLock::acquire()?;
    if let Some(op) = Operation::find_imported(record)? {
        if op.summary()?.phase.is_some() {
            return op.preview_restore(cancel);
        }
    }
    let c = check(record, capacity, cancel)?;
    Ok(Summary { root: String::new(), target_root: c.contract.destination.clone(), phase: Some(Phase::Migrated), details: format!("历史 BAT 迁移还原\n原位置：{}\n当前目标：{}\n{} 个文件，{} 字节\n\n从当前目标复制最新数据回 C 盘，完整核验后再切换路径。无需旧备份或 robocopy 文本日志；已有备份和目标隔离副本保留。确认时重新检查并建立可恢复事务；额外配置动作不自动处理。", c.contract.source, c.contract.destination, c.contract.baseline.files, c.contract.baseline.bytes) })
}
pub fn prepare(
    record: &MigrationRecord,
    capacity: &Capacity,
    cancel: &AtomicBool,
) -> Result<Operation> {
    let _lock = OperationLock::acquire()?;
    // Reuse a prior adoption after interruption; never create competing journals.
    if let Some(op) = Operation::find_imported(record)? {
        if op.summary()?.phase.is_none() {
            let c = check(record, capacity, cancel)?;
            op.initialize_imported(c.backup, c.target, c.link)?;
        }
        return Ok(op);
    }
    let user = native::user_context()?;
    for entry in transaction::discover(&user)? {
        let summary = entry.summary?;
        if summary.phase.is_some_and(|p| {
            !matches!(
                p,
                Phase::Migrated | Phase::Restored | Phase::RolledBack | Phase::RestoreRolledBack
            )
        }) {
            return Err("存在未完成事务，请先处理恢复任务".into());
        }
    }
    let c = check(record, capacity, cancel)?;
    let source_parent = PathBuf::from(&c.contract.source)
        .parent()
        .ok_or("缺少源父目录")?
        .to_path_buf();
    let _source_pins = native::pin_directories(&source_parent)?;
    let _link_pin = native::pin_entry(Path::new(&c.contract.source), &c.link)?;
    let _target_pin = native::pin_entry(Path::new(&c.contract.destination), &c.target)?;
    let engine = Lab::create_real(c.contract)?;
    engine.initialize_imported(c.backup, c.target, c.link)?;
    Operation::open(engine.root())
}
