//! Small audited Win32 boundary. Handles and allocated strings have single owners.
pub mod media;
pub mod process;
use crate::{path, Result};
use std::{
    ffi::c_void,
    fs::OpenOptions,
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle},
    path::Path,
};

type Handle = *mut c_void;
#[repr(C)]
#[derive(Default)]
struct SystemTimeUtc {
    year: u16,
    month: u16,
    day_of_week: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
    millis: u16,
}
#[link(name = "kernel32")]
extern "system" {
    fn GetSystemTime(value: *mut SystemTimeUtc);
}
#[repr(C)]
struct SecurityAttributes {
    length: u32,
    descriptor: Handle,
    inherit: i32,
}
#[link(name = "kernel32")]
extern "system" {
    fn CreateDirectoryW(value: *const u16, attributes: *const SecurityAttributes) -> i32;
    fn CreateFileW(
        value: *const u16,
        access: u32,
        share: u32,
        attributes: *const SecurityAttributes,
        disposition: u32,
        flags: u32,
        template: Handle,
    ) -> Handle;
}
/// Assign the source ACL at object creation, before any payload is copied.
/// Protect it from merging target-parent ACEs; never grant additional rights.
pub fn create_secured(value: &Path, security: &str, directory: bool) -> Result<()> {
    path::check_ancestors(
        &value.parent().ok_or("缺少父目录")?.to_string_lossy(),
        false,
    )?;
    let mut descriptor = std::ptr::null_mut();
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide(security).as_ptr(),
            1,
            &mut descriptor,
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(os_error("权限基线无法解析"));
    }
    struct Descriptor(Handle);
    impl Drop for Descriptor {
        fn drop(&mut self) {
            unsafe {
                LocalFree(self.0);
            }
        }
    }
    let descriptor = Descriptor(descriptor);
    if unsafe { SetSecurityDescriptorControl(descriptor.0, 0x1000, 0x1000) } == 0 {
        return Err(os_error("权限保护标志失败"));
    }
    let attributes = SecurityAttributes {
        length: std::mem::size_of::<SecurityAttributes>() as u32,
        descriptor: descriptor.0,
        inherit: 0,
    };
    let value = wide(path::extended(value));
    if directory {
        if unsafe { CreateDirectoryW(value.as_ptr(), &attributes) } == 0 {
            return Err(os_error("无法按原权限创建新目录"));
        }
    } else {
        let handle = unsafe {
            CreateFileW(
                value.as_ptr(),
                0,
                7,
                &attributes,
                1,
                0x80,
                std::ptr::null_mut(),
            )
        };
        if handle as isize == -1 {
            return Err(os_error("无法按原权限创建新文件"));
        }
        drop(OwnedHandle(handle));
    }
    Ok(())
}
pub fn utc_now() -> String {
    let mut value = SystemTimeUtc::default();
    unsafe {
        GetSystemTime(&mut value);
    }
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        value.year, value.month, value.day, value.hour, value.minute, value.second
    )
}
#[link(name = "advapi32")]
extern "system" {
    fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
        value: *const u16,
        revision: u32,
        output: *mut Handle,
        size: *mut u32,
    ) -> i32;
    fn SetSecurityDescriptorControl(descriptor: Handle, mask: u16, value: u16) -> i32;
    fn GetFileSecurityW(
        path: *const u16,
        information: u32,
        descriptor: Handle,
        length: u32,
        needed: *mut u32,
    ) -> i32;
    fn ConvertSecurityDescriptorToStringSecurityDescriptorW(
        descriptor: Handle,
        revision: u32,
        information: u32,
        output: *mut *mut u16,
        length: *mut u32,
    ) -> i32;
}
/// Owner/group/DACL comparison; SACL is outside the supported contract.
pub fn file_security(value: &Path) -> Result<String> {
    let value = wide(path::extended(value));
    let mut needed = 0;
    unsafe {
        GetFileSecurityW(value.as_ptr(), 7, std::ptr::null_mut(), 0, &mut needed);
    }
    if needed == 0 || needed > 1024 * 1024 {
        return Err(os_error("权限描述符大小无效"));
    }
    let mut buffer = vec![0u32; (needed as usize).div_ceil(4)];
    if unsafe {
        GetFileSecurityW(
            value.as_ptr(),
            7,
            buffer.as_mut_ptr().cast(),
            (buffer.len() * 4) as u32,
            &mut needed,
        )
    } == 0
    {
        return Err(os_error("无法读取文件权限"));
    }
    let mut output = std::ptr::null_mut();
    let mut length = 0;
    if unsafe {
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            buffer.as_mut_ptr().cast(),
            1,
            7,
            &mut output,
            &mut length,
        )
    } == 0
    {
        return Err(os_error("无法比较文件权限"));
    }
    let result = unsafe { text(std::slice::from_raw_parts(output, length as usize)) };
    unsafe {
        LocalFree(output.cast());
    }
    Ok(result)
}
#[repr(C)]
struct Guid {
    a: u32,
    b: u16,
    c: u16,
    d: [u8; 8],
}
#[repr(C)]
#[derive(Default)]
struct FileInfo {
    attributes: u32,
    times: [u32; 6],
    serial: u32,
    size_high: u32,
    size_low: u32,
    links: u32,
    index_high: u32,
    index_low: u32,
}
#[repr(C)]
struct SidAndAttributes {
    sid: Handle,
    attributes: u32,
}

