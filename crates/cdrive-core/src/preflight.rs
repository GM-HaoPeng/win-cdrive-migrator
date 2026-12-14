use crate::{
    exclusion, manifest,
    native::{self, UserContext, Volume},
    path,
    scanner::{self, Candidate},
    Result,
};
use std::{
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

#[derive(Clone, Debug)]
pub struct Preview {
    pub source: String,
    pub destination: String,
    pub backup: String,
    pub target: Volume,
    pub bytes: u64,
    pub notes: Vec<String>,
}
pub fn preview(
    user: &UserContext,
    candidate: &Candidate,
    selected_volume: &Volume,
    cancelled: &AtomicBool,
) -> Result<Preview> {
    preview_with_progress(user, candidate, selected_volume, cancelled, |_| {})
}
pub fn preview_with_progress(
    user: &UserContext,
    candidate: &Candidate,
    selected_volume: &Volume,
    cancelled: &AtomicBool,
    progress: impl FnMut(u64),
) -> Result<Preview> {
    preview_with_policy(
        user,
        candidate,
        selected_volume,
        cancelled,
        &crate::settings::Policy::default(),
        progress,
    )
}
pub fn preview_with_policy(
    user: &UserContext,
    candidate: &Candidate,
    selected_volume: &Volume,
    cancelled: &AtomicBool,
    policy: &crate::settings::Policy,
    progress: impl FnMut(u64),
) -> Result<Preview> {
    policy.capacity.validate()?;
    if cancelled.load(Ordering::Acquire) {
        return Err("预检已停止".into());
    }
    if !user.session_matches {
        return Err("当前进程账户与交互会话不一致；请用正确账户重新启动".into());
    }
    path::valid_leaf(&candidate.name)?;
    let root = match candidate.kind {
        scanner::RootKind::UserRoot => &user.profile,
        scanner::RootKind::Local => &user.local,
        scanner::RootKind::Roaming => &user.roaming,
    };
    let source = path::normalize(&candidate.source)?;
    let expected = path::normalize(&format!(
        "{}\\{}",
        root.trim_end_matches('\\'),
        candidate.name
    ))?;
    if path::key(&source)? != path::key(&expected)? || exclusion::excluded(&candidate.name, &[]) {
        return Err("源目录不在允许范围，或命中强制保护规则".into());
    }
    if !source.starts_with("C:\\") {
        return Err("本版只预检 C 盘中的用户目录".into());
    }
    path::check_ancestors(&source, false)?;
    if candidate.identity.as_ref() != Some(&native::directory_identity(&source)?) {
        return Err("源目录身份与扫描时不一致，请重新扫描".into());
    }
    let source_volume = native::volume(&source)?;
    let target = native::volume(&selected_volume.root)?;
    if target.guid != selected_volume.guid || target.serial != selected_volume.serial {
        return Err("目标盘身份发生变化，请重新选择".into());
    }
    if !target.fixed || target.filesystem != "NTFS" || target.guid == source_volume.guid {
        return Err("目标必须是不同于源卷的本地固定 NTFS 卷".into());
    }
    let root_bytes = target.root.as_bytes();
    if root_bytes.len() != 3 || !root_bytes[0].is_ascii_alphabetic() || &root_bytes[1..] != b":\\" {
        return Err("首版目标只支持盘符根目录".into());
    }
    let base = match &policy.target_base {
        Some(base) => crate::settings::validate_target(base, Some(&target))?.base,
        None => format!("{}CDriveMigrated", target.root),
    };
    let destination = path::normalize(
        &Path::new(&base)
            .join(candidate.kind.bucket())
            .join(&candidate.name)
            .to_string_lossy(),
    )?;
    let backup = format!("{source}.__migrating_bak");
    if path::contains(&source, &destination)? || path::contains(&destination, &source)? {
        return Err("源与目标路径重叠".into());
    }
    path::check_ancestors(&destination, true)?;
    for value in [&destination, &backup] {
        match std::fs::symlink_metadata(path::extended(Path::new(value))) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(format!("无法确认路径不存在：{value}：{e}")),
            Ok(_) => return Err(format!("路径已存在，拒绝覆盖：{value}")),
        }
    }
    let ledger_path = Path::new(&user.profile).join(".cdrive_migration_manifest.json");
    let ledger = manifest::load(&ledger_path)?;
    for record in &ledger.records {
        if !record.known_states() {
            return Err("账本含未知状态，需先核对记录".into());
        }
        if path::key(record.text("SrcPath"))? == path::key(&source)? {
            return Err("源目录已存在迁移记录，请先核对记录".into());
        }
    }
    let (stats, issues) = scanner::directory_stats(&source, cancelled, progress)?;
    if stats != candidate.stats || stats.errors != 0 || !issues.is_empty() {
        return Err("目录内容或统计已变化，或读取不完整；请关闭相关软件后重新扫描".into());
    }
    if stats.links != 0 || stats.special != 0 {
        return Err("目录含链接、稀疏/脱机/加密等特殊对象，本阶段暂不开放迁移".into());
    }
    if stats
        .files
        .saturating_add(stats.directories)
        .saturating_add(1)
        > policy.capacity.max_entries as u64
    {
        return Err(format!(
            "目录超过设置的 {} 条目上限，未执行迁移",
            policy.capacity.max_entries
        ));
    }
    if target.available < stats.bytes.saturating_add(256 * 1024 * 1024) {
        return Err("目标可用空间不足（预留 256 MiB）".into());
    }
    if candidate.identity.as_ref() != Some(&native::directory_identity(&source)?) {
        return Err("预检期间目录身份变化，请重新扫描".into());
    }
    let checked_target = native::volume(&target.root)?;
    if checked_target.guid != target.guid
        || checked_target.serial != target.serial
        || checked_target.filesystem != target.filesystem
    {
        return Err("预检期间目标卷发生变化，请重新选择磁盘".into());
    }
    path::check_ancestors(&destination, true)?;
    if cancelled.load(Ordering::Acquire) {
        return Err("预检已停止".into());
    }
    if manifest::load(&ledger_path)?.fingerprint != ledger.fingerprint {
        return Err("预检期间迁移账本发生变化，请重新检查".into());
    }
    if native::volume(&source)?.guid != source_volume.guid {
        return Err("预检期间源卷发生变化".into());
    }
    if checked_target.available < stats.bytes.saturating_add(256 * 1024 * 1024) {
        return Err("预检期间目标可用空间不足".into());
    }
    let target = checked_target;
    Ok(Preview {
        source,
        destination,
        backup,
        target,
        bytes: stats.bytes,
        notes: vec![
            "仅预览，未复制、改名或创建联接".into(),
            "正式迁移前须退出相关软件，重新核对卷与目录身份".into(),
            "默认保留源备份；迁移完成不会立即释放 C 盘空间".into(),
            "四项统计相同不能证明内容一致，真实迁移仍须完整元数据核验".into(),
        ],
    })
}
