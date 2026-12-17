use crate::page::{self, DeskCommand, DeskRowCommand, DeskRowVm, DeskVm};
use cdrive_core::{
    cleanup::{self, Kind as CleanupKind},
    exclusion, junk,
    lab::{self, Lab, Phase, RunOptions},
    legacy, manifest,
    native::{
        self,
        media::{self, MediaType, VolumeMedia},
        process::{self, RunningProcess},
        UserContext, Volume,
    },
    path, preflight,
    scanner::{self, Progress, Report, ScanRoot},
    settings::{self, Policy, Settings},
    transaction::{self, Operation},
};
use oneui::{
    view::{StableList, VmContext, VmResult},
    UiDispatcher,
};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    os::windows::process::CommandExt,
    path::Path,
    rc::Rc,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread::JoinHandle,
};

#[derive(Clone)]
pub struct Message {
    generation: u64,
    payload: Payload,
}
#[derive(Clone)]
struct RecordListing {
    snapshot: manifest::Snapshot,
    retained: Vec<manifest::MigrationRecord>,
    issues: Vec<String>,
}
fn load_records(
    file: &Path,
    user: Option<UserContext>,
    cancel: &AtomicBool,
    mut progress: impl FnMut(u64),
) -> cdrive_core::Result<RecordListing> {
    let snapshot = manifest::load(file)?;
    let mut retained = vec![];
    let mut issues = vec![];
    if let Some(user) = user {
        match transaction::discover_with_progress(&user, cancel, &mut progress) {
            Ok(entries) => {
                for entry in entries {
                    match entry.summary {
                        Ok(summary) if summary.phase == Some(Phase::Restored) => {
                            let found = Operation::open(Path::new(&entry.root))
                                .and_then(|op| op.retained_backup_record())
                                .and_then(|r| {
                                    cleanup::backup_pending(&r).map(|pending| pending.then_some(r))
                                });
                            match found {
                                Ok(Some(record)) => retained.push(record),
                                Ok(None) => (),
                                Err(e) => issues.push(e),
                            }
                        }
                        Err(e) => issues.push(e),
                        _ => (),
                    }
                }
            }
            Err(e) => issues.push(e),
        }
    }
    Ok(RecordListing {
        snapshot,
        retained,
        issues,
    })
}
#[derive(Clone)]
enum Payload {
    Scan(Progress, bool),
    Records(cdrive_core::Result<RecordListing>),
    Volumes(Vec<cdrive_core::Result<VolumeMedia>>),
    SettingsSaved(cdrive_core::Result<(Settings, Option<[u8; 32]>)>),
    Preview(Vec<(String, cdrive_core::Result<preflight::Preview>)>),
    PreviewProgress(String, f64),
    Error(String),
    Lab(cdrive_core::Result<lab::Summary>),
    LabProgress(String),
    RestoreReady(cdrive_core::Result<(String, lab::Summary)>),
    Recovery(cdrive_core::Result<Vec<transaction::Pending>>),
    RealProgress(String, f64),
    RealDone(String, bool, usize),
    CleanupReady(cdrive_core::Result<cleanup::Plan>),
    CleanupDone(cdrive_core::Result<String>),
    JunkScanned(cdrive_core::Result<junk::Snapshot>),
    JunkDone(cdrive_core::Result<String>),
    LegacyRestoreReady(
        cdrive_core::Result<(manifest::MigrationRecord, settings::Capacity, lab::Summary)>,
    ),
    ProcessesKilled(Vec<u32>, Vec<(u32, String)>, Vec<RunningProcess>),
    RecordsHealth(Vec<(usize, manifest::RecordHealth)>),
    UpdateChecked(Result<Option<(String, String)>, String>),
}
#[derive(Clone, Copy, PartialEq)]
enum Page {
    Scan,
    Settings,
    About,
    Records,
    Details,
    Lab,
    LabReview,
    RealReview,
    Recovery,
    CleanupReview,
    Junk,
    JunkReview,
}
#[derive(Clone, Copy)]
enum LabAction {
    Create,
    Inspect,
    Migrate,
    Restore,
    Recover,
}
enum RealAction {
    Migrate(Vec<scanner::Candidate>, Volume, Policy),
    Restore(String),
    LegacyRestore(manifest::MigrationRecord, settings::Capacity),
    Recover(String),
}
pub struct Row {
    id: String,
    title: String,
    subtitle: String,
    footnote: String,
    selected: bool,
    checkable: bool,
    open_path: Option<String>,
    badge: String,
    action_label: String,
    action: Option<Rc<dyn Fn(String)>>,
}
impl DeskRowVm for Row {
    fn id(&self) -> &str {
        &self.id
    }
    fn title(&self) -> &str {
        &self.title
    }
    fn subtitle(&self) -> &str {
        &self.subtitle
    }
    fn footnote(&self) -> &str {
        &self.footnote
    }
    fn selected(&self) -> bool {
        self.selected
    }
    fn set_selected(&mut self, value: bool, _: &VmContext) -> VmResult {
        if self.checkable && value != self.selected {
            if let Some(action) = &self.action {
                action(self.id.clone());
            }
        }
        Ok(())
    }
    fn checkable(&self) -> bool {
        self.checkable
    }
    fn actionable(&self) -> bool {
        !self.checkable
    }
    fn openable(&self) -> bool {
        self.open_path.is_some()
    }
    fn badge(&self) -> &str {
        &self.badge
    }
    fn has_badge(&self) -> bool {
        !self.badge.is_empty()
    }
    fn choice_class(&self) -> &str {
        if self.selected {
            "target-choice target-selected"
        } else {
            "target-choice"
        }
    }
    fn action_label(&self) -> &str {
        &self.action_label
    }
    fn invoke(&mut self, command: DeskRowCommand, _: &VmContext) -> VmResult {
        match command {
            DeskRowCommand::Select => {
                if let Some(action) = &self.action {
                    action(self.id.clone());
                }
            }
            DeskRowCommand::OpenFolder => {
                if let Some(path) = &self.open_path {
                    let _ = open_in_explorer(path);
                }
            }
        }
        Ok(())
    }
}
pub struct Desk {
    dispatcher: UiDispatcher,
    user: cdrive_core::Result<UserContext>,
    sandbox: Option<String>,
    focus_source: Option<String>,
    account: String,
    heading: String,
    summary: String,
    detail: String,
    status: String,
    target: String,
    target_volume: Option<Volume>,
    page: Page,
    nav_context: Page,
    rows: StableList<Row>,
    report: Report,
    records: Vec<manifest::MigrationRecord>,
    retained_only: HashSet<String>,
    record_health: HashMap<usize, manifest::RecordHealth>,
    scan_filter: String,
    scan_sort_by_name: bool,
    cdrive_summary: String,
    cdrive_used_ratio: f64,
    migration_overview: String,
    has_retained_backups: bool,
    update_status: String,
    update_url: Option<String>,
    volumes: Vec<Volume>,
    volume_media: HashMap<String, MediaType>,
    target_rows: StableList<Row>,
    target_base: Option<String>,
    preferences: Settings,
    settings_fp: Option<[u8; 32]>,
    settings_issue: String,
    settings_baseline: String,
    settings_entries: String,
    settings_directory: String,
    settings_threshold: String,
    settings_exclusions: String,
    builtin_exclusions: String,
    preview_policy: Policy,
    selected: HashSet<String>,
    selection_summary: String,
    contexts: Vec<VmContext>,
    generation: u64,
    busy: bool,
    task_progress: f64,
    progress_title: String,
    progress_percent: String,
    progress_detail: String,
    cancelling: bool,
    cancel_flag: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    pub selection: Option<Rc<dyn Fn(String)>>,
    pub on_about_shown: Option<Rc<dyn Fn()>>,
    sender: Option<Arc<dyn Fn(Message) + Send + Sync>>,
    lab_path: String,
    lab_valid: bool,
    lab_phase: Option<Phase>,
    pending_lab: Option<(LabAction, String)>,
    confirm_label: String,
    lab_work: bool,
    close_prompt: bool,
    close_prompt_saved: Option<(String, String, String)>,
    real_work: bool,
    pending_real: Option<RealAction>,
    preview_candidates: Vec<scanner::Candidate>,
    preview_target: Option<Volume>,
    restore_record: Option<manifest::MigrationRecord>,
    recovery: Vec<transaction::Pending>,
    real_confirm_label: String,
    locking_processes: Vec<RunningProcess>,
    kill_processes_label: String,
    review_base_brief: String,
    pending_cleanup: Option<cleanup::Plan>,
    cleanup_ack: bool,
    junk_snapshot: Option<junk::Snapshot>,
    junk_selected: HashSet<usize>,
    junk_plan: Option<junk::Plan>,
    junk_ack: bool,
    keep_logs: bool,
    developer_tools: bool,
    advanced_settings: bool,
    record_more: bool,
    technical_details: bool,
    review_brief: String,
}
impl Desk {
    pub fn new(dispatcher: UiDispatcher, sandbox: Option<String>) -> Self {
        let developer_tools = sandbox.is_some();
        let user = native::user_context();
        let mut account = match &user {
            Ok(u) => format!(
                "{} · {}{}",
                u.account,
                u.profile,
                if u.session_matches {
                    ""
                } else {
                    " · 会话身份待核对"
                }
            ),
            Err(e) => format!("无法确认用户：{e}"),
        };
        if sandbox.is_some() {
            account.push_str(" · 测试目录模式");
        }
        let summary = if sandbox.is_some() {
            "测试目录模式 · 仅扫描指定夹具，不执行迁移"
        } else {
            "把占空间的文件夹搬到其他磁盘，软件仍可从原位置使用。"
        };
        let settings_file = user.as_ref().ok().map(settings::file);
        let loaded = settings_file
            .as_ref()
            .ok_or_else(|| "账户不可用".to_owned())
            .and_then(|p| settings::load_snapshot(p));
        let (preferences, settings_fp, settings_issue) = match loaded {
            Ok((settings, fingerprint)) => (settings, fingerprint, String::new()),
            Err(error) => (
                Settings::default(),
                settings_file
                    .as_ref()
                    .and_then(|p| settings::fingerprint(p).ok())
                    .flatten(),
                error,
            ),
        };
        Self {
            settings_baseline: preferences.capacity.baseline_mib.to_string(),
            settings_entries: preferences.capacity.max_entries.to_string(),
            settings_directory: preferences
                .destination
                .as_ref()
                .map_or_else(String::new, |d| d.base.clone()),
            settings_threshold: preferences.scan_threshold_mib.to_string(),
            settings_exclusions: preferences.additional_exclusions.join(", "),
            builtin_exclusions: exclusion::builtin_summary(),
            preferences,
            settings_fp,
            settings_issue,
            target_rows: StableList::new(),
            target_base: None,
            preview_policy: Policy::default(),
            dispatcher,
            user,
            sandbox,
            focus_source: None,
            account,
            heading: "给 C 盘腾出空间".into(),
            summary: summary.into(),
            detail: String::new(),
            status: "扫描只读取信息，不会搬移或删除文件。".into(),
            target: "尚未选择".into(),
            target_volume: None,
            page: Page::Scan,
            nav_context: Page::Scan,
            rows: StableList::new(),
            report: Report::default(),
            records: Vec::new(),
            retained_only: HashSet::new(),
            record_health: HashMap::new(),
            scan_filter: String::new(),
            scan_sort_by_name: false,
            cdrive_summary: String::new(),
            cdrive_used_ratio: 0.0,
            migration_overview: String::new(),
            has_retained_backups: false,
            update_status: "点击“检查更新”可查询 GitHub 最新版本。".into(),
            update_url: None,
            volumes: Vec::new(),
            volume_media: HashMap::new(),
            selected: HashSet::new(),
            selection_summary: "已勾选 0 项 · 0.00 GiB".into(),
            contexts: Vec::new(),
            generation: 0,
            busy: false,
            task_progress: 0.0,
            progress_title: String::new(),
            progress_percent: String::new(),
            progress_detail: String::new(),
            cancelling: false,
            cancel_flag: Arc::new(AtomicBool::new(false)),
            worker: None,
            selection: None,
            on_about_shown: None,
            sender: None,
            lab_path: String::new(),
            lab_valid: false,
            lab_phase: None,
            pending_lab: None,
            confirm_label: String::new(),
            lab_work: false,
            close_prompt: false,
            close_prompt_saved: None,
            real_work: false,
            pending_real: None,
            preview_candidates: vec![],
            preview_target: None,
            restore_record: None,
            recovery: vec![],
            real_confirm_label: String::new(),
            locking_processes: vec![],
            kill_processes_label: String::new(),
            review_base_brief: String::new(),
            pending_cleanup: None,
            cleanup_ack: false,
            junk_snapshot: None,
            junk_selected: HashSet::new(),
            junk_plan: None,
            junk_ack: false,
            keep_logs: true,
            developer_tools,
            advanced_settings: false,
            record_more: false,
            technical_details: false,
            review_brief: String::new(),
        }
    }
    pub fn set_sender(&mut self, sender: Arc<dyn Fn(Message) + Send + Sync>) {
        self.sender = Some(sender);
    }
    fn notify(&self) -> VmResult {
        for cx in &self.contexts {
            for id in [
                page::SCAN_HAS_RESULTS,
                page::SCAN_FILTER,
                page::SCAN_SORT_LABEL,
                page::SHOW_OVERVIEW,
                page::CDRIVE_SUMMARY,
                page::CDRIVE_USED_RATIO,
                page::MIGRATION_OVERVIEW,
                page::HAS_RETAINED_BACKUPS,
                page::SETTINGS_CONTENT_HEIGHT,
                page::SCAN_START,
                page::SCAN_GUIDANCE,
                page::DEVELOPER_TOOLS,
                page::ADVANCED_SETTINGS,
                page::ADVANCED_LABEL,
                page::CAN_GO_BACK,
                page::BACK_LABEL,
                page::RECORD_DETAILS,
                page::RECORD_NAME,
                page::RECORD_SOURCE,
                page::RECORD_DESTINATION,
                page::RECORD_TIME,
                page::RECORD_BACKUP,
                page::RECORD_GUIDANCE,
                page::HAS_RECORD_HEALTH,
                page::RECORD_HEALTH_SUMMARY,
                page::CAN_CHECK_RECORDS,
                page::CAN_CHECK_BACKUP,
                page::RECORD_MORE,
                page::RECORD_MORE_LABEL,
                page::CAN_TOGGLE_DETAILS,
                page::TECHNICAL_LABEL,
                page::JUNK_NAV_CLASS,
                page::CAN_SHOW_JUNK_ISSUES,
                page::JUNK_DIAGNOSTICS,
                page::JUNK_PAGE,
                page::JUNK_REVIEW,
                page::CAN_REVIEW_JUNK,
                page::CAN_CONFIRM_JUNK,
                page::JUNK_ACK,
                page::KEEP_LOGS,
                page::ACCOUNT,
                page::SCAN_NAV_CLASS,
                page::SETTINGS_NAV_CLASS,
                page::SETTINGS_PAGE,
                page::ABOUT_NAV_CLASS,
                page::ABOUT_PAGE,
                page::UPDATE_STATUS,
                page::HAS_UPDATE,
                page::SETTINGS_BASELINE,
                page::SETTINGS_ENTRIES,
                page::SETTINGS_DIRECTORY,
                page::SETTINGS_THRESHOLD,
                page::SETTINGS_EXCLUSIONS,
                page::BUILTIN_EXCLUSIONS,
                page::RECORDS_NAV_CLASS,
                page::RECOVERY_NAV_CLASS,
                page::LAB_NAV_CLASS,
                page::SHOW_EMPTY,
                page::EMPTY_TITLE,
                page::EMPTY_MESSAGE,
                page::SHOW_LOADING,
                page::LOADING_TITLE,
                page::LOADING_MESSAGE,
                page::HEADING,
                page::SUMMARY,
                page::DETAIL,
                page::STATUS,
                page::BUSY,
                page::SHOW_PROGRESS,
                page::TASK_PROGRESS,
                page::PROGRESS_TITLE,
                page::PROGRESS_PERCENT,
                page::PROGRESS_DETAIL,
                page::IDLE,
                page::CAN_PREVIEW,
                page::REAL_REVIEW,
                page::CAN_CONFIRM_REAL,
                page::CAN_RESTORE_REAL,
                page::RECORD_ACTIONS,
                page::CAN_REMOVE_RECORD,
                page::RECORDS_CONTEXT,
                page::CLEANUP_REVIEW,
                page::CAN_CONFIRM_CLEANUP,
                page::CLEANUP_ACK,
                page::CLEANUP_ACK_LABEL,
                page::CLEANUP_CONFIRM_LABEL,
                page::REAL_CONFIRM_LABEL,
                page::HAS_LOCKING_PROCESSES,
                page::KILL_PROCESSES_LABEL,
                page::SELECTION_SUMMARY,
                page::TARGET,
                page::SHOW_LIST,
                page::SHOW_DETAILS,
                page::SCAN_PAGE,
                page::LAB_PAGE,
                page::LAB_REVIEW,
                page::CLOSE_PROMPT,
                page::CAN_LAB_MIGRATE,
                page::CAN_LAB_RESTORE,
                page::CAN_LAB_RECOVER,
                page::CONFIRM_LABEL,
                page::LAB_PATH,
            ] {
                cx.notify(id)?;
            }
        }
        Ok(())
    }
    fn notify_progress(&self) -> VmResult {
        for cx in &self.contexts {
            cx.notify(page::STATUS)?;
            cx.notify(page::SUMMARY)?;
            cx.notify(page::TASK_PROGRESS)?;
            cx.notify(page::PROGRESS_TITLE)?;
            cx.notify(page::PROGRESS_PERCENT)?;
            cx.notify(page::PROGRESS_DETAIL)?;
        }
        Ok(())
    }
    fn set_progress(&mut self, value: f64, title: impl Into<String>, detail: impl Into<String>) {
        let clamped = value.clamp(0.0, 1.0);
        self.task_progress = clamped;
        self.progress_title = title.into();
        self.progress_percent = format!("{}%", (clamped * 100.0).round() as u32);
        self.progress_detail = detail.into();
    }
    fn review_process_targets(&self) -> Vec<(String, String)> {
        match &self.pending_real {
            Some(RealAction::Migrate(candidates, _, _)) => candidates
                .iter()
                .map(|c| (c.name.clone(), c.source.clone()))
                .collect(),
            Some(RealAction::LegacyRestore(record, _)) => vec![
                (
                    record.text("Name").to_owned(),
                    record.text("SrcPath").to_owned(),
                ),
                (
                    record.text("Name").to_owned(),
                    record.text("DstPath").to_owned(),
                ),
            ],
            Some(RealAction::Restore(_)) => self
                .restore_record
                .as_ref()
                .map(|r| {
                    vec![
                        (r.text("Name").to_owned(), r.text("SrcPath").to_owned()),
                        (r.text("Name").to_owned(), r.text("DstPath").to_owned()),
                    ]
                })
                .unwrap_or_default(),
            _ => Vec::new(),
        }
    }
    fn update_locking_processes(&mut self, processes: Vec<RunningProcess>) {
        self.locking_processes = processes;
        self.kill_processes_label = if self.locking_processes.is_empty() {
            String::new()
        } else {
            format!("结束占用进程（{} 个）", self.locking_processes.len())
        };
        if self.locking_processes.is_empty() {
            self.review_brief = self.review_base_brief.clone();
        } else {
            let list = self
                .locking_processes
                .iter()
                .map(|p| format!("  - {} (PID {}) · {}", p.name, p.pid, p.reason))
                .collect::<Vec<_>>()
                .join("\n");
            self.review_brief = format!(
                "⚠ 检测到 {} 个可能占用所选目录的进程正在运行（搬移前请先保存工作并关闭，或点击上方“结束占用进程”）：\n{}\n\n{}",
                self.locking_processes.len(),
                list,
                self.review_base_brief
            );
        }
    }
    pub fn refresh_targets(&mut self) -> VmResult {
        if self.busy {
            return Ok(());
        }
        self.start(|_, _, _| Payload::Volumes(media::volumes()))
    }
    fn update_targets(&mut self) -> VmResult {
        if let Some(volume) = &self.target_volume {
            if self.target_base.is_none() {
                self.target_base = Some(format!("{}CDriveMigrated", volume.root));
            }
            self.target = format!("保存位置：{}", self.target_base.as_deref().unwrap_or(""));
        } else {
            self.target_base = None;
            self.target = if self.preferences.destination.is_some() {
                "原来的保存磁盘暂不可用，请重新选择。".into()
            } else {
                "请选择一个空间充足的磁盘；也可在设置中保存默认位置。".into()
            };
        }
        let rows = self
            .volumes
            .iter()
            .map(|volume| {
                let selected = self
                    .target_volume
                    .as_ref()
                    .is_some_and(|v| v.guid == volume.guid && v.serial == volume.serial);
                let row = Row {
                    id: format!("target/{}", volume.root),
                    title: format!(
                        "{}{} · {} · {} 可用",
                        if selected { "已选 " } else { "" },
                        volume.root.trim_end_matches('\\'),
                        self.volume_media
                            .get(&volume.guid)
                            .copied()
                            .unwrap_or(MediaType::Unknown)
                            .label(),
                        format_size(volume.available)
                    ),
                    subtitle: String::new(),
                    footnote: String::new(),
                    selected,
                    checkable: false,
                    open_path: None,
                    badge: String::new(),
                    action_label: "选择磁盘".into(),
                    action: self.selection.clone(),
                };
                (row.id.clone(), Rc::new(RefCell::new(row)))
            })
            .collect();
        let change = self.target_rows.reset(rows)?;
        for cx in &self.contexts {
            cx.notify_list(page::TARGET_ROWS, &change)?;
        }
        Ok(())
    }
    fn reset_rows(&mut self) -> VmResult {
        let change = self.rows.reset(Vec::new())?;
        for cx in &self.contexts {
            cx.notify_list(page::ROWS, &change)?;
        }
        Ok(())
    }
    fn row(
        &mut self,
        id: String,
        title: String,
        subtitle: String,
        footnote: String,
        badge: String,
    ) -> VmResult {
        let open_path = if self.page == Page::Scan {
            Some(subtitle.clone())
        } else {
            None
        };
        let row = Rc::new(RefCell::new(Row {
            selected: self.page == Page::Scan && self.selected.contains(&id),
            checkable: matches!(self.page, Page::Scan | Page::Junk),
            open_path,
            badge,
            action_label: match self.page {
                Page::Records => "查看记录",
                Page::Recovery => "核对事务",
                _ => "查看",
            }
            .into(),
            id: id.clone(),
            title,
            subtitle,
            footnote,
            action: self.selection.clone(),
        }));
        let change = self.rows.insert(self.rows.len(), id, row)?;
        for cx in &self.contexts {
            cx.notify_list(page::ROWS, &change)?;
        }
        Ok(())
    }
    fn current_record_health(&self) -> Option<&manifest::RecordHealth> {
        let current = self.restore_record.as_ref()?;
        let index = self.records.iter().position(|r| r == current)?;
        self.record_health.get(&index)
    }
    fn refresh_overview(&mut self) {
        if let Ok((total, free)) = native::disk_space("C:\\") {
            let used = total.saturating_sub(free);
            self.cdrive_used_ratio = if total > 0 {
                (used as f64 / total as f64).clamp(0.0, 1.0)
            } else {
                0.0
            };
            self.cdrive_summary = format!(
                "C 盘已用 {} / {} · 可用 {}",
                format_size(used),
                format_size(total),
                format_size(free)
            );
        } else {
            self.cdrive_summary.clear();
            self.cdrive_used_ratio = 0.0;
        }
        let manifest_path = if let Some(root) = &self.sandbox {
            Some(Path::new(root).join(".cdrive_migration_manifest.json"))
        } else {
            self.user
                .as_ref()
                .ok()
                .map(|u| Path::new(&u.profile).join(".cdrive_migration_manifest.json"))
        };
        let (migrated_count, retained_count) = manifest_path
            .as_deref()
            .and_then(|p| manifest::load(p).ok())
            .map(|snap| {
                let total = snap.records.len();
                let retained = snap
                    .records
                    .iter()
                    .filter(|r| {
                        !r.text("BakPath").is_empty() && r.text("BackupState") != "deleted"
                    })
                    .count();
                (total, retained)
            })
            .unwrap_or((0, 0));
        self.has_retained_backups = retained_count > 0;
        let threshold_mib = self.preferences.scan_threshold_mib;
        self.migration_overview = if migrated_count == 0 {
            format!("尚未搬移任何文件夹 · 当前扫描阈值 {threshold_mib} MiB")
        } else if retained_count > 0 {
            format!(
                "已搬移 {migrated_count} 个文件夹 · 其中 {retained_count} 项旧备份待清理 · 当前扫描阈值 {threshold_mib} MiB"
            )
        } else {
            format!(
                "已搬移 {migrated_count} 个文件夹 · 旧备份均已清理 · 当前扫描阈值 {threshold_mib} MiB"
            )
        };
    }
    fn scan_row_footnote(c: &scanner::Candidate) -> String {
        let hint = directory_hint(&c.name)
            .map(|h| format!(" · {h}"))
            .unwrap_or_default();
        format!(
            "{} · {} 个文件 · {} 个目录{}{}{}",
            c.kind.label(),
            c.stats.files,
            c.stats.directories,
            if c.stats.links > 0 {
                format!(" · {} 个链接", c.stats.links)
            } else {
                String::new()
            },
            if c.stats.errors > 0 {
                format!(" · {} 个读取错误", c.stats.errors)
            } else {
                String::new()
            },
            hint
        )
    }
    fn filtered_sorted_candidates(&self) -> Vec<scanner::Candidate> {
        let needle = self.scan_filter.trim().to_lowercase();
        let mut candidates: Vec<_> = self
            .report
            .candidates
            .iter()
            .filter(|c| {
                needle.is_empty()
                    || c.name.to_lowercase().contains(&needle)
                    || friendly_name(&c.name).to_lowercase().contains(&needle)
                    || c.source.to_lowercase().contains(&needle)
            })
            .cloned()
            .collect();
        if self.scan_sort_by_name {
            candidates.sort_by(|a, b| {
                friendly_name(&a.name)
                    .to_lowercase()
                    .cmp(&friendly_name(&b.name).to_lowercase())
                    .then_with(|| b.stats.bytes.cmp(&a.stats.bytes))
            });
        } else {
            candidates.sort_by(|a, b| {
                b.stats
                    .bytes
                    .cmp(&a.stats.bytes)
                    .then_with(|| a.name.cmp(&b.name))
            });
        }
        candidates
    }
    fn rebuild_scan_rows(&mut self) -> VmResult {
        self.reset_rows()?;
        self.update_selection_summary();
        let candidates = self.filtered_sorted_candidates();
        for c in &candidates {
            let id = path::key(&c.source).unwrap_or_else(|_| c.source.clone());
            self.row(
                id,
                friendly_name(&c.name).into(),
                c.source.clone(),
                Self::scan_row_footnote(c),
                format_size(c.stats.bytes),
            )?;
        }
        Ok(())
    }
    fn rebuild_record_rows(&mut self) -> VmResult {
        self.reset_rows()?;
        let records = self.records.clone();
        for (i, r) in records.iter().enumerate() {
            let health = self.record_health.get(&i).cloned();
            let footnote = if let Some(h) = &health {
                format!(
                    "搬移时间：{} · 旧备份：{} · {}",
                    r.text("MigratedAt"),
                    backup_label(r.text("BackupState")),
                    h.summary()
                )
            } else {
                format!(
                    "搬移时间：{} · 旧备份：{}{}",
                    r.text("MigratedAt"),
                    backup_label(r.text("BackupState")),
                    if r.known_states() {
                        ""
                    } else {
                        " · 未知状态，仅供核对"
                    }
                )
            };
            let badge = if let Some(h) = &health {
                h.badge().into()
            } else if self.retained_only.contains(r.text("RustOperationId")) {
                "已还原 · 旧备份".into()
            } else {
                String::new()
            };
            self.row(
                format!("record/{i}"),
                friendly_name(r.text("Name")).into(),
                format!("{} → {}", r.text("SrcPath"), r.text("DstPath")),
                footnote,
                badge,
            )?;
        }
        Ok(())
    }
    fn sync_scan(&mut self) -> VmResult {
        if !self.scan_filter.trim().is_empty() || self.scan_sort_by_name {
            return self.rebuild_scan_rows();
        }
        self.update_selection_summary();
        let candidates = self.report.candidates.clone();
        for c in &candidates {
            let id = path::key(&c.source).unwrap_or_else(|_| c.source.clone());
            if self.rows.iter().any(|(k, _)| k == id) {
                continue;
            }
            self.row(
                id,
                friendly_name(&c.name).into(),
                c.source.clone(),
                Self::scan_row_footnote(c),
                format_size(c.stats.bytes),
            )?;
        }
        let keys = candidates
            .iter()
            .map(|c| path::key(&c.source).unwrap_or_else(|_| c.source.clone()))
            .collect();
        if !self.rows.is_empty() {
            let change = self.rows.reorder(keys)?;
            for cx in &self.contexts {
                cx.notify_list(page::ROWS, &change)?;
            }
        }
        Ok(())
    }
    fn start(
        &mut self,
        work: impl FnOnce(u64, Arc<AtomicBool>, Arc<dyn Fn(Message) + Send + Sync>) -> Payload
            + Send
            + 'static,
    ) -> VmResult {
        if self.busy || self.worker.as_ref().is_some_and(|w| !w.is_finished()) {
            return Ok(());
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        let Some(sender) = self.sender.clone() else {
            self.status = "后台调度尚未就绪".into();
            return self.notify();
        };
        self.generation += 1;
        self.cancel_flag = Arc::new(AtomicBool::new(false));
        let cancel = self.cancel_flag.clone();
        let generation = self.generation;
        let result = std::thread::Builder::new()
            .name("cdrive-worker".into())
            .spawn(move || {
                let terminal = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    work(generation, cancel, sender.clone())
                }))
                .unwrap_or_else(|_| Payload::Error("后台任务异常退出，请重新操作".into()));
                sender(Message {
                    generation,
                    payload: terminal,
                });
            });
        match result {
            Ok(worker) => {
                self.worker = Some(worker);
                self.busy = true;
                self.cancelling = false;
                let title = self.heading.clone();
                let detail = self.status.clone();
                self.set_progress(0.03, title, detail);
            }
            Err(e) => self.status = format!("无法启动后台任务：{e}"),
        }
        self.notify()
    }
    fn scan(&mut self) -> VmResult {
        if self.busy {
            return Ok(());
        }
        let roots = if let Some(root) = &self.sandbox {
            vec![ScanRoot {
                path: root.clone(),
                kind: scanner::RootKind::UserRoot,
            }]
        } else {
            match &self.user {
                Ok(u) => scanner::roots(u),
                Err(e) => {
                    self.status = e.clone();
                    return self.notify();
                }
            }
        };
        self.page = Page::Scan;
        self.pending_real = None;
        self.restore_record = None;
        self.selected.clear();
        self.report = Report::default();
        self.reset_rows()?;
        self.heading = "正在扫描用户目录".into();
        self.status = "正在读取目录，可随时停止；读取失败会明确列出".into();
        let threshold = if self.sandbox.is_some() {
            0
        } else {
            self.preferences.scan_threshold_bytes()
        };
        let focus = self.focus_source.clone();
        let user = self.user.clone();
        let additional_exclusions = self.preferences.additional_exclusions.clone();
        self.start(move |generation, cancel, sender| {
            if let Some(source) = focus {
                let started = std::time::Instant::now();
                return match user.and_then(|u| transaction::inspect_candidate(&u, &source, &cancel))
                {
                    Ok(candidate) => Payload::Scan(
                        Progress {
                            current: String::new(),
                            report: Report {
                                visited: candidate.stats.files + candidate.stats.directories,
                                errors: candidate.stats.errors,
                                issues: candidate.issues.clone(),
                                candidates: vec![candidate],
                                cancelled: cancel.load(Ordering::Acquire),
                                directories_total: 1,
                                directories_done: 1,
                                workers: 1,
                                elapsed_ms: started.elapsed().as_millis().min(u64::MAX as u128)
                                    as u64,
                                ..Report::default()
                            },
                        },
                        true,
                    ),
                    Err(e) => Payload::Error(e),
                };
            }
            let report = scanner::scan(
                &roots,
                threshold,
                &additional_exclusions,
                &cancel,
                |progress| {
                    sender(Message {
                        generation,
                        payload: Payload::Scan(progress, false),
                    })
                },
            );
            Payload::Scan(
                Progress {
                    report,
                    current: String::new(),
                },
                true,
            )
        })
    }
    pub fn apply(&mut self, message: Message) -> VmResult {
        if message.generation != self.generation {
            return Ok(());
        }
        let progress_only = matches!(
            &message.payload,
            Payload::LabProgress(_) | Payload::RealProgress(_, _) | Payload::PreviewProgress(_, _)
        );
        let terminal = !matches!(
            &message.payload,
            Payload::Scan(_, false)
                | Payload::LabProgress(_)
                | Payload::RealProgress(_, _)
                | Payload::PreviewProgress(_, _)
        );
        // Results must stay visible; only an explicitly opened record uses the concise card.
        if matches!(
            &message.payload,
            Payload::LegacyRestoreReady(_)
                | Payload::RestoreReady(_)
                | Payload::RealDone(_, _, _)
                | Payload::CleanupReady(_)
                | Payload::CleanupDone(_)
                | Payload::Error(_)
        ) {
            self.technical_details = true;
        }
        match message.payload {
            Payload::JunkScanned(result) => {
                self.page = Page::Junk;
                self.reset_rows()?;
                self.junk_snapshot = None;
                self.junk_selected.clear();
                match result {
                    Ok(snapshot) => {
                        self.summary = format!(
                            "{} 类可清理文件 · 请自行勾选 · {} 条扫描提示",
                            snapshot.categories.len(),
                            snapshot.issues.len()
                        );
                        for (i, c) in snapshot.categories.iter().enumerate() {
                            self.row(
                                format!("junk/{i}"),
                                c.name.clone(),
                                c.note.clone(),
                                format!("{} 个文件；只删除本次扫描列出的普通文件", c.count),
                                format_size(c.bytes),
                            )?;
                        }
                        self.detail = snapshot.issues.join("\n");
                        self.status = if snapshot.issues.is_empty() {
                            "扫描完成，勾选后检查范围；尚未删除任何文件。".into()
                        } else {
                            "扫描完成，部分项目未列入；已列出的文件可正常检查清理。原因见“查看扫描详情”。".into()
                        };
                        self.junk_snapshot = Some(snapshot);
                    }
                    Err(e) => {
                        self.status = e;
                        self.summary = "扫描未完成，未生成清理方案。".into();
                    }
                }
                self.heading = "垃圾清理".into();
            }
            Payload::JunkDone(result) => {
                self.page = Page::Details;
                self.real_work = false;
                self.junk_snapshot = None;
                self.refresh_overview();
                self.junk_selected.clear();
                self.junk_plan = None;
                self.heading = "垃圾清理结果".into();
                self.detail = result.unwrap_or_else(|e| format!("清理未完成：{e}"));
                self.summary = "删除不可撤销；停止后未删除部分保留。".into();
                self.status = "重新扫描可查看剩余内容；可从侧栏返回垃圾清理。".into();
            }
            Payload::LegacyRestoreReady(result) => match result {
                Ok((record, capacity, snapshot)) => {
                    self.review_base_brief = restore_brief(&record);
                    self.technical_details = false;
                    self.pending_real = Some(RealAction::LegacyRestore(record, capacity));
                    let targets = self.review_process_targets();
                    self.update_locking_processes(process::detect_for_targets(&targets));
                    self.page = Page::RealReview;
                    self.heading = "确认搬回 C 盘".into();
                    self.summary = "从当前目标还原最新数据，无需旧备份或文本日志。".into();
                    self.detail = snapshot.details;
                    self.real_confirm_label = "开始搬回 C 盘".into();
                    self.status = if self.locking_processes.is_empty() {
                        "请退出相关软件。确认后重新核验并建立恢复事务，保留所有旧副本。".into()
                    } else {
                        "检测到可能占用目录的进程；建议先保存工作并点击“结束占用进程”后再开始。"
                            .into()
                    };
                }
                Err(e) => {
                    self.page = Page::Details;
                    self.heading = "历史还原预检未通过".into();
                    self.detail = e;
                    self.status = "未切换路径或修改历史账本。".into();
                }
            },
            Payload::ProcessesKilled(terminated, failed, remaining) => {
                self.update_locking_processes(remaining);
                self.status = if failed.is_empty() && self.locking_processes.is_empty() {
                    format!(
                        "已结束 {} 个占用进程，现在可以点击“{}”继续。",
                        terminated.len(),
                        self.real_confirm_label
                    )
                } else if failed.is_empty() {
                    format!(
                        "已结束 {} 个进程，但仍有 {} 个进程在运行（可能已自动重启）。",
                        terminated.len(),
                        self.locking_processes.len()
                    )
                } else {
                    let first_err = failed
                        .first()
                        .map(|(pid, e)| format!("PID {pid}: {e}"))
                        .unwrap_or_default();
                    format!(
                        "已结束 {} 个进程，{} 个未能结束（{first_err}）；请手动关闭或以管理员运行。",
                        terminated.len(),
                        failed.len()
                    )
                };
            }
            Payload::Scan(progress, done) => {
                self.report = progress.report;
                self.summary = format!(
                    "找到 {} 个大文件夹 · 已检查 {} 项 · 用时 {:.1} 秒{}",
                    self.report.candidates.len(),
                    self.report.visited,
                    self.report.elapsed_ms as f64 / 1000.0,
                    if self.report.errors > 0 {
                        format!(" · {} 项未能读取", self.report.errors)
                    } else {
                        String::new()
                    }
                );
                self.status = if done {
                    if self.report.cancelled {
                        "扫描已停止，保留完整扫描过的目录；请重新扫描后做迁移预检".into()
                    } else if self.report.errors != 0 {
                        format!(
                            "扫描不完整：{}",
                            self.report
                                .issues
                                .first()
                                .cloned()
                                .unwrap_or_else(|| "部分目录读取失败".into())
                        )
                    } else {
                        "扫描完成。勾选需要检查的目录，并选择目标盘。".into()
                    }
                } else {
                    format!("正在扫描：{}", progress.current)
                };
                self.heading = if done {
                    "选择要搬移的文件夹".into()
                } else {
                    "正在扫描用户目录".into()
                };
                if !done {
                    let frac = if self.report.directories_total > 0 {
                        (self.report.directories_done as f64 / self.report.directories_total as f64)
                            .clamp(0.04, 0.98)
                    } else {
                        0.08
                    };
                    let detail = if progress.current.is_empty() {
                        format!(
                            "已完成 {} / {} 个目录 · 已检查 {} 项",
                            self.report.directories_done,
                            self.report.directories_total,
                            self.report.visited
                        )
                    } else {
                        format!(
                            "已完成 {} / {} 个目录 · 正在检查：{}",
                            self.report.directories_done,
                            self.report.directories_total,
                            progress.current
                        )
                    };
                    self.set_progress(frac, "正在扫描大目录", detail);
                }
                self.sync_scan()?;
            }
            Payload::Volumes(values) => {
                let previous = self.target_volume.clone();
                self.volume_media.clear();
                self.volumes = values
                    .into_iter()
                    .filter_map(Result::ok)
                    .map(|info| {
                        self.volume_media
                            .insert(info.volume.guid.clone(), info.media);
                        info.volume
                    })
                    .filter(|v| {
                        v.fixed && v.filesystem == "NTFS" && !v.root.eq_ignore_ascii_case("C:\\")
                    })
                    .collect();
                self.target_volume = None;
                if let Some(previous) = previous {
                    self.target_volume = self
                        .volumes
                        .iter()
                        .find(|v| v.guid == previous.guid && v.serial == previous.serial)
                        .cloned();
                } else if let Some(saved) = &self.preferences.destination {
                    if let Some(volume) = self
                        .volumes
                        .iter()
                        .find(|v| v.guid == saved.volume_guid && v.serial == saved.volume_serial)
                    {
                        self.target_volume = Some(volume.clone());
                        self.target_base = Some(saved.base.clone());
                    }
                }
                self.update_targets()?;
                self.refresh_overview();
                if !self.settings_issue.is_empty() {
                    self.status = format!(
                        "设置需要处理：{}。请打开设置检查并保存。",
                        self.settings_issue
                    );
                } else if self.target_volume.is_none() {
                    self.status = "请选择要保存到的磁盘，然后点击“开始扫描”。".into();
                }
            }
            Payload::SettingsSaved(result) => match result {
                Ok((settings, fingerprint)) => {
                    self.preferences = settings;
                    self.settings_fp = fingerprint;
                    self.settings_issue.clear();
                    self.target_volume = None;
                    self.target_base = None;
                    if let Some(saved) = &self.preferences.destination {
                        self.target_volume = self
                            .volumes
                            .iter()
                            .find(|v| {
                                v.guid == saved.volume_guid && v.serial == saved.volume_serial
                            })
                            .cloned();
                        if self.target_volume.is_some() {
                            self.target_base = Some(saved.base.clone());
                        }
                    }
                    self.settings_directory = self
                        .preferences
                        .destination
                        .as_ref()
                        .map_or_else(String::new, |d| d.base.clone());
                    self.settings_threshold = self.preferences.scan_threshold_mib.to_string();
                    self.settings_exclusions = self.preferences.additional_exclusions.join(", ");
                    self.update_targets()?;
                    self.refresh_overview();
                    self.status = format!(
                        "已保存：单份基线 {} MiB，事务状态 {} MiB，最多 {} 条目，额外排除 {} 项。旧事务继续使用其原有容量。",
                        self.preferences.capacity.baseline_mib,
                        self.preferences.capacity.state_bytes() / settings::MIB,
                        self.preferences.capacity.max_entries,
                        self.preferences.additional_exclusions.len()
                    );
                }
                Err(error) => self.status = format!("设置未保存：{error}"),
            },
            Payload::Records(result) => {
                self.reset_rows()?;
                self.record_health.clear();
                match result {
                    Ok(listing) => {
                        self.records = listing.snapshot.records;
                        self.retained_only.clear();
                        for record in listing.retained {
                            if !self.records.iter().any(|r| {
                                path::key(r.text("SrcPath")).ok()
                                    == path::key(record.text("SrcPath")).ok()
                            }) {
                                self.retained_only
                                    .insert(record.text("RustOperationId").to_owned());
                                self.records.push(record);
                            }
                        }
                        self.rebuild_record_rows()?;
                        let records = &self.records;
                        self.summary = if records.is_empty() {
                            "暂无搬移记录".into()
                        } else {
                            format!(
                                "{} 条搬移记录 · {} 份待清理的旧备份",
                                records.len() - self.retained_only.len(),
                                self.retained_only.len()
                            )
                        };
                        self.status =
                            "打开记录，可搬回 C 盘；确认软件正常后，可清理旧备份释放空间。".into();
                        if let Some(error) = listing.issues.first() {
                            self.status = format!(
                                "有 {} 项历史事务无法核对，未开放对应清理：{error}",
                                listing.issues.len()
                            );
                        }
                    }
                    Err(e) => {
                        self.records.clear();
                        self.summary = "账本无法读取，已保留原件".into();
                        self.status = e;
                    }
                }
                self.refresh_overview();
            }
            Payload::RecordsHealth(results) => {
                self.record_health.clear();
                let mut ok_count = 0usize;
                let mut backup_count = 0usize;
                let mut issue_count = 0usize;
                for (index, health) in results {
                    if health.is_issue() {
                        issue_count += 1;
                    } else if matches!(
                        health,
                        manifest::RecordHealth::BackupRetained
                            | manifest::RecordHealth::RestoredBackupRetained
                    ) {
                        backup_count += 1;
                    } else {
                        ok_count += 1;
                    }
                    self.record_health.insert(index, health);
                }
                if self.page == Page::Records {
                    self.rebuild_record_rows()?;
                }
                self.status = format!(
                    "核检完成：{ok_count} 项正常，{backup_count} 项待清理旧备份，{issue_count} 项异常。"
                );
            }
            Payload::UpdateChecked(result) => match result {
                Ok(Some((tag, url))) => {
                    self.update_status = format!(
                        "发现新版本 {tag}（当前 v{}），可点击右侧按钮前往下载。",
                        env!("CARGO_PKG_VERSION")
                    );
                    self.update_url = Some(url);
                    self.status = format!("检测到新版本 {tag}。");
                }
                Ok(None) => {
                    self.update_status =
                        format!("当前已是最新版本（v{}）。", env!("CARGO_PKG_VERSION"));
                    self.update_url = None;
                    self.status = self.update_status.clone();
                }
                Err(error) => {
                    self.update_status = error.clone();
                    self.update_url = None;
                    self.status = error;
                }
            },
            Payload::PreviewProgress(message, frac) => {
                self.summary = message.clone();
                self.status = message.clone();
                self.set_progress(frac, "正在核对搬移方案", message);
            }
            Payload::Preview(results) => {
                let total = results.len();
                let passed = results.iter().filter(|(_, r)| r.is_ok()).count();
                let plans: Vec<_> = results
                    .iter()
                    .filter_map(|(_, r)| r.as_ref().ok().cloned())
                    .collect();
                let batch_error = transaction::check_batch(&plans).err();
                self.technical_details = false;
                self.review_base_brief = format!(
                    "将搬移 {} 个文件夹。\n\n{}\n\n开始前请关闭相关软件。程序会先完整检查文件和权限；检查不通过不会搬移。\n\n搬移后先保留 C 盘原文件。软件运行正常后，到“搬移记录”清理旧备份，才会释放对应空间。",
                    plans.len(),
                    plans
                        .iter()
                        .map(|p| format!(
                            "{}\n从：{}\n搬到：{}\n大小：{}",
                            friendly_name(
                                Path::new(&p.source)
                                    .file_name()
                                    .and_then(|s| s.to_str())
                                    .unwrap_or(&p.source)
                            ),
                            p.source,
                            p.destination,
                            format_size(p.bytes)
                        ))
                        .collect::<Vec<_>>()
                        .join("\n\n")
                );
                self.review_brief = self.review_base_brief.clone();
                self.heading = "查看搬移清单".into();
                self.summary = format!(
                    "已检查 {total} 项 · {passed} 项基础预检通过 · {} 项未通过",
                    total - passed
                );
                let mut sections = Vec::new();
                if let Some(error) = &batch_error {
                    sections.push(format!("批次不能执行：{error}"));
                }
                let mut failed_lines = Vec::new();
                let mut passed_lines = Vec::new();
                let shared_notes = plans.first().map(|p| p.notes.join("\n"));
                for (source, result) in results {
                    match result {
                        Err(e) => failed_lines.push(format!("✗ 未通过 · {source}\n  原因：{e}")),
                        Ok(p) => passed_lines.push(format!(
                            "✓ 通过 · {}（{}）\n  目标：{}\n  备份：{}",
                            p.source,
                            format_size(p.bytes),
                            p.destination,
                            p.backup
                        )),
                    }
                }
                if !failed_lines.is_empty() {
                    sections.push(format!(
                        "【未通过项目（{} 项）— 请返回取消勾选或先处理】\n{}",
                        failed_lines.len(),
                        failed_lines.join("\n\n")
                    ));
                }
                if !passed_lines.is_empty() {
                    sections.push(format!(
                        "【通过项目（{} 项）】\n{}",
                        passed_lines.len(),
                        passed_lines.join("\n\n")
                    ));
                }
                if let Some(notes) = shared_notes {
                    sections.push(format!("【通用说明】\n{notes}"));
                }
                self.detail = sections.join("\n\n────────\n\n");
                self.pending_real = None;
                self.locking_processes.clear();
                self.kill_processes_label.clear();
                if total > 0 && total == passed && batch_error.is_none() && self.sandbox.is_none() {
                    if let Some(volume) = self.preview_target.take() {
                        self.pending_real = Some(RealAction::Migrate(
                            self.preview_candidates.clone(),
                            volume,
                            self.preview_policy.clone(),
                        ));
                        let targets = self.review_process_targets();
                        self.update_locking_processes(process::detect_for_targets(&targets));
                        self.page = Page::RealReview;
                        self.heading = "确认搬移".into();
                        self.real_confirm_label = format!("开始搬移（{total} 个文件夹）");
                    }
                }
                self.status = if total > passed {
                    format!(
                        "有 {} 项未通过预检（已置顶显示原因）；请返回取消勾选后重试。",
                        total - passed
                    )
                } else if !self.locking_processes.is_empty() {
                    "检测到可能占用目录的进程；建议先保存工作并点击“结束占用进程”后再开始搬移。"
                        .into()
                } else {
                    "请先退出相关软件。确认后先完整核验，未通过不会改名或复制；逐项执行，原始备份默认保留。".into()
                };
            }
            Payload::RestoreReady(result) => match result {
                Ok((root, snapshot)) => {
                    self.technical_details = false;
                    self.review_base_brief = self
                        .restore_record
                        .as_ref()
                        .map(restore_brief)
                        .unwrap_or_default();
                    self.pending_real = Some(RealAction::Restore(root));
                    let targets = self.review_process_targets();
                    self.update_locking_processes(process::detect_for_targets(&targets));
                    self.page = Page::RealReview;
                    self.heading = "确认搬回 C 盘".into();
                    self.summary = "还原使用目标的当前内容，原始备份与还原隔离副本均保留。".into();
                    self.detail = snapshot.details;
                    self.real_confirm_label = "开始搬回 C 盘".into();
                    self.status = if self.locking_processes.is_empty() {
                        "请关闭正在使用这些文件的相关软件，再开始搬回。".into()
                    } else {
                        "检测到可能占用目录的进程；建议先保存工作并点击“结束占用进程”后再开始。"
                            .into()
                    };
                }
                Err(e) => {
                    self.page = Page::Details;
                    self.heading = "还原预检未通过".into();
                    self.summary = "未切换任何路径".into();
                    self.detail = e;
                }
            },
            Payload::Recovery(result) => {
                self.page = Page::Recovery;
                self.reset_rows()?;
                self.pending_real = None;
                self.restore_record = None;
                match result {
                    Ok(entries) => {
                        self.recovery = entries.into_iter().filter(recovery_needed).collect();
                        self.summary = format!(
                            "{} 项需要处理 · 打开查看原因；不会自动修改文件",
                            self.recovery.len()
                        );
                        let entries = self.recovery.clone();
                        for (i, entry) in entries.iter().enumerate() {
                            self.row(
                                format!("operation/{i}"),
                                entry
                                    .summary
                                    .as_ref()
                                    .map(|s| phase_label(s.phase).into())
                                    .unwrap_or_else(|_| "暂时无法确认，需要查看原因".into()),
                                entry.root.clone(),
                                "查看说明后，再决定是否继续处理".into(),
                                String::new(),
                            )?;
                        }
                    }
                    Err(e) => {
                        self.summary = "事务记录无法读取".into();
                        self.status = e;
                    }
                }
            }
            Payload::RealProgress(value, frac) => {
                self.status = value.clone();
                let title = self.heading.clone();
                self.set_progress(frac, title, value);
            }
            Payload::RealDone(details, failed, completed) => {
                self.real_work = false;
                self.pending_real = None;
                self.locking_processes.clear();
                self.refresh_overview();
                self.kill_processes_label.clear();
                self.restore_record = None;
                self.selected.clear();
                self.report = Report::default();
                self.update_selection_summary();
                self.page = Page::Details;
                self.heading = if failed {
                    "目录操作未完成"
                } else {
                    "目录操作已完成"
                }
                .into();
                self.summary = format!(
                    "已完成 {completed} 项操作 · 原始备份默认保留{}",
                    if failed {
                        "；请核对失败及未执行项目。"
                    } else {
                        "。"
                    }
                );
                self.detail = details;
                self.status =
                    "失败或停止项的自动回滚结果见详情；待恢复项目请到“恢复任务”核对。重新迁移前需重新扫描。".into();
            }
            Payload::CleanupReady(result) => {
                self.pending_cleanup = None;
                self.cleanup_ack = false;
                match result {
                    Ok(plan) => {
                        self.page = Page::CleanupReview;
                        self.heading = if plan.kind() == CleanupKind::Backup {
                            "验收并清理旧备份"
                        } else {
                            "确认移除过时记录"
                        }
                        .into();
                        self.summary = "请核对下面的路径与清理范围，勾选确认后才会执行。".into();
                        self.detail = plan.description();
                        self.status = "尚未清理任何内容；可返回迁移记录。".into();
                        self.pending_cleanup = Some(plan);
                    }
                    Err(e) => {
                        self.page = Page::Details;
                        self.heading = "清理预检未通过".into();
                        self.detail = e;
                        self.status = "未删除数据或记录；核对原因后再重试。".into();
                    }
                }
            }
            Payload::CleanupDone(result) => {
                self.page = Page::Details;
                self.real_work = false;
                self.pending_cleanup = None;
                self.refresh_overview();
                self.cleanup_ack = false;
                self.restore_record = None;
                match result {
                    Ok(message) => {
                        self.heading = "清理已完成".into();
                        self.detail = message;
                        self.summary = "仅处理了确认范围内的 1 项。".into();
                        self.status = "返回迁移记录可刷新备份与账本状态。".into();
                    }
                    Err(e) => {
                        self.heading = "清理未完成".into();
                        self.detail = e;
                        self.summary = "已停止；未删除部分及清理日志保留。".into();
                        self.status =
                            "请返回同一条记录，重新检查备份清理以继续。已删除的备份内容无法撤销。"
                                .into();
                    }
                }
            }
            Payload::Error(e) => self.status = e,
            Payload::LabProgress(phase) => {
                let label = stage_label(&phase);
                let frac = stage_progress(&phase).unwrap_or(self.task_progress.max(0.15));
                self.status = label.clone();
                self.set_progress(frac, "测试实验室 · 正在执行", label);
            }
            Payload::Lab(result) => {
                self.lab_work = false;
                self.page = Page::Lab;
                match result {
                    Ok(snapshot) => {
                        self.lab_path = snapshot.root;
                        self.lab_valid = true;
                        self.lab_phase = snapshot.phase;
                        self.heading = "测试实验室 · 仅操作新建数据".into();
                        self.summary = phase_label(snapshot.phase).into();
                        self.status = if matches!(
                            snapshot.phase,
                            Some(Phase::RolledBack | Phase::RestoreRolledBack)
                        ) {
                            "路径已安全回滚；副本和失败原因保留，可核对详情后重新预检。".into()
                        } else if snapshot.details.starts_with("操作未完成") {
                            "操作未完成。请查看原因，再检查并恢复；不要手动删掉副本。".into()
                        } else {
                            "实验室测试副本和状态文件均保留；此处不操作真实用户数据。".into()
                        };
                        self.detail = snapshot.details;
                    }
                    Err(error) => {
                        self.lab_valid = false;
                        self.summary = "实验室无法操作，未扩大操作范围".into();
                        self.detail = error;
                        self.status = "请确认实验室路径及状态；损坏或身份不明时仅保留现场。".into();
                    }
                }
            }
        }
        if terminal {
            self.busy = false;
            self.task_progress = 0.0;
            self.progress_percent.clear();
            self.cancelling = false;
            self.close_prompt = false;
            self.close_prompt_saved = None;
            if matches!(self.page, Page::Details) {
                self.real_work = false;
            }
        }
        if progress_only {
            self.notify_progress()
        } else {
            self.notify()
        }
    }
    pub fn select(&mut self, id: &str) -> VmResult {
        if self.page == Page::Junk && !self.busy {
            if let Some(index) = id
                .strip_prefix("junk/")
                .and_then(|s| s.parse::<usize>().ok())
            {
                if !self.junk_selected.remove(&index) {
                    self.junk_selected.insert(index);
                }
                self.status = format!(
                    "已勾选 {} 类；先检查清理范围，再确认删除。",
                    self.junk_selected.len()
                );
                return self.refresh_selection(id);
            }
        }
        if self.busy {
            return self.refresh_selection("");
        }
        if let Some(root) = id.strip_prefix("target/") {
            if self.busy {
                return Ok(());
            }
            if let Some(volume) = self.volumes.iter().find(|v| v.root == root).cloned() {
                self.target_base = self
                    .preferences
                    .destination
                    .as_ref()
                    .filter(|d| d.volume_guid == volume.guid && d.volume_serial == volume.serial)
                    .map(|d| d.base.clone());
                self.target_volume = Some(volume);
                self.pending_real = None;
                self.update_targets()?;
                if self.page == Page::Settings {
                    self.settings_directory = self.target_base.clone().unwrap_or_default();
                }
                self.status = if self.page == Page::Settings {
                    "已填入所选位置；保存设置后，下次会自动选中。"
                } else {
                    "位置已选好。勾选文件夹后，点击“下一步：确认搬移”。"
                }
                .into();
            }
            return self.notify();
        } else if self.page == Page::Records {
            if let Some(r) = id
                .strip_prefix("record/")
                .and_then(|v| v.parse::<usize>().ok())
                .and_then(|i| self.records.get(i))
            {
                self.restore_record = Some(r.clone());
                self.record_more = false;
                self.technical_details = false;
                self.summary = if self.retained_only.contains(r.text("RustOperationId")) {
                    "文件夹已搬回原来的位置。软件正常后可清理旧备份。"
                } else if r.text("RustOperationId").is_empty() {
                    "可以检查后搬回 C 盘；使用其他磁盘上的最新数据。"
                } else {
                    "可以搬回 C 盘，或在确认软件正常后清理旧备份。"
                }
                .into();
                self.detail = format!("目录\n{}\n\n原始位置\n{}\n\n目标位置\n{}\n\n备份位置\n{}\n\n迁移时间\n{}\n\n备份状态\n{}\n\n核验记录\n{}\n\n记录仅供核对，不代表当前目录、映射或备份健康。", r.text("Name"), r.text("SrcPath"), r.text("DstPath"), missing_label(r.text("BakPath")), missing_label(r.text("MigratedAt")), backup_label(r.text("BackupState")), verify_label(r.text("VerifyState")));
                self.page = Page::Details;
                self.heading = if self.retained_only.contains(r.text("RustOperationId")) {
                    "已搬回 C 盘 · 旧备份仍保留"
                } else {
                    "搬移记录详情"
                }
                .into();
            }
        } else if self.page == Page::Recovery {
            self.review_brief.clear();
            self.technical_details = false;
            if let Some(entry) = id
                .strip_prefix("operation/")
                .and_then(|s| s.parse::<usize>().ok())
                .and_then(|i| self.recovery.get(i))
            {
                self.page = Page::RealReview;
                self.heading = "检查未完成的操作".into();
                self.summary = "先检查现场；无法确定时停止并保留所有副本。".into();
                self.detail = match &entry.summary {
                    Ok(s) => s.details.clone(),
                    Err(e) => e.clone(),
                };
                self.pending_real = entry
                    .summary
                    .as_ref()
                    .ok()
                    .map(|_| RealAction::Recover(entry.root.clone()));
                self.real_confirm_label = "检查并处理此中断".into();
            }
        } else if self.page == Page::Scan {
            if !self
                .report
                .candidates
                .iter()
                .any(|c| path::key(&c.source).as_deref() == Ok(id))
            {
                return Ok(());
            }
            if !self.selected.remove(id) {
                self.selected.insert(id.into());
            }
            self.status = "勾选仅用于只读预检，可随时取消；不会开始迁移。".into();
        }
        self.refresh_selection(id)
    }
    fn refresh_selection(&mut self, active: &str) -> VmResult {
        self.update_selection_summary();
        for index in 0..self.rows.len() {
            let row = self.rows.get(index).unwrap();
            let selected = if self.page == Page::Junk {
                row.borrow()
                    .id
                    .strip_prefix("junk/")
                    .and_then(|s| s.parse::<usize>().ok())
                    .is_some_and(|i| self.junk_selected.contains(&i))
            } else if self.page == Page::Scan {
                self.selected.contains(&row.borrow().id)
            } else {
                row.borrow().id == active
            };
            row.borrow_mut().selected = selected;
            let change = self.rows.update(index, &[])?;
            for cx in &self.contexts {
                cx.notify_list(page::ROWS, &change)?;
            }
        }
        self.notify()
    }
    pub fn cancel(&mut self) {
        self.cancel_flag.store(true, Ordering::Release);
        self.cancelling = true;
        self.status = "正在停止任务，等待当前读取完成…".into();
        let _ = self.notify();
    }
    fn update_selection_summary(&mut self) {
        let bytes: u64 = self
            .report
            .candidates
            .iter()
            .filter(|c| path::key(&c.source).is_ok_and(|id| self.selected.contains(&id)))
            .map(|c| c.stats.bytes)
            .sum();
        self.selection_summary =
            format!("已勾选 {} 项 · {}", self.selected.len(), format_size(bytes));
    }
    pub fn shutdown(&mut self) -> Option<JoinHandle<()>> {
        self.cancel_flag.store(true, Ordering::Release);
        self.worker.take()
    }
    pub fn set_initial_lab(&mut self, root: String) {
        self.developer_tools = true;
        self.lab_path = root;
    }
    pub fn enable_dev_tools(&mut self) {
        self.developer_tools = true;
    }
    fn record_field(&self, key: &str) -> &str {
        self.restore_record.as_ref().map_or("", |r| r.text(key))
    }
    pub fn set_focus_source(&mut self, source: String) {
        if self.sandbox.is_none() {
            self.focus_source = Some(source);
            self.account.push_str(" · 单目录扫描");
            self.summary = "只检查指定的用户目录，仍需勾选、预检和确认。".into();
        }
    }
    pub fn request_close(&mut self) -> bool {
        if self.busy && (self.lab_work || self.real_work) {
            if !self.close_prompt {
                self.close_prompt_saved = Some((
                    self.heading.clone(),
                    self.summary.clone(),
                    self.detail.clone(),
                ));
            }
            self.close_prompt = true;
            self.page = Page::Details;
            self.heading = "停止当前任务并关闭？".into();
            self.summary =
                "停止复制后，尚未发布的任务会尝试安全回滚；已发布路径不会用旧备份覆盖。".into();
            self.detail = format!("实验室\n{}\n\n停止后，尚未发布的任务会先尝试安全回滚；回滚失败或已进入发布阶段时保留状态和副本，下次打开此实验室使用“检查并恢复”核对。\n\n关键路径切换如果已经开始，会先完成可恢复边界，再结束后台工作。", self.lab_path);
            if self.real_work {
                self.detail = "停止复制后会尝试安全回滚，关闭会等待必要的后台路径恢复。已进入发布阶段、目录冲突或无法核对状态时，保留事务与副本；下次启动到“恢复任务”核对。\n\n一项失败或取消后不会继续后续目录。关键路径切换若已开始，会先完成可恢复边界；已经公开的数据不会用旧备份覆盖。".into();
            }
            let _ = self.notify();
            false
        } else {
            self.cancel_flag.store(true, Ordering::Release);
            true
        }
    }
    fn run_lab(&mut self, action: LabAction, root: String) -> VmResult {
        self.nav_context = Page::Lab;
        self.page = Page::Lab;
        self.lab_work = true;
        self.heading = "测试实验室 · 正在执行".into();
        self.status = "正在核对实验室归属、卷身份和状态…".into();
        self.start(move |generation, cancel, sender| {
            let opened = match action {
                LabAction::Create => Lab::create(&std::env::temp_dir(), &std::env::temp_dir()),
                _ => Lab::open(Path::new(&root)),
            };
            let result = opened.and_then(|lab| {
                let progress = |phase: &str| {
                    sender(Message {
                        generation,
                        payload: Payload::LabProgress(phase.into()),
                    })
                };
                let options = RunOptions {
                    cancel: &cancel,
                    progress: &progress,
                    checkpoint: &lab::no_checkpoint,
                };
                let result = match action {
                    LabAction::Create | LabAction::Inspect => lab.summary(),
                    LabAction::Migrate => lab.migrate(&options),
                    LabAction::Restore => lab.restore(&options),
                    LabAction::Recover => lab.recover(&options),
                };
                match result {
                    Ok(summary) => Ok(summary),
                    Err(error) => {
                        let mut summary = lab
                            .summary()
                            .map_err(|diagnostic| format!("{error}\n\n状态诊断：{diagnostic}"))?;
                        summary.details = format!("操作未完成\n{error}\n\n{}", summary.details);
                        Ok(summary)
                    }
                }
            });
            Payload::Lab(result)
        })
    }
    fn run_real(&mut self, action: RealAction) -> VmResult {
        self.nav_context = match &action {
            RealAction::Migrate(..) => Page::Scan,
            RealAction::Restore(..) | RealAction::LegacyRestore(..) => Page::Records,
            RealAction::Recover(..) => Page::Recovery,
        };
        self.page = Page::Details;
        self.real_work = true;
        self.restore_record = None;
        self.heading = "正在处理目录".into();
        self.summary = "正在逐个处理。失败或停止后会尝试安全恢复，不会继续处理后面的项目。".into();
        self.start(move |generation, cancel, sender| {
            let emit = |value: String, frac: f64| {
                sender(Message {
                    generation,
                    payload: Payload::RealProgress(value, frac),
                })
            };
            let mut results = vec![];
            let mut failed = false;
            let mut completed = 0;
            let restore = matches!(&action, RealAction::Restore(_));
            match action {
                RealAction::LegacyRestore(record, capacity) => {
                    let progress = |phase: &str| {
                        emit(
                            stage_label(phase),
                            stage_progress(phase).unwrap_or(0.5),
                        )
                    };
                    let options = RunOptions {
                        cancel: &cancel,
                        progress: &progress,
                        checkpoint: &lab::no_checkpoint,
                    };
                    emit("正在核验历史记录并建立还原事务…".into(), 0.08);
                    let result = legacy::prepare(&record, &capacity, &cancel)
                        .and_then(|op| op.restore(&options));
                    failed = result.is_err();
                    completed = usize::from(!failed);
                    results.push(result.map(|s| s.details).unwrap_or_else(|e| {
                        format!("历史还原未完成\n{e}\n请在恢复任务检查状态。")
                    }));
                }
                RealAction::Migrate(candidates, target, policy) => {
                    let user = native::user_context();
                    let total_items = candidates.len().max(1) as f64;
                    let mut processed = 0;
                    for (i, candidate) in candidates.iter().enumerate() {
                        if cancel.load(Ordering::Acquire) {
                            failed = true;
                            results.push("已停止，后续项目未执行".into());
                            break;
                        }
                        processed += 1;
                        let item_base = i as f64 / total_items;
                        let item_span = 1.0 / total_items;
                        let expected_entries =
                            (candidate.stats.files + candidate.stats.directories).max(1) as f64;
                        emit(
                            format!(
                                "第 {} / {} 项 · {} · 重新预检",
                                i + 1,
                                candidates.len(),
                                candidate.name
                            ),
                            (item_base + item_span * 0.02).clamp(0.02, 0.99),
                        );
                        let result = (|| {
                            let user = user.as_ref().map_err(Clone::clone)?;
                            let baseline_start = std::time::Instant::now();
                            let mut last_baseline = baseline_start;
                            emit(
                                format!(
                                    "第 {} 项 · {} · 检查文件和访问权限（尚未搬移）",
                                    i + 1,
                                    candidate.name
                                ),
                                (item_base + item_span * 0.04).clamp(0.02, 0.99),
                            );
                            let operation = Operation::prepare_with_policy_progress(
                                user,
                                candidate,
                                &target,
                                &cancel,
                                &policy,
                                |count| {
                                    if last_baseline.elapsed()
                                        >= std::time::Duration::from_millis(120)
                                    {
                                        last_baseline = std::time::Instant::now();
                                        let ratio =
                                            (count as f64 / expected_entries).clamp(0.0, 1.0);
                                        emit(
                                            format!(
                                                "第 {} 项 · {} · 已检查 {count} 个文件和文件夹 · 已耗时 {:.1} 秒（尚未改名或复制）",
                                                i + 1,
                                                candidate.name,
                                                baseline_start.elapsed().as_secs_f64()
                                            ),
                                            (item_base + item_span * (0.04 + 0.26 * ratio))
                                                .clamp(0.02, 0.99),
                                        );
                                    }
                                },
                            )?;
                            let root = operation.root().display().to_string();
                            let progress = |phase: &str| {
                                let local = stage_progress(phase).unwrap_or(0.55);
                                emit(
                                    format!(
                                        "第 {} 项 · {} · {}",
                                        i + 1,
                                        candidate.name,
                                        stage_label(phase)
                                    ),
                                    (item_base + item_span * local).clamp(0.02, 0.99),
                                )
                            };
                            let options = RunOptions {
                                cancel: &cancel,
                                progress: &progress,
                                checkpoint: &lab::no_checkpoint,
                            };
                            operation
                                .migrate(&options)
                                .map(|summary| {
                                    format!(
                                        "已完成 · {}\n{}\n事务：{root}",
                                        candidate.source, summary.details
                                    )
                                })
                                .map_err(|e| format!("{e}\n事务：{root}"))
                        })();
                        match result {
                            Ok(value) => {
                                completed += 1;
                                results.push(value);
                            }
                            Err(e) => {
                                failed = true;
                                results.push(format!(
                                    "未完成 · {}\n{e}\n后续项目未执行。",
                                    candidate.source
                                ));
                                break;
                            }
                        }
                    }
                    for candidate in &candidates[processed..] {
                        results.push(format!("未执行 · {}", candidate.source));
                    }
                }
                RealAction::Restore(root) | RealAction::Recover(root) => {
                    let progress = |phase: &str| {
                        emit(
                            stage_label(phase),
                            stage_progress(phase).unwrap_or(0.5),
                        )
                    };
                    let options = RunOptions {
                        cancel: &cancel,
                        progress: &progress,
                        checkpoint: &lab::no_checkpoint,
                    };
                    let result = Operation::open(Path::new(&root)).and_then(|op| {
                        if restore {
                            op.restore(&options)
                        } else {
                            op.recover(&options)
                        }
                    });
                    failed = result.is_err();
                    completed = usize::from(!failed);
                    results.push(match result {
                        Ok(s) => s.details,
                        Err(e) => format!("操作未完成\n{e}\n事务：{root}"),
                    });
                }
            }
            Payload::RealDone(results.join("\n\n────────\n\n"), failed, completed)
        })
    }
}
impl DeskVm for Desk {
    type RowsItem = Row;
    type TargetRowsItem = Row;
    fn scan_has_results(&self) -> bool {
        self.page == Page::Scan && !self.report.candidates.is_empty()
    }
    fn scan_start(&self) -> bool {
        self.page == Page::Scan && self.report.candidates.is_empty()
    }
    fn scan_guidance(&self) -> &str {
        if self.selected.is_empty() {
            "勾选要搬移的文件夹。不认识的项目可以先不选。"
        } else if self.target_volume.is_none() {
            "已选好文件夹，请在上方选择一个保存磁盘。"
        } else {
            "已选好文件夹和位置，点击“下一步”查看清单；现在还不会搬移。"
        }
    }
    fn scan_filter(&self) -> &str {
        &self.scan_filter
    }
    fn set_scan_filter(&mut self, value: String, _: &VmContext) -> VmResult {
        if self.scan_filter != value {
            self.scan_filter = value;
            if self.page == Page::Scan && !self.busy {
                self.rebuild_scan_rows()?;
            }
        }
        self.notify()
    }
    fn scan_sort_label(&self) -> &str {
        if self.scan_sort_by_name {
            "排序：按名称"
        } else {
            "排序：按大小"
        }
    }
    fn show_overview(&self) -> bool {
        self.page == Page::Scan && !self.cdrive_summary.is_empty()
    }
    fn cdrive_summary(&self) -> &str {
        &self.cdrive_summary
    }
    fn cdrive_used_ratio(&self) -> f64 {
        self.cdrive_used_ratio
    }
    fn migration_overview(&self) -> &str {
        &self.migration_overview
    }
    fn has_retained_backups(&self) -> bool {
        self.has_retained_backups && !self.busy
    }
    fn developer_tools(&self) -> bool {
        self.developer_tools
    }
    fn set_developer_tools(&mut self, value: bool, _: &VmContext) -> VmResult {
        if !self.busy {
            self.developer_tools = value;
        }
        self.notify()
    }
    fn advanced_settings(&self) -> bool {
        self.advanced_settings
    }
    fn settings_content_height(&self) -> f64 {
        if self.advanced_settings {
            1620.0
        } else {
            660.0
        }
    }
    fn advanced_label(&self) -> &str {
        if self.advanced_settings {
            "收起高级选项"
        } else {
            "高级选项（通常无需修改）"
        }
    }
    fn can_go_back(&self) -> bool {
        !self.busy
            && !self.close_prompt
            && matches!(
                self.page,
                Page::Details
                    | Page::RealReview
                    | Page::CleanupReview
                    | Page::JunkReview
                    | Page::LabReview
                    | Page::Settings
            )
    }
    fn back_label(&self) -> &str {
        match self.nav_context {
            Page::Records => "返回搬移记录",
            Page::Recovery => "返回中断处理",
            Page::Junk => "返回垃圾清理",
            Page::Lab => "返回测试工具",
            _ => "返回文件夹列表",
        }
    }
    fn record_details(&self) -> bool {
        self.page == Page::Details
            && self.nav_context == Page::Records
            && self.restore_record.is_some()
            && !self.busy
            && !self.close_prompt
            && !self.technical_details
    }
    fn record_name(&self) -> &str {
        friendly_name(self.record_field("Name"))
    }
    fn record_source(&self) -> &str {
        self.record_field("SrcPath")
    }
    fn record_destination(&self) -> &str {
        self.record_field("DstPath")
    }
    fn record_time(&self) -> &str {
        missing_label(self.record_field("MigratedAt"))
    }
    fn record_backup(&self) -> &str {
        if self.record_field("BakPath").is_empty() {
            backup_label(self.record_field("BackupState"))
        } else {
            self.record_field("BakPath")
        }
    }
    fn record_guidance(&self) -> &str {
        if self
            .retained_only
            .contains(self.record_field("RustOperationId"))
        {
            "已搬回 C 盘。确认软件运行正常后，可以清理这份旧备份。"
        } else if self.record_field("BackupState") == "deleted" {
            "旧备份已清理。只要搬移位置的数据完整，仍可检查后搬回 C 盘。"
        } else {
            "确认软件运行正常后，可以清理旧备份释放空间。搬回 C 盘时会使用其他磁盘上的最新数据。"
        }
    }
    fn has_record_health(&self) -> bool {
        self.current_record_health().is_some()
    }
    fn record_health_summary(&self) -> &str {
        match self.current_record_health() {
            Some(manifest::RecordHealth::Healthy) => {
                "核检结果：正常（C 盘联接指向正确，目标目录完好，旧备份已清理）"
            }
            Some(manifest::RecordHealth::BackupRetained) => {
                "核检结果：正常 · 待清理旧备份（联接与目标目录完好，旧备份仍保留在 C 盘）"
            }
            Some(manifest::RecordHealth::RestoredBackupRetained) => {
                "核检结果：已搬回 C 盘 · 旧备份仍保留，确认正常后可清理"
            }
            Some(manifest::RecordHealth::TargetMissing) => {
                "核检异常：C 盘联接存在，但目标目录缺失或目标磁盘未挂载"
            }
            Some(manifest::RecordHealth::LinkTargetChanged(_)) => {
                "核检异常：C 盘联接实际指向与账本记录不一致"
            }
            Some(manifest::RecordHealth::LinkReplaced) => {
                "核检异常：C 盘原位置现为普通目录（联接可能已被软件更新覆盖）"
            }
            Some(manifest::RecordHealth::SourceMissing) => {
                "核检异常：C 盘原位置已不存在"
            }
            Some(manifest::RecordHealth::InvalidRecord) => "核检异常：账本路径字段无效",
            None => "",
        }
    }
    fn can_check_records(&self) -> bool {
        self.page == Page::Records && !self.busy && !self.records.is_empty()
    }
    fn can_check_backup(&self) -> bool {
        self.record_actions()
            && !self.record_field("BakPath").is_empty()
            && self.record_field("BackupState") != "deleted"
    }
    fn record_more(&self) -> bool {
        self.record_more && self.can_remove_record()
    }
    fn record_more_label(&self) -> &str {
        if self.record_more {
            "收起更多操作"
        } else {
            "更多操作"
        }
    }
    fn can_toggle_details(&self) -> bool {
        !self.busy
            && !self.close_prompt
            && ((self.page == Page::Details
                && self.nav_context == Page::Records
                && self.restore_record.is_some())
                || (self.page == Page::RealReview
                    && self.pending_real.is_some()
                    && !self.review_brief.is_empty()))
    }
    fn technical_label(&self) -> &str {
        if self.technical_details {
            "返回简要说明"
        } else {
            "查看技术详情"
        }
    }
    fn junk_nav_class(&self) -> &str {
        if self.nav_context == Page::Junk {
            "nav nav-active"
        } else {
            "nav"
        }
    }
    fn junk_page(&self) -> bool {
        self.page == Page::Junk && !self.busy
    }
    fn junk_review(&self) -> bool {
        self.page == Page::JunkReview && !self.busy && !self.close_prompt
    }
    fn can_show_junk_issues(&self) -> bool {
        self.junk_page()
            && self
                .junk_snapshot
                .as_ref()
                .is_some_and(|s| !s.issues.is_empty())
    }
    fn junk_diagnostics(&self) -> bool {
        self.page == Page::Details
            && self.nav_context == Page::Junk
            && !self.busy
            && self.junk_snapshot.is_some()
    }
    fn can_review_junk(&self) -> bool {
        self.junk_page() && !self.junk_selected.is_empty() && self.junk_snapshot.is_some()
    }
    fn can_confirm_junk(&self) -> bool {
        self.junk_review() && self.junk_ack && self.junk_plan.is_some() && self.sandbox.is_none()
    }
    fn junk_ack(&self) -> bool {
        self.junk_ack
    }
    fn set_junk_ack(&mut self, value: bool, _: &VmContext) -> VmResult {
        if self.junk_review() {
            self.junk_ack = value;
        }
        self.notify()
    }
    fn keep_logs(&self) -> bool {
        self.keep_logs
    }
    fn set_keep_logs(&mut self, value: bool, _: &VmContext) -> VmResult {
        if !self.busy {
            self.keep_logs = value;
        }
        self.notify()
    }
    fn app_version(&self) -> &str {
        concat!("v", env!("CARGO_PKG_VERSION"))
    }
    fn scan_nav_class(&self) -> &str {
        if self.nav_context == Page::Scan {
            "nav nav-active"
        } else {
            "nav"
        }
    }
    fn settings_nav_class(&self) -> &str {
        if self.nav_context == Page::Settings {
            "nav nav-active"
        } else {
            "nav"
        }
    }
    fn about_nav_class(&self) -> &str {
        if self.nav_context == Page::About {
            "nav nav-active"
        } else {
            "nav"
        }
    }
    fn records_nav_class(&self) -> &str {
        if self.nav_context == Page::Records {
            "nav nav-active"
        } else {
            "nav"
        }
    }
    fn recovery_nav_class(&self) -> &str {
        if self.nav_context == Page::Recovery {
            "nav nav-active"
        } else {
            "nav"
        }
    }
    fn lab_nav_class(&self) -> &str {
        if self.nav_context == Page::Lab {
            "nav nav-active"
        } else {
            "nav"
        }
    }
    fn show_empty(&self) -> bool {
        matches!(
            self.page,
            Page::Scan | Page::Records | Page::Recovery | Page::Junk
        ) && self.rows.is_empty()
            && !self.busy
    }
    fn show_loading(&self) -> bool {
        matches!(
            self.page,
            Page::Scan | Page::Records | Page::Recovery | Page::Junk
        ) && self.rows.is_empty()
            && self.busy
    }
    fn loading_title(&self) -> &str {
        match self.page {
            Page::Records => "正在读取搬移记录",
            Page::Recovery => "正在检查中断任务",
            Page::Junk => "正在扫描可清理文件",
            _ => "正在读取目录",
        }
    }
    fn loading_message(&self) -> &str {
        match self.page {
            Page::Records => "正在核对历史账本与保留备份状态，请稍候…",
            Page::Recovery => "正在检查未完成事务的状态文件，请稍候…",
            Page::Junk => "正在后台只读扫描缓存目录，可随时停止。",
            _ => "正在后台读取，可随时停止。",
        }
    }
    fn empty_title(&self) -> &str {
        match self.page {
            Page::Junk => "先看看哪些文件可以清理",
            Page::Records => "暂无搬移记录",
            Page::Recovery => "没有需要处理的中断",
            _ if self.report.elapsed_ms > 0 => "没有发现符合条件的大目录",
            _ => "先看看哪些文件夹占空间",
        }
    }
    fn empty_message(&self) -> &str {
        match self.page {
            Page::Junk => "点击扫描，勾选想清理的类别，再检查内容并确认删除。",
            Page::Records => "搬移完成后，可在这里搬回 C 盘，或清理旧备份释放空间。",
            Page::Recovery => "普通失败通常会自动恢复原位置；需要进一步处理的中断会列在这里。",
            _ => "点击“开始扫描”，再勾选想搬移的文件夹。确认之前不会改动文件。",
        }
    }
    fn target_rows(&self) -> &StableList<Row> {
        &self.target_rows
    }
    fn settings_page(&self) -> bool {
        self.page == Page::Settings
    }
    fn about_page(&self) -> bool {
        self.page == Page::About
    }
    fn update_status(&self) -> &str {
        &self.update_status
    }
    fn has_update(&self) -> bool {
        self.update_url.is_some() && !self.busy
    }
    fn settings_baseline(&self) -> &str {
        &self.settings_baseline
    }
    fn set_settings_baseline(&mut self, value: String, _: &VmContext) -> VmResult {
        if !self.busy {
            self.settings_baseline = value;
        }
        self.notify()
    }
    fn settings_entries(&self) -> &str {
        &self.settings_entries
    }
    fn set_settings_entries(&mut self, value: String, _: &VmContext) -> VmResult {
        if !self.busy {
            self.settings_entries = value;
        }
        self.notify()
    }
    fn settings_directory(&self) -> &str {
        &self.settings_directory
    }
    fn set_settings_directory(&mut self, value: String, _: &VmContext) -> VmResult {
        if !self.busy {
            self.settings_directory = value;
        }
        self.notify()
    }
    fn settings_threshold(&self) -> &str {
        &self.settings_threshold
    }
    fn set_settings_threshold(&mut self, value: String, _: &VmContext) -> VmResult {
        if !self.busy {
            self.settings_threshold = value;
        }
        self.notify()
    }
    fn settings_exclusions(&self) -> &str {
        &self.settings_exclusions
    }
    fn set_settings_exclusions(&mut self, value: String, _: &VmContext) -> VmResult {
        if !self.busy {
            self.settings_exclusions = value;
        }
        self.notify()
    }
    fn builtin_exclusions(&self) -> &str {
        &self.builtin_exclusions
    }
    fn rows(&self) -> &StableList<Row> {
        &self.rows
    }
    fn account(&self) -> &str {
        &self.account
    }
    fn heading(&self) -> &str {
        &self.heading
    }
    fn summary(&self) -> &str {
        &self.summary
    }
    fn detail(&self) -> &str {
        if self.page == Page::RealReview && !self.technical_details && !self.review_brief.is_empty()
        {
            &self.review_brief
        } else {
            &self.detail
        }
    }
    fn status(&self) -> &str {
        if self.page == Page::Scan && !self.busy && !self.settings_issue.is_empty() {
            return "设置文件需要处理；迁移已暂停。请打开“设置”查看原因并保存。";
        }
        &self.status
    }
    fn busy(&self) -> bool {
        self.busy && !self.cancelling
    }
    fn show_progress(&self) -> bool {
        self.busy && !self.close_prompt
    }
    fn task_progress(&self) -> f64 {
        self.task_progress
    }
    fn progress_title(&self) -> &str {
        &self.progress_title
    }
    fn progress_percent(&self) -> &str {
        &self.progress_percent
    }
    fn progress_detail(&self) -> &str {
        &self.progress_detail
    }
    fn idle(&self) -> bool {
        !self.busy
    }
    fn can_preview(&self) -> bool {
        !self.busy
            && !self.report.cancelled
            && !self.selected.is_empty()
            && self.selected.iter().all(|id| {
                self.report
                    .candidates
                    .iter()
                    .any(|c| path::key(&c.source).as_deref() == Ok(id.as_str()))
            })
            && self.settings_issue.is_empty()
            && self.target_volume.is_some()
            && self.page == Page::Scan
    }
    fn target(&self) -> &str {
        &self.target
    }
    fn selection_summary(&self) -> &str {
        &self.selection_summary
    }
    fn show_list(&self) -> bool {
        !self.rows.is_empty()
            && matches!(
                self.page,
                Page::Scan | Page::Records | Page::Recovery | Page::Junk
            )
    }
    fn show_details(&self) -> bool {
        !self.record_details()
            && matches!(
                self.page,
                Page::Details
                    | Page::Lab
                    | Page::LabReview
                    | Page::RealReview
                    | Page::CleanupReview
                    | Page::JunkReview
            )
    }
    fn scan_page(&self) -> bool {
        self.page == Page::Scan
    }
    fn real_review(&self) -> bool {
        self.page == Page::RealReview && !self.close_prompt
    }
    fn can_confirm_real(&self) -> bool {
        self.real_review() && !self.busy && self.pending_real.is_some() && self.sandbox.is_none()
    }
    fn can_restore_real(&self) -> bool {
        self.page == Page::Details
            && !self.busy
            && self.sandbox.is_none()
            && self
                .restore_record
                .as_ref()
                .is_some_and(|r| r.known_states())
            && !self
                .restore_record
                .as_ref()
                .is_some_and(|r| self.retained_only.contains(r.text("RustOperationId")))
    }
    fn record_actions(&self) -> bool {
        self.page == Page::Details
            && !self.busy
            && self.sandbox.is_none()
            && self
                .restore_record
                .as_ref()
                .is_some_and(|r| r.known_states())
    }
    fn can_remove_record(&self) -> bool {
        self.record_actions()
            && !self
                .restore_record
                .as_ref()
                .is_some_and(|r| self.retained_only.contains(r.text("RustOperationId")))
    }
    fn records_context(&self) -> bool {
        self.nav_context == Page::Records
            && !self.busy
            && matches!(self.page, Page::Details | Page::CleanupReview)
    }
    fn cleanup_review(&self) -> bool {
        self.page == Page::CleanupReview && !self.busy && !self.close_prompt
    }
    fn can_confirm_cleanup(&self) -> bool {
        self.cleanup_review()
            && self.cleanup_ack
            && self.pending_cleanup.is_some()
            && self.sandbox.is_none()
    }
    fn cleanup_ack(&self) -> bool {
        self.cleanup_ack
    }
    fn set_cleanup_ack(&mut self, value: bool, _: &VmContext) -> VmResult {
        if self.cleanup_review() {
            self.cleanup_ack = value;
        }
        self.notify()
    }
    fn cleanup_ack_label(&self) -> &str {
        if self
            .pending_cleanup
            .as_ref()
            .is_some_and(|p| p.kind() == CleanupKind::Backup)
        {
            "我已验证软件运行正常，确认删除旧备份（不可撤销）"
        } else {
            "我已核对记录及联接处理范围，确认保留实体数据"
        }
    }
    fn cleanup_confirm_label(&self) -> &str {
        if self
            .pending_cleanup
            .as_ref()
            .is_some_and(|p| p.kind() == CleanupKind::Backup)
        {
            "删除这份旧备份"
        } else {
            "移除这条过时记录"
        }
    }
    fn real_confirm_label(&self) -> &str {
        &self.real_confirm_label
    }
    fn has_locking_processes(&self) -> bool {
        self.real_review()
            && !self.busy
            && !self.locking_processes.is_empty()
            && self.sandbox.is_none()
    }
    fn kill_processes_label(&self) -> &str {
        &self.kill_processes_label
    }
    fn lab_page(&self) -> bool {
        self.page == Page::Lab && !self.close_prompt
    }
    fn lab_review(&self) -> bool {
        self.page == Page::LabReview && !self.close_prompt
    }
    fn close_prompt(&self) -> bool {
        self.close_prompt
    }
    fn can_lab_migrate(&self) -> bool {
        !self.busy
            && self.lab_valid
            && self.lab_phase.is_none()
            && self.page == Page::Lab
            && !self.close_prompt
    }
    fn can_lab_restore(&self) -> bool {
        !self.busy
            && self.lab_valid
            && self.lab_phase == Some(Phase::Migrated)
            && self.page == Page::Lab
            && !self.close_prompt
    }
    fn can_lab_recover(&self) -> bool {
        !self.busy
            && self.lab_valid
            && self.lab_phase.is_some()
            && self.page == Page::Lab
            && !self.close_prompt
    }
    fn confirm_label(&self) -> &str {
        &self.confirm_label
    }
    fn lab_path(&self) -> &str {
        &self.lab_path
    }
    fn set_lab_path(&mut self, value: String, _: &VmContext) -> VmResult {
        if !self.busy && value != self.lab_path {
            self.lab_path = value;
            self.lab_valid = false;
            self.lab_phase = None;
        }
        self.notify()
    }
    fn on_view_connect(&mut self, cx: &VmContext) -> VmResult {
        self.contexts.push(cx.clone());
        Ok(())
    }
    fn on_view_disconnect(&mut self, cx: &VmContext) {
        self.contexts.retain(|c| !c.same_connections(cx));
    }
    fn invoke(&mut self, command: DeskCommand, _cx: &VmContext) -> VmResult {
        if self.busy
            && !matches!(
                command,
                DeskCommand::Cancel | DeskCommand::ConfirmClose | DeskCommand::ContinueTask
            )
        {
            return Ok(());
        }
        match command {
            DeskCommand::ToggleAdvanced => self.advanced_settings = !self.advanced_settings,
            DeskCommand::ToggleRecordMore => self.record_more = !self.record_more,
            DeskCommand::ToggleTechnical => {
                if self.can_toggle_details() {
                    self.technical_details = !self.technical_details;
                }
            }
            DeskCommand::Back => {
                if !self.can_go_back() {
                    return Ok(());
                }
                self.pending_real = None;
                self.locking_processes.clear();
                self.kill_processes_label.clear();
                self.pending_cleanup = None;
                self.pending_lab = None;
                self.cleanup_ack = false;
                self.junk_ack = false;
                self.junk_plan = None;
                self.technical_details = false;
                self.record_more = false;
                if self.nav_context == Page::Junk && self.junk_snapshot.is_some() {
                    self.page = Page::Junk;
                    self.heading = "垃圾清理".into();
                    self.summary =
                        format!("已勾选 {} 类；原扫描结果已保留", self.junk_selected.len());
                    self.status = "可以调整勾选，再检查要删除的内容。".into();
                } else {
                    let command = match self.nav_context {
                        Page::Records => DeskCommand::ShowRecords,
                        Page::Recovery => DeskCommand::ShowRecovery,
                        Page::Junk => DeskCommand::ShowJunk,
                        Page::Lab => DeskCommand::ShowLab,
                        _ => DeskCommand::ShowScan,
                    };
                    return self.invoke(command, _cx);
                }
            }
            DeskCommand::ShowJunkIssues => {
                if !self.can_show_junk_issues() {
                    return Ok(());
                }
                if let Some(snapshot) = &self.junk_snapshot {
                    self.page = Page::Details;
                    self.heading = "扫描详情 · 跳过与未扫描项".into();
                    self.summary = "最多显示 40 条提示；返回后保留扫描结果和勾选。".into();
                    self.detail=format!("读取失败：可能是访问权限、文件占用或扫描期间文件变化；对应文件未列入清理。\n保护跳过：不进入链接或重解析点。\n扫描上限：本次仅列出已核对的部分文件，未列出内容保留。\n\n{}",snapshot.issues.join("\n\n"));
                    self.status =
                        "这些提示不会阻止已列出文件的清理；本页只展示原因，不执行删除。".into();
                }
            }
            DeskCommand::BackJunkResults => {
                if !self.junk_diagnostics() {
                    return Ok(());
                }
                self.page = Page::Junk;
                self.heading = "垃圾清理".into();
                self.summary = format!(
                    "{} 类可清理文件 · 已勾选 {} 类",
                    self.junk_snapshot
                        .as_ref()
                        .map_or(0, |s| s.categories.len()),
                    self.junk_selected.len()
                );
                self.status = "扫描结果与勾选已保留；可检查清理范围，或查看扫描详情。".into();
            }
            DeskCommand::ShowJunk => {
                self.nav_context = Page::Junk;
                self.page = Page::Junk;
                self.pending_real = None;
                self.restore_record = None;
                self.junk_plan = None;
                self.junk_ack = false;
                self.junk_snapshot = None;
                self.junk_selected.clear();
                self.reset_rows()?;
                self.heading = "垃圾清理".into();
                self.summary = "清理临时文件和缓存。先扫描、勾选，再确认删除。".into();
                self.status = "删除不可撤销；不清理文档、下载、浏览器登录数据或迁移目标。".into();
            }
            DeskCommand::ScanJunk => {
                self.page = Page::Junk;
                self.nav_context = Page::Junk;
                self.reset_rows()?;
                self.junk_snapshot = None;
                self.junk_plan = None;
                self.junk_selected.clear();
                self.junk_ack = false;
                self.heading = "正在扫描垃圾与日志".into();
                self.summary = "只读扫描；可随时停止。".into();
                let user = self.user.clone();
                return self.start(move |generation, cancel, sender| {
                    Payload::JunkScanned(user.and_then(|user| {
                        junk::scan(&user, &cancel, &|count| {
                            let frac =
                                (1.0 - 1.0 / (1.0 + count as f64 / 4000.0)).clamp(0.05, 0.95);
                            sender(Message {
                                generation,
                                payload: Payload::RealProgress(
                                    format!("已检查 {count} 个缓存条目"),
                                    frac,
                                ),
                            });
                        })
                    }))
                });
            }
            DeskCommand::ReviewJunk => {
                if !self.can_review_junk() {
                    return Ok(());
                }
                let selected = self.junk_selected.iter().copied().collect::<Vec<_>>();
                if let Some(snapshot) = &self.junk_snapshot {
                    match junk::plan(snapshot, &selected, self.keep_logs) {
                        Ok(plan) => {
                            self.detail = plan.description();
                            self.junk_plan = Some(plan);
                            self.junk_ack = false;
                            self.page = Page::JunkReview;
                            self.heading = "确认要删除的内容".into();
                            self.summary = "仅处理勾选类别的扫描快照。".into();
                            self.status = "请核对路径和影响，勾选确认后才会删除文件。".into();
                        }
                        Err(e) => self.status = e,
                    }
                }
            }
            DeskCommand::ConfirmJunk => {
                if !self.can_confirm_junk() {
                    return Ok(());
                }
                let total_files: u64 = self
                    .junk_snapshot
                    .as_ref()
                    .map(|s| {
                        self.junk_selected
                            .iter()
                            .filter_map(|i| s.categories.get(*i))
                            .map(|c| c.count as u64)
                            .sum()
                    })
                    .unwrap_or(1)
                    .max(1);
                let Some(plan) = self.junk_plan.take() else {
                    return Ok(());
                };
                let user = self.user.clone();
                self.page = Page::Details;
                self.real_work = true;
                self.junk_ack = false;
                self.heading = "正在清理已确认的文件".into();
                self.status = "可停止；已删除文件不可恢复，尚未删除部分保留。".into();
                return self.start(move |generation, cancel, sender| {
                    Payload::JunkDone(user.and_then(|user| {
                        junk::execute(&user, &plan, &cancel, &|count| {
                            let frac = (count as f64 / total_files as f64).clamp(0.04, 0.99);
                            sender(Message {
                                generation,
                                payload: Payload::RealProgress(
                                    format!("已删除 {count} / {total_files} 个缓存文件"),
                                    frac,
                                ),
                            });
                        })
                    }))
                });
            }
            DeskCommand::RequestCleanBackup | DeskCommand::RequestRemoveRecord => {
                if !self.record_actions() {
                    return Ok(());
                }
                let Some(record) = self.restore_record.clone() else {
                    return Ok(());
                };
                let user = self.user.clone();
                let kind = if matches!(command, DeskCommand::RequestCleanBackup) {
                    CleanupKind::Backup
                } else {
                    CleanupKind::Record
                };
                self.pending_cleanup = None;
                self.cleanup_ack = false;
                self.heading = "正在检查清理范围".into();
                return self.start(move |_, _, _| {
                    Payload::CleanupReady(user.and_then(|u| cleanup::preview(&u, &record, kind)))
                });
            }
            DeskCommand::ConfirmCleanup => {
                if !self.can_confirm_cleanup() {
                    return Ok(());
                }
                let Some(plan) = self.pending_cleanup.take() else {
                    return Ok(());
                };
                let user = self.user.clone();
                self.page = Page::Details;
                self.real_work = true;
                self.cleanup_ack = false;
                self.heading = "正在清理已确认的项目".into();
                self.status = "可停止；删除不会回滚，尚未删除部分与日志保留。".into();
                return self.start(move |generation, cancel, sender| {
                    let progress = |count| {
                        if count % 64 == 0 {
                            let frac =
                                (1.0 - 1.0 / (1.0 + count as f64 / 2000.0)).clamp(0.05, 0.96);
                            sender(Message {
                                generation,
                                payload: Payload::RealProgress(
                                    format!("已删除 {count} 个备份条目；当前目标数据保持不变"),
                                    frac,
                                ),
                            });
                        }
                    };
                    Payload::CleanupDone(
                        user.and_then(|u| cleanup::execute(&u, &plan, &cancel, &progress)),
                    )
                });
            }
            DeskCommand::ContinueTask => {
                self.close_prompt = false;
                self.page = if self.lab_work {
                    Page::Lab
                } else {
                    Page::Details
                };
                if let Some((heading, summary, detail)) = self.close_prompt_saved.take() {
                    self.heading = heading;
                    self.summary = summary;
                    self.detail = detail;
                } else {
                    self.heading = "当前任务与恢复说明".into();
                }
            }
            DeskCommand::ConfirmReal => {
                if !self.can_confirm_real() {
                    return Ok(());
                }
                self.locking_processes.clear();
                self.kill_processes_label.clear();
                if let Some(action) = self.pending_real.take() {
                    return self.run_real(action);
                }
            }
            DeskCommand::KillLockingProcesses => {
                if !self.has_locking_processes() {
                    return Ok(());
                }
                let processes = self.locking_processes.clone();
                let targets = self.review_process_targets();
                self.status = format!("正在结束 {} 个占用进程…", processes.len());
                return self.start(move |_, _, _| {
                    let (terminated, failed) = process::terminate_processes(&processes);
                    let remaining = process::detect_for_targets(&targets);
                    Payload::ProcessesKilled(terminated, failed, remaining)
                });
            }
            DeskCommand::RequestRestoreReal => {
                if !self.can_restore_real() {
                    return Ok(());
                }
                let Some(record) = self.restore_record.clone() else {
                    return Ok(());
                };
                self.pending_real = None;
                self.page = Page::Details;
                self.heading = "正在检查还原方案".into();
                if record.text("RustOperationId").is_empty() {
                    let capacity = self.preferences.capacity.clone();
                    return self.start(move |_, cancel, _| {
                        Payload::LegacyRestoreReady(
                            legacy::preview(&record, &capacity, &cancel)
                                .map(|summary| (record, capacity, summary)),
                        )
                    });
                }
                return self.start(move |_, cancel, _| {
                    Payload::RestoreReady((|| {
                        let op = Operation::from_record(&record)?;
                        let summary = op.preview_restore(&cancel)?;
                        Ok((op.root().display().to_string(), summary))
                    })())
                });
            }
            DeskCommand::ShowRecovery => {
                self.nav_context = Page::Recovery;
                self.pending_real = None;
                self.restore_record = None;
                self.page = Page::Recovery;
                self.heading = "中断处理".into();
                self.summary = "正在读取当前账户的事务状态…".into();
                self.reset_rows()?;
                let user = self.user.clone();
                return self.start(move |generation, cancel, sender| {
                    Payload::Recovery(user.and_then(|u| {
                        transaction::discover_with_progress(&u, &cancel, |count| {
                            let frac = (1.0 - 1.0 / (1.0 + count as f64 / 4.0)).clamp(0.1, 0.92);
                            sender(Message {
                                generation,
                                payload: Payload::RealProgress(
                                    format!("已检查 {count} 条历史事务记录…"),
                                    frac,
                                ),
                            });
                        })
                    }))
                });
            }
            DeskCommand::SelectAll | DeskCommand::ClearSelection => {
                if self.page != Page::Scan {
                    return Ok(());
                }
                self.selected = if matches!(command, DeskCommand::SelectAll) {
                    self.report
                        .candidates
                        .iter()
                        .filter_map(|c| path::key(&c.source).ok())
                        .collect()
                } else {
                    HashSet::new()
                };
                return self.refresh_selection("");
            }
            DeskCommand::ShowLab => {
                self.nav_context = Page::Lab;
                self.close_prompt = false;
                self.pending_lab = None;
                self.page = Page::Lab;
                self.heading = "测试实验室 · 不操作原有用户数据".into();
                if !self.busy && !self.lab_path.is_empty() {
                    return self.run_lab(LabAction::Inspect, self.lab_path.clone());
                }
                self.summary = "新建测试数据，或打开此前的实验室以检查恢复。".into();
                self.detail = "实验室只接受自身新建并登记身份的目录。\n\n迁移会将测试源改名保留备份，再复制、核验并创建 Junction；还原会复制当前目标的新数据，而不是退回迁移时的旧备份。\n\n恢复会先检查现场，不能确定时保留副本并提示人工核对。\n\n新建按钮默认在 Windows 临时目录生成两组独立测试目录，不创建真实用户目录迁移任务。".into();
            }
            DeskCommand::CreateLab => return self.run_lab(LabAction::Create, String::new()),
            DeskCommand::InspectLab => {
                return self.run_lab(LabAction::Inspect, self.lab_path.clone())
            }
            DeskCommand::RequestMigrate
            | DeskCommand::RequestRestore
            | DeskCommand::RequestRecover => {
                let (action, title, label) = match command {
                    DeskCommand::RequestMigrate => {
                        (LabAction::Migrate, "确认迁移测试数据", "确认迁移测试数据")
                    }
                    DeskCommand::RequestRestore => (
                        LabAction::Restore,
                        "确认还原当前测试数据",
                        "确认还原测试数据",
                    ),
                    _ => (
                        LabAction::Recover,
                        "检查并处理此中断测试目录",
                        "检查并处理此中断",
                    ),
                };
                self.pending_lab = Some((action, self.lab_path.clone()));
                self.page = Page::LabReview;
                self.heading = title.into();
                self.confirm_label = label.into();
                self.summary =
                    "仅限下列实验室。会短暂切换测试路径，备份和目标副本默认保留。".into();
                self.detail = format!("确认操作前请核对这些路径。恢复不会用旧备份覆盖已经公开的新数据；无法确定时会停止。\n\n{}", self.detail);
            }
            DeskCommand::ConfirmLab => {
                if self.page != Page::LabReview || self.close_prompt {
                    return Ok(());
                }
                let Some((action, root)) = self.pending_lab.take() else {
                    return Ok(());
                };
                return self.run_lab(action, root);
            }
            DeskCommand::ConfirmClose => {
                if self.close_prompt {
                    self.cancel_flag.store(true, Ordering::Release);
                    let _ = self.dispatcher.close();
                }
            }
            DeskCommand::Scan => return self.scan(),
            DeskCommand::Cancel => self.cancel(),
            DeskCommand::ShowScan => {
                self.nav_context = Page::Scan;
                self.pending_real = None;
                self.restore_record = None;
                self.page = Page::Scan;
                self.heading = "选择要搬移的文件夹".into();
                self.reset_rows()?;
                self.sync_scan()?;
                self.summary = format!(
                    "{} 个候选目录 · 先选择目录，再检查迁移方案",
                    self.report.candidates.len()
                );
                self.status = if self.report.cancelled {
                    "上次扫描已停止；请重新扫描以检查迁移方案。".into()
                } else if self.target_volume.is_some() {
                    format!("{}；勾选文件夹后点击“下一步”。", self.target)
                } else {
                    "勾选文件夹、选择保存磁盘，再点击“下一步”。".into()
                };
            }
            DeskCommand::RefreshTargets => return self.refresh_targets(),
            DeskCommand::ShowSettings => {
                if let Ok(user) = &self.user {
                    let file = settings::file(user);
                    match settings::load_snapshot(&file) {
                        Ok((settings, fingerprint)) => {
                            self.preferences = settings;
                            self.settings_fp = fingerprint;
                            self.settings_issue.clear();
                        }
                        Err(error) => {
                            self.settings_issue = error;
                            self.settings_fp = settings::fingerprint(&file).ok().flatten();
                        }
                    }
                }
                self.pending_real = None;
                self.restore_record = None;
                self.page = Page::Settings;
                self.nav_context = Page::Settings;
                self.heading = "设置".into();
                self.summary = "选择默认保存位置；一般保留推荐设置即可。".into();
                self.settings_baseline = self.preferences.capacity.baseline_mib.to_string();
                self.settings_entries = self.preferences.capacity.max_entries.to_string();
                self.settings_directory = self
                    .preferences
                    .destination
                    .as_ref()
                    .map_or_else(String::new, |d| d.base.clone());
                self.settings_threshold = self.preferences.scan_threshold_mib.to_string();
                self.settings_exclusions = self.preferences.additional_exclusions.join(", ");
                self.status = if self.settings_issue.is_empty() {
                    "点击保存后生效，不会改变已经搬移的文件。".into()
                } else {
                    format!(
                        "原设置不可用：{}。保存新设置时会保留原件副本。",
                        self.settings_issue
                    )
                };
            }
            DeskCommand::ShowAbout => {
                self.pending_real = None;
                self.restore_record = None;
                self.page = Page::About;
                self.nav_context = Page::About;
                self.heading = "关于 C 盘瘦身".into();
                self.summary =
                    "零撕裂、可逆、可恢复的 Windows C 盘大目录迁移与安全清理工具。".into();
                self.status = "开源协议：MIT License · 感谢使用与支持。".into();
                if let Some(cb) = &self.on_about_shown {
                    cb();
                }
            }
            DeskCommand::OpenRepo => {
                let _ = std::process::Command::new("explorer.exe")
                    .arg("https://github.com/GM-HaoPeng/win-cdrive-migrator")
                    .spawn();
                self.status = "已在浏览器中打开 GitHub 开源仓库。".into();
            }
            DeskCommand::ToggleScanSort => {
                if self.scan_has_results() {
                    self.scan_sort_by_name = !self.scan_sort_by_name;
                    self.rebuild_scan_rows()?;
                    self.status = if self.scan_sort_by_name {
                        "已切换为按名称排序。".into()
                    } else {
                        "已切换为按体积降序排列。".into()
                    };
                }
            }
            DeskCommand::CheckRecordsHealth => {
                if !self.can_check_records() {
                    return Ok(());
                }
                let records = self.records.clone();
                let retained = self.retained_only.clone();
                self.status = "正在只读核检所有搬移记录的联接与目标状态…".into();
                return self.start(move |_, _, _| {
                    let results = records
                        .iter()
                        .enumerate()
                        .map(|(i, r)| {
                            let is_retained = retained.contains(r.text("RustOperationId"));
                            (i, manifest::inspect_record_health(r, is_retained))
                        })
                        .collect();
                    Payload::RecordsHealth(results)
                });
            }
            DeskCommand::OpenRecordSource => {
                let target = self.record_source().to_owned();
                match open_in_explorer(&target) {
                    Ok(()) => self.status = format!("已打开原位置：{target}"),
                    Err(e) => self.status = e,
                }
            }
            DeskCommand::OpenRecordDestination => {
                let target = self.record_destination().to_owned();
                match open_in_explorer(&target) {
                    Ok(()) => self.status = format!("已打开搬移位置：{target}"),
                    Err(e) => self.status = e,
                }
            }
            DeskCommand::CheckUpdate => {
                self.update_status = "正在连接 GitHub 查询最新版本…".into();
                self.update_url = None;
                self.status = self.update_status.clone();
                return self.start(move |_, _, _| Payload::UpdateChecked(check_github_update()));
            }
            DeskCommand::OpenReleasePage => {
                if let Some(url) = &self.update_url {
                    let _ = std::process::Command::new("explorer.exe").arg(url).spawn();
                    self.status = "已在浏览器中打开发布页面。".into();
                }
            }
            DeskCommand::UseCurrentTarget => {
                if let Some(base) = &self.target_base {
                    self.settings_directory = base.clone();
                } else {
                    self.status = "请先在扫描页选择磁盘。".into();
                }
            }
            DeskCommand::ResetSettings => {
                self.settings_baseline = "64".into();
                self.settings_entries = "500000".into();
                self.settings_threshold = settings::DEFAULT_SCAN_THRESHOLD_MIB.to_string();
                self.status = "已恢复推荐容量与默认扫描阈值，保存位置保持不变；点击保存后生效。".into();
            }
            DeskCommand::SaveSettings => {
                let user = self.user.clone();
                let baseline = self.settings_baseline.clone();
                let entries = self.settings_entries.clone();
                let directory = self.settings_directory.trim().to_owned();
                let threshold = self.settings_threshold.clone();
                let exclusions = self.settings_exclusions.clone();
                let expected = self.settings_fp;
                return self.start(move |_, _, _| {
                    Payload::SettingsSaved((|| {
                        let user = user?;
                        if !user.session_matches {
                            return Err("会话账户不一致".into());
                        }
                        let capacity = settings::Capacity {
                            baseline_mib: baseline
                                .trim()
                                .parse()
                                .map_err(|_| "基线容量须为整数")?,
                            max_entries: entries.trim().parse().map_err(|_| "条目上限须为整数")?,
                        };
                        capacity.validate()?;
                        let scan_threshold_mib: u64 = threshold
                            .trim()
                            .parse()
                            .map_err(|_| "扫描大目录阈值须为整数")?;
                        let destination = if directory.is_empty() {
                            None
                        } else {
                            Some(settings::validate_target(&directory, None)?)
                        };
                        let additional_exclusions = settings::parse_exclusions(&exclusions)?;
                        let preferences = Settings {
                            version: 1,
                            capacity,
                            destination,
                            additional_exclusions,
                            scan_threshold_mib,
                        };
                        preferences.validate()?;
                        let file = settings::file(&user);
                        settings::save(&file, &preferences, expected)?;
                        settings::load_snapshot(&file)
                    })())
                });
            }
            DeskCommand::ShowRecords => {
                self.nav_context = Page::Records;
                self.pending_real = None;
                self.restore_record = None;
                let file = if let Some(root) = &self.sandbox {
                    Path::new(root).join(".cdrive_migration_manifest.json")
                } else {
                    match &self.user {
                        Ok(u) => Path::new(&u.profile).join(".cdrive_migration_manifest.json"),
                        Err(e) => {
                            self.status = e.clone();
                            return self.notify();
                        }
                    }
                };
                self.page = Page::Records;
                self.heading = "搬移记录".into();
                self.summary = "正在读取搬移记录…".into();
                self.reset_rows()?;
                let user = if self.sandbox.is_none() {
                    self.user.clone().ok()
                } else {
                    None
                };
                return self.start(move |generation, cancel, sender| {
                    Payload::Records(load_records(&file, user, &cancel, |count| {
                        let frac = (1.0 - 1.0 / (1.0 + count as f64 / 4.0)).clamp(0.1, 0.92);
                        sender(Message {
                            generation,
                            payload: Payload::RealProgress(
                                format!("已核对 {count} 条关联事务状态…"),
                                frac,
                            ),
                        });
                    }))
                });
            }
            DeskCommand::Preview => {
                if !self.can_preview() {
                    return Ok(());
                }
                let candidates: Vec<_> = self
                    .report
                    .candidates
                    .iter()
                    .filter(|c| path::key(&c.source).is_ok_and(|id| self.selected.contains(&id)))
                    .cloned()
                    .collect();
                let user = self.user.clone();
                let target = self.target_volume.clone();
                self.preview_candidates = candidates.clone();
                self.preview_target = target.clone();
                let policy = Policy {
                    capacity: self.preferences.capacity.clone(),
                    target_base: self.target_base.clone(),
                };
                self.preview_policy = policy.clone();
                self.pending_real = None;
                self.restore_record = None;
                self.page = Page::Details;
                self.heading = "正在检查迁移方案".into();
                self.summary = "基础预检：重新统计目录，核对卷身份、冲突路径和空间…".into();
                self.detail = "仅检查，不会复制、改名或创建目标目录。\n完整元数据、ADS、硬链接和权限基线在确认后、任何改名或复制之前建立；不支持的项目会保持原目录不动并停止。".into();
                return self.start(move |generation, cancel, sender| {
                    let start = std::time::Instant::now();
                    let mut last = start;
                    let mut previous = (usize::MAX, "");
                    let results: cdrive_core::Result<Vec<_>> = (|| {
                        let user = user.as_ref().map_err(Clone::clone)?;
                        let volume = target.as_ref().ok_or("请先选择目标磁盘")?;
                        Ok(transaction::preview_batch_with_policy(user, &candidates, volume, &cancel, &policy, |index, phase, count| {
                            if previous != (index, phase) || last.elapsed() >= std::time::Duration::from_millis(120) {
                                previous = (index, phase);
                                last = std::time::Instant::now();
                                let current = candidates.get(index).map_or("", |c| c.name.as_str());
                                let expected = candidates
                                    .get(index)
                                    .map(|c| (c.stats.files + c.stats.directories).max(1) as f64)
                                    .unwrap_or(1.0);
                                let item_frac = (count as f64 / expected).clamp(0.0, 1.0);
                                let frac = ((index as f64 + item_frac) / candidates.len().max(1) as f64)
                                    .clamp(0.04, 0.98);
                                sender(Message { generation, payload: Payload::PreviewProgress(format!("第 {} / {} 项 · {current} · {phase} · 已检查 {count} 个条目 · 已耗时 {:.1} 秒", index + 1, candidates.len(), start.elapsed().as_secs_f64()), frac) });
                            }
                        }))
                    })();
                    Payload::Preview(match results {
                        Ok(results) => results,
                        Err(error) => candidates.into_iter().map(|c| (c.source, Err(error.clone()))).collect(),
                    })
                });
            }
        }
        self.notify()
    }
}

