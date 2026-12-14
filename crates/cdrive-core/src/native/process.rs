//! Detect and optionally terminate user processes associated with selected migration directories.
use super::{text, GetCurrentProcessId, Handle, OwnedHandle, WaitForSingleObject};
use crate::path;
use std::collections::{BTreeMap, HashSet};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunningProcess {
    pub pid: u32,
    pub name: String,
    pub exe_path: Option<String>,
    pub created_at: Option<u64>,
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
    fn GetProcessTimes(
        process: Handle,
        created: *mut u64,
        exited: *mut u64,
        kernel: *mut u64,
        user: *mut u64,
    ) -> i32;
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

fn query_process_identity(pid: u32) -> Option<(u64, String)> {
    let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if raw.is_null() {
        return None;
    }
    let handle = OwnedHandle(raw);
    identity_from_handle(handle.0).ok()
}
fn identity_from_handle(handle: Handle) -> crate::Result<(u64, String)> {
    let mut created = 0u64;
    let mut exited = 0u64;
    let mut kernel = 0u64;
    let mut user = 0u64;
    if unsafe { GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) } == 0 {
        return Err("无法核对进程创建时间，拒绝终止".into());
    }
    let mut buffer = vec![0u16; 32768];
    let mut len = buffer.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(handle, 0, buffer.as_mut_ptr(), &mut len) };
    if ok == 0 || len == 0 {
        return Err("无法核对进程映像，拒绝终止".into());
    }
    Ok((created, text(&buffer[..len as usize])))
}
fn validate_identity(
    expected: &RunningProcess,
    actual: &(u64, String),
    current_pid: u32,
) -> crate::Result<()> {
    let name = std::path::Path::new(&actual.1)
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("进程映像名称无效")?;
    if is_protected_process(expected.pid, current_pid, &stem_lower(name)) {
        return Err("受保护的系统或当前进程，拒绝终止".into());
    }
    if expected.created_at != Some(actual.0)
        || !name.eq_ignore_ascii_case(&expected.name)
        || expected
            .exe_path
            .as_deref()
            .map(path::key)
            .transpose()?
            .as_ref()
            != Some(&path::key(&actual.1)?)
    {
        return Err("进程身份已改变或无法核对，请重新检查，未终止进程".into());
    }
    Ok(())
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
            let identity = query_process_identity(pid);
            let created_at = identity.as_ref().map(|i| i.0);
            let exe_path = identity.map(|i| i.1);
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
                        created_at,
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

/// Revalidate the displayed identities on the same handles used for termination.
/// Returns (terminated_pids, failed_pid_and_reason).
pub fn terminate_processes(processes: &[RunningProcess]) -> (Vec<u32>, Vec<(u32, String)>) {
    let current_pid = unsafe { GetCurrentProcessId() };
    let mut terminated = Vec::new();
    let mut failed = Vec::new();
    let mut seen = HashSet::new();

    for expected in processes {
        let pid = expected.pid;
        if !seen.insert(pid) {
            continue;
        }
        if pid <= 4 || pid == current_pid {
            failed.push((pid, "受保护的系统或当前进程，拒绝终止".into()));
            continue;
        }
        let raw = unsafe {
            OpenProcess(
                PROCESS_TERMINATE | SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                0,
                pid,
            )
        };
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
        if let Err(error) = identity_from_handle(handle.0)
            .and_then(|actual| validate_identity(expected, &actual, current_pid))
        {
            failed.push((pid, error));
            continue;
        }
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
    #[ignore = "subprocess helper"]
    fn identity_child_probe() {
        if std::env::var_os("CDRIVE_IDENTITY_CHILD").is_some() {
            loop {
                std::thread::sleep(std::time::Duration::from_secs(10));
            }
        }
    }

    #[test]
    fn changed_or_unknown_identity_never_terminates_test_child() {
        use std::{
            os::windows::process::CommandExt,
            process::{Command, Stdio},
        };
        struct ChildGuard(std::process::Child);
        impl Drop for ChildGuard {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let mut child = ChildGuard(
            Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "native::process::tests::identity_child_probe",
                    "--ignored",
                ])
                .env("CDRIVE_IDENTITY_CHILD", "1")
                .creation_flags(0x08000000)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let (created, image) = query_process_identity(child.0.id()).unwrap();
        let expected = RunningProcess {
            pid: child.0.id(),
            name: std::path::Path::new(&image)
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into(),
            exe_path: Some(image),
            created_at: Some(created),
            reason: "isolated test child".into(),
        };
        let mut stale = expected.clone();
        stale.created_at = Some(created.wrapping_add(1));
        let mut replaced = expected.clone();
        replaced.exe_path = Some("C:\\unrelated.exe".into());
        let mut unknown = expected.clone();
        unknown.created_at = None;
        for snapshot in [stale, replaced, unknown] {
            let (ok, failed) = terminate_processes(&[snapshot]);
            assert!(ok.is_empty());
            assert_eq!(failed.len(), 1);
            assert!(child.0.try_wait().unwrap().is_none());
        }
        let protected = (created, "C:\\Windows\\explorer.exe".into());
        assert!(
            validate_identity(&expected, &protected, unsafe { GetCurrentProcessId() }).is_err()
        );
        let (ok, failed) = terminate_processes(&[expected]);
        assert!(failed.is_empty(), "{failed:?}");
        assert_eq!(ok, vec![child.0.id()]);
        assert!(child.0.try_wait().unwrap().is_some());
    }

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
        let protected = [0, 4, me].map(|pid| RunningProcess {
            pid,
            name: "system".into(),
            exe_path: None,
            created_at: None,
            reason: String::new(),
        });
        let (ok, failed) = terminate_processes(&protected);
        assert!(ok.is_empty());
        assert_eq!(failed.len(), 3);
    }
}
