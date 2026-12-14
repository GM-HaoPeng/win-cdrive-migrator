//! Allowlisted cache snapshots. Deletion is file-only, bounded and never follows links.
use crate::{
    native::{self, DirectoryIdentity, OperationLock, UserContext},
    path, Result,
};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};
#[derive(Clone, Debug)]
struct File {
    path: PathBuf,
    id: DirectoryIdentity,
    bytes: u64,
    modified: u64,
}
#[derive(Clone, Debug)]
struct Root {
    path: PathBuf,
    id: DirectoryIdentity,
    operation_state: Option<[u8; 32]>,
}
#[derive(Clone, Debug)]
pub struct Category {
    pub name: String,
    pub note: String,
    pub bytes: u64,
    pub count: usize,
    roots: Vec<Root>,
    files: Vec<File>,
}
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub categories: Vec<Category>,
    pub issues: Vec<String>,
    profile: String,
    ledger_fingerprint: Option<[u8; 32]>,
}
#[derive(Clone, Debug)]
pub struct Plan {
    snapshot: Snapshot,
    selected: Vec<usize>,
}
impl Plan {
    pub fn description(&self) -> String {
        let mut text=String::from("删除不可撤销。只删除本次扫描列出的文件；保留目录结构。关闭相关应用，Windows 更新期间不要清理更新缓存。文件占用、发生变化、链接或身份异常均跳过。迁移账本、恢复状态和迁移目标不属于清理范围。\n\n");
        for i in &self.selected {
            let c = &self.snapshot.categories[*i];
            text.push_str(&format!(
                "{} · {} 个文件 · {} 字节\n{}\n",
                c.name, c.count, c.bytes, c.note
            ));
            for root in &c.roots {
                text.push_str(&format!("  {}\n", root.path.display()));
            }
        }
        text
    }
}
pub fn plan(snapshot: &Snapshot, selected: &[usize], keep_logs: bool) -> Result<Plan> {
    if selected.is_empty() || selected.iter().any(|i| *i >= snapshot.categories.len()) {
        return Err("请先勾选有效类别".into());
    }
    let mut snapshot = snapshot.clone();
    if keep_logs {
        for c in &mut snapshot.categories {
            if c.name == "迁移与还原日志" {
                c.files.sort_by_key(|f| std::cmp::Reverse(f.modified));
                c.files = c.files.iter().skip(5).cloned().collect();
                c.count = c.files.len();
                c.bytes = c.files.iter().map(|f| f.bytes).sum();
                c.note.push_str("；保留本次扫描最新 5 份日志");
            }
        }
    }
    Ok(Plan {
        snapshot,
        selected: selected.to_vec(),
    })
}
fn add(map: &mut Roots, index: usize, name: &str, note: &str, p: PathBuf, flat: bool) {
    map.entry(index)
        .or_insert_with(|| (name.into(), note.into(), vec![]))
        .2
        .push((p, flat));
}
fn windows_directory() -> Result<PathBuf> {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetWindowsDirectoryW(buffer: *mut u16, size: u32) -> u32;
    }
    let mut buffer = vec![0u16; 32768];
    let n = unsafe { GetWindowsDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    if n == 0 || n >= buffer.len() {
        return Err("无法读取 Windows 目录".into());
    }
    Ok(PathBuf::from(
        String::from_utf16(&buffer[..n]).map_err(|e| e.to_string())?,
    ))
}
pub fn scan(user: &UserContext, cancel: &AtomicBool, progress: &dyn Fn(u64)) -> Result<Snapshot> {
    let current = native::user_context()?;
    if !user.session_matches
        || !current.session_matches
        || path::key(&user.profile)? != path::key(&current.profile)?
    {
        return Err("会话用户不一致".into());
    }
    let local = Path::new(&user.local);
    let mut map = BTreeMap::new();
    for root in [&user.local, &user.roaming] {
        path::check_ancestors(root, false)?;
        for entry in fs::read_dir(path::extended(Path::new(root))).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let name = entry.file_name().to_string_lossy().to_lowercase();
            if name.ends_with("-updater") || name == "squirreltemp" {
                add(
                    &mut map,
                    0,
                    "软件更新包与安装缓存",
                    "历史安装包；请先关闭更新程序",
                    Path::new(root).join(entry.file_name()),
                    false,
                );
            }
        }
    }
    add(
        &mut map,
        0,
        "软件更新包与安装缓存",
        "历史安装包；请先关闭更新程序",
        local.join("JetBrains/Toolbox/download"),
        false,
    );
    add(
        &mut map,
        1,
        "用户临时文件",
        "当前用户 Local\\Temp；占用文件跳过",
        local.join("Temp"),
        false,
    );
    let windows = windows_directory()?;
    add(
        &mut map,
        2,
        "Windows 系统临时文件",
        "权限不足或占用文件跳过",
        windows.join("Temp"),
        false,
    );
    add(
        &mut map,
        3,
        "崩溃转储日志",
        "删除后失去相应闪退或蓝屏诊断资料",
        local.join("CrashDumps"),
        false,
    );
    add(
        &mut map,
        3,
        "崩溃转储日志",
        "删除后失去相应闪退或蓝屏诊断资料",
        windows.join("Minidump"),
        false,
    );
    for browser in [
        "Google/Chrome/User Data",
        "Microsoft/Edge/User Data",
        "BraveSoftware/Brave-Browser/User Data",
    ] {
        let root = local.join(browser);
        if path::check_ancestors(&root.to_string_lossy(), false).is_err() {
            continue;
        }
        if let Ok(entries) = fs::read_dir(path::extended(&root)) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name == "Default" || name.starts_with("Profile ") {
                    for sub in ["Cache/Cache_Data", "Code Cache", "GPUCache"] {
                        add(
                            &mut map,
                            4,
                            "浏览器静态缓存",
                            "Chrome / Edge / Brave；不包含 Cookie、密码、书签或历史",
                            root.join(entry.file_name()).join(sub),
                            false,
                        );
                    }
                }
            }
        }
    }
    add(
        &mut map,
        5,
        "Windows 更新下载缓存",
        "只清 Download，不动 DataStore；更新安装期间勿清理",
        windows.join("SoftwareDistribution/Download"),
        false,
    );
    for sub in [
        "D3DSCache",
        "NVIDIA/DXCache",
        "NVIDIA/GLCache",
        "AMD/DxCache",
    ] {
        add(
            &mut map,
            6,
            "显卡与 DirectX 着色器缓存",
            "系统会重建；下次运行可能重新编译",
            local.join(sub),
            false,
        );
    }
    add(
        &mut map,
        7,
        "Windows 缩略图缓存",
        "仅 thumbcache_*.db，系统按需重建",
        local.join("Microsoft/Windows/Explorer"),
        true,
    );
    add(
        &mut map,
        8,
        "迁移与还原日志",
        "仅 *.log；不删除账本和恢复状态",
        Path::new(&user.profile).join(".cdrive_migration_logs"),
        true,
    );
    let operations = crate::transaction::directory(user);
    if let Ok(entries) = fs::read_dir(path::extended(&operations)) {
        for entry in entries.flatten() {
            let operation_root = operations.join(entry.file_name());
            if crate::lab::Lab::summary_real_fast(&operation_root).is_ok_and(|s| {
                matches!(
                    s.phase,
                    Some(
                        crate::lab::Phase::Migrated
                            | crate::lab::Phase::Restored
                            | crate::lab::Phase::RolledBack
                            | crate::lab::Phase::RestoreRolledBack
                    )
                )
            }) {
                let control = operation_root.join("control");
                add(
                    &mut map,
                    8,
                    "迁移与还原日志",
                    "仅 *.log；不删除账本和恢复状态",
                    control.clone(),
                    true,
                );
                add(
                    &mut map,
                    9,
                    "已完成事务的历史状态快照",
                    "仅已完成/已回滚事务的 state-*.previous.json 过程备份；不动 state.json 和账本",
                    control,
                    true,
                );
            }
        }
    }
    scan_roots(user.profile.clone(), map, cancel, progress)
}
type Roots = BTreeMap<usize, (String, String, Vec<(PathBuf, bool)>)>;
#[cfg(test)]
pub(crate) fn scan_operation_snapshots(user: &UserContext, operation: &Path) -> Result<Snapshot> {
    let mut roots = BTreeMap::new();
    add(
        &mut roots,
        9,
        "已完成事务的历史状态快照",
        "测试",
        operation.join("control"),
        true,
    );
    scan_roots(
        user.profile.clone(),
        roots,
        &AtomicBool::new(false),
        &|_| {},
    )
}
fn scan_roots(
    profile: String,
    map: Roots,
    cancel: &AtomicBool,
    progress: &dyn Fn(u64),
) -> Result<Snapshot> {
    scan_roots_bounded(profile, map, cancel, progress, 50_000, 2_000_000)
}
fn scan_roots_bounded(
    profile: String,
    map: Roots,
    cancel: &AtomicBool,
    progress: &dyn Fn(u64),
    max_entries: u64,
    max_chars: usize,
) -> Result<Snapshot> {
    let ledger =
        crate::manifest::load(&Path::new(&profile).join(".cdrive_migration_manifest.json"))?;
    let mut protected = vec![Path::new(&profile)
        .join(".cdrive-operations")
        .to_string_lossy()
        .into_owned()];
    for record in &ledger.records {
        for field in ["SrcPath", "DstPath", "BakPath"] {
            if !record.text(field).is_empty() {
                protected.push(record.text(field).into());
            }
        }
        protected.push(format!("{}.__restoring_tmp", record.text("SrcPath")));
        protected.push(format!("{}.__restoring_src", record.text("DstPath")));
    }
    let protected = protected
        .iter()
        .map(|p| path::key(p))
        .collect::<Result<HashSet<_>>>()?;
    let mut snapshot = Snapshot {
        categories: vec![],
        issues: vec![],
        profile,
        ledger_fingerprint: ledger.fingerprint,
    };
    let mut seen = HashSet::new();
    let mut total = 0u64;
    for (index, (name, note, roots)) in map {
        let mut chars = 0usize;
        let mut visited = 0u64;
        let mut category = Category {
            name,
            note,
            bytes: 0,
            count: 0,
            roots: vec![],
            files: vec![],
        };
        'roots: for (root, flat) in roots {
            let operation_state = if index == 9 {
                match root
                    .parent()
                    .ok_or_else(|| "历史快照缺少所属事务".to_string())
                    .and_then(crate::lab::Lab::completed_state_fingerprint)
                {
                    Ok(hash) => Some(hash),
                    Err(e) => {
                        issue(
                            &mut snapshot.issues,
                            format!("[保留历史快照] {}：{e}", root.display()),
                        );
                        continue;
                    }
                }
            } else {
                None
            };
            if !matches!(index, 8 | 9) && protected_path(&protected, &root) {
                continue;
            }
            if matches!(
                fs::symlink_metadata(path::extended(&root)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound
            ) {
                continue;
            }
            let id = match path::check_ancestors(&root.to_string_lossy(), false)
                .and_then(|()| native::directory_identity(&root.to_string_lossy()))
            {
                Ok(id) => id,
                Err(e) => {
                    let kind = if e.contains("重解析点") {
                        "保护跳过"
                    } else {
                        "路径检查失败"
                    };
                    issue(
                        &mut snapshot.issues,
                        format!("[{kind}] {}：{e}", root.display()),
                    );
                    continue;
                }
            };
            category.roots.push(Root {
                path: root.clone(),
                id,
                operation_state,
            });
            let mut pending = vec![(root, 0)];
            while let Some((dir, depth)) = pending.pop() {
                if cancel.load(Ordering::Acquire) {
                    return Err("垃圾扫描已停止，未生成可执行清理方案".into());
                }
                if depth > 128 {
                    issue(
                        &mut snapshot.issues,
                        format!("[扫描上限] {}：目录层级超限，部分内容未扫描", dir.display()),
                    );
                    continue;
                }
                let entries = match fs::read_dir(path::extended(&dir)) {
                    Ok(v) => v,
                    Err(e) => {
                        issue(
                            &mut snapshot.issues,
                            format!("[读取目录失败] {}：{e}", dir.display()),
                        );
                        continue;
                    }
                };
                for entry in entries {
                    total += 1;
                    visited += 1;
                    if total.is_multiple_of(256) {
                        progress(total);
                    }
                    if visited > max_entries || chars > max_chars {
                        category.note.push_str(
                            "；达到本次扫描上限，仅列出部分文件；未列出内容保留，清理后可重新扫描",
                        );
                        issue(
                            &mut snapshot.issues,
                            format!(
                                "[扫描上限] {} · {}：仅列出已核对的部分文件，未扫描内容保留",
                                category.name,
                                dir.display()
                            ),
                        );
                        break 'roots;
                    }
                    if cancel.load(Ordering::Acquire) {
                        return Err("垃圾扫描已停止".into());
                    }
                    let result = (|| -> Result<()> {
                        let entry =
                            entry.map_err(|e| format!("[读取条目失败] {}：{e}", dir.display()))?;
                        let p = dir.join(entry.file_name());
                        chars += p.as_os_str().len();
                        if !matches!(index, 8 | 9) && protected_path(&protected, &p) {
                            return Ok(());
                        }
                        // Windows DirEntry caches WIN32_FIND_DATAW without following reparse points.
                        let m = entry
                            .metadata()
                            .map_err(|e| format!("[读取文件属性失败] {}：{e}", p.display()))?;
                        if path::is_reparse(&m) {
                            issue(
                                &mut snapshot.issues,
                                format!("[保护跳过] {}：不进入重解析点或链接", p.display()),
                            );
                            return Ok(());
                        }
                        if m.is_dir() {
                            if !flat {
                                pending.push((p, depth + 1));
                            }
                            return Ok(());
                        }
                        let filename = entry.file_name().to_string_lossy().to_lowercase();
                        if !m.is_file()
                            || (m.file_attributes() & (0x400 | 1) != 0)
                            || (flat
                                && ((index == 7
                                    && !(filename.starts_with("thumbcache_")
                                        && filename.ends_with(".db")))
                                    || (index == 8 && !filename.ends_with(".log"))
                                    || (index == 9
                                        && !(filename.starts_with("state-")
                                            && filename.ends_with(".previous.json")))))
                        {
                            return Ok(());
                        }
                        let (id, attrs, links) = native::entry_info_fast(&p)
                            .map_err(|e| format!("[读取对象身份失败] {}：{e}", p.display()))?;
                        if attrs & (0x400 | 1) != 0 || links != 1 {
                            return Ok(());
                        }
                        if !seen.insert((id.volume_serial, id.file_id)) {
                            return Ok(());
                        }
                        category.bytes = category.bytes.saturating_add(m.len());
                        category.files.push(File {
                            path: p,
                            id,
                            bytes: m.len(),
                            modified: m.last_write_time(),
                        });
                        Ok(())
                    })();
                    if let Err(e) = result {
                        issue(&mut snapshot.issues, e);
                    }
                }
            }
        }
        category.count = category.files.len();
        if category.count > 0 {
            snapshot.categories.push(category);
        }
    }
    progress(total);
    Ok(snapshot)
}
fn issue(issues: &mut Vec<String>, error: String) {
    if issues.len() < 40 {
        issues.push(error);
    }
}
fn protected_path(protected: &HashSet<String>, p: &Path) -> bool {
    let Ok(key) = path::key(&p.to_string_lossy()) else {
        return true;
    };
    let mut prefix = key.as_str();
    loop {
        if protected.contains(prefix) {
            return true;
        }
        if let Some((parent, _)) = prefix.rsplit_once('\\') {
            prefix = parent;
        } else {
            return false;
        }
    }
}
pub fn execute(
    user: &UserContext,
    plan: &Plan,
    cancel: &AtomicBool,
    progress: &dyn Fn(u64),
) -> Result<String> {
    let _lock = OperationLock::acquire()?;
    let current = native::user_context()?;
    if !user.session_matches
        || !current.session_matches
        || path::key(&current.profile)? != path::key(&plan.snapshot.profile)?
    {
        return Err("清理账户身份改变".into());
    }
    if crate::manifest::load(&Path::new(&current.profile).join(".cdrive_migration_manifest.json"))?
        .fingerprint
        != plan.snapshot.ledger_fingerprint
    {
        return Err("扫描后迁移账本发生变化，请重新扫描，未删除文件".into());
    }
    // Validate every transaction before deleting any file. Holding the global
    // mutation lock prevents another instance from starting restore afterwards.
    for i in &plan.selected {
        for root in &plan.snapshot.categories[*i].roots {
            if let Some(expected) = root.operation_state {
                let operation = root.path.parent().ok_or("历史快照缺少所属事务")?;
                let actual = crate::lab::Lab::completed_state_fingerprint(operation)?;
                if actual != expected {
                    return Err("扫描后事务状态发生变化，保留全部文件，请重新扫描".into());
                }
            }
        }
    }
    let mut deleted = 0u64;
    let mut bytes = 0u64;
    let mut skipped = 0u64;
    let mut errors = vec![];
    let mut stopped = false;
    for i in &plan.selected {
        let c = &plan.snapshot.categories[*i];
        for f in &c.files {
            if cancel.load(Ordering::Acquire) {
                stopped = true;
                break;
            }
            let result = (|| {
                let root = c
                    .roots
                    .iter()
                    .find(|r| f.path.starts_with(&r.path))
                    .ok_or("清理文件不在扫描根目录")?;
                if native::directory_identity(&root.path.to_string_lossy())? != root.id {
                    return Err("缓存根目录身份改变".into());
                }
                native::delete_cache_file(&f.path, &f.id, f.bytes, f.modified)
            })();
            match result {
                Ok(()) => {
                    deleted += 1;
                    bytes = bytes.saturating_add(f.bytes);
                }
                Err(e) => {
                    skipped += 1;
                    issue(&mut errors, format!("{}：{e}", f.path.display()));
                }
            }
            if (deleted + skipped).is_multiple_of(64) {
                progress(deleted);
            }
        }
        if stopped {
            break;
        }
    }
    Ok(format!("{}\n已删除 {deleted} 个文件，逻辑大小 {bytes} 字节；跳过 {skipped} 个。目录结构保留。实际释放空间以磁盘为准。\n{}",if stopped{"清理已停止，未删除部分保留"}else{"清理已完成"},errors.join("\n")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs::OpenOptions,
        os::windows::fs::OpenOptionsExt,
        time::{SystemTime, UNIX_EPOCH},
    };
    #[test]
    fn bounded_category_is_explicit_partial_snapshot_and_other_categories_continue() {
        let _serial = native::serialize_operation_test();
        let user = native::user_context().unwrap();
        let root = std::env::temp_dir().join(format!(
            "cdrive-junk-bounded-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(root.join("first")).unwrap();
        fs::create_dir(root.join("second")).unwrap();
        for i in 0..10 {
            fs::write(root.join("first").join(format!("{i}.tmp")), b"temp").unwrap();
        }
        fs::write(root.join("second/other.tmp"), b"other").unwrap();
        let mut roots = BTreeMap::new();
        add(&mut roots, 1, "用户缓存", "说明", root.join("first"), false);
        add(
            &mut roots,
            2,
            "其他缓存",
            "说明",
            root.join("second"),
            false,
        );
        let snapshot = scan_roots_bounded(
            user.profile,
            roots,
            &AtomicBool::new(false),
            &|_| {},
            5,
            100_000,
        )
        .unwrap();
        assert_eq!(snapshot.categories.len(), 2);
        assert_eq!(snapshot.categories[0].count, 5);
        assert!(snapshot.categories[0].note.contains("仅列出部分"));
        assert_eq!(snapshot.categories[1].count, 1);
        assert!(snapshot
            .issues
            .iter()
            .any(|issue| issue.contains("[扫描上限]") && issue.contains("first")));
        assert!(plan(&snapshot, &[0], true)
            .unwrap()
            .description()
            .contains("未列出内容保留"));
    }
    #[test]
    fn migration_paths_are_excluded_and_ledger_changes_invalidate_cleanup() {
        let _serial = native::serialize_operation_test();
        let mut user = native::user_context().unwrap();
        let root = std::env::temp_dir().join(format!(
            "cdrive-junk-ledger-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let cache = root.join("cache");
        fs::create_dir_all(cache.join("MigratedData")).unwrap();
        user.profile = root.to_string_lossy().into();
        let _user = native::use_test_user(user.clone());
        fs::write(cache.join("temp.bin"), b"temporary").unwrap();
        fs::write(cache.join("MigratedData/important.txt"), b"protected").unwrap();
        let record=crate::manifest::MigrationRecord::from_value(serde_json::json!({"Name":"MigratedData","Tag":"UserRoot","SrcPath":root.join("MigratedData").to_string_lossy(),"DstPath":cache.join("MigratedData").to_string_lossy()})).unwrap();
        let ledger = root.join(".cdrive_migration_manifest.json");
        crate::manifest::Store::open(&ledger)
            .unwrap()
            .commit(&[record])
            .unwrap();
        let mut roots = BTreeMap::new();
        add(&mut roots, 1, "测试缓存", "测试", cache.clone(), false);
        let cancel = AtomicBool::new(false);
        let snapshot = scan_roots(user.profile.clone(), roots, &cancel, &|_| {}).unwrap();
        assert_eq!(snapshot.categories[0].count, 1);
        let plan = plan(&snapshot, &[0], true).unwrap();
        crate::manifest::Store::open(&ledger)
            .unwrap()
            .commit(&[])
            .unwrap();
        assert!(execute(&user, &plan, &cancel, &|_| {})
            .unwrap_err()
            .contains("账本发生变化"));
        assert!(cache.join("temp.bin").exists());
        assert!(cache.join("MigratedData/important.txt").exists());
    }
    #[test]
    fn cancellation_preserves_remaining_files_and_replaced_root_is_refused() {
        let _serial = native::serialize_operation_test();
        let mut user = native::user_context().unwrap();
        let base = std::env::temp_dir().join(format!(
            "cdrive-junk-stop-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let cache = base.join("cache");
        fs::create_dir_all(&cache).unwrap();
        user.profile = base.to_string_lossy().into();
        let _user = native::use_test_user(user.clone());
        for i in 0..150 {
            fs::write(cache.join(format!("{i}.tmp")), b"temporary").unwrap();
        }
        let roots = || {
            let mut map = BTreeMap::new();
            add(&mut map, 1, "临时缓存", "测试", cache.clone(), false);
            map
        };
        let cancel = AtomicBool::new(false);
        let snapshot = scan_roots(user.profile.clone(), roots(), &cancel, &|_| {}).unwrap();
        let first = plan(&snapshot, &[0], true).unwrap();
        let result = execute(&user, &first, &cancel, &|_| {
            cancel.store(true, Ordering::Release)
        })
        .unwrap();
        assert!(result.contains("已停止"));
        assert_eq!(fs::read_dir(&cache).unwrap().count(), 86);
        cancel.store(false, Ordering::Release);
        let snapshot = scan_roots(user.profile.clone(), roots(), &cancel, &|_| {}).unwrap();
        let second = plan(&snapshot, &[0], true).unwrap();
        fs::rename(&cache, base.join("original-cache")).unwrap();
        fs::create_dir(&cache).unwrap();
        fs::write(cache.join("0.tmp"), b"new protected data").unwrap();
        let result = execute(&user, &second, &cancel, &|_| {}).unwrap();
        assert!(result.contains("根目录身份改变"));
        assert!(cache.join("0.tmp").exists());
        assert_eq!(
            fs::read_dir(base.join("original-cache")).unwrap().count(),
            86
        );
    }
    #[test]
    fn snapshot_deletes_only_unchanged_files_preserves_links_new_files_and_cancellation() {
        let _serial = native::serialize_operation_test();
        let mut user = native::user_context().unwrap();
        let root = std::env::temp_dir().join(format!(
            "cdrive-junk-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let cache = root.join("cache");
        fs::create_dir_all(cache.join("sub")).unwrap();
        let outside = root.join("Documents");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("keep.txt"), b"keep").unwrap();
        user.profile = root.to_string_lossy().into();
        let _user = native::use_test_user(user.clone());
        fs::write(cache.join("old.txt"), b"delete").unwrap();
        fs::write(cache.join("changed.txt"), b"old").unwrap();
        fs::write(cache.join("locked.txt"), b"locked").unwrap();
        fs::write(cache.join("sub/stale.txt"), b"stale").unwrap();
        fs::hard_link(outside.join("keep.txt"), cache.join("hardlink.txt")).unwrap();
        native::create_junction(&cache.join("linked"), &outside).unwrap();
        let roots = || {
            let mut map = BTreeMap::new();
            add(&mut map, 1, "测试缓存", "测试范围", cache.clone(), false);
            map
        };
        let cancel = AtomicBool::new(false);
        let snapshot = scan_roots(user.profile.clone(), roots(), &cancel, &|_| {}).unwrap();
        let plan = plan(&snapshot, &[0], true).unwrap();
        fs::write(cache.join("changed.txt"), b"new longer data").unwrap();
        assert!(snapshot
            .issues
            .iter()
            .any(|issue| issue.contains("[保护跳过]") && issue.contains("linked")));
        fs::write(cache.join("new.txt"), b"new").unwrap();
        let _locked = OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(cache.join("locked.txt"))
            .unwrap();
        cancel.store(true, Ordering::Release);
        assert!(execute(&user, &plan, &cancel, &|_| {})
            .unwrap()
            .contains("已停止"));
        assert!(cache.join("old.txt").exists());
        cancel.store(false, Ordering::Release);
        let result = execute(&user, &plan, &cancel, &|_| {}).unwrap();
        assert!(result.contains("跳过 2"), "{result}");
        assert!(!cache.join("old.txt").exists());
        assert!(!cache.join("sub/stale.txt").exists());
        assert!(cache.join("sub").is_dir());
        assert!(cache.join("new.txt").exists());
        assert!(cache.join("changed.txt").exists());
        assert!(cache.join("locked.txt").exists());
        assert_eq!(fs::read(outside.join("keep.txt")).unwrap(), b"keep");
        assert!(cache.join("hardlink.txt").exists());
        assert!(cache.join("linked").exists());
        cancel.store(true, Ordering::Release);
        assert!(scan_roots(user.profile.clone(), roots(), &cancel, &|_| {}).is_err());
    }
    #[test]
    fn logs_keep_latest_five_and_only_log_files_are_selected() {
        let _serial = native::serialize_operation_test();
        let user = native::user_context().unwrap();
        let root = std::env::temp_dir().join(format!(
            "cdrive-logs-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        for i in 0..8 {
            fs::write(root.join(format!("{i}.log")), b"log").unwrap();
        }
        fs::write(root.join("state.json"), b"never delete").unwrap();
        let mut roots = BTreeMap::new();
        add(&mut roots, 8, "迁移与还原日志", "日志", root, true);
        let snapshot = scan_roots(user.profile, roots, &AtomicBool::new(false), &|_| {}).unwrap();
        assert_eq!(snapshot.categories[0].count, 8);
        assert_eq!(
            plan(&snapshot, &[0], true).unwrap().snapshot.categories[0].count,
            3
        );
        assert_eq!(
            plan(&snapshot, &[0], false).unwrap().snapshot.categories[0].count,
            8
        );
    }
    #[test]
    fn unowned_state_snapshots_are_not_eligible_for_cleanup() {
        let _serial = native::serialize_operation_test();
        let user = native::user_context().unwrap();
        let root = std::env::temp_dir().join(format!(
            "cdrive-prev-snap-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        fs::write(root.join("state-1-100.previous.json"), b"old1").unwrap();
        fs::write(root.join("state-1-200.previous.json"), b"old2").unwrap();
        fs::write(root.join("state.json"), b"live").unwrap();
        fs::write(root.join("execution-started.json"), b"marker").unwrap();
        let mut roots = BTreeMap::new();
        add(
            &mut roots,
            9,
            "已完成事务的历史状态快照",
            "快照",
            root,
            true,
        );
        let snapshot = scan_roots(user.profile, roots, &AtomicBool::new(false), &|_| {}).unwrap();
        assert!(snapshot.categories.is_empty());
        assert!(snapshot.issues.iter().any(|s| s.contains("保留历史快照")));
    }
    #[test]
    fn scans_and_deletes_cache_files_beyond_max_path() {
        let _serial = native::serialize_operation_test();
        let mut user = native::user_context().unwrap();
        let root = std::env::temp_dir().join(format!(
            "cdrive-junk-long-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let cache = root.join("cache");
        let mut deep = cache.clone();
        for i in 0..8 {
            deep = deep.join(format!("segment_{i}_012345678901234567890123456789"));
        }
        fs::create_dir_all(path::extended(&deep)).unwrap();
        let long_file = deep.join("deep_cache_payload.tmp");
        assert!(long_file.to_string_lossy().len() > 260);
        fs::write(path::extended(&long_file), b"deep-temp").unwrap();
        user.profile = root.to_string_lossy().into();
        let _user = native::use_test_user(user.clone());
        let mut roots = BTreeMap::new();
        add(&mut roots, 1, "长路径缓存", "测试", cache, false);
        let cancel = AtomicBool::new(false);
        let snapshot = scan_roots(user.profile.clone(), roots, &cancel, &|_| {}).unwrap();
        assert_eq!(snapshot.categories.len(), 1);
        assert_eq!(snapshot.categories[0].count, 1);
        assert!(snapshot.issues.is_empty(), "{:?}", snapshot.issues);
        let p = plan(&snapshot, &[0], true).unwrap();
        let report = execute(&user, &p, &cancel, &|_| {}).unwrap();
        assert!(report.contains("已删除 1 个文件"), "{report}");
        assert!(fs::symlink_metadata(path::extended(&long_file)).is_err());
    }
}
