use cdrive_core::{
    lab::{self, Lab, Phase, RunOptions},
    manifest, verifier,
};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    os::windows::fs::OpenOptionsExt,
    path::Path,
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

fn options(cancel: &AtomicBool) -> RunOptions<'_> {
    RunOptions {
        cancel,
        progress: &|_| {},
        checkpoint: &lab::no_checkpoint,
    }
}
fn lab() -> Lab {
    let target_base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../artifacts");
    fs::create_dir_all(&target_base).unwrap();
    let target_base = fs::canonicalize(target_base)
        .unwrap()
        .to_string_lossy()
        .trim_start_matches("\\\\?\\")
        .to_string();
    Lab::create(&std::env::temp_dir(), Path::new(&target_base)).unwrap()
}
fn hashes(root: &Path) -> BTreeMap<String, String> {
    let root = cdrive_core::path::extended(root);
    let mut result = BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for child in
            fs::read_dir(&dir).unwrap_or_else(|e| panic!("cannot hash {}: {e}", dir.display()))
        {
            let child = child.unwrap();
            let metadata = fs::symlink_metadata(child.path()).unwrap();
            assert!(!cdrive_core::path::is_reparse(&metadata));
            if metadata.is_dir() {
                pending.push(child.path());
            } else {
                result.insert(
                    child
                        .path()
                        .strip_prefix(&root)
                        .unwrap()
                        .to_string_lossy()
                        .into(),
                    format!("{:x}", Sha256::digest(fs::read(child.path()).unwrap())),
                );
            }
        }
    }
    result
}
fn kill_at(lab: &Lab, command: &str, boundary: &str) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_cdrive-cli"))
        .arg(command)
        .arg(lab.root())
        .args(["--pause-at", boundary])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let marker = lab.root().join(format!("control/pause-{boundary}"));
    let start = Instant::now();
    while !marker.exists() {
        if let Some(status) = child.try_wait().unwrap() {
            panic!(
                "child exited before {boundary}: {status}; state={:?}",
                lab.summary()
            );
        }
        if start.elapsed() > Duration::from_secs(30) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("timed out at {boundary}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    child.kill().unwrap();
    child.wait().unwrap();
}

#[test]
fn migration_restore_and_crash_recovery_in_real_test_directories() {
    let cancel = AtomicBool::new(false);
    let options = options(&cancel);
    let normal = lab();
    let readonly = normal.source().join("只读.txt");
    fs::write(&readonly, b"read only fixture").unwrap();
    let mut permissions = fs::metadata(&readonly).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&readonly, permissions).unwrap();
    let mut long = cdrive_core::path::extended(&normal.source());
    for _ in 0..8 {
        long.push("long-directory-中文路径-1234567890");
    }
    fs::create_dir_all(&long).unwrap();
    fs::write(long.join("long-file.txt"), b"long path fixture").unwrap();
    let original = hashes(&normal.source());
    let before = verifier::inventory(&normal.source(), &cancel).unwrap();
    assert_eq!(
        normal.migrate(&options).unwrap().phase,
        Some(Phase::Migrated)
    );
    assert_eq!(hashes(&normal.target()), original);
    assert_eq!(
        verifier::inventory(&normal.target(), &cancel).unwrap(),
        before
    );
    assert_eq!(hashes(&normal.backup()), original);
    fs::write(
        normal.target().join("迁移后新增.txt"),
        b"new after migration",
    )
    .unwrap();
    fs::write(normal.target().join("说明.txt"), b"updated after migration").unwrap();
    let latest = hashes(&normal.target());
    assert_eq!(
        normal.restore(&options).unwrap().phase,
        Some(Phase::Restored)
    );
    assert_eq!(hashes(&normal.source()), latest);
    assert_eq!(hashes(&normal.isolated_target()), latest);
    assert_eq!(hashes(&normal.backup()), original);
    assert!(manifest::load(&normal.ledger()).unwrap().records.is_empty());
    assert_eq!(
        normal.recover(&options).unwrap().phase,
        Some(Phase::Restored)
    );

    for boundary in [
        "isolate_action",
        "copy_started",
        "Verified",
        "publish_action",
        "ledger_action",
    ] {
        let fixture = lab();
        let original = hashes(&fixture.source());
        kill_at(&fixture, "lab-migrate", boundary);
        let published = matches!(boundary, "publish_action" | "ledger_action");
        if published {
            fs::write(
                fixture.target().join("post-publish-new.txt"),
                b"must survive recovery",
            )
            .unwrap();
        }
        let result = fixture.recover(&options).unwrap();
        assert_eq!(
            result.phase,
            Some(if published {
                Phase::Migrated
            } else {
                Phase::RolledBack
            }),
            "{boundary}"
        );
        if published {
            assert_eq!(
                fs::read(fixture.source().join("post-publish-new.txt")).unwrap(),
                b"must survive recovery"
            );
            assert_eq!(hashes(&fixture.backup()), original);
            assert_eq!(manifest::load(&fixture.ledger()).unwrap().records.len(), 1);
        } else {
            assert_eq!(hashes(&fixture.source()), original);
        }
        assert_eq!(fixture.recover(&options).unwrap().phase, result.phase);
    }
    for boundary in [
        "restore_isolate_action",
        "restore_copy_started",
        "unlink_action",
        "restore_publish_action",
        "restore_ledger_action",
    ] {
        let fixture = lab();
        fixture.migrate(&options).unwrap();
        fs::write(fixture.target().join("latest.txt"), b"latest data").unwrap();
        let latest = hashes(&fixture.target());
        kill_at(&fixture, "lab-restore", boundary);
        let published = matches!(boundary, "restore_publish_action" | "restore_ledger_action");
        if published {
            fs::write(
                fixture.source().join("new-after-restore.txt"),
                b"must not overwrite",
            )
            .unwrap();
        }
        let result = fixture.recover(&options).unwrap();
        assert_eq!(
            result.phase,
            Some(if published {
                Phase::Restored
            } else {
                Phase::RestoreRolledBack
            }),
            "{boundary}"
        );
        if published {
            assert_eq!(
                fs::read(fixture.source().join("new-after-restore.txt")).unwrap(),
                b"must not overwrite"
            );
            assert_eq!(hashes(&fixture.isolated_target()), latest);
        } else {
            assert_eq!(hashes(&fixture.target()), latest);
            assert_eq!(
                fs::read(fixture.source().join("latest.txt")).unwrap(),
                b"latest data"
            );
        }
        assert_eq!(fixture.recover(&options).unwrap().phase, result.phase);
    }

    let failure = lab();
    let held = fs::OpenOptions::new()
        .access_mode(0)
        .share_mode(6)
        .open(failure.source().join("说明.txt"))
        .unwrap();
    assert!(failure.migrate(&options).is_err());
    drop(held);
    if failure.state_file().exists() {
        assert_eq!(
            failure.recover(&options).unwrap().phase,
            Some(Phase::RolledBack)
        );
    }
    assert!(failure.source().join("说明.txt").is_file());

    let stopped = lab();
    let original = hashes(&stopped.source());
    let stop = AtomicBool::new(false);
    let stop_hook = |boundary: &str| {
        if boundary == "copy_started" {
            stop.store(true, Ordering::Release);
        }
        Ok(())
    };
    let stopped_error = stopped
        .migrate(&RunOptions {
            cancel: &stop,
            progress: &|_| {},
            checkpoint: &stop_hook,
        })
        .unwrap_err();
    assert!(stopped_error.contains("已自动安全回滚"));
    assert_eq!(stopped.summary().unwrap().phase, Some(Phase::RolledBack));
    assert_eq!(hashes(&stopped.source()), original);
    assert!(!stopped.backup().exists());
    assert_eq!(
        stopped.recover(&options).unwrap().phase,
        Some(Phase::RolledBack)
    );
    assert_eq!(hashes(&stopped.source()), original);

    let conflict = lab();
    kill_at(&conflict, "lab-migrate", "isolate_action");
    fs::create_dir(conflict.source()).unwrap();
    fs::write(conflict.source().join("unrelated.txt"), b"do not overwrite").unwrap();
    assert!(conflict.recover(&options).is_err());
    assert_eq!(
        fs::read(conflict.source().join("unrelated.txt")).unwrap(),
        b"do not overwrite"
    );
    assert!(conflict.backup().is_dir());

    let corrupt = lab();
    kill_at(&corrupt, "lab-migrate", "isolate_action");
    fs::write(corrupt.state_file(), b"{broken").unwrap();
    assert!(corrupt.recover(&options).is_err());
    assert!(corrupt.backup().is_dir());

    let ads = lab();
    fs::write(ads.source().join("说明.txt:extra"), b"ADS").unwrap();
    assert!(ads.migrate(&options).is_err());
    assert!(!ads.state_file().exists());
    let hard = lab();
    fs::hard_link(
        hard.source().join("说明.txt"),
        hard.source().join("second-link"),
    )
    .unwrap();
    assert!(hard.migrate(&options).is_err());
    assert!(!hard.state_file().exists());

    let drift = lab();
    let before_drift = hashes(&drift.source());
    let hook = |boundary: &str| {
        if boundary == "Copied" {
            fs::write(drift.target().join("说明.txt"), b"different").map_err(|e| e.to_string())?;
        }
        Ok(())
    };
    assert!(drift
        .migrate(&RunOptions {
            cancel: &cancel,
            progress: &|_| {},
            checkpoint: &hook
        })
        .unwrap_err()
        .contains("mismatch"));
    assert_eq!(drift.summary().unwrap().phase, Some(Phase::RolledBack));
    assert_eq!(hashes(&drift.source()), before_drift);
    assert!(!drift.backup().exists());
    assert_eq!(
        fs::read(drift.target().join("说明.txt")).unwrap(),
        b"different"
    );
    assert_eq!(
        drift.recover(&options).unwrap().phase,
        Some(Phase::RolledBack)
    );
}
