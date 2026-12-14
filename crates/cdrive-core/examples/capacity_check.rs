//! Read-only full metadata/permission capacity check; never migrates data.
use cdrive_core::{settings::Capacity, verifier};
use std::{path::Path, sync::atomic::AtomicBool, time::Instant};
fn main() -> Result<(), String> {
    let source = std::env::args()
        .nth(1)
        .ok_or("capacity_check <directory> [baseline-MiB]")?;
    let mut capacity = Capacity::default();
    if let Some(value) = std::env::args().nth(2) {
        capacity.baseline_mib = value.parse().map_err(|_| "invalid MiB")?;
    }
    let start = Instant::now();
    let inventory = verifier::inventory_with_capacity(
        Path::new(&source),
        &AtomicBool::new(false),
        true,
        &capacity,
        |_| {},
    )?;
    let bytes = serde_json::to_vec(&inventory)
        .map_err(|e| e.to_string())?
        .len();
    println!(
        "{}",
        serde_json::json!({"entries":inventory.entries.len(),"files":inventory.files,"metadata_bytes":bytes,"baseline_mib":capacity.baseline_mib,"seconds":start.elapsed().as_secs_f64(),"readonly":true})
    );
    Ok(())
}
