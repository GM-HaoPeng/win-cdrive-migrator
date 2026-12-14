//! Detect and optionally terminate user processes associated with selected migration directories.
use super::{text, GetCurrentProcessId, Handle, OwnedHandle, WaitForSingleObject};
use crate::path;
use std::collections::{BTreeMap, HashSet};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunningProcess {
    pub pid: u32,
    pub name: String,
    pub exe_path: Option<String>,
    pub reason: String,
}

#[repr(C)]
struct ProcessEntry32W {
    size: u32,
    usage: u32,
    process_id: u32,
    default_heap_id: usize,
    module_id: u32,
    threads: u32,
    parent_process_id: u32,
    pri_class_base: i32,
    flags: u32,
    exe_file: [u16; 260],
}

#[link(name = "kernel32")]
extern "system" {
    fn CreateToolhelp32Snapshot(flags: u32, process_id: u32) -> Handle;
    fn Process32FirstW(snapshot: Handle, entry: *mut ProcessEntry32W) -> i32;
    fn Process32NextW(snapshot: Handle, entry: *mut ProcessEntry32W) -> i32;
    fn OpenProcess(access: u32, inherit: i32, process_id: u32) -> Handle;
    fn QueryFullProcessImageNameW(
        process: Handle,
        flags: u32,
        exe_name: *mut u16,
        size: *mut u32,
    ) -> i32;
    fn TerminateProcess(process: Handle, exit_code: u32) -> i32;
}

const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
const PROCESS_TERMINATE: u32 = 0x0001;
const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
const SYNCHRONIZE: u32 = 0x0010_0000;

/// Never terminate critical Windows system processes.
const PROTECTED_PROCESSES: &[&str] = &[
    "system",
    "registry",
    "smss",
    "csrss",
    "wininit",
    "services",
    "lsass",
    "winlogon",
    "dwm",
    "explorer",
    "svchost",
    "fontdrvhost",
    "sihost",
    "taskhostw",
    "ctfmon",
    "conhost",
];

fn known_processes_for_folder(folder_name: &str) -> &'static [&'static str] {
    match folder_name.to_ascii_lowercase().as_str() {
        "jetbrains" => &[
            "jetbrains-toolbox",
            "idea64",
            "pycharm64",
            "rustrover64",
            "webstorm64",
            "datagrip64",
            "goland64",
            "clion64",
            "rider64",
            "phpstorm64",
            "rubymine64",
            "fsnotifier",
            "jcef_helper",
        ],
        ".rustup" | ".cargo" => &["rust-analyzer", "rustc", "cargo", "rustup", "clippy-driver"],
        "tencent" | "wechat" | "weixin" => &["wechat", "weixin", "wxwork", "qq", "wechatappex"],
        "qqex" | "qq" => &["qq"],
        "google" | "chrome" => &["chrome"],
        "bravesoftware" => &["brave"],
        "discord" => &["discord"],
        "slack" => &["slack"],
        "spotify" => &["spotify"],
        "apifox" => &["apifox"],
        "postman" => &["postman"],
        "notion" => &["notion"],
        "figma" => &["figma", "figma_agent"],
        "dingtalk" => &["dingtalk"],
        "feishu" | "lark" => &["feishu", "lark"],
        "ima.copilot" => &["ima.copilot", "ima"],
        "steam" => &["steam", "steamwebhelper"],
        "epic" | "epicgameslauncher" => &["epicgameslauncher"],
        "baidunetdisk" => &["baidunetdisk"],
        _ => &[],
    }
}

fn stem_lower(exe_name: &str) -> String {
    let lower = exe_name.to_ascii_lowercase();
    lower.strip_suffix(".exe").unwrap_or(&lower).to_owned()
}

fn is_protected_process(pid: u32, current_pid: u32, name_stem: &str) -> bool {
    pid <= 4 || pid == current_pid || PROTECTED_PROCESSES.contains(&name_stem)
}

fn query_process_image(pid: u32) -> Option<String> {
    let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if raw.is_null() {
        return None;
    }
    let handle = OwnedHandle(raw);
    let mut buffer = vec![0u16; 32768];
    let mut len = buffer.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(handle.0, 0, buffer.as_mut_ptr(), &mut len) };
    if ok == 0 || len == 0 {
        return None;
    }
    Some(text(&buffer[..len as usize]))
}