#[link(name = "kernel32")]
extern "system" {
    fn GetVolumePathNameW(path: *const u16, output: *mut u16, len: u32) -> i32;
    fn GetVolumeNameForVolumeMountPointW(root: *const u16, output: *mut u16, len: u32) -> i32;
    fn GetVolumeInformationW(
        root: *const u16,
        label: *mut u16,
        len: u32,
        serial: *mut u32,
        component: *mut u32,
        flags: *mut u32,
        fs: *mut u16,
        fs_len: u32,
    ) -> i32;
    fn GetDiskFreeSpaceExW(
        root: *const u16,
        available: *mut u64,
        total: *mut u64,
        free: *mut u64,
    ) -> i32;
    fn GetDriveTypeW(root: *const u16) -> u32;
    fn GetLogicalDrives() -> u32;
    fn GetFileInformationByHandle(handle: Handle, info: *mut FileInfo) -> i32;
    fn GetCurrentProcess() -> Handle;
    fn GetCurrentProcessId() -> u32;
    fn ProcessIdToSessionId(pid: u32, session: *mut u32) -> i32;
    fn CloseHandle(handle: Handle) -> i32;
    fn LocalFree(pointer: Handle) -> Handle;
    fn CreateMutexW(attributes: Handle, owner: i32, name: *const u16) -> Handle;
    fn WaitForSingleObject(handle: Handle, timeout: u32) -> u32;
    fn ReleaseMutex(handle: Handle) -> i32;
    fn ReplaceFileW(
        replaced: *const u16,
        replacement: *const u16,
        backup: *const u16,
        flags: u32,
        exclude: Handle,
        reserved: Handle,
    ) -> i32;
    fn MoveFileExW(from: *const u16, to: *const u16, flags: u32) -> i32;
}
#[link(name = "advapi32")]
extern "system" {
    fn OpenProcessToken(process: Handle, access: u32, token: *mut Handle) -> i32;
    fn GetTokenInformation(
        token: Handle,
        class: u32,
        output: Handle,
        size: u32,
        needed: *mut u32,
    ) -> i32;
    fn ConvertSidToStringSidW(sid: Handle, output: *mut *mut u16) -> i32;
    fn LookupAccountSidW(
        system: *const u16,
        sid: Handle,
        name: *mut u16,
        name_len: *mut u32,
        domain: *mut u16,
        domain_len: *mut u32,
        usage: *mut u32,
    ) -> i32;
}
#[link(name = "shell32")]
extern "system" {
    fn SHGetKnownFolderPath(
        id: *const Guid,
        flags: u32,
        token: Handle,
        output: *mut *mut u16,
    ) -> i32;
}
#[link(name = "ole32")]
extern "system" {
    fn CoTaskMemFree(pointer: Handle);
}
#[link(name = "wtsapi32")]
extern "system" {
    fn WTSQuerySessionInformationW(
        server: Handle,
        session: u32,
        class: u32,
        output: *mut *mut u16,
        bytes: *mut u32,
    ) -> i32;
    fn WTSFreeMemory(pointer: Handle);
}

fn wide(value: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    value.as_ref().encode_wide().chain(Some(0)).collect()
}
fn text(buffer: &[u16]) -> String {
    String::from_utf16_lossy(&buffer[..buffer.iter().position(|c| *c == 0).unwrap_or(buffer.len())])
}
fn os_error(label: &str) -> String {
    format!("{label}：{}", std::io::Error::last_os_error())
}
struct OwnedHandle(Handle);
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DirectoryIdentity {
    pub volume_serial: u32,
    pub file_id: u64,
}
pub fn directory_identity(value: &str) -> Result<DirectoryIdentity> {
    path::check_ancestors(value, false)?;
    let file = OpenOptions::new()
        .access_mode(0)
        .share_mode(7)
        .custom_flags(0x02200000)
        .open(path::extended(Path::new(value)))
        .map_err(|e| format!("目录身份不可读：{e}"))?;
    let mut info = FileInfo::default();
    // The open File owns a valid handle; info is correctly sized writable storage.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(os_error("读取目录身份失败"));
    }
    if info.attributes & 0x400 != 0 || info.attributes & 0x10 == 0 {
        return Err("目录类型发生变化".into());
    }
    Ok(DirectoryIdentity {
        volume_serial: info.serial,
        file_id: ((info.index_high as u64) << 32) | info.index_low as u64,
    })
}