fn phase_label(phase: Option<Phase>) -> &'static str {
    match phase {
        None => "尚未开始",
        Some(Phase::Migrated) => "搬移已完成",
        Some(Phase::Restored) => "已搬回 C 盘",
        Some(Phase::RolledBack) => "已恢复原来的位置",
        Some(Phase::RestoreRolledBack) => "已恢复搬移后的状态",
        _ => "操作中断，需要检查",
    }
}
fn format_size(bytes: u64) -> String {
    if bytes >= 1024 * 1024 * 1024 {
        format!("{:.1} GiB", bytes as f64 / 1073741824.0)
    } else if bytes >= 1024 * 1024 {
        format!("{:.0} MiB", bytes as f64 / 1048576.0)
    } else if bytes >= 1024 {
        format!("{:.0} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}
fn stage_progress(value: &str) -> Option<f64> {
    match value {
        "Prepared" => Some(0.32),
        "IsolateIntent" => Some(0.35),
        "SourceIsolated" => Some(0.38),
        "CopyIntent" => Some(0.42),
        "Copied" => Some(0.76),
        "Verified" => Some(0.88),
        "PublishIntent" => Some(0.92),
        "Published" => Some(0.95),
        "LedgerIntent" => Some(0.97),
        "Migrated" => Some(1.0),
        "RestoreIsolateIntent" => Some(0.15),
        "RestoreSourceIsolated" => Some(0.22),
        "RestoreCopyIntent" => Some(0.30),
        "RestoreVerified" => Some(0.82),
        "RestoreUnlinkIntent" => Some(0.88),
        "RestoreLinkRemoved" => Some(0.91),
        "RestorePublishIntent" => Some(0.94),
        "RestorePublished" => Some(0.96),
        "RestoreLedgerIntent" => Some(0.98),
        "Restored" => Some(1.0),
        _ if value.starts_with("正在复制") => {
            let secs = value
                .split("已用 ")
                .nth(1)
                .and_then(|s| s.split(' ').next())
                .and_then(|s| s.parse::<f64>().ok())
                .unwrap_or(0.0);
            Some((0.44 + 0.28 * (1.0 - 1.0 / (1.0 + secs / 25.0))).clamp(0.44, 0.72))
        }
        _ if value.contains("回滚") => Some(0.90),
        _ => None,
    }
}
fn stage_label(value: &str) -> String {
    match value {
        "Prepared" => "预检和基线已保存",
        "IsolateIntent" | "SourceIsolated" => "正在隔离源目录，原始数据保留在备份",
        "CopyIntent" | "RestoreCopyIntent" => "正在准备复制，日志已单独保留",
        "Copied" | "Verified" | "RestoreVerified" => "正在完整核对每个条目的元数据和源变化",
        "PublishIntent" | "Published" | "RestorePublishIntent" | "RestorePublished" => {
            "正在切换目录路径，请等待当前步骤完成"
        }
        "LedgerIntent" | "RestoreLedgerIntent" => "正在提交迁移账本",
        "RestoreIsolateIntent" | "RestoreSourceIsolated" => "正在隔离当前目标，准备还原最新数据",
        "RestoreUnlinkIntent" | "RestoreLinkRemoved" => "核对并切换原位置的联接",
        _ => value.split('（').next().unwrap_or(value),
    }
    .into()
}

fn missing_label(value: &str) -> &str {
    if value.is_empty() {
        "未记录"
    } else {
        value
    }
}
fn open_in_explorer(target: &str) -> cdrive_core::Result<()> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return Err("路径为空，无法打开。".into());
    }
    let normalized = path::normalize(trimmed)?;
    let ext = path::extended(Path::new(&normalized));
    if std::fs::symlink_metadata(&ext).is_err() {
        return Err(format!("路径不存在，无法打开：{normalized}"));
    }
    std::process::Command::new("explorer.exe")
        .arg(&normalized)
        .spawn()
        .map_err(|e| format!("无法打开资源管理器：{e}"))?;
    Ok(())
}
fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let clean = raw.trim().trim_start_matches(['v', 'V']);
    let core = clean.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    Some((major, minor, patch))
}
fn check_github_update() -> Result<Option<(String, String)>, String> {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let output = std::process::Command::new("curl.exe")
        .args([
            "-fsSL",
            "--connect-timeout",
            "8",
            "--max-time",
            "15",
            "-H",
            "User-Agent: win-cdrive-migrator",
            "-H",
            "Accept: application/vnd.github+json",
            "https://api.github.com/repos/GM-HaoPeng/win-cdrive-migrator/releases/latest",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("无法调用 curl 检查更新：{e}"))?;
    if !output.status.success() {
        return Err("检查更新失败（无法连接 GitHub），请稍后重试或手动打开仓库。".into());
    }
    let json: serde_json::Value = serde_json::from_slice(&output.stdout)
        .map_err(|_| "检查更新失败：返回数据无法解析。".to_owned())?;
    let tag = json
        .get("tag_name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "检查更新失败：缺少版本标签。".to_owned())?;
    let url = json
        .get("html_url")
        .and_then(|v| v.as_str())
        .unwrap_or("https://github.com/GM-HaoPeng/win-cdrive-migrator/releases");
    let current = parse_semver(env!("CARGO_PKG_VERSION")).unwrap_or((0, 0, 0));
    let latest = parse_semver(tag).ok_or_else(|| format!("无法识别远端版本号：{tag}"))?;
    if latest > current {
        Ok(Some((tag.to_owned(), url.to_owned())))
    } else {
        Ok(None)
    }
}
fn friendly_name(value: &str) -> &str {
    match value {
        ".rustup" => "Rust 工具链（.rustup）",
        ".cargo" => "Cargo 包缓存（.cargo）",
        ".nuget" => ".NET 工具包（.nuget）",
        ".gradle" => "Gradle 缓存（.gradle）",
        ".m2" => "Maven 仓库（.m2）",
        "npm-cache" => "npm 缓存",
        "pnpm-store" => "pnpm 包存储",
        "JetBrains" => "JetBrains 开发工具",
        "WeChat Files" | "xwechat_files" => "微信聊天文件",
        "Tencent Files" => "QQ 聊天文件",
        "Apifox" => "Apifox 接口工具",
        "Postman" => "Postman 接口工具",
        "Code" => "VS Code 数据",
        "pip" => "Python pip 缓存",
        "uv" => "Python uv 缓存",
        "huggingface" => "HuggingFace 模型缓存",
        "Steam" => "Steam 客户端数据",
        _ => value,
    }
}
fn directory_hint(value: &str) -> Option<&'static str> {
    match value {
        "WeChat Files" | "xwechat_files" | "Tencent Files" => {
            Some("提示：搬移前请完全退出微信/QQ")
        }
        ".rustup" | ".cargo" | ".nuget" | ".gradle" | ".m2" | "npm-cache" | "pnpm-store"
        | "pip" | "uv" | "huggingface" => Some("开发缓存/工具链：可搬移，也可改环境变量"),
        "JetBrains" | "Code" | "Apifox" | "Postman" | "Steam" => {
            Some("提示：搬移前请关闭对应软件")
        }
        _ => None,
    }
}
fn restore_brief(record: &manifest::MigrationRecord) -> String {
    format!("文件夹：{}\n\n从：{}\n搬回：{}\n\n使用搬移位置的最新数据，不会退回旧备份。{}\n\n开始前请关闭相关软件。程序会先检查 C 盘空间并完整核验文件；原有备份和还原副本会保留。",friendly_name(record.text("Name")),record.text("DstPath"),record.text("SrcPath"),if record.text("BackupState")=="deleted"{"旧备份已清理也可以检查还原。"}else{""})
}
fn recovery_needed(entry: &transaction::Pending) -> bool {
    match &entry.summary {
        Err(_) => true,
        Ok(summary) => !matches!(
            summary.phase,
            None | Some(
                Phase::Migrated | Phase::Restored | Phase::RolledBack | Phase::RestoreRolledBack
            )
        ),
    }
}
fn backup_label(value: &str) -> &str {
    match value {
        "kept" => "已保留",
        "deleted" => "已清理",
        "missing" => "记录为缺失，需核对",
        "" => "未记录",
        _ => "未知状态，需核对",
    }
}
fn verify_label(value: &str) -> &str {
    match value {
        "full" => "旧脚本四项统计相符，不代表内容哈希一致",
        "metadata" => "记录为元数据核验完成",
        "size" => "记录为大小核验完成",
        "" => "未记录",
        _ => "未知状态，需核对",
    }
}

#[cfg(test)]
mod usability_tests {
    use super::*;
    #[test]
    fn recovery_list_keeps_uncertain_and_incomplete_operations_visible() {
        let pending = |phase| transaction::Pending {
            root: "test operation".into(),
            summary: Ok(lab::Summary {
                root: String::new(),
                target_root: String::new(),
                phase,
                details: String::new(),
            }),
        };
        for phase in [
            None,
            Some(Phase::Migrated),
            Some(Phase::Restored),
            Some(Phase::RolledBack),
            Some(Phase::RestoreRolledBack),
        ] {
            assert!(!recovery_needed(&pending(phase)));
        }
        for phase in [
            Phase::Prepared,
            Phase::IsolateIntent,
            Phase::SourceIsolated,
            Phase::CopyIntent,
            Phase::Copied,
            Phase::Verified,
            Phase::PublishIntent,
            Phase::Published,
            Phase::LedgerIntent,
            Phase::RestoreIsolateIntent,
            Phase::RestoreSourceIsolated,
            Phase::RestoreCopyIntent,
            Phase::RestoreVerified,
            Phase::RestoreUnlinkIntent,
            Phase::RestoreLinkRemoved,
            Phase::RestorePublishIntent,
            Phase::RestorePublished,
            Phase::RestoreLedgerIntent,
        ] {
            assert!(recovery_needed(&pending(Some(phase))), "{phase:?}");
        }
        assert!(recovery_needed(&transaction::Pending {
            root: "unreadable".into(),
            summary: Err("corrupt state".into())
        }));
    }
    #[test]
    fn simple_restore_review_keeps_exact_paths_and_current_data_warning() {
        let record=manifest::MigrationRecord::from_value(serde_json::json!({"Name":".rustup","Tag":"UserRoot","SrcPath":"C:\\Users\\Fixture\\.rustup","DstPath":"D:\\CDriveMigrated\\UserRoot\\.rustup","BackupState":"deleted"})).unwrap();
        let before = record.value();
        let brief = restore_brief(&record);
        assert!(brief.contains(record.text("SrcPath")));
        assert!(brief.contains(record.text("DstPath")));
        assert!(brief.contains("最新数据"));
        assert!(brief.contains("旧备份已清理"));
        assert_eq!(record.value(), before);
    }
}
