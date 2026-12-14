use super::*;
#[path = "transaction_rollback_tests.rs"]
mod auto_rollback;
use crate::{
    lab,
    scanner::{self, Candidate, RootKind},
};
use std::{
    sync::atomic::Ordering,
    time::{SystemTime, UNIX_EPOCH},
};

fn candidate(user: &UserContext, name: &str, cancel: &AtomicBool) -> Candidate {
    let source = Path::new(&user.profile).join(name);
    fs::create_dir(&source).unwrap();
    fs::create_dir(source.join("空目录")).unwrap();
    fs::write(source.join("中文.txt"), b"original").unwrap();
    let (stats, issues) =
        scanner::directory_stats(&source.to_string_lossy(), cancel, |_| {}).unwrap();
    Candidate {
        source: source.to_string_lossy().into(),
        name: name.into(),
        kind: RootKind::UserRoot,
        identity: Some(native::directory_identity(&source.to_string_lossy()).unwrap()),
        stats,
        issues,
    }
}

#[test]
fn legacy_record_restore_without_backup_or_logs_and_interruption() {
    let _serial = native::serialize_operation_test();
    let mut user = native::user_context().unwrap();
    let id = format!(
        "{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let root = std::env::temp_dir().join(format!("cdrive-legacy-{id}"));
    fs::create_dir(&root).unwrap();
    user.profile = root.to_string_lossy().into();
    user.local = root.join("Local").to_string_lossy().into();
    user.roaming = root.join("Roaming").to_string_lossy().into();
    fs::create_dir(&user.local).unwrap();
    fs::create_dir(&user.roaming).unwrap();
    let _user = native::use_test_user(user.clone());
    let volume = native::volume("D:\\").unwrap();
    let cancel = AtomicBool::new(false);
    let options = RunOptions {
        cancel: &cancel,
        progress: &|_| {},
        checkpoint: &lab::no_checkpoint,
    };
    for kept in [false, true] {
        let name = format!("Legacy-{id}-{kept}");
        let source = root.join(&name);
        let target = destination_base(&volume).join("UserRoot").join(&name);
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("最新数据.txt"), b"current data").unwrap();
        native::create_junction(&source, &target).unwrap();
        let backup = PathBuf::from(format!("{}.__migrating_bak", source.display()));
        if kept {
            fs::create_dir(&backup).unwrap();
            fs::write(backup.join("old.txt"), b"old backup").unwrap();
        }
        let record=manifest::MigrationRecord::from_value(serde_json::json!({"Name":name,"Tag":"用户根目录","SrcPath":source.to_string_lossy(),"DstPath":target.to_string_lossy(),"BakPath":if kept{backup.to_string_lossy().into_owned()}else{String::new()},"BackupState":if kept{"kept"}else{"deleted"},"VerifyState":"full","Files":1,"Bytes":12,"Links":0,"ExtraAction":"none"})).unwrap();
        let ledger = root.join(".cdrive_migration_manifest.json");
        manifest::Store::open(&ledger)
            .unwrap()
            .commit(std::slice::from_ref(&record))
            .unwrap();
        let hash = manifest::load(&ledger).unwrap().fingerprint;
        let capacity = Capacity::default();
        crate::legacy::preview(&record, &capacity, &cancel).unwrap();
        assert_eq!(manifest::load(&ledger).unwrap().fingerprint, hash);
        assert!(
            !directory(&user).exists()
                || discover(&user)
                    .unwrap()
                    .iter()
                    .all(|e| e.summary.as_ref().unwrap().phase == Some(Phase::Restored))
        );
        let mut bad = record.value();
        bad["ExtraAction"] = "change-registry".into();
        assert!(crate::legacy::preview(
            &manifest::MigrationRecord::from_value(bad).unwrap(),
            &capacity,
            &cancel
        )
        .is_err());
        let op = crate::legacy::prepare(&record, &capacity, &cancel).unwrap();
        assert_eq!(
            manifest::load(&ledger).unwrap().records[0].text("ExtraAction"),
            "none"
        );
        assert_eq!(manifest::load(&ledger).unwrap().fingerprint, hash);
        assert_eq!(Operation::from_record(&record).unwrap().root(), op.root());
        let interrupted = RunOptions {
            cancel: &cancel,
            progress: &|_| {},
            checkpoint: &|phase| {
                if phase == "restore_isolate_action" {
                    Err("injected interruption".into())
                } else {
                    Ok(())
                }
            },
        };
        assert!(op.restore(&interrupted).is_err());
        let reopened = Operation::open(op.root()).unwrap();
        assert_eq!(
            reopened.recover(&options).unwrap().phase,
            Some(Phase::RestoreRolledBack)
        );
        assert_eq!(
            reopened.restore(&options).unwrap().phase,
            Some(Phase::Restored)
        );
        assert_eq!(
            fs::read(source.join("最新数据.txt")).unwrap(),
            b"current data"
        );
        assert!(!target.exists());
        assert!(PathBuf::from(format!("{}.__restoring_src", target.display())).exists());
        assert_eq!(backup.exists(), kept);
        assert!(manifest::load(&ledger).unwrap().records.is_empty());
    }
}
#[test]
fn production_policy_roundtrip_batch_ledger_and_recovery() {
    let _serial = native::serialize_operation_test();
    let mut user = native::user_context().unwrap();
    let unique = format!(
        "{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let root = std::env::temp_dir().join(format!("cdrive-production-{unique}"));
    fs::create_dir(&root).unwrap();
    user.profile = root.to_string_lossy().into();
    user.local = root.join("Local").to_string_lossy().into();
    user.roaming = root.join("Roaming").to_string_lossy().into();
    fs::create_dir(&user.local).unwrap();
    fs::create_dir(&user.roaming).unwrap();
    // Only cfg(test) can substitute Known Folders. Release always queries Windows.
    let _user_guard = native::use_test_user(user.clone());
    let target = native::volume("D:\\").unwrap();
    let cancel = AtomicBool::new(false);
    let options = RunOptions {
        cancel: &cancel,
        progress: &|_| {},
        checkpoint: &lab::no_checkpoint,
    };
    let first = candidate(&user, &format!("CDriveTest-{unique}-first"), &cancel);
    let second = candidate(&user, &format!("CDriveTest-{unique}-second"), &cancel);
    let plans = vec![
        preview(&user, &first, &target, &cancel).unwrap(),
        preview(&user, &second, &target, &cancel).unwrap(),
    ];
    check_batch(&plans).unwrap();
    let never_started = Operation::prepare(&user, &first, &target, &cancel).unwrap();
    cancel.store(true, Ordering::Release);
    assert!(never_started.migrate(&options).is_err());
    cancel.store(false, Ordering::Release);
    assert_eq!(never_started.recover(&options).unwrap().phase, None);
    assert!(check_batch(&[plans[0].clone(), plans[0].clone()]).is_err());
    let first_op = Operation::prepare(&user, &first, &target, &cancel).unwrap();
    assert_eq!(
        first_op.migrate(&options).unwrap().phase,
        Some(Phase::Migrated)
    );
    let second_op = Operation::prepare(&user, &second, &target, &cancel).unwrap();
    assert_eq!(
        second_op.migrate(&options).unwrap().phase,
        Some(Phase::Migrated)
    );
    let ledger = Path::new(&user.profile).join(".cdrive_migration_manifest.json");
    let records = manifest::load(&ledger).unwrap().records;
    assert_eq!(records.len(), 2);
    assert!(Operation::from_record(&records[0]).is_ok());
    fs::write(
        Path::new(&plans[0].destination).join("新增.txt"),
        b"current data",
    )
    .unwrap();
    first_op.preview_restore(&cancel).unwrap();
    assert_eq!(
        first_op.restore(&options).unwrap().phase,
        Some(Phase::Restored)
    );
    assert_eq!(
        fs::read(Path::new(&first.source).join("新增.txt")).unwrap(),
        b"current data"
    );
    assert!(Path::new(&plans[0].backup).is_dir());
    assert_eq!(
        manifest::load(&ledger).unwrap().records,
        vec![records[1].clone()]
    );
    assert_eq!(
        second_op.restore(&options).unwrap().phase,
        Some(Phase::Restored)
    );
    assert!(manifest::load(&ledger).unwrap().records.is_empty());
    for (index, boundary) in [
        "isolate_action",
        "copy_started",
        "Verified",
        "publish_action",
        "ledger_action",
    ]
    .iter()
    .enumerate()
    {
        let item = candidate(&user, &format!("CDriveTest-{unique}-crash{index}"), &cancel);
        let op = Operation::prepare(&user, &item, &target, &cancel).unwrap();
        let hook = |phase: &str| {
            if phase == *boundary {
                Err("injected interruption".into())
            } else {
                Ok(())
            }
        };
        assert!(op
            .migrate(&RunOptions {
                cancel: &cancel,
                progress: &|_| {},
                checkpoint: &hook
            })
            .is_err());
        let reopened = Operation::open(op.root()).unwrap();
        let phase = reopened.recover(&options).unwrap().phase;
        if index < 3 {
            assert_eq!(phase, Some(Phase::RolledBack));
        } else {
            assert_eq!(phase, Some(Phase::Migrated));
            reopened.restore(&options).unwrap();
        }
        assert_eq!(
            fs::read(Path::new(&item.source).join("中文.txt")).unwrap(),
            b"original"
        );
    }
    for (index, boundary) in [
        "restore_isolate_action",
        "restore_copy_started",
        "unlink_action",
        "restore_publish_action",
        "restore_ledger_action",
    ]
    .iter()
    .enumerate()
    {
        let item = candidate(
            &user,
            &format!("CDriveTest-{unique}-restore{index}"),
            &cancel,
        );
        let plan = preview(&user, &item, &target, &cancel).unwrap();
        let op = Operation::prepare(&user, &item, &target, &cancel).unwrap();
        op.migrate(&options).unwrap();
        fs::write(Path::new(&plan.destination).join("latest.txt"), b"latest").unwrap();
        let hook = |phase: &str| {
            if phase == *boundary {
                Err("restore interrupted".into())
            } else {
                Ok(())
            }
        };
        assert!(op
            .restore(&RunOptions {
                cancel: &cancel,
                progress: &|_| {},
                checkpoint: &hook
            })
            .is_err());
        if index >= 3 {
            fs::write(
                Path::new(&item.source).join("after-publish.txt"),
                b"keep newest",
            )
            .unwrap();
        }
        let op = Operation::open(op.root()).unwrap();
        let result = op.recover(&options).unwrap();
        if index < 3 {
            assert_eq!(result.phase, Some(Phase::RestoreRolledBack));
            op.preview_restore(&cancel).unwrap();
            assert_eq!(op.restore(&options).unwrap().phase, Some(Phase::Restored));
        } else {
            assert_eq!(result.phase, Some(Phase::Restored));
            assert_eq!(
                fs::read(Path::new(&item.source).join("after-publish.txt")).unwrap(),
                b"keep newest"
            );
        }
        assert_eq!(
            fs::read(Path::new(&item.source).join("latest.txt")).unwrap(),
            b"latest"
        );
    }
    let item = candidate(&user, &format!("CDriveTest-{unique}-cancel"), &cancel);
    let op = Operation::prepare(&user, &item, &target, &cancel).unwrap();
    let hook = |phase: &str| {
        if phase == "copy_started" {
            cancel.store(true, Ordering::Release);
        }
        Ok(())
    };
    assert!(op
        .migrate(&RunOptions {
            cancel: &cancel,
            progress: &|_| {},
            checkpoint: &hook
        })
        .is_err());
    cancel.store(false, Ordering::Release);
    assert_eq!(op.recover(&options).unwrap().phase, Some(Phase::RolledBack));
    let mut forbidden = first.clone();
    forbidden.name = "Documents".into();
    assert!(Operation::prepare(&user, &forbidden, &target, &cancel).is_err());
    assert!(discover(&user).unwrap().iter().all(|p| p.summary.is_ok()));
    assert_eq!(never_started.summary().unwrap().phase, None);
    // Lightweight previews must never become permission to skip the full gate.
    let light_a = candidate(&user, &format!("CDriveTest-{unique}-light-a"), &cancel);
    let light_b = candidate(&user, &format!("CDriveTest-{unique}-light-b"), &cancel);
    let operation_count = discover(&user).unwrap().len();
    let mut history_starts = 0;
    let mut visited = 0;
    let batch = preview_batch(
        &user,
        &[light_a.clone(), light_b.clone()],
        &target,
        &cancel,
        |_, stage, count| {
            if stage == "核对事务状态" && count == 0 {
                history_starts += 1;
            }
            if stage == "重新统计目录" {
                visited = visited.max(count);
            }
        },
    );
    assert!(batch.iter().all(|(_, result)| result.is_ok()));
    assert_eq!(history_starts, 1);
    assert!(visited >= 2);
    fs::write(
        Path::new(&light_a.source).join("中文.txt:extra"),
        b"hidden stream",
    )
    .unwrap();
    assert!(preview(&user, &light_a, &target, &cancel).is_ok());
    assert!(Operation::prepare(&user, &light_a, &target, &cancel)
        .err()
        .expect("ADS must be rejected before preparation")
        .contains("ADS"));
    assert_eq!(discover(&user).unwrap().len(), operation_count);
    assert!(Path::new(&light_a.source).join("中文.txt").exists());
    assert!(!Path::new(&format!("{}.__migrating_bak", light_a.source)).exists());
    let rejected = Operation::prepare_with_progress(&user, &light_b, &target, &cancel, |_| {
        cancel.store(true, Ordering::Release)
    });
    assert!(rejected.is_err());
    cancel.store(false, Ordering::Release);
    assert_eq!(discover(&user).unwrap().len(), operation_count);
    let mut changed = false;
    let rejected = Operation::prepare_with_progress(&user, &light_b, &target, &cancel, |_| {
        if !changed {
            changed = true;
            fs::write(
                Path::new(&light_b.source).join("中文.txt"),
                b"changed during baseline",
            )
            .unwrap();
        }
    });
    assert!(rejected.is_err());
    assert_eq!(discover(&user).unwrap().len(), operation_count);
    assert!(Path::new(&light_b.source).join("中文.txt").exists());
    let hard = candidate(&user, &format!("CDriveTest-{unique}-light-hard"), &cancel);
    fs::hard_link(
        Path::new(&hard.source).join("中文.txt"),
        root.join("outside-hardlink.txt"),
    )
    .unwrap();
    assert!(preview(&user, &hard, &target, &cancel).is_ok());
    assert!(Operation::prepare(&user, &hard, &target, &cancel)
        .err()
        .expect("hardlink must be rejected")
        .contains("硬链接"));
    assert_eq!(discover(&user).unwrap().len(), operation_count);
    assert_eq!(
        fs::read(root.join("outside-hardlink.txt")).unwrap(),
        b"original"
    );
    let marker_file = never_started.root().join("transaction.json");
    let mut legacy_marker: serde_json::Value =
        serde_json::from_slice(&fs::read(&marker_file).unwrap()).unwrap();
    legacy_marker["production"]
        .as_object_mut()
        .unwrap()
        .remove("capacity");
    legacy_marker["production"]
        .as_object_mut()
        .unwrap()
        .remove("target_base");
    fs::write(&marker_file, serde_json::to_vec(&legacy_marker).unwrap()).unwrap();
    assert_eq!(
        Operation::open(never_started.root())
            .unwrap()
            .summary()
            .unwrap()
            .phase,
        None
    );
}

#[test]
#[ignore = "large real-file migration and recovery; run explicitly"]
fn large_capacity_custom_target_restores_after_settings_change() {
    let _serial = native::serialize_operation_test();
    let unique = format!(
        "{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let root = std::env::temp_dir().join(format!("cdrive-large-{unique}"));
    fs::create_dir(&root).unwrap();
    let mut user = native::user_context().unwrap();
    user.profile = root.to_string_lossy().into();
    user.local = root.to_string_lossy().into();
    user.roaming = root.to_string_lossy().into();
    let _user_guard = native::use_test_user(user.clone());
    let source = root.join(format!("RustupFixture-{unique}"));
    fs::create_dir(&source).unwrap();
    let suffix = "测".repeat(190);
    for i in 0..12000 {
        fs::write(
            path::extended(&source.join(format!("{i:05}-{suffix}.dat"))),
            b"large-baseline",
        )
        .unwrap();
    }
    let cancel = AtomicBool::new(false);
    let candidate = inspect_candidate(&user, &source.to_string_lossy(), &cancel).unwrap();
    let target = native::volume("D:\\").unwrap();
    let target_base = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap()
        .join("artifacts")
        .join(format!("custom-large-{unique}"));
    let policy = crate::settings::Policy {
        capacity: crate::settings::Capacity {
            baseline_mib: 32,
            max_entries: 500000,
        },
        target_base: Some(target_base.to_string_lossy().into()),
    };
    assert!(verifier::inventory_with_security(&source, &cancel, true).is_err());
    let inventory =
        verifier::inventory_with_capacity(&source, &cancel, true, &policy.capacity, |_| {})
            .unwrap();
    let metadata_bytes = verifier::encoded_size(&inventory).unwrap();
    assert!(
        metadata_bytes > 8 * crate::settings::MIB,
        "baseline size {metadata_bytes}"
    );
    drop(inventory);
    eprintln!("Large fixture baseline: {metadata_bytes} bytes, 12000 files");
    let op = Operation::prepare_with_policy_progress(
        &user,
        &candidate,
        &target,
        &cancel,
        &policy,
        |_| {},
    )
    .unwrap();
    let options = RunOptions {
        cancel: &cancel,
        progress: &|s| eprintln!("large: {s}"),
        checkpoint: &lab::no_checkpoint,
    };
    assert!(op
        .migrate(&RunOptions {
            checkpoint: &|phase| if phase == "publish_action" {
                Err("simulated interruption after publish".into())
            } else {
                Ok(())
            },
            ..options
        })
        .is_err());
    // Lowering global preferences must not make an existing large transaction unreadable.
    let preferences = crate::settings::Settings {
        capacity: crate::settings::Capacity::legacy(),
        ..crate::settings::Settings::default()
    };
    crate::settings::save(&crate::settings::file(&user), &preferences, None).unwrap();
    let op = Operation::open(op.root()).unwrap();
    assert_eq!(op.recover(&options).unwrap().phase, Some(Phase::Migrated));
    let record = manifest::load(&Path::new(&user.profile).join(".cdrive_migration_manifest.json"))
        .unwrap()
        .records[0]
        .clone();
    assert!(record
        .text("DstPath")
        .starts_with(&target_base.to_string_lossy().to_string()));
    fs::write(
        Path::new(record.text("DstPath")).join("latest.txt"),
        b"latest data",
    )
    .unwrap();
    op.preview_restore(&cancel).unwrap();
    assert_eq!(op.restore(&options).unwrap().phase, Some(Phase::Restored));
    let state = op.root().join("control/state.json");
    assert!(fs::metadata(&state).unwrap().len() > 16 * crate::settings::MIB as u64);
    assert_eq!(
        Operation::open(op.root()).unwrap().summary().unwrap().phase,
        Some(Phase::Restored)
    );
    assert_eq!(fs::read(source.join("latest.txt")).unwrap(), b"latest data");
    assert_eq!(
        fs::read_dir(path::extended(&source)).unwrap().count(),
        12001
    );
    assert!(Path::new(record.text("BakPath")).is_dir());
    assert!(crate::cleanup::preview(&user, &record, crate::cleanup::Kind::Record).is_err());
    let retained = op.retained_backup_record().unwrap();
    assert!(crate::cleanup::preview(&user, &retained, crate::cleanup::Kind::Backup).is_ok());
}