/// Pin ordinary ancestor names against rename while operating below them.
pub struct DirectoryPins(Vec<std::fs::File>);
pub fn pin_directories(value: &Path) -> Result<DirectoryPins> {
    path::check_ancestors(&value.to_string_lossy(), false)?;
    let mut pins = DirectoryPins(Vec::new());
    for ancestor in value.ancestors().collect::<Vec<_>>().into_iter().rev() {
        let file = OpenOptions::new()
            .access_mode(0)
            .share_mode(3)
            .custom_flags(0x02200000)
            .open(path::extended(ancestor))
            .map_err(|e| format!("无法固定目录 {}：{e}", ancestor.display()))?;
        let mut info = FileInfo::default();
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0
            || info.attributes & 0x400 != 0
            || info.attributes & 0x10 == 0
        {
            return Err("固定路径包含异常目录".into());
        }
        pins.0.push(file);
    }
    Ok(pins)
}

pub fn rename_unique(from: &Path, to: &Path) -> Result<()> {
    if unsafe {
        MoveFileExW(
            wide(path::extended(from)).as_ptr(),
            wide(path::extended(to)).as_ptr(),
            0,
        )
    } == 0
    {
        let err = std::io::Error::last_os_error();
        if matches!(err.raw_os_error(), Some(5 | 32)) {
            return Err(format!(
                "目录改名隔离失败（可能正被软件占用或权限不足，请先关闭相关软件后重试）：{err}"
            ));
        }
        return Err(format!("原子隔离改名失败，未覆盖任何目录：{err}"));
    }
    Ok(())
}
pub fn pin_entry(value: &Path, expected: &DirectoryIdentity) -> Result<std::fs::File> {
    let file = OpenOptions::new()
        .access_mode(0)
        .share_mode(1)
        .custom_flags(0x02200000)
        .open(path::extended(value))
        .map_err(|e| format!("无法固定源联接：{e}"))?;
    let mut info = FileInfo::default();
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(os_error("固定对象身份不可读"));
    }
    let id = DirectoryIdentity {
        volume_serial: info.serial,
        file_id: ((info.index_high as u64) << 32) | info.index_low as u64,
    };
    if &id != expected {
        return Err("固定对象身份改变".into());
    }
    Ok(file)
}

