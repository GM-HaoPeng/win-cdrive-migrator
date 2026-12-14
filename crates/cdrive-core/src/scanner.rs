use crate::{
    exclusion,
    native::{self, DirectoryIdentity, UserContext},
    path, Result,
};
use std::{
    fs,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RootKind {
    UserRoot,
    Local,
    Roaming,
}
impl RootKind {
    pub fn bucket(self) -> &'static str {
        match self {
            Self::UserRoot => "UserRoot",
            Self::Local => "Local",
            Self::Roaming => "Roaming",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::UserRoot => "用户根目录",
            Self::Local => "AppData\\Local",
            Self::Roaming => "AppData\\Roaming",
        }
    }
}
#[derive(Clone, Debug)]
pub struct ScanRoot {
    pub path: String,
    pub kind: RootKind,
}
pub fn roots(user: &UserContext) -> Vec<ScanRoot> {
    vec![
        ScanRoot {
            path: user.profile.clone(),
            kind: RootKind::UserRoot,
        },
        ScanRoot {
            path: user.local.clone(),
            kind: RootKind::Local,
        },
        ScanRoot {
            path: user.roaming.clone(),
            kind: RootKind::Roaming,
        },
    ]
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub files: u64,
    pub directories: u64,
    pub bytes: u64,
    pub links: u64,
    pub special: u64,
    pub errors: u64,
}
#[derive(Clone, Debug)]
pub struct Candidate {
    pub name: String,
    pub source: String,
    pub kind: RootKind,
    pub stats: Stats,
    pub identity: Option<DirectoryIdentity>,
    pub issues: Vec<String>,
}
#[derive(Clone, Debug, Default)]
pub struct Report {
    pub candidates: Vec<Candidate>,
    pub issues: Vec<String>,
    pub errors: u64,
    pub excluded: u64,
    pub visited: u64,
    pub cancelled: bool,
    pub directories_total: usize,
    pub directories_done: usize,
    pub workers: usize,
    pub elapsed_ms: u64,
}
#[derive(Clone, Debug)]
pub struct Progress {
    pub report: Report,
    pub current: String,
}
pub const DEFAULT_THRESHOLD: u64 = 500 * 1024 * 1024;
#[derive(Clone, Copy, Debug)]
pub struct ScanOptions {
    pub workers: usize,
}
impl Default for ScanOptions {
    fn default() -> Self {
        Self {
            workers: std::thread::available_parallelism().map_or(1, |n| n.get().min(2)),
        }
    }
}
#[path = "scan_pool.rs"]
mod pool;

fn issue(stats: &mut Stats, issues: &mut Vec<String>, value: String) {
    stats.errors += 1;
    if issues.len() < 100 {
        issues.push(value);
    }
}
pub fn directory_stats(
    value: &str,
    cancel: &AtomicBool,
    mut progress: impl FnMut(u64),
) -> Result<(Stats, Vec<String>)> {
    path::check_ancestors(value, false)?;
    let mut pending = vec![path::extended(Path::new(value))];
    let mut stats = Stats::default();
    let mut issues = Vec::new();
    let mut visited = 0;
    while let Some(dir) = pending.pop() {
        if cancel.load(Ordering::Acquire) {
            return Err("扫描已取消".into());
        }
        let metadata = fs::symlink_metadata(&dir).map_err(|e| format!("目录发生变化：{e}"))?;
        if path::is_reparse(&metadata) || !metadata.is_dir() {
            return Err("扫描目录类型发生变化，请重新扫描".into());
        }
        let entries = match fs::read_dir(&dir) {
            Ok(v) => v,
            Err(e) => {
                issue(&mut stats, &mut issues, format!("{}：{e}", dir.display()));
                continue;
            }
        };
        for entry in entries {
            if cancel.load(Ordering::Acquire) {
                return Err("扫描已取消".into());
            }
            visited += 1;
            progress(visited);
            let entry = match entry {
                Ok(e) => e,
                Err(e) => {
                    issue(&mut stats, &mut issues, e.to_string());
                    continue;
                }
            };
            // Windows DirEntry caches enumeration metadata, without following
            // reparse points. Pending directories are checked afresh above.
            let metadata = match entry.metadata() {
                Ok(m) => m,
                Err(e) => {
                    issue(
                        &mut stats,
                        &mut issues,
                        format!("{}：{e}", entry.path().display()),
                    );
                    continue;
                }
            };
            if path::is_reparse(&metadata) {
                stats.links += 1;
                continue;
            }
            use std::os::windows::fs::MetadataExt;
            if metadata.file_attributes() & (0x200 | 0x800 | 0x1000 | 0x4000) != 0 {
                stats.special += 1;
            }
            if metadata.is_dir() {
                stats.directories += 1;
                pending.push(entry.path());
            } else if metadata.is_file() {
                stats.files += 1;
                stats.bytes = stats
                    .bytes
                    .checked_add(metadata.len())
                    .ok_or("字节统计溢出")?;
            } else {
                stats.special += 1;
            }
        }
    }
    Ok((stats, issues))
}

pub fn scan(
    roots: &[ScanRoot],
    threshold: u64,
    additional: &[String],
    cancel: &AtomicBool,
    publish: impl FnMut(Progress),
) -> Report {
    scan_with_options(
        roots,
        threshold,
        additional,
        cancel,
        ScanOptions::default(),
        publish,
    )
}
pub fn scan_with_options(
    roots: &[ScanRoot],
    threshold: u64,
    additional: &[String],
    cancel: &AtomicBool,
    options: ScanOptions,
    publish: impl FnMut(Progress),
) -> Report {
    pool::scan(roots, threshold, additional, cancel, options, publish)
}
