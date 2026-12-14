use cdrive_core::{
    exclusion,
    manifest::{self, MigrationRecord, Store},
    native,
    scanner::{self, RootKind, ScanRoot},
};
use serde_json::json;
static LEDGER_CASE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
use std::{
    fs,
    path::PathBuf,
    sync::atomic::AtomicBool,
    time::{SystemTime, UNIX_EPOCH},
};
fn record() -> serde_json::Value {
    json!({"Name":"测试目录","Tag":"AppData\\Local","SrcPath":"C:\\Users\\Tester\\AppData\\Local\\测试目录","DstPath":"D:\\CDriveMigrated\\Local\\测试目录","BackupState":"kept","VerifyState":"full","SizeGB":1.25,"Files":2,"Bytes":42,"Links":0,"BackupDeletedAt":"unknown","Future":{"nested":[1,true,"中文"]}})
}
fn fixture() -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "cdrive-contract-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&root).unwrap();
    root
}
#[test]
fn manifest_legacy_shapes_and_unknown_values_round_trip() {
    let single = record();
    let bytes = serde_json::to_vec(&single).unwrap();
    let records = manifest::decode(&bytes).unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].value(), single);
    let mut bom = vec![0xef, 0xbb, 0xbf];
    bom.extend(&bytes);
    assert_eq!(manifest::decode(&bom).unwrap(), records);
    assert_eq!(
        manifest::decode(&manifest::encode(&records).unwrap()).unwrap(),
        records
    );
    for bytes in [b"".as_slice(), b" \r\n", b"[]"] {
        assert!(manifest::decode(bytes).unwrap().is_empty());
    }
    assert_eq!(manifest::encode(&[]).unwrap(), b"[]");
}
#[test]
fn fractional_capacity_and_unknown_float_survive_atomic_commit() {
    let _serial = LEDGER_CASE_LOCK.lock().unwrap();
    let mut value = record();
    value["Bytes"] = json!(67);
    value["SizeGB"] = json!(67.0_f64 / 1073741824.0);
    value["Future"]["precise_float"] = json!(0.12345678912345678_f64);
    let records = vec![MigrationRecord::from_value(value).unwrap()];
    assert_eq!(
        manifest::decode(&manifest::encode(&records).unwrap()).unwrap(),
        records
    );
    let file = fixture().join("fractional.json");
    Store::open(&file).unwrap().commit(&records).unwrap();
    assert_eq!(manifest::load(&file).unwrap().records, records);
}
#[test]
fn manifest_rejects_corrupt_types_duplicates_and_bad_paths() {
    for raw in [
        "null",
        "[null]",
        "[{}]",
        "{\"Name\":\"x\",\"Name\":\"y\"}",
        "[[]]",
    ] {
        assert!(manifest::decode(raw.as_bytes()).is_err(), "{raw}");
    }
    for (field, value) in [
        ("Bytes", json!(-1)),
        ("Files", json!(1.5)),
        ("SizeGB", json!(-1)),
        ("BakPath", json!(null)),
        ("SrcPath", json!("C:\\x\\..\\测试目录")),
    ] {
        let mut r = record();
        r[field] = value;
        assert!(
            manifest::decode(&serde_json::to_vec(&vec![r]).unwrap()).is_err(),
            "{field}"
        );
    }
    assert!(manifest::decode(&serde_json::to_vec(&vec![record(), record()]).unwrap()).is_err());
    let mut r = record();
    r["BackupState"] = json!("future-state");
    assert!(!MigrationRecord::from_value(r).unwrap().known_states());
}
#[test]
fn atomic_ledger_retains_backup_and_refuses_external_changes() {
    let _serial = LEDGER_CASE_LOCK.lock().unwrap();
    let root = fixture();
    let ledger = root.join("manifest.json");
    let first = Store::open(&ledger).unwrap();
    assert!(first.snapshot().records.is_empty());
    first.commit(&[]).unwrap();
    assert_eq!(fs::read(&ledger).unwrap(), b"[]");
    let records = vec![MigrationRecord::from_value(record()).unwrap()];
    let backup = Store::open(&ledger)
        .unwrap()
        .commit(&records)
        .unwrap()
        .unwrap();
    assert_eq!(fs::read(backup).unwrap(), b"[]");
    assert_eq!(manifest::load(&ledger).unwrap().records, records);
    let pending = Store::open(&ledger).unwrap();
    fs::write(&ledger, b"external-corruption").unwrap();
    assert!(pending.commit(&[]).unwrap_err().contains("外部修改"));
    assert_eq!(fs::read(&ledger).unwrap(), b"external-corruption");
    assert!(Store::open(&ledger).is_err());
    let _guard = native::OperationLock::acquire().unwrap();
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "lock_child_probe", "--nocapture"])
        .env("CDRIVE_TEST_LOCK_PROBE", "1")
        .output()
        .unwrap();
    assert!(child.status.success(), "{:?}", child);
    // Keep failed-commit evidence in the isolated temp fixture for inspection.
}
#[test]
fn lock_child_probe() {
    if std::env::var("CDRIVE_TEST_LOCK_PROBE").as_deref() == Ok("1") {
        assert!(native::OperationLock::acquire().is_err());
    }
}