/// Delete by pinned, no-follow handles. Reparse entries are removed as shells;
/// an ordinary directory cannot be renamed or turned into a reparse point while
/// we enumerate it (share-read only). Cancellation retains the remaining tree.
pub fn delete_tree_no_follow(
    root: &Path,
    expected: &DirectoryIdentity,
    cancel: &std::sync::atomic::AtomicBool,
    progress: &dyn Fn(u64),
) -> Result<u64> {
    let _pins = pin_directories(root.parent().ok_or("清理目录缺少父目录")?)?;
    let mut count = 0;
    delete_entry(root, Some(expected), cancel, progress, &mut count, 0)?;
    Ok(count)
}
/// Delete one unchanged, ordinary cache file through its pinned no-follow handle.
/// Never clear readonly flags, traverse directories, or change shared hardlink data.
pub(crate) fn delete_cache_file(
    value: &Path,
    expected: &DirectoryIdentity,
    bytes: u64,
    modified: u64,
) -> Result<()> {
    use std::os::windows::fs::MetadataExt;
    let _pins = pin_directories(value.parent().ok_or("缓存文件缺少父目录")?)?;
    let file = OpenOptions::new()
        .access_mode(0x10000 | 0x80)
        .share_mode(1)
        .custom_flags(0x02200000)
        .open(path::extended(value))
        .map_err(|e| format!("文件占用或不可删除：{e}"))?;
    let mut info = FileInfo::default();
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(os_error("缓存身份读取失败"));
    }
    let id = DirectoryIdentity {
        volume_serial: info.serial,
        file_id: ((info.index_high as u64) << 32) | info.index_low as u64,
    };
    let metadata = file.metadata().map_err(|e| e.to_string())?;
    if &id != expected
        || info.attributes & (0x400 | 0x10 | 1) != 0
        || info.links != 1
        || metadata.file_size() != bytes
        || metadata.last_write_time() != modified
    {
        return Err("文件已变化、只读、链接或类型异常，跳过".into());
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn SetFileInformationByHandle(
            handle: Handle,
            class: u32,
            info: *const c_void,
            size: u32,
        ) -> i32;
    }
    let delete = 1u8;
    if unsafe {
        SetFileInformationByHandle(file.as_raw_handle(), 4, (&delete as *const u8).cast(), 1)
    } == 0
    {
        return Err(os_error("缓存文件删除失败"));
    }
    Ok(())
}
fn delete_entry(
    value: &Path,
    expected: Option<&DirectoryIdentity>,
    cancel: &std::sync::atomic::AtomicBool,
    progress: &dyn Fn(u64),
    count: &mut u64,
    depth: usize,
) -> Result<()> {
    if cancel.load(std::sync::atomic::Ordering::Acquire) {
        return Err("清理已停止，保留未删除部分，可重新预检后继续".into());
    }
    if depth > 256 {
        return Err("目录层级超过安全上限，剩余内容已保留".into());
    }
    let file = OpenOptions::new()
        .access_mode(0x10000 | 0x80 | 0x100)
        .share_mode(1)
        .custom_flags(0x02200000)
        .open(path::extended(value))
        .map_err(|e| format!("清理对象被占用或无法打开 {}：{e}", value.display()))?;
    let mut info = FileInfo::default();
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(os_error("清理身份读取失败"));
    }
    let identity = DirectoryIdentity {
        volume_serial: info.serial,
        file_id: ((info.index_high as u64) << 32) | info.index_low as u64,
    };
    if expected.is_some_and(|id| id != &identity) {
        return Err("清理对象已被替换，禁止删除".into());
    }
    if expected.is_some() && (info.attributes & 0x400 != 0 || info.attributes & 0x10 == 0) {
        return Err("备份根不是实体目录".into());
    }
    if info.attributes & 0x10 != 0 && info.attributes & 0x400 == 0 {
        for entry in std::fs::read_dir(path::extended(value)).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            delete_entry(
                &value.join(entry.file_name()),
                None,
                cancel,
                progress,
                count,
                depth + 1,
            )?;
        }
    }
    #[repr(C)]
    struct BasicInfo {
        creation: i64,
        access: i64,
        write: i64,
        change: i64,
        attributes: u32,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn SetFileInformationByHandle(
            handle: Handle,
            class: u32,
            info: *const c_void,
            size: u32,
        ) -> i32;
    }
    if info.attributes & 1 != 0 {
        if info.links > 1 {
            return Err("只读文件包含多个硬链接，拒绝修改共享属性；未删除部分已保留".into());
        }
        let attributes = info.attributes & !1;
        let basic = BasicInfo {
            creation: 0,
            access: 0,
            write: 0,
            change: 0,
            attributes: if attributes == 0 { 0x80 } else { attributes },
        };
        if unsafe {
            SetFileInformationByHandle(
                file.as_raw_handle(),
                0,
                (&basic as *const BasicInfo).cast(),
                std::mem::size_of::<BasicInfo>() as u32,
            )
        } == 0
        {
            return Err(os_error("清理只读属性失败"));
        }
    }
    let delete = 1u8;
    if unsafe {
        SetFileInformationByHandle(file.as_raw_handle(), 4, (&delete as *const u8).cast(), 1)
    } == 0
    {
        return Err(os_error("按句柄删除失败，剩余数据保留"));
    }
    drop(file);
    *count += 1;
    progress(*count);
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Volume {
    pub root: String,
    pub guid: String,
    pub serial: u32,
    pub filesystem: String,
    pub fixed: bool,
    pub available: u64,
}
pub fn volume(value: &str) -> Result<Volume> {
    let value = path::normalize(value)?;
    let mut root = vec![0; 32768];
    let mut guid = [0; 128];
    let mut fs = [0; 64];
    let mut serial = 0;
    let mut available = 0;
    // All buffers are owned and NUL terminated. No handles escape these queries.
    unsafe {
        if GetVolumePathNameW(wide(&value).as_ptr(), root.as_mut_ptr(), root.len() as u32) == 0 {
            return Err(os_error("卷路径不可用"));
        }
        if GetVolumeNameForVolumeMountPointW(root.as_ptr(), guid.as_mut_ptr(), guid.len() as u32)
            == 0
        {
            return Err(os_error("卷 ID 不可用"));
        }
        if GetVolumeInformationW(
            root.as_ptr(),
            std::ptr::null_mut(),
            0,
            &mut serial,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            fs.as_mut_ptr(),
            fs.len() as u32,
        ) == 0
        {
            return Err(os_error("文件系统不可读"));
        }
        if GetDiskFreeSpaceExW(
            root.as_ptr(),
            &mut available,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        ) == 0
        {
            return Err(os_error("剩余空间不可读"));
        }
        Ok(Volume {
            root: text(&root),
            guid: text(&guid),
            serial,
            filesystem: text(&fs),
            fixed: GetDriveTypeW(root.as_ptr()) == 3,
            available,
        })
    }
}
pub fn disk_space(value: &str) -> Result<(u64, u64)> {
    let value = path::normalize(value)?;
    let mut root = vec![0; 32768];
    let mut available = 0u64;
    let mut total = 0u64;
    unsafe {
        if GetVolumePathNameW(wide(&value).as_ptr(), root.as_mut_ptr(), root.len() as u32) == 0 {
            return Err(os_error("卷路径不可用"));
        }
        if GetDiskFreeSpaceExW(
            root.as_ptr(),
            &mut available,
            &mut total,
            std::ptr::null_mut(),
        ) == 0
        {
            return Err(os_error("磁盘空间不可读"));
        }
    }
    Ok((total, available))
}
pub fn volumes() -> Vec<Result<Volume>> {
    let mask = unsafe { GetLogicalDrives() };
    if mask == 0 {
        return vec![Err(os_error("无法枚举磁盘"))];
    }
    (0..26)
        .filter(|i| mask & (1 << i) != 0)
        .filter(|i| unsafe {
            GetDriveTypeW(wide(format!("{}:\\", (b'A' + *i) as char)).as_ptr()) == 3
        })
        .map(|i| volume(&format!("{}:\\", (b'A' + i) as char)))
        .collect()
}

