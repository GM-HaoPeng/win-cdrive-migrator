#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod page {
    #![allow(
        dead_code,
        non_snake_case,
        unused_variables,
        unused_imports,
        clippy::all
    )]
    include!(concat!(env!("OUT_DIR"), "/app.rs"));
    pub fn modal_spec<V: PrototypeVm>() -> oneui::view::ViewSpec<V> {
        oneui::view::ViewSpec::from_generated(
            include_bytes!(concat!(env!("OUT_DIR"), "/dialog.oneview")),
            model_Prototype::<V>(),
        )
    }
}
mod smoke;
mod viewmodel;
mod worker;

use oneui::{
    view::{View, ViewMount},
    Insets, OverlayAlignment, Window, WindowOptions,
};
use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
};

fn main() {
    if let Err(error) = run() {
        eprintln!("M0 failed: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    oneui::register_bundled_fonts().map_err(|e| format!("font: {e:?}"))?;
    let args: Vec<_> = std::env::args().collect();
    let self_test = args.iter().any(|s| s == "--self-test");
    let report = args
        .iter()
        .position(|s| s == "--report")
        .and_then(|i| args.get(i + 1))
        .map(PathBuf::from);
    let mut window = Window::new(&WindowOptions {
        title: "CDrive Migrator · OneUI M0".into(),
        width: 1120,
        height: 820,
        ..WindowOptions::default()
    })
    .map_err(|e| format!("window: {e:?}"))?;
    let dispatcher = window.dispatcher();
    dispatcher
        .set_default_font_family(oneui::BUNDLED_UI_FONT_FAMILY)
        .map_err(|e| format!("font family: {e:?}"))?;
    if let Some(i) = args.iter().position(|s| s == "--scale") {
        let scale: f32 = args.get(i + 1).ok_or("missing scale")?.parse()?;
        dispatcher
            .set_content_scale(scale)
            .map_err(|e| format!("scale: {e:?}"))?;
    }
    // Only empty composition boundaries are imperative. All visible controls remain in .one.
    let overlay = ViewMount::overlay_boundary().map_err(|e| format!("overlay: {e:?}"))?;
    let destination = ViewMount::destination().map_err(|e| format!("destination: {e:?}"))?;
    let modal_destination =
        Rc::new(ViewMount::destination().map_err(|e| format!("modal destination: {e:?}"))?);
    modal_destination.as_widget().set_visible(false);
    overlay.set_content(destination.as_widget());
    overlay.add_modal_anchored_overlay(
        modal_destination.as_widget(),
        10,
        520.0,
        280.0,
        Insets::default(),
        OverlayAlignment::Center,
        OverlayAlignment::Center,
    );
    window.set_content(overlay.as_widget());
    let mount = Rc::new(ViewMount::new(&window, Some(destination.as_widget()))?);
    let modal_mount = Rc::new(ViewMount::new(
        &window,
        Some(modal_destination.as_widget()),
    )?);
    let dark = Rc::new(Cell::new(args.iter().any(|s| s == "--dark")));
    mount.set_styles(&styles(dark.get()), false)?;
    modal_mount.set_styles(&styles(dark.get()), false)?;
    let vm = Rc::new(RefCell::new(viewmodel::Prototype::new(dispatcher.clone())));
    let view = Rc::new(View::instantiate(&mount, page::spec(), vm.clone())?);
    let modal_view = View::instantiate(&modal_mount, page::modal_spec(), vm.clone())?;
    let modal_panel = modal_destination.clone();
    let previous_visibility = Cell::new(false);
    vm.borrow_mut().modal_visibility = Some(Box::new(move |visible| {
        if previous_visibility.replace(visible) != visible {
            modal_panel.as_widget().set_visible(visible);
        }
    }));
    let failed = Rc::new(Cell::new(false));
    let weak = Rc::downgrade(&vm);
    let failure = failed.clone();
    let close = dispatcher.clone();
    let (signal, subscription) = dispatcher
        .latest_signal(move |snapshot| {
            if let Some(vm) = weak.upgrade() {
                if let Err(error) = vm.borrow_mut().apply(snapshot) {
                    eprintln!("UI apply failed: {error}");
                    failure.set(true);
                    let _ = close.close();
                }
            }
        })
        .map_err(|e| format!("signal: {e:?}"))?;
    vm.borrow_mut().start_worker = Some(Box::new(move |generation| {
        let signal = signal.clone();
        worker::spawn(generation, move |snapshot| signal.send(snapshot).is_ok())
    }));
    let weak = Rc::downgrade(&vm);
    let post = dispatcher.clone();
    vm.borrow_mut().refresh_selection = Some(Rc::new(move || {
        let weak = weak.clone();
        let _ = post.dispatch_local(move || {
            if let Some(vm) = weak.upgrade() {
                if let Err(error) = vm.borrow_mut().notify() {
                    eprintln!("selection: {error}");
                }
            }
        });
    }));
    let theme_mount = mount.clone();
    let theme_modal_mount = modal_mount.clone();
    let theme_dispatcher = dispatcher.clone();
    let theme_failed = failed.clone();
    vm.borrow_mut().change_theme = Some(Box::new(move || {
        // Style replacement is forbidden inside a View command callback.
        let mount = theme_mount.clone();
        let modal_mount = theme_modal_mount.clone();
        let dark = dark.clone();
        let failed = theme_failed.clone();
        let close = theme_dispatcher.clone();
        theme_dispatcher
            .dispatch_local(move || {
                let next = !dark.get();
                let css = styles(next);
                let result = mount
                    .set_styles(&css, false)
                    .and_then(|()| modal_mount.set_styles(&css, false));
                match result {
                    Ok(()) => dark.set(next),
                    Err(error) => {
                        eprintln!("theme: {error}");
                        failed.set(true);
                        let _ = close.close();
                    }
                }
            })
            .map_err(|_| oneui::view::ViewError::CLOSED)
    }));
    let weak = Rc::downgrade(&vm);
    window.set_on_close_requested(move |_| {
        if let Some(vm) = weak.upgrade() {
            if let Err(error) = vm.borrow_mut().close_requested() {
                eprintln!("close: {error}");
            }
        }
    });
    // Opt-in M0 diagnostics: real native client units and DPI, never content-scale emulation.
    let _geometry_subscription = if let Some(i) = args.iter().position(|s| s == "--geometry-report")
    {
        let path = PathBuf::from(args.get(i + 1).ok_or("missing geometry report path")?);
        Some(
            window
                .observe_state(move |state| {
                    let value = serde_json::json!({
                        "dpi_scale": state.dpi_scale,
                        "client_width": state.width,
                        "client_height": state.height,
                        "pixel_width": state.pixel_width,
                        "pixel_height": state.pixel_height,
                    });
                    if let Err(error) = std::fs::write(&path, value.to_string()) {
                        eprintln!("geometry report: {error}");
                    }
                })
                .ok_or("window state observation unavailable")?,
        )
    } else {
        None
    };
    if let Some(i) = args.iter().position(|s| s == "--position") {
        let mut placement = window.placement().ok_or("window placement unavailable")?;
        placement.x = args.get(i + 1).ok_or("missing x position")?.parse()?;
        placement.y = args.get(i + 2).ok_or("missing y position")?.parse()?;
        if !window.set_placement(placement) {
            return Err("could not set validation window position".into());
        }
    }
    if let Some(i) = args.iter().position(|s| s == "--client-size") {
        let width: f32 = args.get(i + 1).ok_or("missing client width")?.parse()?;
        let height: f32 = args.get(i + 2).ok_or("missing client height")?.parse()?;
        if !width.is_finite() || !height.is_finite() || width < 320.0 || height < 320.0 {
            return Err("client dimensions must be finite and at least 320".into());
        }
        if !window.set_client_size(width, height) {
            return Err("could not set validation client size".into());
        }
    }
    window.show();
    let smoke = if self_test {
        Some(smoke::start(
            vm.clone(),
            view.clone(),
            dispatcher.clone(),
            report.clone(),
        ))
    } else {
        None
    };
    let code = window.run();
    // Stop producers, join off the event loop, revoke queued delivery, then destroy views.
    let handle = vm.borrow_mut().shutdown();
    if let Some(handle) = handle {
        handle.join().map_err(|_| "worker panic")?;
    }
    drop(subscription);
    let smoke_result = smoke
        .as_ref()
        .map(|test| test.borrow().finish(&vm.borrow()));
    drop(view);
    drop(modal_view);
    if code != 0 || failed.get() {
        return Err(format!("window exited {code}, UI failure={}", failed.get()).into());
    }
    if let Some(result) = smoke_result {
        result?;
    }
    if !self_test {
        if let Some(path) = report {
            std::fs::write(
                path,
                format!(
                    "rows={}\nstatus={}\n",
                    vm.borrow().rows.len(),
                    vm.borrow().status
                ),
            )?;
        }
    }
    Ok(())
}

fn styles(dark: bool) -> String {
    let base = include_str!("../ui/theme.css");
    if !dark {
        return base.into();
    }
    // Replace the palette at its source; do not depend on duplicate :root precedence.
    base.replace("--canvas: #f3f6f9", "--canvas: #151c24")
        .replace("--surface: #ffffff", "--surface: #202b38")
        .replace("--ink: #202d3a", "--ink: #e5edf7")
        .replace("--muted: #647488", "--muted: #a1b0c3")
        .replace("--accent: #2167ce", "--accent: #4d8feb")
        .replace("#e2ecfb", "#30445e")
        .replace("#c7dcfa", "#405d80")
        .replace("#eaf1fd", "#2c3e55")
}