#[test]
fn preflight_rejects_changed_content_identity_and_volume() {
    use cdrive_core::preflight;
    let root = fixture();
    let source = root.join("App");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("data"), b"initial").unwrap();
    let user = native::UserContext {
        sid: "test-only".into(),
        account: "test-only".into(),
        profile: root.to_str().unwrap().into(),
        local: root.to_str().unwrap().into(),
        roaming: root.to_str().unwrap().into(),
        session_matches: true,
    };
    let cancel = AtomicBool::new(false);
    let (stats, issues) =
        scanner::directory_stats(source.to_str().unwrap(), &cancel, |_| {}).unwrap();
    let candidate = scanner::Candidate {
        name: "App".into(),
        source: source.to_str().unwrap().into(),
        kind: RootKind::UserRoot,
        stats,
        issues,
        identity: Some(native::directory_identity(source.to_str().unwrap()).unwrap()),
    };
    let volume = native::volume("D:\\").unwrap();
    let preview = preflight::preview(&user, &candidate, &volume, &cancel).unwrap();
    assert!(preview.destination.ends_with("UserRoot\\App"));
    assert!(!std::path::Path::new(&preview.destination).exists());
    let mut changed = volume.clone();
    changed.guid.push_str("changed");
    assert!(preflight::preview(&user, &candidate, &changed, &cancel)
        .unwrap_err()
        .contains("身份"));
    fs::write(source.join("data"), b"different length").unwrap();
    assert!(preflight::preview(&user, &candidate, &volume, &cancel)
        .unwrap_err()
        .contains("统计"));
    let mut changed = candidate.clone();
    changed.identity.as_mut().unwrap().file_id ^= 1;
    assert!(preflight::preview(&user, &changed, &volume, &cancel)
        .unwrap_err()
        .contains("身份"));
    let mut invalid = candidate;
    invalid.name.clear();
    assert!(preflight::preview(&user, &invalid, &volume, &cancel).is_err());
}
#[test]
fn exclusion_fixture_exactly_matches_local_bat() {
    let bat = include_str!("../../../1_C盘大户智能迁移工具.bat");
    use sha2::{Digest, Sha256};
    assert_eq!(
        format!("{:x}", Sha256::digest(bat.as_bytes())),
        exclusion::BASELINE_SHA256
    );
    let block = bat
        .split("$ExcludeFolders = @(")
        .nth(1)
        .unwrap()
        .split("\n)")
        .next()
        .unwrap();
    let mut names = Vec::new();
    for line in block.lines().filter(|l| !l.trim_start().starts_with('#')) {
        for (i, piece) in line.split('\'').enumerate() {
            if i % 2 == 1 {
                names.push(piece);
            }
        }
    }
    assert_eq!(names, exclusion::FOLDERS);
    for name in [
        ".SSH",
        "OneDrive - 公司",
        "my-updater",
        "SQUIRRELTEMP",
        "x.__restoring_tmp",
        "Docker",
    ] {
        assert!(exclusion::excluded(name, &[]));
    }
    assert!(!exclusion::excluded("JetBrains", &[]));
    assert!(exclusion::excluded("JetBrains", &["JetBrains".into()]));
}
#[test]
fn scanner_counts_real_files_and_stops_at_junctions_and_cancel() {
    let root = fixture();
    let app = root.join("App");
    let protected = root.join(".ssh");
    let sentinel = root.join("sentinel");
    for dir in [&app, &protected, &sentinel] {
        fs::create_dir(dir).unwrap();
    }
    fs::write(app.join("hello.txt"), b"hello").unwrap();
    fs::write(protected.join("secret"), b"do not scan").unwrap();
    fs::write(sentinel.join("outside"), b"external sentinel").unwrap();
    let junction = app.join("link");
    let output = std::process::Command::new("cmd.exe")
        .args(["/d", "/c", "mklink", "/J"])
        .arg(&junction)
        .arg(&sentinel)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "junction fixture failed: {:?}",
        output
    );
    let (stats, _) =
        scanner::directory_stats(app.to_str().unwrap(), &AtomicBool::new(false), |_| {}).unwrap();
    assert_eq!(stats.bytes, 5);
    assert_eq!(stats.files, 1);
    assert_eq!(stats.links, 1);
    let report = scanner::scan(
        &[ScanRoot {
            path: root.to_str().unwrap().into(),
            kind: RootKind::UserRoot,
        }],
        0,
        &[],
        &AtomicBool::new(false),
        |_| {},
    );
    assert!(!report.candidates.iter().any(|c| c.name == ".ssh"));
    assert_eq!(
        fs::read(sentinel.join("outside")).unwrap(),
        b"external sentinel"
    );
    assert!(
        scanner::directory_stats(junction.to_str().unwrap(), &AtomicBool::new(false), |_| {})
            .is_err()
    );
    assert!(
        scanner::directory_stats(app.to_str().unwrap(), &AtomicBool::new(true), |_| {}).is_err()
    );
    assert!(native::directory_identity(app.to_str().unwrap()).is_ok());
    let during_scan = AtomicBool::new(false);
    assert!(
        scanner::directory_stats(app.to_str().unwrap(), &during_scan, |_| {
            during_scan.store(true, std::sync::atomic::Ordering::Release);
        })
        .is_err()
    );
}