#[derive(Clone, Debug)]
pub struct UserContext {
    pub sid: String,
    pub account: String,
    pub profile: String,
    pub local: String,
    pub roaming: String,
    pub session_matches: bool,
}
pub fn user_context() -> Result<UserContext> {
    #[cfg(test)]
    if let Some(user) = TEST_USER.with(|value| value.borrow().clone()) {
        return Ok(user);
    }
    let mut raw = std::ptr::null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), 8, &mut raw) } == 0 {
        return Err(os_error("无法读取当前用户令牌"));
    }
    let token = OwnedHandle(raw);
    let mut needed = 0;
    unsafe {
        GetTokenInformation(token.0, 1, std::ptr::null_mut(), 0, &mut needed);
    }
    let mut data = vec![0usize; (needed as usize).div_ceil(std::mem::size_of::<usize>())];
    if unsafe { GetTokenInformation(token.0, 1, data.as_mut_ptr().cast(), needed, &mut needed) }
        == 0
    {
        return Err(os_error("用户 SID 不可读"));
    }
    // usize storage provides pointer alignment and remains live while SID is borrowed.
    let sid = unsafe { &*(data.as_ptr().cast::<SidAndAttributes>()) }.sid;
    let mut sid_text = std::ptr::null_mut();
    if unsafe { ConvertSidToStringSidW(sid, &mut sid_text) } == 0 {
        return Err(os_error("SID 转换失败"));
    }
    let sid_string = unsafe { nul_string(sid_text) };
    unsafe {
        LocalFree(sid_text.cast());
    }
    let mut name = [0; 512];
    let mut domain = [0; 512];
    let mut name_len = name.len() as u32;
    let mut domain_len = domain.len() as u32;
    let mut usage = 0;
    if unsafe {
        LookupAccountSidW(
            std::ptr::null(),
            sid,
            name.as_mut_ptr(),
            &mut name_len,
            domain.as_mut_ptr(),
            &mut domain_len,
            &mut usage,
        )
    } == 0
    {
        return Err(os_error("账户名称不可读"));
    }
    let account = format!("{}\\{}", text(&domain), text(&name));
    let mut session = 0;
    let session_matches = unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) } != 0
        && session != 0
        && session_text(session, 5).is_some_and(|v| v.eq_ignore_ascii_case(&text(&name)))
        && session_text(session, 7).is_some_and(|v| v.eq_ignore_ascii_case(&text(&domain)));
    let profile = known_folder(
        0x5e6c858f,
        0x0e22,
        0x4760,
        [0x9a, 0xfe, 0xea, 0x33, 0x17, 0xb6, 0x71, 0x73],
        token.0,
    )?;
    let local = known_folder(
        0xf1b32785,
        0x6fba,
        0x4fcf,
        [0x9d, 0x55, 0x7b, 0x8e, 0x7f, 0x15, 0x70, 0x91],
        token.0,
    )?;
    let roaming = known_folder(
        0x3eb685db,
        0x65f9,
        0x4cf6,
        [0xa0, 0x3a, 0xe3, 0xef, 0x65, 0x72, 0x9f, 0x3d],
        token.0,
    )?;
    Ok(UserContext {
        sid: sid_string,
        account,
        profile,
        local,
        roaming,
        session_matches,
    })
}
#[cfg(test)]
thread_local! { static TEST_USER: std::cell::RefCell<Option<UserContext>> = const { std::cell::RefCell::new(None) }; }
#[cfg(test)]
pub(crate) fn serialize_operation_test() -> std::sync::MutexGuard<'static, ()> {
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
    SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
