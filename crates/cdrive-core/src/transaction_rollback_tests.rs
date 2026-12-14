//! Normal errors use automatic rollback; process-death coverage remains in lab_e2e.
use super::*;

fn fixture(label: &str) -> (UserContext, Volume, String) {
    let mut user = native::user_context().unwrap();
    let id = format!(
        "{}-{}-{}",
        label,
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let root = std::env::temp_dir().join(format!("cdrive-auto-rollback-{id}"));
    fs::create_dir(&root).unwrap();
    user.profile = root.to_string_lossy().into();
    user.local = root.join("Local").to_string_lossy().into();
    user.roaming = root.join("Roaming").to_string_lossy().into();
    fs::create_dir(&user.local).unwrap();
    fs::create_dir(&user.roaming).unwrap();
    (user, native::volume("D:\\").unwrap(), id)
}
fn options(cancel: &AtomicBool) -> RunOptions<'_> {
    RunOptions {
        cancel,
        progress: &|_| {},
        checkpoint: &lab::no_checkpoint,
    }
}
fn assert_original(item: &Candidate) {
    assert_eq!(
        fs::read(Path::new(&item.source).join("中文.txt")).unwrap(),
        b"original"
    );
    assert!(native::directory_identity(&item.source).is_ok());
}

#[test]
fn corrupt_or_changed_state_never_authorizes_snapshot_deletion() {
    let _serial = native::serialize_operation_test();
    let (user, target, id) = fixture("snapshot-contract");
    let _user = native::use_test_user(user.clone());
    let cancel = AtomicBool::new(false);
    let item = candidate(&user, &format!("Snapshot-{id}"), &cancel);
    let op = Operation::prepare(&user, &item, &target, &cancel).unwrap();
    op.migrate(&options(&cancel)).unwrap();
    let control = op.root().join("control");
    let state_file = control.join("state.json");
    let marker_file = op.root().join("transaction.json");
    let state_bytes = fs::read(&state_file).unwrap();
    let marker_bytes = fs::read(&marker_file).unwrap();
    let sentinel = control.join("state-0-0.previous.json");
    fs::write(&sentinel, b"retained recovery evidence").unwrap();
    fs::write(control.join("state-keep.json"), b"not a previous snapshot").unwrap();
    let snapshot = crate::junk::scan_operation_snapshots(&user, op.root()).unwrap();
    assert_eq!(snapshot.categories.len(), 1);
    assert!(snapshot.categories[0].count > 0);
    let plan = crate::junk::plan(&snapshot, &[0], true).unwrap();

    // Valid JSON with invalid inventory structure must not be hidden as completed.
    for (file, original, key) in [
        (&state_file, &state_bytes, "baseline"),
        (&state_file, &state_bytes, "restore_baseline"),
        (&marker_file, &marker_bytes, "production"),
    ] {
        let mut value: serde_json::Value = serde_json::from_slice(original).unwrap();
        if key == "production" {
            value["production"]["baseline"] = serde_json::json!({"entries": "invalid"});
        } else {
            value[key] = serde_json::json!("invalid inventory");
        }
        fs::write(file, serde_json::to_vec(&value).unwrap()).unwrap();
        let found = discover(&user).unwrap();
        assert!(found
            .iter()
            .any(|p| p.root == op.root().to_string_lossy() && p.summary.is_err()));
        let rejected = crate::junk::scan_operation_snapshots(&user, op.root()).unwrap();
        assert!(rejected.categories.is_empty());
        assert!(!rejected.issues.is_empty());
        assert!(crate::junk::execute(&user, &plan, &cancel, &|_| {}).is_err());
        assert!(sentinel.exists());
        fs::write(file, original).unwrap();
    }

    // Even a different healthy, completed revision invalidates the scanned plan.
    let mut value: serde_json::Value = serde_json::from_slice(&state_bytes).unwrap();
    value["revision"] = serde_json::json!(value["revision"].as_u64().unwrap() + 1);
    fs::write(&state_file, serde_json::to_vec(&value).unwrap()).unwrap();
    assert!(crate::junk::execute(&user, &plan, &cancel, &|_| {})
        .unwrap_err()
        .contains("事务状态发生变化"));
    assert!(sentinel.exists());
    fs::write(&state_file, &state_bytes).unwrap();

    // An interrupted restore has not committed its ledger: the old ledger hash
    // alone must never authorize deleting its previous state snapshots.
    let ledger = Path::new(&user.profile).join(".cdrive_migration_manifest.json");
    let ledger_bytes = fs::read(&ledger).unwrap();
    let hook = |phase: &str| {
        if phase == "RestorePublishIntent" {
            Err("injected restore interruption".into())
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
    assert_eq!(
        op.summary().unwrap().phase,
        Some(Phase::RestorePublishIntent)
    );
    assert_eq!(fs::read(&ledger).unwrap(), ledger_bytes);
    assert!(crate::junk::execute(&user, &plan, &cancel, &|_| {})
        .unwrap_err()
        .contains("事务尚未完成"));
    assert!(sentinel.exists());
    assert_eq!(
        op.recover(&options(&cancel)).unwrap().phase,
        Some(Phase::Restored)
    );
    assert_original(&item);

    // A new confirmed snapshot after recovery may delete only previous files.
    let snapshot = crate::junk::scan_operation_snapshots(&user, op.root()).unwrap();
    let plan = crate::junk::plan(&snapshot, &[0], true).unwrap();
    let current_state = fs::read(&state_file).unwrap();
    let report = crate::junk::execute(&user, &plan, &cancel, &|_| {}).unwrap();
    assert!(report.contains("跳过 0 个"), "{report}");
    assert!(!sentinel.exists());
    assert_eq!(fs::read(&state_file).unwrap(), current_state);
    assert!(control.join("execution-started.json").exists());
    assert!(control.join("state-keep.json").exists());
    assert_eq!(fs::read(&marker_file).unwrap(), marker_bytes);
    assert_original(&item);
}

#[test]
fn migration_errors_and_cancellation_restore_paths_before_returning() {
    let _serial = native::serialize_operation_test();
    let (user, target, id) = fixture("migrate");
    let _user = native::use_test_user(user.clone());
    let cancel = AtomicBool::new(false);
    for (i, boundary) in ["isolate_action", "copy_started", "Copied", "Verified"]
        .iter()
        .enumerate()
    {
        let item = candidate(&user, &format!("Auto-{id}-error-{i}"), &cancel);
        let plan = preview(&user, &item, &target, &cancel).unwrap();
        let op = Operation::prepare(&user, &item, &target, &cancel).unwrap();
        let hook = |phase: &str| {
            if phase == *boundary {
                Err("injected migration failure".into())
            } else {
                Ok(())
            }
        };
        let error = op
            .migrate(&RunOptions {
                cancel: &cancel,
                progress: &|_| {},
                checkpoint: &hook,
            })
            .unwrap_err();
        assert!(error.contains("已自动安全回滚"), "{boundary}: {error}");
        assert_eq!(op.summary().unwrap().phase, Some(Phase::RolledBack));
        assert_original(&item);
        assert!(!Path::new(&plan.backup).exists());
        assert!(!Path::new(&plan.destination).exists());
        if i > 0 {
            assert!(PathBuf::from(format!(
                "{}.__incomplete-{}",
                plan.destination,
                op.root().file_name().unwrap().to_string_lossy()
            ))
            .exists());
        }
        assert!(op
            .summary()
            .unwrap()
            .details
            .contains("injected migration failure"));
        assert_eq!(
            op.recover(&options(&cancel)).unwrap().phase,
            Some(Phase::RolledBack)
        );
    }
    for (i, boundary) in ["SourceIsolated", "copy_started", "Verified"]
        .iter()
        .enumerate()
    {
        let item = candidate(&user, &format!("Auto-{id}-cancel-{i}"), &cancel);
        let op = Operation::prepare(&user, &item, &target, &cancel).unwrap();
        let hook = |phase: &str| {
            if phase == *boundary {
                cancel.store(true, Ordering::Release);
            }
            Ok(())
        };
        let error = op
            .migrate(&RunOptions {
                cancel: &cancel,
                progress: &|_| {},
                checkpoint: &hook,
            })
            .unwrap_err();
        assert!(error.contains("已自动安全回滚"), "{boundary}: {error}");
        assert!(cancel.load(Ordering::Acquire));
        assert_original(&item);
        assert_eq!(op.summary().unwrap().phase, Some(Phase::RolledBack));
        cancel.store(false, Ordering::Release);
    }
    assert!(
        manifest::load(&Path::new(&user.profile).join(".cdrive_migration_manifest.json"))
            .unwrap()
            .records
            .is_empty()
    );
}

#[test]
fn restore_errors_and_cancellation_restore_current_mapping_and_allow_retry() {
    let _serial = native::serialize_operation_test();
    let (user, target, id) = fixture("restore");
    let _user = native::use_test_user(user.clone());
    let cancel = AtomicBool::new(false);
    for (i, boundary) in [
        "restore_isolate_action",
        "restore_copy_started",
        "unlink_action",
        "RestoreVerified",
    ]
    .iter()
    .enumerate()
    {
        let item = candidate(&user, &format!("Auto-{id}-error-{i}"), &cancel);
        let plan = preview(&user, &item, &target, &cancel).unwrap();
        let op = Operation::prepare(&user, &item, &target, &cancel).unwrap();
        op.migrate(&options(&cancel)).unwrap();
        fs::write(Path::new(&plan.destination).join("latest.txt"), b"latest").unwrap();
        let hook = |phase: &str| {
            if phase == *boundary {
                Err("injected restore failure".into())
            } else {
                Ok(())
            }
        };
        let error = op
            .restore(&RunOptions {
                cancel: &cancel,
                progress: &|_| {},
                checkpoint: &hook,
            })
            .unwrap_err();
        assert!(error.contains("已自动安全回滚"), "{boundary}: {error}");
        assert_eq!(op.summary().unwrap().phase, Some(Phase::RestoreRolledBack));
        assert!(native::junction_target(Path::new(&item.source)).is_ok());
        assert_eq!(
            fs::read(Path::new(&item.source).join("latest.txt")).unwrap(),
            b"latest"
        );
        assert!(!PathBuf::from(format!("{}.__restoring_src", plan.destination)).exists());
        assert!(Path::new(&plan.backup).exists());
        op.preview_restore(&cancel).unwrap();
        assert_eq!(
            op.restore(&options(&cancel)).unwrap().phase,
            Some(Phase::Restored)
        );
        assert_eq!(
            fs::read(Path::new(&item.source).join("latest.txt")).unwrap(),
            b"latest"
        );
    }
    for (i, boundary) in [
        "RestoreSourceIsolated",
        "restore_copy_started",
        "RestoreVerified",
    ]
    .iter()
    .enumerate()
    {
        let item = candidate(&user, &format!("Auto-{id}-cancel-{i}"), &cancel);
        let op = Operation::prepare(&user, &item, &target, &cancel).unwrap();
        op.migrate(&options(&cancel)).unwrap();
        let hook = |phase: &str| {
            if phase == *boundary {
                cancel.store(true, Ordering::Release);
            }
            Ok(())
        };
        let error = op
            .restore(&RunOptions {
                cancel: &cancel,
                progress: &|_| {},
                checkpoint: &hook,
            })
            .unwrap_err();
        assert!(error.contains("已自动安全回滚"), "{boundary}: {error}");
        assert_eq!(op.summary().unwrap().phase, Some(Phase::RestoreRolledBack));
        assert!(native::junction_target(Path::new(&item.source)).is_ok());
        assert!(cancel.load(Ordering::Acquire));
        cancel.store(false, Ordering::Release);
        op.restore(&options(&cancel)).unwrap();
    }
}

#[test]
fn verification_failure_retains_partial_data_and_conflicts_never_overwrite() {
    let _serial = native::serialize_operation_test();
    let (user, target, id) = fixture("conflict");
    let _user = native::use_test_user(user.clone());
    let cancel = AtomicBool::new(false);
    let item = candidate(&user, &format!("Auto-{id}-verify"), &cancel);
    let plan = preview(&user, &item, &target, &cancel).unwrap();
    let op = Operation::prepare(&user, &item, &target, &cancel).unwrap();
    let hook = |phase: &str| {
        if phase == "Copied" {
            fs::write(
                Path::new(&plan.destination).join("中文.txt"),
                b"changed target content, retain me",
            )
            .unwrap();
        }
        Ok(())
    };
    let error = op
        .migrate(&RunOptions {
            cancel: &cancel,
            progress: &|_| {},
            checkpoint: &hook,
        })
        .unwrap_err();
    assert!(error.contains("已自动安全回滚"));
    assert_original(&item);
    let archive = PathBuf::from(format!(
        "{}.__incomplete-{}",
        plan.destination,
        op.root().file_name().unwrap().to_string_lossy()
    ));
    assert_eq!(
        fs::read(archive.join("中文.txt")).unwrap(),
        b"changed target content, retain me"
    );

    let item = candidate(&user, &format!("Auto-{id}-occupied"), &cancel);
    let op = Operation::prepare(&user, &item, &target, &cancel).unwrap();
    let hook = |phase: &str| {
        if phase == "isolate_action" {
            fs::create_dir(&item.source).unwrap();
            fs::write(
                Path::new(&item.source).join("keep.txt"),
                b"new external data",
            )
            .unwrap();
            return Err("external recreation".into());
        }
        Ok(())
    };
    let error = op
        .migrate(&RunOptions {
            cancel: &cancel,
            progress: &|_| {},
            checkpoint: &hook,
        })
        .unwrap_err();
    assert!(error.contains("自动安全回滚未能完成"));
    assert_eq!(
        fs::read(Path::new(&item.source).join("keep.txt")).unwrap(),
        b"new external data"
    );
    assert_eq!(
        fs::read(Path::new(&format!("{}.__migrating_bak", item.source)).join("中文.txt")).unwrap(),
        b"original"
    );
    fs::remove_file(Path::new(&item.source).join("keep.txt")).unwrap();
    fs::remove_dir(&item.source).unwrap();
    assert_eq!(
        op.recover(&options(&cancel)).unwrap().phase,
        Some(Phase::RolledBack)
    );
    assert_original(&item);
}

#[test]
fn external_state_edits_block_automatic_recovery_and_published_data_is_preserved() {
    let _serial = native::serialize_operation_test();
    let (user, target, id) = fixture("published");
    let _user = native::use_test_user(user.clone());
    let cancel = AtomicBool::new(false);
    let item = candidate(&user, &format!("Auto-{id}-state"), &cancel);
    let op = Operation::prepare(&user, &item, &target, &cancel).unwrap();
    let state_file = op.root().join("control/state.json");
    let hook = |phase: &str| {
        if phase == "isolate_action" {
            let mut state: serde_json::Value =
                serde_json::from_slice(&fs::read(&state_file).unwrap()).unwrap();
            state["revision"] = (state["revision"].as_u64().unwrap() + 10).into();
            fs::write(&state_file, serde_json::to_vec(&state).unwrap()).unwrap();
            return Err("external state edit".into());
        }
        Ok(())
    };
    let error = op
        .migrate(&RunOptions {
            cancel: &cancel,
            progress: &|_| {},
            checkpoint: &hook,
        })
        .unwrap_err();
    assert!(error.contains("事务状态已变化"));
    assert!(!Path::new(&item.source).exists());
    assert!(Path::new(&format!("{}.__migrating_bak", item.source)).exists());
    op.recover(&options(&cancel)).unwrap();
    assert_original(&item);

    let item = candidate(&user, &format!("Auto-{id}-live"), &cancel);
    let op = Operation::prepare(&user, &item, &target, &cancel).unwrap();
    let hook = |phase: &str| {
        if phase == "publish_action" {
            fs::write(
                Path::new(&item.source).join("new-after-publish.txt"),
                b"new current data",
            )
            .unwrap();
            return Err("after publication".into());
        }
        Ok(())
    };
    let error = op
        .migrate(&RunOptions {
            cancel: &cancel,
            progress: &|_| {},
            checkpoint: &hook,
        })
        .unwrap_err();
    assert!(error.contains("已进入发布阶段"));
    assert_eq!(
        fs::read(Path::new(&item.source).join("new-after-publish.txt")).unwrap(),
        b"new current data"
    );
    assert_eq!(
        op.recover(&options(&cancel)).unwrap().phase,
        Some(Phase::Migrated)
    );
    let hook = |phase: &str| {
        if phase == "restore_publish_action" {
            fs::write(
                Path::new(&item.source).join("new-after-restore.txt"),
                b"new restored data",
            )
            .unwrap();
            return Err("after restore publication".into());
        }
        Ok(())
    };
    let error = op
        .restore(&RunOptions {
            cancel: &cancel,
            progress: &|_| {},
            checkpoint: &hook,
        })
        .unwrap_err();
    assert!(error.contains("已进入发布阶段"));
    assert!(native::directory_identity(&item.source).is_ok());
    assert_eq!(
        op.recover(&options(&cancel)).unwrap().phase,
        Some(Phase::Restored)
    );
    assert_eq!(
        fs::read(Path::new(&item.source).join("new-after-restore.txt")).unwrap(),
        b"new restored data"
    );
    assert_eq!(
        fs::read(Path::new(&item.source).join("new-after-publish.txt")).unwrap(),
        b"new current data"
    );
}

#[test]
fn cancellation_during_final_path_switch_finishes_boundary_without_old_backup_overwrite() {
    let _serial = native::serialize_operation_test();
    let (user, target, id) = fixture("cutover");
    let _user = native::use_test_user(user.clone());
    let cancel = AtomicBool::new(false);
    let item = candidate(&user, &format!("Auto-{id}"), &cancel);
    let op = Operation::prepare(&user, &item, &target, &cancel).unwrap();
    let hook = |phase: &str| {
        if phase == "publish_action" {
            cancel.store(true, Ordering::Release);
        }
        Ok(())
    };
    assert_eq!(
        op.migrate(&RunOptions {
            cancel: &cancel,
            progress: &|_| {},
            checkpoint: &hook
        })
        .unwrap()
        .phase,
        Some(Phase::Migrated)
    );
    assert!(cancel.load(Ordering::Acquire));
    cancel.store(false, Ordering::Release);
    fs::write(Path::new(&item.source).join("latest.txt"), b"latest").unwrap();
    let hook = |phase: &str| {
        if phase == "RestoreLinkRemoved" {
            cancel.store(true, Ordering::Release);
        }
        Ok(())
    };
    assert_eq!(
        op.restore(&RunOptions {
            cancel: &cancel,
            progress: &|_| {},
            checkpoint: &hook
        })
        .unwrap()
        .phase,
        Some(Phase::Restored)
    );
    assert!(cancel.load(Ordering::Acquire));
    assert_eq!(
        fs::read(Path::new(&item.source).join("latest.txt")).unwrap(),
        b"latest"
    );
}

#[test]
fn publish_action_failure_recovery_populates_link_id_for_future_restore() {
    let _serial = native::serialize_operation_test();
    let (user, target, id) = fixture("publish-link-id");
    let _user = native::use_test_user(user.clone());
    let cancel = AtomicBool::new(false);
    let item = candidate(&user, &format!("PubLink-{id}"), &cancel);
    let op = Operation::prepare(&user, &item, &target, &cancel).unwrap();
    let hook = |phase: &str| {
        if phase == "publish_action" {
            Err("simulated crash after create_junction before Published".into())
        } else {
            Ok(())
        }
    };
    let err = op
        .migrate(&RunOptions {
            cancel: &cancel,
            progress: &|_| {},
            checkpoint: &hook,
        })
        .unwrap_err();
    assert!(err.contains("已进入发布阶段"), "{err}");
    assert_eq!(op.summary().unwrap().phase, Some(Phase::PublishIntent));
    assert_eq!(
        op.recover(&options(&cancel)).unwrap().phase,
        Some(Phase::Migrated)
    );
    op.preview_restore(&cancel).unwrap();
    assert_eq!(
        op.restore(&options(&cancel)).unwrap().phase,
        Some(Phase::Restored)
    );
    assert_original(&item);
}

#[test]
fn legacy_prepare_allows_prior_restore_rolled_back_transaction() {
    let _serial = native::serialize_operation_test();
    let (user, target, id) = fixture("legacy-after-restore-rb");
    let _user = native::use_test_user(user.clone());
    let cancel = AtomicBool::new(false);
    let item = candidate(&user, &format!("Prior-{id}"), &cancel);
    let op = Operation::prepare(&user, &item, &target, &cancel).unwrap();
    assert_eq!(
        op.migrate(&options(&cancel)).unwrap().phase,
        Some(Phase::Migrated)
    );
    let hook = |phase: &str| {
        if phase == "restore_isolate_action" {
            Err("injected restore failure".into())
        } else {
            Ok(())
        }
    };
    assert!(op
        .restore(&RunOptions {
            cancel: &cancel,
            progress: &|_| {},
            checkpoint: &hook,
        })
        .is_err());
    assert_eq!(op.summary().unwrap().phase, Some(Phase::RestoreRolledBack));

    let legacy_name = format!("LegacyAfterRB-{id}");
    let legacy_source = Path::new(&user.profile).join(&legacy_name);
    let legacy_target = destination_base(&target)
        .join("UserRoot")
        .join(&legacy_name);
    fs::create_dir_all(&legacy_target).unwrap();
    fs::write(legacy_target.join("data.txt"), b"legacy-data").unwrap();
    native::create_junction(&legacy_source, &legacy_target).unwrap();
    let legacy_record = manifest::MigrationRecord::from_value(serde_json::json!({
        "Name": legacy_name,
        "Tag": "用户根目录",
        "SrcPath": legacy_source.to_string_lossy(),
        "DstPath": legacy_target.to_string_lossy(),
        "BakPath": "",
        "BackupState": "deleted",
        "VerifyState": "full",
        "Files": 1,
        "Bytes": 11,
        "Links": 0,
        "ExtraAction": "none"
    }))
    .unwrap();
    let ledger = Path::new(&user.profile).join(".cdrive_migration_manifest.json");
    let mut records = manifest::load(&ledger).unwrap().records;
    records.push(legacy_record.clone());
    manifest::Store::open(&ledger)
        .unwrap()
        .commit(&records)
        .unwrap();

    let legacy_op = crate::legacy::prepare(&legacy_record, &Capacity::default(), &cancel).unwrap();
    assert_eq!(
        legacy_op.restore(&options(&cancel)).unwrap().phase,
        Some(Phase::Restored)
    );
    assert_eq!(
        fs::read(legacy_source.join("data.txt")).unwrap(),
        b"legacy-data"
    );
}
