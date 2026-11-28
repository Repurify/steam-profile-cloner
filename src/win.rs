//! Minimal Win32/NT FFI for the Steam cookie store and DPAPI.
#![allow(non_snake_case, dead_code)]
use std::collections::HashMap;
use std::ffi::c_void;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};

pub type HANDLE = *mut c_void;
type BOOL = i32;
type DWORD = u32;

const PROCESS_DUP_HANDLE: u32 = 0x0040;
const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
const DUPLICATE_SAME_ACCESS: u32 = 0x0000_0002;
const CRYPTPROTECT_UI_FORBIDDEN: u32 = 0x1;
const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
const INVALID_HANDLE_VALUE: HANDLE = -1isize as HANDLE;

#[repr(C)]
#[derive(Clone, Copy)]
struct DataBlob {
    cb_data: u32,
    pb_data: *mut u8,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct ProcessEntry32W {
    dw_size: u32,
    cnt_usage: u32,
    th32_process_id: u32,
    th32_default_heap_id: usize,
    th32_module_id: u32,
    cnt_threads: u32,
    th32_parent_process_id: u32,
    pc_pri_class_base: i32,
    dw_flags: u32,
    sz_exe_file: [u16; 260],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct IoStatusBlock {
    status: i32,
    _pad: i32,
    information: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SystemHandleEntry {
    object: *mut c_void,
    process_id: usize,
    handle_value: usize,
    granted_access: u32,
    creator_back_trace_index: u16,
    object_type_index: u16,
    handle_attributes: u32,
    reserved: u32,
}

#[link(name = "crypt32")]
extern "system" {
    #[link_name = "CryptUnprotectData"]
    fn crypt_unprotect_data(
        data_in: *const DataBlob,
        descr: *mut *mut u16,
        entropy: *const DataBlob,
        reserved: *mut c_void,
        prompt: *mut c_void,
        flags: u32,
        data_out: *mut DataBlob,
    ) -> BOOL;
}

#[link(name = "kernel32")]
extern "system" {
    fn OpenProcess(access: u32, inherit: BOOL, pid: u32) -> HANDLE;
    fn DuplicateHandle(
        source_process: HANDLE,
        source_handle: HANDLE,
        target_process: HANDLE,
        target_handle: *mut HANDLE,
        access: u32,
        inherit: BOOL,
        options: u32,
    ) -> BOOL;
    fn CloseHandle(handle: HANDLE) -> BOOL;
    fn GetCurrentProcess() -> HANDLE;
    fn GetFileSizeEx(handle: HANDLE, size: *mut i64) -> BOOL;
    fn GetFinalPathNameByHandleW(handle: HANDLE, path: *mut u16, chars: u32, flags: u32) -> u32;
    fn LocalFree(mem: *mut c_void) -> *mut c_void;
    fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> HANDLE;
    fn Process32FirstW(snapshot: HANDLE, entry: *mut ProcessEntry32W) -> BOOL;
    fn Process32NextW(snapshot: HANDLE, entry: *mut ProcessEntry32W) -> BOOL;
}

#[link(name = "ntdll")]
extern "system" {
    #[link_name = "NtQuerySystemInformation"]
    fn nt_query_system_information(
        class: u32,
        info: *mut c_void,
        len: u32,
        returned: *mut u32,
    ) -> i32;
    #[link_name = "NtReadFile"]
    fn nt_read_file(
        handle: HANDLE,
        event: HANDLE,
        apc: *mut c_void,
        apc_context: *mut c_void,
        iosb: *mut IoStatusBlock,
        buffer: *mut c_void,
        length: u32,
        offset: *mut i64,
        key: *mut u32,
    ) -> i32;
}

struct OwnedHandle(HANDLE);
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

pub fn dpapi_unprotect(data: &[u8]) -> Result<Vec<u8>> {
    if data.is_empty() {
        bail!("empty DPAPI blob");
    }
    let input = DataBlob {
        cb_data: data.len() as u32,
        pb_data: data.as_ptr() as *mut u8,
    };
    let mut output = DataBlob {
        cb_data: 0,
        pb_data: std::ptr::null_mut(),
    };
    let ok = unsafe {
        crypt_unprotect_data(
            &input,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if ok == 0 {
        return Err(anyhow!(
            "CryptUnprotectData failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    let bytes =
        unsafe { std::slice::from_raw_parts(output.pb_data, output.cb_data as usize).to_vec() };
    unsafe {
        LocalFree(output.pb_data as *mut c_void);
    }
    Ok(bytes)
}

fn steam_webhelper_pids() -> Result<Vec<u32>> {
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        bail!("CreateToolhelp32Snapshot failed");
    }
    let _guard = OwnedHandle(snapshot);

    let mut entry = ProcessEntry32W {
        dw_size: std::mem::size_of::<ProcessEntry32W>() as u32,
        cnt_usage: 0,
        th32_process_id: 0,
        th32_default_heap_id: 0,
        th32_module_id: 0,
        cnt_threads: 0,
        th32_parent_process_id: 0,
        pc_pri_class_base: 0,
        dw_flags: 0,
        sz_exe_file: [0; 260],
    };

    let mut pids = Vec::new();
    if unsafe { Process32FirstW(snapshot, &mut entry) } != 0 {
        loop {
            let end = entry
                .sz_exe_file
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.sz_exe_file.len());
            let name = String::from_utf16_lossy(&entry.sz_exe_file[..end]).to_lowercase();
            if name == "steamwebhelper.exe" {
                pids.push(entry.th32_process_id);
            }
            if unsafe { Process32NextW(snapshot, &mut entry) } == 0 {
                break;
            }
        }
    }
    Ok(pids)
}

fn system_handles(pids: &[u32]) -> Result<Vec<SystemHandleEntry>> {
    let wanted: std::collections::HashSet<usize> =
        pids.iter().map(|&pid| pid as usize).collect();
    let mut size: usize = 1 << 20;
    loop {
        let mut buffer = vec![0u8; size];
        let mut returned: u32 = 0;
        let status = unsafe {
            nt_query_system_information(
                64, // SystemExtendedHandleInformation
                buffer.as_mut_ptr() as *mut c_void,
                size as u32,
                &mut returned,
            )
        };
        if status == 0 {
            let count = unsafe { *(buffer.as_ptr() as *const usize) };
            let entries = unsafe {
                std::slice::from_raw_parts(
                    buffer.as_ptr().add(16) as *const SystemHandleEntry,
                    count,
                )
            };
            return Ok(entries
                .iter()
                .copied()
                .filter(|entry| wanted.contains(&entry.process_id))
                .collect());
        }
        if status as u32 == 0xC000_0004 {
            size = size.max(returned as usize + 65536) * 2;
            continue;
        }
        bail!("NtQuerySystemInformation failed: {status:#x}");
    }
}

fn final_path(handle: HANDLE) -> Option<String> {
    let mut buffer = vec![0u16; 1024];
    let len = unsafe {
        GetFinalPathNameByHandleW(handle, buffer.as_mut_ptr(), buffer.len() as u32, 0)
    };
    if len == 0 || len as usize >= buffer.len() {
        return None;
    }
    Some(String::from_utf16_lossy(&buffer[..len as usize]))
}

fn file_type_index() -> Option<u16> {
    let path = std::env::temp_dir().join(format!("profileclone-type-{}", std::process::id()));
    std::fs::write(&path, b"x").ok()?;
    let file = std::fs::File::open(&path).ok()?;
    let raw = file.as_raw_handle() as usize;
    let entries = system_handles(&[std::process::id()]).ok()?;
    let index = entries
        .iter()
        .find(|entry| entry.handle_value == raw)
        .map(|entry| entry.object_type_index);
    drop(file);
    let _ = std::fs::remove_file(&path);
    index
}

fn read_handle(handle: HANDLE) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut offset: i64 = 0;
    let mut chunk = vec![0u8; 256 * 1024];

    let mut size: i64 = 0;
    let expected = if unsafe { GetFileSizeEx(handle, &mut size) } != 0 && size > 0 {
        size as usize
    } else {
        0
    };

    loop {
        let mut iosb = IoStatusBlock {
            status: 0,
            _pad: 0,
            information: 0,
        };
        let status = unsafe {
            nt_read_file(
                handle,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut iosb,
                chunk.as_mut_ptr() as *mut c_void,
                chunk.len() as u32,
                &mut offset,
                std::ptr::null_mut(),
            )
        };
        if status < 0 {
            if status as u32 == 0xC000_0011 {
                break;
            }
            bail!("NtReadFile failed: {:#x}", status as u32);
        }
        let count = iosb.information;
        if count == 0 {
            break;
        }
        out.extend_from_slice(&chunk[..count]);
        offset += count as i64;
        if expected > 0 && out.len() >= expected {
            break;
        }
        if out.len() > 32 * 1024 * 1024 {
            break;
        }
    }
    if out.is_empty() {
        bail!("cookie database read returned no data");
    }
    Ok(out)
}

fn path_tail(path: &Path) -> String {
    let mut text = path.to_string_lossy().to_lowercase().replace('/', "\\");
    if let Some(stripped) = text.strip_prefix("\\\\?\\") {
        text = stripped.to_string();
    }
    if text.len() >= 2 && text.as_bytes()[1] == b':' {
        text = text[2..].to_string();
    }
    text
}

fn network_service_pids() -> Vec<u32> {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let script = "Get-CimInstance Win32_Process -Filter \"Name='steamwebhelper.exe'\" | Where-Object { $_.CommandLine -match 'network.mojom.NetworkService' } | Select-Object -ExpandProperty ProcessId";
    let Ok(output) = std::process::Command::new("powershell")
        .args(["-NoProfile", "-Command", script])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    else {
        return Vec::new();
    };
    String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .filter_map(|token| token.parse::<u32>().ok())
        .collect()
}

/// Copy a file that Steam holds with an exclusive lock by duplicating the
/// owning handle inside steamwebhelper and reading it with NtReadFile.
pub fn read_locked_file(path: &Path) -> Result<Vec<u8>> {
    let network_pids = network_service_pids();
    let pids = if network_pids.is_empty() {
        steam_webhelper_pids().context("listing Steam processes")?
    } else {
        network_pids
    };
    if pids.is_empty() {
        bail!("Steam is not running");
    }

    let tail = path_tail(path);
    let handles = system_handles(&pids)?;
    let file_type = file_type_index();
    let mut opened: HashMap<u32, HANDLE> = HashMap::new();
    let mut fallback: Option<(HANDLE, String)> = None;

    for entry in handles {
        if let Some(file_type) = file_type {
            if entry.object_type_index != file_type {
                continue;
            }
        }
        let pid = entry.process_id as u32;
        let process = if let Some(&handle) = opened.get(&pid) {
            handle
        } else {
            let handle = unsafe {
                OpenProcess(
                    PROCESS_DUP_HANDLE | PROCESS_QUERY_LIMITED_INFORMATION,
                    0,
                    pid,
                )
            };
            if handle.is_null() {
                continue;
            }
            opened.insert(pid, handle);
            handle
        };

        let mut duplicate: HANDLE = std::ptr::null_mut();
        let ok = unsafe {
            DuplicateHandle(
                process,
                entry.handle_value as HANDLE,
                GetCurrentProcess(),
                &mut duplicate,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            )
        };
        if ok == 0 || duplicate.is_null() {
            continue;
        }

        let Some(name) = final_path(duplicate) else {
            unsafe {
                CloseHandle(duplicate);
            }
            continue;
        };
        let normalised = name.to_lowercase().replace('/', "\\");
        if !normalised.ends_with("\\cookies") {
            unsafe {
                CloseHandle(duplicate);
            }
            continue;
        }
        if normalised.ends_with(&tail) {
            let data = read_handle(duplicate);
            unsafe {
                CloseHandle(duplicate);
            }
            for handle in opened.values() {
                unsafe {
                    CloseHandle(*handle);
                }
            }
            return data;
        }
        if fallback.is_none() {
            fallback = Some((duplicate, name));
        } else {
            unsafe {
                CloseHandle(duplicate);
            }
        }
    }

    for handle in opened.values() {
        unsafe {
            CloseHandle(*handle);
        }
    }

    if let Some((handle, _name)) = fallback {
        let data = read_handle(handle);
        unsafe {
            CloseHandle(handle);
        }
        return data;
    }

    bail!("could not locate Steam's cookie file handle")
}

pub fn steam_path() -> Option<PathBuf> {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    let key = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey("Software\\Valve\\Steam")
        .ok()?;
    let path: String = key.get_value("SteamPath").ok()?;
    let path = PathBuf::from(path);
    path.exists().then_some(path)
}

pub fn active_user() -> Option<u64> {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    let key = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey("Software\\Valve\\Steam\\ActiveProcess")
        .ok()?;
    let id: u32 = key.get_value("ActiveUser").ok()?;
    (id != 0).then_some(76_561_197_960_265_728 + id as u64)
}