#[cfg(test)]
pub(crate) struct TestUserGuard;
#[cfg(test)]
impl Drop for TestUserGuard {
    fn drop(&mut self) {
        TEST_USER.with(|value| *value.borrow_mut() = None);
    }
}
#[cfg(test)]
pub(crate) fn use_test_user(user: UserContext) -> TestUserGuard {
    TEST_USER.with(|value| *value.borrow_mut() = Some(user));
    TestUserGuard
}
#[cfg(test)]
pub(crate) fn test_user_active() -> bool {
    TEST_USER.with(|value| value.borrow().is_some())
}
unsafe fn nul_string(pointer: *const u16) -> String {
    let mut len = 0;
    while *pointer.add(len) != 0 {
        len += 1;
    }
    String::from_utf16_lossy(std::slice::from_raw_parts(pointer, len))
}
fn known_folder(a: u32, b: u16, c: u16, d: [u8; 8], token: Handle) -> Result<String> {
    let mut output = std::ptr::null_mut();
    if unsafe { SHGetKnownFolderPath(&Guid { a, b, c, d }, 0x4000, token, &mut output) } < 0 {
        return Err("Known Folder 查询失败".into());
    }
    let value = unsafe { nul_string(output) };
    unsafe {
        CoTaskMemFree(output.cast());
    }
    path::normalize(&value)
}
fn session_text(session: u32, class: u32) -> Option<String> {
    let mut output = std::ptr::null_mut();
    let mut bytes = 0;
    if unsafe {
        WTSQuerySessionInformationW(
            std::ptr::null_mut(),
            session,
            class,
            &mut output,
            &mut bytes,
        )
    } == 0
    {
        return None;
    }
    let value = if bytes >= 2 && !output.is_null() {
        Some(unsafe { nul_string(output) })
    } else {
        None
    };
    unsafe {
        WTSFreeMemory(output.cast());
    }
    value
}

pub struct OperationLock {
    handle: OwnedHandle,
    _thread: std::marker::PhantomData<std::rc::Rc<()>>,
}
impl OperationLock {
    pub fn acquire() -> Result<Self> {
        Self::acquire_inner(false)
    }
    /// Recovery must validate the persisted state and actual objects before acting.
    pub fn for_recovery() -> Result<Self> {
        Self::acquire_inner(true)
    }
    fn acquire_inner(allow_abandoned: bool) -> Result<Self> {
        let handle = unsafe {
            CreateMutexW(
                std::ptr::null_mut(),
                0,
                wide("Global\\CDriveMigrator-Mutation-v1").as_ptr(),
            )
        };
        if handle.is_null() {
            return Err(os_error("操作锁不可用"));
        }
        let handle = OwnedHandle(handle);
        match unsafe { WaitForSingleObject(handle.0, 0) } {
            0 => Ok(Self {
                handle,
                _thread: std::marker::PhantomData,
            }),
            0x80 if allow_abandoned => Ok(Self {
                handle,
                _thread: std::marker::PhantomData,
            }),
            0x80 => {
                unsafe {
                    ReleaseMutex(handle.0);
                }
                Err("上次操作异常退出，请先核对账本与现场".into())
            }
            _ => Err("另一实例正在操作，请稍后重试".into()),
        }
    }
}
impl Drop for OperationLock {
    fn drop(&mut self) {
        unsafe {
            ReleaseMutex(self.handle.0);
        }
    }
}
pub fn atomic_replace(from: &Path, to: &Path, backup: Option<&Path>) -> Result<()> {
    let from = wide(path::extended(from));
    let to = wide(path::extended(to));
    let ok = if let Some(backup) = backup {
        unsafe {
            ReplaceFileW(
                to.as_ptr(),
                from.as_ptr(),
                wide(path::extended(backup)).as_ptr(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        }
    } else {
        unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) }
    };
    if ok == 0 {
        Err(os_error("账本原子提交失败，保留临时文件供诊断"))
    } else {
        Ok(())
    }
}

