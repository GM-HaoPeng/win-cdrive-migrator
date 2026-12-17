#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#[path = "../desk.rs"]
mod desk;
mod page {
    #![allow(
        dead_code,
        non_snake_case,
        unused_variables,
        unused_imports,
        clippy::all
    )]
    include!(concat!(env!("OUT_DIR"), "/desk.rs"));
}
use oneui::{
    view::{View, ViewMount},
    Color, ImageContentAlignment, ImageContentMode, ImageView, Panel, Window, WindowOptions,
};
use std::{cell::RefCell, rc::Rc};
const SPONSOR_QR_SIZE: u32 = 320;
const SPONSOR_QR_RGB: &[u8] = include_bytes!("../../assets/sponsor-qr.rgb");
fn main() {
    if let Err(e) = run() {
        eprintln!("启动失败：{e}");
        std::process::exit(1);
    }
}
fn run() -> Result<(), Box<dyn std::error::Error>> {
    oneui::register_bundled_fonts().map_err(|e| format!("font: {e:?}"))?;
    let args: Vec<_> = std::env::args().collect();
    let mut window = Window::new(&WindowOptions {
        title: "CDrive Migrator · 安全迁移与还原".into(),
        width: 1000,
        height: 820,
        ..WindowOptions::default()
    })
    .map_err(|e| format!("window: {e:?}"))?;
    window.set_minimum_client_size(640.0, 600.0);
    let dispatcher = window.dispatcher();
    dispatcher
        .set_default_font_family(oneui::BUNDLED_UI_FONT_FAMILY)
        .map_err(|e| format!("font: {e:?}"))?;
    let mount = Rc::new(ViewMount::new(&window, None)?);
    let forced_dark = args.iter().any(|arg| arg == "--dark");
    let dark = Rc::new(std::cell::Cell::new(forced_dark || prefers_dark()));
    let initial = window.desktop_state().ok_or("window state unavailable")?;
    let applied_style = Rc::new(RefCell::new(viewport_styles(
        dark.get(),
        initial.width,
        initial.height,
    )));
    mount
        .set_styles(&applied_style.borrow(), false)
        .map_err(|e| format!("styles: {e}; {:?}", oneui::last_native_error()))?;
    let appearance_mount = mount.clone();
    let appearance_dispatcher = dispatcher.clone();
    let _appearance = window.observe_state(move |state| {
        if state.width <= 0.0 || state.height <= 0.0 || state.minimized == Some(true) {
            return;
        }
        let next = if forced_dark {
            true
        } else if state.active == Some(true) {
            prefers_dark()
        } else {
            dark.get()
        };
        let css = viewport_styles(next, state.width, state.height);
        if *applied_style.borrow() == css {
            return;
        }
        let dark = dark.clone();
        let mount = appearance_mount.clone();
        let applied_style = applied_style.clone();
        let _ = appearance_dispatcher.dispatch_local(move || match mount.set_styles(&css, false) {
            Ok(()) => {
                dark.set(next);
                *applied_style.borrow_mut() = css;
            }
            Err(e) => eprintln!("appearance: {e}"),
        });
    });
    let sandbox = args
        .iter()
        .position(|s| s == "--sandbox")
        .and_then(|i| args.get(i + 1))
        .cloned();
    let vm = Rc::new(RefCell::new(desk::Desk::new(dispatcher.clone(), sandbox)));
    if args.iter().any(|arg| arg == "--dev-tools") {
        vm.borrow_mut().enable_dev_tools();
    }
    if let Some(root) = args
        .iter()
        .position(|s| s == "--lab")
        .and_then(|i| args.get(i + 1))
    {
        vm.borrow_mut().set_initial_lab(root.clone());
    }
    if let Some(source) = args
        .iter()
        .position(|s| s == "--scan-candidate")
        .and_then(|i| args.get(i + 1))
    {
        vm.borrow_mut().set_focus_source(source.clone());
    }
    let view = Rc::new(
        View::instantiate(&mount, page::spec(), vm.clone())
            .map_err(|e| format!("view: {e}; {:?}", oneui::last_native_error()))?,
    );
    let sponsor_qr_slot: Rc<RefCell<Option<(Panel, ImageView)>>> = Rc::new(RefCell::new(None));
    let weak = Rc::downgrade(&vm);
    let close = dispatcher.clone();
    let (signal, subscription) = dispatcher
        .latest_signal(move |message| {
            if let Some(vm) = weak.upgrade() {
                if let Err(e) = vm.borrow_mut().apply(message) {
                    eprintln!("UI: {e}");
                    let _ = close.close();
                }
            }
        })
        .map_err(|e| format!("signal: {e:?}"))?;
    vm.borrow_mut()
        .set_sender(std::sync::Arc::new(move |message| {
            let _ = signal.send(message);
        }));
    let weak = Rc::downgrade(&vm);
    let post = dispatcher.clone();
    vm.borrow_mut().selection = Some(Rc::new(move |id| {
        let weak = weak.clone();
        let _ = post.dispatch_local(move || {
            if let Some(vm) = weak.upgrade() {
                let _ = vm.borrow_mut().select(&id);
            }
        });
    }));
    let qr_view = Rc::downgrade(&view);
    let qr_slot = sponsor_qr_slot.clone();
    let qr_post = dispatcher.clone();
    vm.borrow_mut().on_about_shown = Some(Rc::new(move || {
        let qr_view = qr_view.clone();
        let qr_slot = qr_slot.clone();
        let _ = qr_post.dispatch_local(move || {
            let Some(view) = qr_view.upgrade() else {
                return;
            };
            match mount_sponsor_qr(&view) {
                Ok(mounted) => *qr_slot.borrow_mut() = Some(mounted),
                Err(e) => eprintln!("sponsor_qr: {e}"),
            }
        });
    }));
    let weak = Rc::downgrade(&vm);
    let close = dispatcher.clone();
    window.set_on_close_requested(move |_| {
        let allowed = weak
            .upgrade()
            .is_none_or(|vm| vm.borrow_mut().request_close());
        if allowed {
            let _ = close.close();
        }
    });
    if let Some(i) = args.iter().position(|s| s == "--client-size") {
        let width: f32 = args.get(i + 1).ok_or("missing width")?.parse()?;
        let height: f32 = args.get(i + 2).ok_or("missing height")?.parse()?;
        if !width.is_finite() || !height.is_finite() || width < 640.0 || height < 600.0 {
            return Err("minimum client is 640×600".into());
        }
        window.set_client_size(width, height);
    }
    window.show();
    apply_embedded_window_icon();
    let startup = Rc::downgrade(&vm);
    dispatcher
        .dispatch_local(move || {
            if let Some(vm) = startup.upgrade() {
                let _ = vm.borrow_mut().refresh_targets();
            }
        })
        .map_err(|e| format!("startup: {e:?}"))?;
    let exit = window.run();
    let worker = vm.borrow_mut().shutdown();
    if let Some(worker) = worker {
        worker.join().map_err(|_| "worker panic")?;
    }
    drop(subscription);
    *sponsor_qr_slot.borrow_mut() = None;
    drop(view);
    if exit != 0 {
        return Err(format!("window exit: {exit}").into());
    }
    Ok(())
}
fn mount_sponsor_qr(view: &View) -> Result<(Panel, ImageView), String> {
    let panel = view
        .mount_point("sponsor_qr")
        .map_err(|e| format!("mount_point: {e}"))?;
    panel.set_background(Color::rgba(0, 0, 0, 0));
    panel.set_border(Color::rgba(0, 0, 0, 0), 0.0);
    let image = ImageView::new().map_err(|e| format!("image_view: {e:?}"))?;
    let mut rgba = Vec::with_capacity((SPONSOR_QR_SIZE * SPONSOR_QR_SIZE * 4) as usize);
    for &[r, g, b] in SPONSOR_QR_RGB.as_chunks::<3>().0 {
        rgba.extend_from_slice(&[r, g, b, 255]);
    }
    image
        .set_rgba(&rgba, SPONSOR_QR_SIZE, SPONSOR_QR_SIZE)
        .map_err(|e| format!("set_rgba: {e:?}"))?;
    image.set_content_mode(ImageContentMode::Contain);
    image.set_content_alignment(ImageContentAlignment::Center, ImageContentAlignment::Center);
    image.set_corner_radius(12.0);
    panel.set_content(image.as_widget());
    Ok((panel, image))
}

