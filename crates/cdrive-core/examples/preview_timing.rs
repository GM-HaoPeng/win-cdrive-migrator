//! Read-only preview timing against an explicitly supplied C: test fixture.
use cdrive_core::{native, scanner, transaction};
use std::{path::Path, sync::atomic::AtomicBool, time::Instant};
fn main() -> Result<(), String> {
    let source = std::env::args()
        .nth(1)
        .ok_or("preview_timing <C: fixture directory>")?;
    let parent = Path::new(&source)
        .parent()
        .ok_or("fixture parent missing")?;
    let user = native::UserContext {
        profile: parent.to_string_lossy().into(),
        local: parent.to_string_lossy().into(),
        roaming: parent.to_string_lossy().into(),
        sid: "read-only-benchmark".into(),
        account: "read-only-benchmark".into(),
        session_matches: true,
    };
    let cancel = AtomicBool::new(false);
    let (stats, issues) = scanner::directory_stats(&source, &cancel, |_| {})?;
    let candidate = scanner::Candidate {
        name: Path::new(&source)
            .file_name()
            .ok_or("name missing")?
            .to_string_lossy()
            .into(),
        source: source.clone(),
        kind: scanner::RootKind::UserRoot,
        identity: Some(native::directory_identity(&source)?),
        stats: stats.clone(),
        issues,
    };
    let target = native::volume("D:\\")?;
    let start = Instant::now();
    let result = transaction::preview(&user, &candidate, &target, &cancel)?;
    println!(
        "{}",
        serde_json::json!({"elapsed_ms":start.elapsed().as_secs_f64()*1000.0,"files":stats.files,"directories":stats.directories,"bytes":result.bytes,"source":result.source,"destination":result.destination,"source_exists":Path::new(&source).is_dir(),"destination_exists":Path::new(&result.destination).exists()})
    );
    Ok(())
}