/// Fast handle-based identity/attributes/link-count read when callers have
/// already verified `root` and every intermediate directory top-down.
pub(crate) fn entry_info_fast(value: &Path) -> Result<(DirectoryIdentity, u32, u32)> {
    let file = OpenOptions::new()
        .access_mode(0)
        .share_mode(7)
        .custom_flags(0x02200000)
        .open(path::extended(value))
        .map_err(|e| format!("对象身份不可读：{e}"))?;
    let mut info = FileInfo::default();
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(os_error("读取对象身份失败"));
    }
    Ok((
        DirectoryIdentity {
            volume_serial: info.serial,
            file_id: ((info.index_high as u64) << 32) | info.index_low as u64,
        },
        info.attributes,
        info.links,
    ))
}
pub fn entry_info(value: &Path) -> Result<(DirectoryIdentity, u32, u32)> {
    let parent = value.parent().ok_or("对象没有父目录")?;
    let normal_parent = parent
        .to_string_lossy()
        .trim_start_matches("\\\\?\\")
        .to_string();
    path::check_ancestors(&normal_parent, false)?;
    entry_info_fast(value)
}

#[repr(C)]
struct StreamData {
    size: i64,
    name: [u16; 296],
}
#[repr(C)]
#[derive(Default)]
struct JobBasic {
    process_time: i64,
    job_time: i64,
    flags: u32,
    min_working: usize,
    max_working: usize,
    active: u32,
    affinity: usize,
    priority: u32,
    scheduling: u32,
}
#[repr(C)]
#[derive(Default)]
struct JobLimits {
    basic: JobBasic,
    io: [u64; 6],
    process_memory: usize,
    job_memory: usize,
    peak_process: usize,
    peak_job: usize,
}
#[link(name = "kernel32")]
extern "system" {
    fn FindFirstStreamW(
        name: *const u16,
        level: u32,
        output: *mut StreamData,
        flags: u32,
    ) -> Handle;
    fn FindNextStreamW(handle: Handle, output: *mut StreamData) -> i32;
    fn FindClose(handle: Handle) -> i32;
    fn DeviceIoControl(
        file: Handle,
        code: u32,
        input: *const c_void,
        input_len: u32,
        output: *mut c_void,
        output_len: u32,
        returned: *mut u32,
        overlapped: Handle,
    ) -> i32;
    fn RemoveDirectoryW(name: *const u16) -> i32;
    fn CreateJobObjectW(attributes: Handle, name: *const u16) -> Handle;
    fn SetInformationJobObject(job: Handle, class: u32, info: *const c_void, size: u32) -> i32;
    fn AssignProcessToJobObject(job: Handle, process: Handle) -> i32;
}
struct StreamHandle(Handle);
impl Drop for StreamHandle {
    fn drop(&mut self) {
        unsafe {
            FindClose(self.0);
        }
    }
}
pub fn reject_alternate_streams(value: &Path) -> Result<()> {
    let mut data = StreamData {
        size: 0,
        name: [0; 296],
    };
    let raw = unsafe { FindFirstStreamW(wide(path::extended(value)).as_ptr(), 0, &mut data, 0) };
    if raw == (-1isize) as Handle {
        return if std::io::Error::last_os_error().raw_os_error() == Some(38) {
            Ok(())
        } else {
            Err(os_error("流清单读取失败"))
        };
    }
    let handle = StreamHandle(raw);
    loop {
        if text(&data.name) != "::$DATA" {
            return Err(format!("不支持非默认 ADS：{}", value.display()));
        }
        if unsafe { FindNextStreamW(handle.0, &mut data) } == 0 {
            return if std::io::Error::last_os_error().raw_os_error() == Some(38) {
                Ok(())
            } else {
                Err(os_error("流枚举不完整"))
            };
        }
    }
}

