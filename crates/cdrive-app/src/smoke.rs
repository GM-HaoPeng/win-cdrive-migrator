//! Exercises the real SDK window/IR/dispatcher. Pointer modality is verified separately.
use crate::{
    page::{PrototypeCommand, PrototypeVm, ScanRowCommand, ScanRowVm},
    viewmodel::Prototype,
    worker::{Outcome, Snapshot},
};
use oneui::{
    view::{View, VmContext},
    UiDispatcher,
};
use std::{
    cell::RefCell,
    path::PathBuf,
    rc::{Rc, Weak},
    time::{Duration, Instant},
};

pub struct Smoke {
    stage: u8,
    started: Instant,
    vm: Weak<RefCell<Prototype>>,
    view: Rc<View>,
    dispatcher: UiDispatcher,
    report: Option<PathBuf>,
    error: Option<String>,
    completed_rows: usize,
    deliveries: usize,
    cancel_ack_ms: f64,
    max_apply_ms: f64,
    retained_first: Option<Rc<RefCell<crate::viewmodel::ScanRow>>>,
    visible_row_verified: bool,
}

pub fn start(
    vm: Rc<RefCell<Prototype>>,
    view: Rc<View>,
    dispatcher: UiDispatcher,
    report: Option<PathBuf>,
) -> Rc<RefCell<Smoke>> {
    let test = Rc::new(RefCell::new(Smoke {
        stage: 0,
        started: Instant::now(),
        vm: Rc::downgrade(&vm),
        view,
        dispatcher: dispatcher.clone(),
        report,
        error: None,
        completed_rows: 0,
        deliveries: 0,
        cancel_ack_ms: 0.0,
        max_apply_ms: 0.0,
        retained_first: None,
        visible_row_verified: false,
    }));
    schedule(test.clone());
    test
}

fn schedule(test: Rc<RefCell<Smoke>>) {
    let dispatcher = test.borrow().dispatcher.clone();
    let retry = test.clone();
    if let Err(error) = dispatcher.request_animation_frame_local(move |_| {
        let again = {
            let mut test = test.borrow_mut();
            match test.tick() {
                Ok(again) => again,
                Err(error) => {
                    test.error = Some(error);
                    let _ = test.dispatcher.close();
                    false
                }
            }
        };
        if again {
            schedule(test);
        }
    }) {
        retry.borrow_mut().error = Some(format!("schedule: {error:?}"));
        let _ = dispatcher.close();
    }
}