/// Detect running user processes that match either the known process map for
/// selected folder names or whose executable resides inside one of the paths.
pub fn detect_for_targets(targets: &[(String, String)]) -> Vec<RunningProcess> {
    if targets.is_empty() {
        return Vec::new();
    }
    let current_pid = unsafe { GetCurrentProcessId() };
    let mut expected_names: HashSet<String> = HashSet::new();
    let mut path_prefixes: Vec<(String, String)> = Vec::new();
    for (folder, full_path) in targets {
        for proc_name in known_processes_for_folder(folder) {
            expected_names.insert((*proc_name).to_owned());
        }
        if let Ok(normalized) = path::normalize(full_path) {
            path_prefixes.push((folder.clone(), normalized));
        }
    }

    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap.is_null() || snap == (-1isize) as Handle {
        return Vec::new();
    }
    let snapshot = OwnedHandle(snap);

    let mut entry = ProcessEntry32W {
        size: std::mem::size_of::<ProcessEntry32W>() as u32,
        usage: 0,
        process_id: 0,
        default_heap_id: 0,
        module_id: 0,
        threads: 0,
        parent_process_id: 0,
        pri_class_base: 0,
        flags: 0,
        exe_file: [0; 260],
    };

    let mut found: BTreeMap<u32, RunningProcess> = BTreeMap::new();
    let mut has_entry = unsafe { Process32FirstW(snapshot.0, &mut entry) } != 0;
    while has_entry {
        let pid = entry.process_id;
        let name = text(&entry.exe_file);
        let stem = stem_lower(&name);
        if !is_protected_process(pid, current_pid, &stem) {
            let exe_path = query_process_image(pid);
            let mut reason = None;
            if let Some(exe) = &exe_path {
                for (folder, prefix) in &path_prefixes {
                    if path::contains(prefix, exe).unwrap_or(false) {
                        reason = Some(format!("程序位于 {folder} 目录内"));
                        break;
                    }
                }
            }
            if reason.is_none() && expected_names.contains(&stem) {
                reason = Some("常见关联软件进程".into());
            }
            if let Some(reason) = reason {
                found.insert(
                    pid,
                    RunningProcess {
                        pid,
                        name,
                        exe_path,
                        reason,
                    },
                );
            }
        }
        entry.size = std::mem::size_of::<ProcessEntry32W>() as u32;
        has_entry = unsafe { Process32NextW(snapshot.0, &mut entry) } != 0;
    }
    found.into_values().collect()
}

/// Terminate the explicitly requested PIDs and wait briefly for exit.
/// Returns (terminated_pids, failed_pid_and_reason).
pub fn terminate_processes(pids: &[u32]) -> (Vec<u32>, Vec<(u32, String)>) {
    let current_pid = unsafe { GetCurrentProcessId() };
    let mut terminated = Vec::new();
    let mut failed = Vec::new();
    let mut seen = HashSet::new();

    for &pid in pids {
        if !seen.insert(pid) {
            continue;
        }
        if pid <= 4 || pid == current_pid {
            failed.push((pid, "受保护的系统或当前进程，拒绝终止".into()));
            continue;
        }
        let raw = unsafe { OpenProcess(PROCESS_TERMINATE | SYNCHRONIZE, 0, pid) };
        if raw.is_null() {
            let err = std::io::Error::last_os_error();
            // Process already exited before we opened it.
            if err.raw_os_error() == Some(87) {
                terminated.push(pid);
            } else {
                failed.push((pid, format!("无法打开进程：{err}")));
            }
            continue;
        }
        let handle = OwnedHandle(raw);
        if unsafe { TerminateProcess(handle.0, 1) } == 0 {
            let err = std::io::Error::last_os_error();
            // Check if it already exited.
            if unsafe { WaitForSingleObject(handle.0, 0) } == 0 {
                terminated.push(pid);
            } else {
                failed.push((pid, format!("结束进程失败：{err}")));
            }
            continue;
        }
        let wait = unsafe { WaitForSingleObject(handle.0, 2000) };
        if wait == 0 {
            terminated.push(pid);
        } else {
            failed.push((pid, "已发送终止信号但 2 秒内未完全退出".into()));
        }
    }
    (terminated, failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_entry_layout_and_safety_guards() {
        #[cfg(target_pointer_width = "64")]
        assert_eq!(std::mem::size_of::<ProcessEntry32W>(), 568);
        let me = unsafe { GetCurrentProcessId() };
        assert!(is_protected_process(0, me, "system"));
        assert!(is_protected_process(4, me, "system"));
        assert!(is_protected_process(me, me, "win-cdrive-migrator"));
        assert!(is_protected_process(9999, me, "explorer"));
        assert!(!is_protected_process(9999, me, "rust-analyzer"));
        assert!(known_processes_for_folder(".rustup").contains(&"rust-analyzer"));
        assert!(known_processes_for_folder("JetBrains").contains(&"idea64"));
        let (ok, failed) = terminate_processes(&[0, 4, me]);
        assert!(ok.is_empty());
        assert_eq!(failed.len(), 3);
    }
}