// preview.7 lays out a declarative root at its natural height. Supply the
// actual logical client height and compact metrics; never scale physical pixels.
fn viewport_styles(dark: bool, width: f32, height: f32) -> String {
    let mut css = styles(dark);
    let (sidebar, padding, heading, empty_padding, empty_gap) = if width <= 780.0 {
        (144, 20, 22, 16, 10)
    } else {
        (180, 28, 26, 24, 16)
    };
    css.push_str(&format!("\n:root {{ --window-height: {height}px; --sidebar-width: {sidebar}px; --workspace-padding: {padding}px; --heading-size: {heading}px; --empty-padding: {empty_padding}px; --empty-gap: {empty_gap}px; }}"));
    css
}

fn styles(dark: bool) -> String {
    let css = include_str!("../../ui/desk.css");
    if !dark {
        return css.into();
    }
    css.replace("--canvas: #f5f5f7", "--canvas: #1b1d23")
        .replace("--sidebar: #eceef2", "--sidebar: #14161b")
        .replace("--surface: #ffffff", "--surface: #24272f")
        .replace("--ink: #1d1d1f", "--ink: #f0f2f6")
        .replace("--muted: #60646c", "--muted: #a6adba")
        .replace("--accent: #0066cc", "--accent: #286bc2")
        .replace("--accent-text: #0057b8", "--accent-text: #9ac7ff")
        .replace("--selected: #dceaff", "--selected: #243b5a")
        .replace("--edge: #d8dce3", "--edge: #4b5464")
        .replace("--control-edge: #8a9099", "--control-edge: #7d899c")
        .replace("--hover: #e7edf5", "--hover: #303744")
}