pub fn create_junction(link: &Path, target: &Path) -> Result<DirectoryIdentity> {
    path::check_ancestors(
        &link.parent().ok_or("联接没有父目录")?.to_string_lossy(),
        false,
    )?;
    let target = path::normalize(&target.to_string_lossy())?;
    path::check_ancestors(&target, false)?;
    std::fs::create_dir(path::extended(link)).map_err(|e| format!("联接条目创建失败：{e}"))?;
    let file = OpenOptions::new()
        .access_mode(0x40000000)
        .share_mode(7)
        .custom_flags(0x02200000)
        .open(path::extended(link))
        .map_err(|e| format!("联接句柄打开失败：{e}"))?;
    let substitute: Vec<u16> = format!("\\??\\{target}").encode_utf16().collect();
    let print: Vec<u16> = target.encode_utf16().collect();
    let mut bytes = Vec::new();
    bytes.extend(0xa0000003u32.to_le_bytes());
    let size = 8 + (substitute.len() + print.len() + 2) * 2;
    if size > 16376 {
        return Err("联接目标过长".into());
    }
    bytes.extend((size as u16).to_le_bytes());
    bytes.extend(0u16.to_le_bytes());
    for number in [
        0,
        substitute.len() * 2,
        (substitute.len() + 1) * 2,
        print.len() * 2,
    ] {
        bytes.extend((number as u16).to_le_bytes());
    }
    for unit in substitute.into_iter().chain([0]).chain(print).chain([0]) {
        bytes.extend(unit.to_le_bytes());
    }
    let mut returned = 0;
    if unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            0x000900a4,
            bytes.as_ptr().cast(),
            bytes.len() as u32,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(os_error("设置 Junction 失败（保留现场）"));
    }
    drop(file);
    if path::key(&junction_target(link)?)? != path::key(&target)? {
        return Err("联接目标核对失败".into());
    }
    Ok(entry_info(link)?.0)
}
pub fn junction_target(link: &Path) -> Result<String> {
    let file = OpenOptions::new()
        .access_mode(0)
        .share_mode(7)
        .custom_flags(0x02200000)
        .open(path::extended(link))
        .map_err(|e| format!("联接不可读：{e}"))?;
    let mut bytes = vec![0u8; 16384];
    let mut returned = 0;
    if unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            0x000900a8,
            std::ptr::null(),
            0,
            bytes.as_mut_ptr().cast(),
            bytes.len() as u32,
            &mut returned,
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(os_error("重解析点不可读"));
    }
    if returned < 16 || u32::from_le_bytes(bytes[0..4].try_into().unwrap()) != 0xa0000003 {
        return Err("条目不是受支持的 Junction".into());
    }
    let start = 16 + u16::from_le_bytes(bytes[8..10].try_into().unwrap()) as usize;
    let len = u16::from_le_bytes(bytes[10..12].try_into().unwrap()) as usize;
    if !len.is_multiple_of(2) || start + len > returned as usize {
        return Err("Junction 数据损坏".into());
    }
    let units: Vec<_> = bytes[start..start + len]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
        .collect();
    let target = String::from_utf16(&units).map_err(|e| e.to_string())?;
    path::normalize(
        target
            .strip_prefix("\\??\\")
            .ok_or("未知 Junction 命名空间")?,
    )
}
pub fn unlink_junction(link: &Path, target: &Path, identity: &DirectoryIdentity) -> Result<()> {
    if &entry_info(link)?.0 != identity
        || path::key(&junction_target(link)?)? != path::key(&target.to_string_lossy())?
    {
        return Err("Junction 身份或目标改变，禁止删壳".into());
    }
    if unsafe { RemoveDirectoryW(wide(path::extended(link)).as_ptr()) } == 0 {
        return Err(os_error("Junction 删壳失败"));
    }
    Ok(())
}
pub struct ChildJob {
    _handle: OwnedHandle,
}
pub fn contain_child(child: &std::process::Child) -> Result<ChildJob> {
    let raw = unsafe { CreateJobObjectW(std::ptr::null_mut(), std::ptr::null()) };
    if raw.is_null() {
        return Err(os_error("复制进程 Job 创建失败"));
    }
    let handle = OwnedHandle(raw);
    let limits = JobLimits {
        basic: JobBasic {
            flags: 0x2000,
            ..JobBasic::default()
        },
        ..JobLimits::default()
    };
    if unsafe {
        SetInformationJobObject(
            handle.0,
            9,
            (&limits as *const JobLimits).cast(),
            std::mem::size_of::<JobLimits>() as u32,
        )
    } == 0
    {
        return Err(os_error("复制 Job 限制设置失败"));
    }
    if unsafe { AssignProcessToJobObject(handle.0, child.as_raw_handle()) } == 0 {
        return Err(os_error("复制进程无法纳入 Job，拒绝继续"));
    }
    Ok(ChildJob { _handle: handle })
}
pub fn robocopy_exe() -> Result<std::path::PathBuf> {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetSystemDirectoryW(buffer: *mut u16, size: u32) -> u32;
    }
    let mut buffer = vec![0; 32768];
    let count = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) };
    if count == 0 || count as usize >= buffer.len() {
        return Err(os_error("无法定位系统 robocopy"));
    }
    Ok(std::path::PathBuf::from(text(&buffer)).join("robocopy.exe"))
}
