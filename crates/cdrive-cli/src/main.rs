use cdrive_core::{
    lab::{Lab, RunOptions},
    manifest, native, path,
    scanner::{self, Candidate, ScanRoot},
    transaction,
};
use std::{path::Path, sync::atomic::AtomicBool};
fn main() {
    if let Err(e) = run() {
        eprintln!("{e}");
        std::process::exit(1);
    }
}
fn run() -> Result<(), String> {
    let args: Vec<_> = std::env::args().collect();
    let cancel = AtomicBool::new(false);
    match args.get(1).map(String::as_str) {
        Some("lab-create") => {
            let source = Path::new(args.get(2).ok_or("lab-create <existing-source-base> <existing-target-base>")?);
            let target = Path::new(args.get(3).ok_or("missing target base")?);
            let lab = Lab::create(source, target)?;
            println!("LAB_ROOT={}\n{}", lab.root().display(), lab.summary()?.details);
        }
        Some(command @ ("lab-status" | "lab-migrate" | "lab-restore" | "lab-recover")) => {
            let lab = Lab::open(Path::new(args.get(2).ok_or("missing lab root")?))?;
            let pause = args.iter().position(|s| s == "--pause-at").and_then(|i| args.get(i+1));
            let hook = |boundary: &str| -> Result<(), String> {
                if pause.is_some_and(|v| v == boundary) {
                    use std::io::Write;
                    let file = lab.root().join(format!("control/pause-{boundary}"));
                    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(file).map_err(|e| e.to_string())?;
                    file.write_all(boundary.as_bytes()).and_then(|()| file.sync_all()).map_err(|e| e.to_string())?;
                    loop { std::thread::sleep(std::time::Duration::from_millis(100)); }
                }
                Ok(())
            };
            let progress = |phase: &str| println!("阶段：{phase}");
            let options = RunOptions { cancel: &cancel, progress: &progress, checkpoint: &hook };
            let summary = match command {
                "lab-migrate" => lab.migrate(&options)?,
                "lab-restore" => lab.restore(&options)?,
                "lab-recover" => lab.recover(&options)?,
                _ => lab.summary()?,
            };
            println!("{}", summary.details);
        }
        Some("volumes") => {
            for v in native::volumes() { println!("{v:?}"); }
        }
        Some("manifest-check") => {
            let p = Path::new(args.get(2).ok_or("manifest-check <path>")?);
            let snapshot = manifest::load(p)?;
            println!("{}", String::from_utf8(manifest::encode(&snapshot.records)?).map_err(|e| e.to_string())?);
        }
        Some("fixture-empty") => {
            use std::io::Write;
            let path = Path::new(args.get(2).ok_or("fixture-empty <new-file-path>")?);
            let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(path).map_err(|e| e.to_string())?;
            file.write_all(&manifest::encode(&[])?).and_then(|()| file.sync_all()).map_err(|e| e.to_string())?;
        }
        Some("scan") => {
            let roots = if args.get(2).is_some_and(|s| s == "--sandbox") {
                vec![ScanRoot { path: path::normalize(args.get(3).ok_or("scan --sandbox <absolute-path>")?)?, kind: scanner::RootKind::UserRoot }]
            } else { scanner::roots(&native::user_context()?) };
            let threshold = args.iter().position(|s| s == "--min-mib").map(|i| args.get(i+1).ok_or("missing MiB").and_then(|s| s.parse::<u64>().map_err(|_| "invalid MiB"))).transpose()?.unwrap_or(500).checked_mul(1024 * 1024).ok_or("threshold overflow")?;
            let workers = args.iter().position(|s| s == "--scan-workers").map(|i| args.get(i+1).ok_or("missing worker count").and_then(|s| s.parse::<usize>().map_err(|_| "invalid worker count"))).transpose()?.unwrap_or_else(|| scanner::ScanOptions::default().workers);
            if !(1..=4).contains(&workers) { return Err("scan-workers 必须为 1 至 4".into()); }
            let report = scanner::scan_with_options(&roots, threshold, &[], &cancel, scanner::ScanOptions { workers }, |_| {});
            if args.iter().any(|s| s == "--scan-timing") { eprintln!("{}", serde_json::json!({"elapsed_ms":report.elapsed_ms,"workers":report.workers,"visited":report.visited,"directories_done":report.directories_done,"directories_total":report.directories_total,"cancelled":report.cancelled,"errors":report.errors})); }
            for c in report.candidates { println!("{}", serde_json::json!({"name":c.name,"source":c.source,"bucket":c.kind.bucket(),"bytes":c.stats.bytes,"files":c.stats.files,"directories":c.stats.directories,"links":c.stats.links,"errors":c.stats.errors})); }
            if report.errors != 0 { return Err(format!("扫描不完整：{} 个错误；{:?}", report.errors, report.issues)); }
        }
        Some("preview") => {
            let user = native::user_context()?;
            let source = path::normalize(args.get(2).ok_or("preview <source> <target-root>")?)?;
            let root = scanner::roots(&user).into_iter().find(|r| Path::new(&source).parent().is_some_and(|p| path::key(&p.to_string_lossy()).ok() == path::key(&r.path).ok())).ok_or("source must be a direct child of a known user root")?;
            let (stats, issues) = scanner::directory_stats(&source, &cancel, |_| {})?;
            let candidate = Candidate { name: source.rsplit('\\').next().ok_or("missing name")?.into(), identity: Some(native::directory_identity(&source)?), source, kind: root.kind, stats, issues };
            let volume = native::volume(args.get(3).ok_or("missing target root")?)?;
            println!("{:#?}", transaction::preview(&user, &candidate, &volume, &cancel)?);
        }
        _ => println!("只读业务核心\n  cdrive-cli scan [--sandbox <root>] [--min-mib <MiB>] [--scan-workers <1..4>] [--scan-timing]\n  cdrive-cli volumes\n  cdrive-cli manifest-check <path>\n  cdrive-cli preview <source> <target-root>\n\n仅限自身新建、登记身份的测试实验室：\n  cdrive-cli lab-create <existing-source-base> <existing-target-base>\n  cdrive-cli lab-status <lab-root>\n  cdrive-cli lab-migrate <lab-root>\n  cdrive-cli lab-restore <lab-root>\n  cdrive-cli lab-recover <lab-root>\n正式迁移与还原请在 win-cdrive-migrator 中预检确认；CLI 的真实目录接口只读；备份与过时记录清理请在桌面程序中预检确认，垃圾清理尚未开放。"),
    }
    Ok(())
}
