use crate::{
    page::{self, PrototypeCommand, PrototypeVm, ScanRowCommand, ScanRowVm},
    worker::{self, Job, Outcome, RowData, Snapshot},
};
use oneui::{
    view::{StableList, VmContext, VmResult},
    UiDispatcher,
};
use std::{cell::RefCell, rc::Rc, sync::atomic::Ordering, thread::ThreadId, time::Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Prompt {
    None,
    Start,
    Information,
    Close,
}

pub struct ScanRow {
    pub data: RowData,
    selected: Rc<RefCell<String>>,
    refresh_selection: Option<Rc<dyn Fn()>>,
}
impl ScanRowVm for ScanRow {
    fn id(&self) -> &str {
        &self.data.id
    }
    fn title(&self) -> &str {
        &self.data.title
    }
    fn detail(&self) -> &str {
        &self.data.detail
    }
    fn badge(&self) -> &str {
        &self.data.badge
    }
    fn invoke(&mut self, _: ScanRowCommand, _: &VmContext) -> VmResult {
        *self.selected.borrow_mut() = format!("已选择：{}", self.data.title);
        if let Some(refresh) = &self.refresh_selection {
            refresh();
        }
        Ok(())
    }
}

pub struct Prototype {
    pub rows: StableList<ScanRow>,
    pub generation: u64,
    pub busy: bool,
    pub cancelling: bool,
    pub progress: f64,
    pub status: String,
    pub summary: String,
    pub last_outcome: Outcome,
    pub deliveries: usize,
    pub stale_ignored: usize,
    pub max_apply_ms: f64,
    prompt: Prompt,
    modal_title: String,
    modal_text: String,
    selected: Rc<RefCell<String>>,
    selection: String,
    contexts: Vec<VmContext>,
    pub dispatcher: UiDispatcher,
    pub start_worker: Option<Box<dyn Fn(u64) -> std::io::Result<Job>>>,
    job: Option<Job>,
    pub modal_visibility: Option<Box<dyn Fn(bool)>>,
    pub change_theme: Option<Box<dyn Fn() -> VmResult>>,
    pub refresh_selection: Option<Rc<dyn Fn()>>,
    ui_thread: ThreadId,
    pub closing: bool,
    cancel_at: Option<Instant>,
    pub cancel_ack_ms: Option<f64>,
}

impl Prototype {
    pub fn new(dispatcher: UiDispatcher) -> Self {
        Self {
            rows: StableList::new(),
            generation: 0,
            busy: false,
            cancelling: false,
            progress: 0.0,
            status: "就绪 · 点击开始生成 500 行中文模拟数据".into(),
            summary: "0 / 500 行 · 等待后台任务".into(),
            last_outcome: Outcome::Running,
            deliveries: 0,
            stale_ignored: 0,
            max_apply_ms: 0.0,
            prompt: Prompt::None,
            modal_title: String::new(),
            modal_text: String::new(),
            selected: Rc::new(RefCell::new("未选择条目".into())),
            selection: "未选择条目".into(),
            contexts: Vec::new(),
            dispatcher,
            start_worker: None,
            job: None,
            modal_visibility: None,
            change_theme: None,
            refresh_selection: None,
            ui_thread: std::thread::current().id(),
            closing: false,
            cancel_at: None,
            cancel_ack_ms: None,
        }
    }

    fn ask(&mut self, prompt: Prompt) {
        self.prompt = prompt;
        let (title, text) = match prompt {
            Prompt::Start => ("开始模拟扫描？", "将由后台线程逐批生成 500 行中文数据；所有列表与进度更新交给 UI 线程。可以安全取消，不会访问真实文件。"),
            Prompt::Close => ("停止任务并关闭？", "确认后先通知后台线程停止，收到停止结果后再关闭窗口；返回则继续当前任务。"),
            _ => ("模态确认测试", "此对话框打开时，背景按钮和列表应无法操作。后台模拟任务可以继续；确认或返回均保留当前列表与选择。"),
        };
        self.modal_title = title.into();
        self.modal_text = text.into();
    }

    fn begin(&mut self) -> VmResult {
        if self.busy || self.closing {
            return Ok(());
        }
        if self
            .job
            .as_ref()
            .is_some_and(|job| !job.handle.is_finished())
        {
            self.status = "上一任务正在退出，请稍后重试".into();
            return Ok(());
        }
        if let Some(job) = self.job.take() {
            if job.handle.join().is_err() {
                self.status = "后台线程异常退出".into();
            }
        }
        self.generation += 1;
        self.cancelling = false;
        self.cancel_at = None;
        self.cancel_ack_ms = None;
        self.progress = 0.0;
        self.deliveries = 0;
        *self.selected.borrow_mut() = "未选择条目".into();
        self.selection = "未选择条目".into();
        let reset = self.rows.reset(Vec::new())?;
        for cx in &self.contexts {
            cx.notify_list(page::ROWS, &reset)?;
        }
        self.summary = "0 / 500 行 · 后台生成中".into();
        let result = self
            .start_worker
            .as_ref()
            .ok_or_else(|| std::io::Error::other("worker not connected"))
            .and_then(|start| start(self.generation));
        match result {
            Ok(job) => {
                self.job = Some(job);
                self.busy = true;
                self.last_outcome = Outcome::Running;
                self.status = "后台扫描中 · 可滚动列表、打开模态框或取消".into();
            }
            Err(error) => {
                self.busy = false;
                self.status = format!("无法启动后台任务：{error}");
            }
        }
        Ok(())
    }

    pub fn request_cancel(&mut self) {
        if let Some(job) = &self.job {
            job.cancel.store(true, Ordering::Release);
        }
        if self.busy && !self.cancelling {
            self.cancelling = true;
            self.cancel_at = Some(Instant::now());
            self.status = "正在安全取消 · 等待后台线程停止".into();
        }
    }

    pub fn close_requested(&mut self) -> VmResult {
        if self.prompt != Prompt::None {
            return Ok(());
        }
        if self.busy {
            self.ask(Prompt::Close);
        } else {
            let _ = self.dispatcher.close();
        }
        self.notify()
    }

    pub fn apply(&mut self, snapshot: Snapshot) -> VmResult {
        assert_eq!(
            std::thread::current().id(),
            self.ui_thread,
            "UI thread only"
        );
        if snapshot.generation != self.generation || !self.busy {
            self.stale_ignored += 1;
            return Ok(());
        }
        let started = Instant::now();
        self.deliveries += 1;
        if !self.cancelling {
            for data in snapshot.rows.into_iter().skip(self.rows.len()) {
                let key = data.id.clone();
                let change = self.rows.insert(
                    self.rows.len(),
                    key,
                    Rc::new(RefCell::new(ScanRow {
                        data,
                        selected: self.selected.clone(),
                        refresh_selection: self.refresh_selection.clone(),
                    })),
                )?;
                for cx in &self.contexts {
                    cx.notify_list(page::ROWS, &change)?;
                }
            }
            self.progress = self.rows.len() as f64 / worker::TOTAL_ROWS as f64;
        }
        self.summary = format!(
            "{} / 500 行 · {:.1} 秒 · UI 已接收 {} 批",
            self.rows.len(),
            snapshot.elapsed.as_secs_f64(),
            self.deliveries
        );
        if snapshot.outcome != Outcome::Running {
            self.busy = false;
            self.last_outcome = if self.cancelling {
                Outcome::Cancelled
            } else {
                snapshot.outcome
            };
            self.cancel_ack_ms = self.cancel_at.map(|t| t.elapsed().as_secs_f64() * 1000.0);
            self.status = if self.last_outcome == Outcome::Cancelled {
                "已安全取消 · 保留已显示结果，可重新扫描"
            } else {
                "完成 · 500 行已增量加载，后台任务已停止"
            }
            .into();
            self.cancelling = false;
        }
        self.notify()?;
        self.max_apply_ms = self
            .max_apply_ms
            .max(started.elapsed().as_secs_f64() * 1000.0);
        if !self.busy && self.closing {
            let _ = self.dispatcher.close();
        }
        Ok(())
    }

    pub fn notify(&mut self) -> VmResult {
        self.selection.clone_from(&self.selected.borrow());
        if let Some(visible) = &self.modal_visibility {
            visible(self.prompt != Prompt::None);
        }
        // List mutations have their own exact deltas; do not RESET the list on scalar updates.
        for id in [
            page::BUSY,
            page::CAN_CANCEL,
            page::IDLE,
            page::MODAL,
            page::MODAL_TEXT,
            page::MODAL_TITLE,
            page::PROGRESS,
            page::SELECTION,
            page::STATUS,
            page::SUMMARY,
        ] {
            for cx in &self.contexts {
                cx.notify(id)?;
            }
        }
        Ok(())
    }

    pub fn shutdown(&mut self) -> Option<std::thread::JoinHandle<()>> {
        self.request_cancel();
        self.job.take().map(|job| job.handle)
    }
}

impl Drop for Prototype {
    fn drop(&mut self) {
        self.request_cancel();
    }
}

impl PrototypeVm for Prototype {
    type RowsItem = ScanRow;
    fn rows(&self) -> &StableList<ScanRow> {
        &self.rows
    }
    fn status(&self) -> &str {
        &self.status
    }
    fn summary(&self) -> &str {
        &self.summary
    }
    fn selection(&self) -> &str {
        &self.selection
    }
    fn progress(&self) -> f64 {
        self.progress
    }
    fn busy(&self) -> bool {
        self.busy
    }
    fn idle(&self) -> bool {
        !self.busy && !self.closing
    }
    fn modal(&self) -> bool {
        self.prompt != Prompt::None
    }
    fn modal_title(&self) -> &str {
        &self.modal_title
    }
    fn modal_text(&self) -> &str {
        &self.modal_text
    }
    fn can_cancel(&self) -> bool {
        self.busy && !self.cancelling
    }
    fn on_view_connect(&mut self, cx: &VmContext) -> VmResult {
        self.contexts.push(cx.clone());
        Ok(())
    }
    fn on_view_disconnect(&mut self, cx: &VmContext) {
        self.request_cancel();
        self.contexts
            .retain(|existing| !existing.same_connections(cx));
    }
    fn invoke(&mut self, command: PrototypeCommand, _: &VmContext) -> VmResult {
        // Core guard also blocks stale/programmatic background actions while a modal is open.
        if self.prompt != Prompt::None
            && !matches!(
                command,
                PrototypeCommand::Accept | PrototypeCommand::Dismiss
            )
        {
            return Ok(());
        }
        match command {
            PrototypeCommand::Start if !self.busy && !self.closing => self.ask(Prompt::Start),
            PrototypeCommand::Cancel => self.request_cancel(),
            PrototypeCommand::ShowModal => self.ask(Prompt::Information),
            PrototypeCommand::Accept => {
                let prompt = std::mem::replace(&mut self.prompt, Prompt::None);
                match prompt {
                    Prompt::Start => self.begin()?,
                    Prompt::Close => {
                        self.closing = true;
                        self.request_cancel();
                        if !self.busy {
                            let _ = self.dispatcher.close();
                        }
                    }
                    _ => {}
                }
            }
            PrototypeCommand::Dismiss => self.prompt = Prompt::None,
            PrototypeCommand::ToggleTheme => {
                if let Some(change) = &self.change_theme {
                    change()?;
                }
            }
            _ => {}
        }
        self.notify()
    }
}