impl Smoke {
    fn tick(&mut self) -> Result<bool, String> {
        if self.started.elapsed() > Duration::from_secs(40) {
            return Err("self-test timed out".into());
        }
        if let Some(error) = self.view.last_error().map_err(|e| e.to_string())? {
            return Err(format!("view: {error:?}"));
        }
        let owner = self.vm.upgrade().ok_or("VM dropped")?;
        let mut vm = owner.borrow_mut();
        let invoke = |vm: &mut Prototype, command| {
            vm.invoke(command, &VmContext::default())
                .map_err(|e| e.to_string())
        };
        match self.stage {
            0 => {
                invoke(&mut vm, PrototypeCommand::Start)?;
                if !vm.modal() || vm.busy {
                    return Err("start modal missing".into());
                }
                invoke(&mut vm, PrototypeCommand::Start)?;
                if vm.generation != 0 {
                    return Err("modal allowed background start".into());
                }
                invoke(&mut vm, PrototypeCommand::Accept)?;
                self.stage = 1;
            }
            1 if vm.rows.len() >= 100 => {
                let first = vm.rows.get(0).unwrap().clone();
                first
                    .borrow_mut()
                    .invoke(ScanRowCommand::Select, &VmContext::default())
                    .map_err(|e| e.to_string())?;
                self.retained_first = Some(first);
                self.stage = 6;
            }
            6 if vm.rows.len() >= 150 => {
                let first = self.retained_first.as_ref().ok_or("retained row missing")?;
                if !Rc::ptr_eq(first, vm.rows.get(0).unwrap()) || !vm.selection().contains("001") {
                    return Err("incremental update lost row identity or selection".into());
                }
                invoke(&mut vm, PrototypeCommand::ShowModal)?;
                invoke(&mut vm, PrototypeCommand::Cancel)?;
                if vm.cancelling {
                    return Err("modal allowed background cancel".into());
                }
                invoke(&mut vm, PrototypeCommand::Dismiss)?;
                if !Rc::ptr_eq(first, vm.rows.get(0).unwrap()) {
                    return Err("row identity changed".into());
                }
                invoke(&mut vm, PrototypeCommand::Cancel)?;
                let count = vm.rows.len();
                let generation = vm.generation;
                vm.apply(Snapshot {
                    generation: generation - 1,
                    rows: Vec::new(),
                    elapsed: Duration::ZERO,
                    outcome: Outcome::Completed,
                })
                .map_err(|e| e.to_string())?;
                if !vm.busy || vm.rows.len() != count || vm.stale_ignored == 0 {
                    return Err("stale generation accepted".into());
                }
                self.stage = 2;
            }
            2 if !vm.busy => {
                if vm.last_outcome != Outcome::Cancelled || vm.rows.len() >= 500 {
                    return Err("cancel did not preserve partial rows".into());
                }
                self.cancel_ack_ms = vm.cancel_ack_ms.ok_or("cancel acknowledgement missing")?;
                if self.cancel_ack_ms > 500.0 {
                    return Err("cancel acknowledgement exceeded 500ms".into());
                }
                invoke(&mut vm, PrototypeCommand::Start)?;
                invoke(&mut vm, PrototypeCommand::Accept)?;
                self.stage = 3;
            }
            3 if !vm.busy => {
                if vm.last_outcome != Outcome::Completed
                    || vm.rows.len() != 500
                    || vm.progress != 1.0
                {
                    return Err("500 row completion failed".into());
                }
                self.completed_rows = vm.rows.len();
                self.deliveries = vm.deliveries;
                self.max_apply_ms = vm.max_apply_ms;
                if self.deliveries < 2 {
                    return Err("list was not incremental".into());
                }
                let row = vm.rows.get(499).unwrap().clone();
                if !row.borrow().title().contains("中文") {
                    return Err("Chinese row missing".into());
                }
                invoke(&mut vm, PrototypeCommand::ToggleTheme)?;
                // Flushing reads the VM through the generated adapter; release its mutable borrow.
                drop(vm);
                self.view.flush().map_err(|e| e.to_string())?;
                {
                    let layout = self
                        .dispatcher
                        .layout_snapshot_json()
                        .map_err(|e| format!("layout: {e:?}"))?;
                    let parsed: serde_json::Value =
                        serde_json::from_str(&layout).map_err(|e| e.to_string())?;
                    self.visible_row_verified = parsed["nodes"]
                        .as_array()
                        .ok_or("layout nodes missing")?
                        .iter()
                        .any(|node| {
                            node["text"]
                                .as_str()
                                .is_some_and(|text| text.starts_with("001"))
                                && node["effectiveVisible"] == true
                                && node["frame"]["height"].as_f64().unwrap_or(0.0) > 10.0
                        });
                    if !self.visible_row_verified {
                        return Err("first Chinese row has no visible layout".into());
                    }
                    if let Some(path) = &self.report {
                        std::fs::write(path.with_extension("layout.json"), layout)
                            .map_err(|e| e.to_string())?;
                    }
                }
                let mut vm = owner.borrow_mut();
                invoke(&mut vm, PrototypeCommand::Start)?;
                invoke(&mut vm, PrototypeCommand::Accept)?;
                self.stage = 4;
            }
            4 if vm.rows.len() >= 30 => {
                vm.close_requested().map_err(|e| e.to_string())?;
                if !vm.modal() || vm.closing {
                    return Err("close guard failed".into());
                }
                invoke(&mut vm, PrototypeCommand::Accept)?;
                self.stage = 5;
                return Ok(false);
            }
            _ => {}
        }
        Ok(true)
    }

    pub fn finish(&self, vm: &Prototype) -> Result<(), Box<dyn std::error::Error>> {
        if let Some(error) = &self.error {
            return Err(error.clone().into());
        }
        if self.stage != 5 || vm.busy || !vm.closing || vm.last_outcome != Outcome::Cancelled {
            return Err(format!("self-test incomplete, stage={}", self.stage).into());
        }
        let report = serde_json::to_string_pretty(&serde_json::json!({
            "result": "passed", "completed_rows": self.completed_rows,
            "ui_deliveries": self.deliveries, "cancel_ack_ms": self.cancel_ack_ms,
            "max_ui_apply_ms": self.max_apply_ms, "elapsed_seconds": self.started.elapsed().as_secs_f64(),
            "stale_ignored": vm.stale_ignored, "close_waited_for_worker": true,
            "visible_chinese_row_verified": self.visible_row_verified,
            "retained_selection_verified": true,
            "physical_input_verified": false,
        }))?;
        if let Some(path) = &self.report {
            std::fs::write(path, &report)?;
        }
        println!("{report}");
        Ok(())
    }
}