fn prefers_dark() -> bool {
    use std::ffi::c_void;
    #[link(name = "advapi32")]
    extern "system" {
        fn RegGetValueW(
            key: *mut c_void,
            subkey: *const u16,
            value: *const u16,
            flags: u32,
            kind: *mut u32,
            data: *mut c_void,
            size: *mut u32,
        ) -> i32;
    }
    let key: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let name: Vec<u16> = "AppsUseLightTheme".encode_utf16().chain(Some(0)).collect();
    let mut value = 1u32;
    let mut size = 4u32;
    // Read-only DWORD query from the current user's appearance preference.
    let result = unsafe {
        RegGetValueW(
            (-2147483647isize) as *mut c_void,
            key.as_ptr(),
            name.as_ptr(),
            0x10,
            std::ptr::null_mut(),
            (&mut value as *mut u32).cast(),
            &mut size,
        )
    };
    result == 0 && value == 0
}

fn apply_embedded_window_icon() {
    use std::ffi::c_void;
    type Handle = *mut c_void;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetModuleHandleW(name: *const u16) -> Handle;
        fn GetCurrentProcessId() -> u32;
    }
    #[link(name = "user32")]
    extern "system" {
        fn LoadImageW(
            instance: Handle,
            name: usize,
            kind: u32,
            cx: i32,
            cy: i32,
            flags: u32,
        ) -> Handle;
        fn GetSystemMetrics(index: i32) -> i32;
        fn EnumWindows(
            callback: unsafe extern "system" fn(Handle, isize) -> i32,
            lparam: isize,
        ) -> i32;
        fn GetWindowThreadProcessId(hwnd: Handle, pid: *mut u32) -> u32;
        fn SendMessageW(hwnd: Handle, msg: u32, wparam: usize, lparam: isize) -> isize;
    }
    struct Icons {
        pid: u32,
        small: Handle,
        big: Handle,
    }
    unsafe extern "system" fn set_icon(hwnd: Handle, lparam: isize) -> i32 {
        let icons = &*(lparam as *const Icons);
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == icons.pid {
            if !icons.small.is_null() {
                SendMessageW(hwnd, 0x0080, 0, icons.small as isize);
            }
            if !icons.big.is_null() {
                SendMessageW(hwnd, 0x0080, 1, icons.big as isize);
            }
        }
        1
    }
    unsafe {
        let module = GetModuleHandleW(std::ptr::null());
        let small = LoadImageW(
            module,
            1,
            1,
            GetSystemMetrics(49),
            GetSystemMetrics(50),
            0x0000_8000,
        );
        let big = LoadImageW(
            module,
            1,
            1,
            GetSystemMetrics(11),
            GetSystemMetrics(12),
            0x0000_8000,
        );
        if !small.is_null() || !big.is_null() {
            let icons = Icons {
                pid: GetCurrentProcessId(),
                small,
                big,
            };
            EnumWindows(set_icon, (&icons as *const Icons) as isize);
        }
    }
}
