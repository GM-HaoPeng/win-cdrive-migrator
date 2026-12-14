use super::*;
use std::{
    collections::{BTreeSet, HashSet},
    sync::{
        atomic::{AtomicU64, AtomicUsize},
        mpsc,
    },
};

struct Job {
    name: String,
    source: String,
    kind: RootKind,
}
enum Event {
    Started(usize),
    Done(usize, Result<Candidate>),
}
fn report_issue(report: &mut Report, message: String) {
    report.errors += 1;
    if report.issues.len() < 100 {
        report.issues.push(message);
    }
}
fn collect(
    roots: &[ScanRoot],
    additional: &[String],
    cancel: &AtomicBool,
    report: &mut Report,
) -> Vec<Job> {
    let mut jobs = vec![];
    let mut seen = HashSet::new();
    for root in roots {
        if cancel.load(Ordering::Acquire) {
            break;
        }
        if let Err(e) = path::check_ancestors(&root.path, false) {
            report_issue(report, e);
            continue;
        }
        let entries = match fs::read_dir(path::extended(Path::new(&root.path))) {
            Ok(v) => v,
            Err(e) => {
                report_issue(report, format!("{}：{e}", root.path));
                continue;
            }
        };
        for entry in entries {
            if cancel.load(Ordering::Acquire) {
                break;
            }
            let entry = match entry {
                Ok(v) => v,
                Err(e) => {
                    report_issue(report, e.to_string());
                    continue;
                }
            };
            let name = match entry.file_name().into_string() {
                Ok(v) => v,
                Err(_) => {
                    report_issue(report, "目录名无法表示为 Unicode".into());
                    continue;
                }
            };
            if exclusion::excluded(&name, additional) {
                report.excluded += 1;
                continue;
            }
            let source = format!("{}\\{name}", root.path.trim_end_matches('\\'));
            let key = match path::key(&source) {
                Ok(v) => v,
                Err(e) => {
                    report_issue(report, e);
                    continue;
                }
            };
            if !seen.insert(key) {
                report_issue(report, format!("扫描范围重复或名称大小写冲突：{source}"));
                continue;
            }
            let metadata = match entry.metadata() {
                Ok(v) => v,
                Err(e) => {
                    report_issue(report, format!("{source}：{e}"));
                    continue;
                }
            };
            if path::is_reparse(&metadata) {
                report.excluded += 1;
                continue;
            }
            if metadata.is_dir() {
                jobs.push(Job {
                    name,
                    source,
                    kind: root.kind,
                });
            }
        }
    }
    jobs
}
fn execute(job: &Job, cancel: &AtomicBool, visited: &AtomicU64) -> Result<Candidate> {
    let before = native::directory_identity(&job.source)?;
    let mut counted = 0;
    let mut current = 0;
    let result = directory_stats(&job.source, cancel, |count| {
        current = count;
        if count - counted >= 64 {
            visited.fetch_add(count - counted, Ordering::Relaxed);
            counted = count;
        }
    });
    visited.fetch_add(current - counted, Ordering::Relaxed);
    let (mut stats, mut issues) = result?;
    if cancel.load(Ordering::Acquire) {
        return Err("扫描已取消".into());
    }
    let identity = match native::directory_identity(&job.source) {
        Ok(id) if id == before => Some(id),
        _ => {
            issue(&mut stats, &mut issues, "目录身份在扫描期间变化".into());
            None
        }
    };
    Ok(Candidate {
        name: job.name.clone(),
        source: job.source.clone(),
        kind: job.kind,
        stats,
        issues,
        identity,
    })
}
fn update(report: &mut Report, visited: &AtomicU64, start: Instant) {
    report.visited = visited.load(Ordering::Relaxed);
    report.elapsed_ms = start.elapsed().as_millis().min(u64::MAX as u128) as u64;
    report.candidates.sort_by(|a, b| {
        b.stats
            .bytes
            .cmp(&a.stats.bytes)
            .then(a.source.cmp(&b.source))
    });
}
pub(super) fn scan(
    roots: &[ScanRoot],
    threshold: u64,
    additional: &[String],
    cancel: &AtomicBool,
    options: ScanOptions,
    mut publish: impl FnMut(Progress),
) -> Report {
    let start = Instant::now();
    let mut report = Report::default();
    let jobs = collect(roots, additional, cancel, &mut report);
    report.directories_total = jobs.len();
    report.workers = options.workers.clamp(1, 4).min(jobs.len());
    let visited = AtomicU64::new(0);
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        let (sender, receiver) = mpsc::sync_channel(report.workers.max(1) * 2);
        let mut handles = vec![];
        for _ in 0..report.workers {
            let sender = sender.clone();
            let jobs = &jobs;
            let next = &next;
            let visited = &visited;
            handles.push(scope.spawn(move || {
                while !cancel.load(Ordering::Acquire) {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(job) = jobs.get(i) else {
                        break;
                    };
                    if sender.send(Event::Started(i)).is_err() {
                        break;
                    }
                    let result = execute(job, cancel, visited);
                    if sender.send(Event::Done(i, result)).is_err() {
                        break;
                    }
                }
            }));
        }
        drop(sender);
        let mut active = BTreeSet::new();
        let mut first = true;
        let mut last = Instant::now();
        loop {
            match receiver.recv_timeout(Duration::from_millis(120)) {
                Ok(Event::Started(i)) => {
                    active.insert(i);
                }
                Ok(Event::Done(i, result)) => {
                    active.remove(&i);
                    report.directories_done += 1;
                    match result {
                        Ok(candidate) => {
                            report.errors += candidate.stats.errors;
                            report.issues.extend(
                                candidate
                                    .issues
                                    .iter()
                                    .take(100 - report.issues.len())
                                    .cloned(),
                            );
                            if candidate.stats.bytes >= threshold || candidate.stats.errors != 0 {
                                report.candidates.push(candidate);
                            }
                        }
                        Err(_) if cancel.load(Ordering::Acquire) => (),
                        Err(e) => report_issue(&mut report, format!("{}：{e}", jobs[i].source)),
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => (),
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            if (first && !active.is_empty()) || last.elapsed() >= Duration::from_millis(120) {
                update(&mut report, &visited, start);
                report.cancelled = cancel.load(Ordering::Acquire);
                let current = active
                    .iter()
                    .map(|&i| jobs[i].source.as_str())
                    .collect::<Vec<_>>()
                    .join("；");
                publish(Progress {
                    report: report.clone(),
                    current,
                });
                first = false;
                last = Instant::now();
            }
        }
        for handle in handles {
            if handle.join().is_err() {
                report_issue(&mut report, "扫描线程异常，结果不完整".into());
            }
        }
    });
    update(&mut report, &visited, start);
    report.cancelled = cancel.load(Ordering::Acquire);
    publish(Progress {
        report: report.clone(),
        current: String::new(),
    });
    report
}
