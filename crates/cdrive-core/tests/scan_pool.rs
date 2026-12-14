use cdrive_core::{
    native,
    scanner::{self, Candidate, RootKind, ScanOptions, ScanRoot},
};
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
fn fixture() -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let root = std::env::temp_dir().join(format!(
        "cdrive-scan-pool-{}-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&root).unwrap();
    root
}
fn roots(root: &std::path::Path) -> Vec<ScanRoot> {
    vec![ScanRoot {
        path: root.to_string_lossy().into(),
        kind: RootKind::UserRoot,
    }]
}
fn signature(candidates: &[Candidate]) -> Vec<(String, scanner::Stats, bool)> {
    candidates
        .iter()
        .map(|c| (c.source.clone(), c.stats.clone(), c.identity.is_some()))
        .collect()
}
#[test]
fn parallel_counts_order_exclusions_and_junction_sentinels_are_identical() {
    let root = fixture();
    let sentinel = fixture();
    fs::write(sentinel.join("outside.txt"), vec![0; 1024 * 1024]).unwrap();
    fs::create_dir(root.join(".ssh")).unwrap();
    fs::write(root.join(".ssh/secret"), b"protected").unwrap();
    for name in ["中文 App", "Second", "Third"] {
        let app = root.join(name);
        fs::create_dir(&app).unwrap();
        fs::create_dir(app.join("empty")).unwrap();
        fs::write(app.join("zero"), []).unwrap();
        fs::write(app.join("payload"), b"12345").unwrap();
    }
    native::create_junction(&root.join("中文 App/link"), &sentinel).unwrap();
    native::create_junction(&root.join("Alias"), &sentinel).unwrap();
    let cancel = AtomicBool::new(false);
    let serial = scanner::scan_with_options(
        &roots(&root),
        0,
        &[],
        &cancel,
        ScanOptions { workers: 1 },
        |_| {},
    );
    assert_eq!(serial.errors, 0);
    assert_eq!(serial.excluded, 2);
    assert_eq!(serial.candidates.len(), 3);
    for candidate in &serial.candidates {
        assert_eq!(candidate.stats.files, 2);
        assert_eq!(candidate.stats.bytes, 5);
        assert_eq!(candidate.stats.directories, 1);
    }
    assert_eq!(
        serial.candidates.iter().map(|c| c.stats.links).sum::<u64>(),
        1
    );
    for workers in [2, 4] {
        let mut visited = 0;
        let mut done = 0;
        let report = scanner::scan_with_options(
            &roots(&root),
            0,
            &[],
            &cancel,
            ScanOptions { workers },
            |p| {
                assert!(p.report.visited >= visited);
                assert!(p.report.directories_done >= done);
                visited = p.report.visited;
                done = p.report.directories_done;
            },
        );
        assert_eq!(signature(&report.candidates), signature(&serial.candidates));
        assert_eq!(report.visited, serial.visited);
        assert_eq!(report.directories_total, 3);
        assert_eq!(report.directories_done, 3);
    }
    let mut duplicate_roots = roots(&root);
    duplicate_roots.extend(roots(&root));
    let duplicate = scanner::scan(&duplicate_roots, 0, &[], &cancel, |_| {});
    assert!(duplicate.errors > 0);
    assert_eq!(duplicate.candidates.len(), 3);
    let extra = scanner::scan(&roots(&root), 0, &["Second".into()], &cancel, |_| {});
    assert_eq!(extra.candidates.len(), 2);
    assert_eq!(
        scanner::scan(&roots(&root), 5, &[], &cancel, |_| {})
            .candidates
            .len(),
        3
    );
    assert!(scanner::scan(&roots(&root), 6, &[], &cancel, |_| {})
        .candidates
        .is_empty());
    assert_eq!(
        fs::read(sentinel.join("outside.txt")).unwrap().len(),
        1024 * 1024
    );
}
#[test]
fn cancellation_joins_workers_and_never_publishes_partial_candidates() {
    let root = fixture();
    for i in 0..64 {
        let app = root.join(format!("App{i:02}"));
        fs::create_dir(&app).unwrap();
        for j in 0..16 {
            fs::write(app.join(format!("{j}.bin")), b"data").unwrap();
        }
    }
    let cancel = AtomicBool::new(false);
    let mut requested = false;
    let report = scanner::scan_with_options(
        &roots(&root),
        0,
        &[],
        &cancel,
        ScanOptions { workers: 2 },
        |p| {
            if !requested && !p.current.is_empty() {
                requested = true;
                std::thread::sleep(Duration::from_millis(20));
                cancel.store(true, Ordering::Release);
            }
        },
    );
    assert!(requested && report.cancelled);
    assert!(report.directories_done < report.directories_total);
    for candidate in report.candidates {
        assert_eq!(candidate.stats.files, 16);
        assert_eq!(candidate.stats.bytes, 64);
        assert!(candidate.identity.is_some());
    }
    let before = scanner::scan(&roots(&root), 0, &[], &AtomicBool::new(true), |_| {});
    assert!(before.cancelled && before.candidates.is_empty());
}
#[test]
fn unreadable_directories_remain_explicit_failures() {
    let root = fixture();
    let user = native::user_context().unwrap();
    native::create_secured(
        &root.join("Denied"),
        &format!("D:P(D;;GR;;;{})(A;;FA;;;{})", user.sid, user.sid),
        true,
    )
    .unwrap();
    let report = scanner::scan(&roots(&root), 0, &[], &AtomicBool::new(false), |_| {});
    assert!(report.errors > 0);
    assert!(!report.issues.is_empty());
}
