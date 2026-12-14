use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub const TOTAL_ROWS: usize = 500;

#[derive(Clone, Debug)]
pub struct RowData {
    pub id: String,
    pub title: String,
    pub detail: String,
    pub badge: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Running,
    Completed,
    Cancelled,
}

// Cumulative snapshots are safe to coalesce: a skipped notification never loses rows.
// The UI appends only the suffix it has not seen, retaining StableList row owners.
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub generation: u64,
    pub rows: Vec<RowData>,
    pub elapsed: Duration,
    pub outcome: Outcome,
}

pub struct Job {
    pub cancel: Arc<AtomicBool>,
    pub handle: JoinHandle<()>,
}

pub fn spawn(
    generation: u64,
    send: impl Fn(Snapshot) -> bool + Send + 'static,
) -> std::io::Result<Job> {
    let cancel = Arc::new(AtomicBool::new(false));
    let worker_cancel = cancel.clone();
    let handle = thread::Builder::new()
        .name(format!("m0-scan-{generation}"))
        .spawn(move || {
            produce(generation, &worker_cancel, Duration::from_millis(16), send);
        })?;
    Ok(Job { cancel, handle })
}

fn produce(
    generation: u64,
    cancel: &AtomicBool,
    row_delay: Duration,
    send: impl Fn(Snapshot) -> bool,
) {
    let started = Instant::now();
    let mut rows = Vec::with_capacity(TOTAL_ROWS);
    for index in 0..TOTAL_ROWS {
        if cancel.load(Ordering::Acquire) {
            break;
        }
        rows.push(row(index));
        if rows.len() % 10 == 0
            && !send(Snapshot {
                generation,
                rows: rows.clone(),
                elapsed: started.elapsed(),
                outcome: Outcome::Running,
            })
        {
            return;
        }
        thread::sleep(row_delay);
    }
    let outcome = if cancel.load(Ordering::Acquire) {
        Outcome::Cancelled
    } else {
        Outcome::Completed
    };
    let _ = send(Snapshot {
        generation,
        rows,
        elapsed: started.elapsed(),
        outcome,
    });
}

fn row(index: usize) -> RowData {
    let names = [
        "开发工具缓存",
        "浏览器测试数据",
        "微信模拟目录",
        "游戏资源样本",
        "中文长路径与空格测试",
    ];
    RowData {
        id: format!("demo/{index:04}"),
        title: format!("{:03} · {}", index + 1, names[index % names.len()]),
        detail: format!(
            "C:\\模拟用户\\AppData\\Local\\示例目录 {:03}\\仅用于 M0 验证",
            index + 1
        ),
        badge: format!(
            "模拟大小 {} MB · 稳定标识 demo/{index:04}",
            500 + index * 13
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn cumulative_delivery_reaches_exactly_500_unique_chinese_rows() {
        let snapshots = RefCell::new(Vec::new());
        produce(7, &AtomicBool::new(false), Duration::ZERO, |value| {
            snapshots.borrow_mut().push(value);
            true
        });
        let snapshots = snapshots.into_inner();
        assert!(snapshots.len() > 1);
        let final_value = snapshots.last().unwrap();
        assert_eq!(final_value.outcome, Outcome::Completed);
        assert_eq!(final_value.rows.len(), TOTAL_ROWS);
        assert_eq!(final_value.generation, 7);
        let keys: std::collections::HashSet<_> = final_value.rows.iter().map(|r| &r.id).collect();
        assert_eq!(keys.len(), TOTAL_ROWS);
        assert!(final_value.rows[499].title.contains("中文"));
    }

    #[test]
    fn cancellation_has_one_terminal_and_no_further_progress() {
        let cancel = AtomicBool::new(false);
        let snapshots = RefCell::new(Vec::new());
        produce(1, &cancel, Duration::ZERO, |value| {
            if value.rows.len() >= 30 {
                cancel.store(true, Ordering::Release);
            }
            snapshots.borrow_mut().push(value);
            true
        });
        let snapshots = snapshots.into_inner();
        assert_eq!(snapshots.last().unwrap().outcome, Outcome::Cancelled);
        assert_eq!(snapshots.last().unwrap().rows.len(), 30);
        assert_eq!(
            snapshots
                .iter()
                .filter(|s| s.outcome != Outcome::Running)
                .count(),
            1
        );
    }

    #[test]
    fn closed_receiver_stops_work_without_a_blocked_producer() {
        let count = std::cell::Cell::new(0);
        produce(1, &AtomicBool::new(false), Duration::ZERO, |_| {
            count.set(count.get() + 1);
            false
        });
        assert_eq!(count.get(), 1);
    }
}
