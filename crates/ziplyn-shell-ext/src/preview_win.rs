use std::time::{Duration, Instant, SystemTime};
use windows::Win32::Foundation::{
    CloseHandle, SetHandleInformation, HANDLE, HANDLE_FLAGS, HANDLE_FLAG_INHERIT,
    INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows::Win32::Security::SECURITY_ATTRIBUTES;
use windows::Win32::Storage::FileSystem::ReadFile;
use windows::Win32::System::Pipes::{CreatePipe, PeekNamedPipe};
use windows::Win32::System::Threading::{
    DeleteProcThreadAttributeList, InitializeProcThreadAttributeList, TerminateProcess,
    UpdateProcThreadAttribute, WaitForSingleObject, CREATE_NO_WINDOW, EXTENDED_STARTUPINFO_PRESENT,
    LPPROC_THREAD_ATTRIBUTE_LIST, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, STARTF_USESTDHANDLES,
    STARTUPINFOEXW,
};

const PREVIEW_TIMEOUT: Duration = Duration::from_millis(500);
const PREVIEW_CACHE_TTL: Duration = Duration::from_secs(5);
const PREVIEW_TIMEOUT_CACHE_TTL: Duration = Duration::from_secs(8);
const PREVIEW_MAX_BYTES: usize = 512 * 1024;

struct CachedPreview {
    path: String,
    size: u64,
    mtime: Option<SystemTime>,
    cached_at: Instant,
    ttl: Duration,
    data: super::preview::PreviewData,
}

static PREVIEW_CACHE: Mutex<Option<CachedPreview>> = Mutex::new(None);

struct ProcAttrList<'a> {
    _storage: Vec<u64>,
    ptr: LPPROC_THREAD_ATTRIBUTE_LIST,
    _handles: std::marker::PhantomData<&'a [HANDLE]>,
}

impl<'a> ProcAttrList<'a> {
    fn with_handle_list(handles: &'a mut [HANDLE]) -> Option<Self> {
        let mut size = 0usize;
        unsafe {
            let _ = InitializeProcThreadAttributeList(None, 1, None, &mut size);
        }
        if size == 0 {
            return None;
        }
        let mut storage = vec![0u64; size.div_ceil(std::mem::size_of::<u64>())];
        let ptr = LPPROC_THREAD_ATTRIBUTE_LIST(storage.as_mut_ptr().cast());
        unsafe {
            InitializeProcThreadAttributeList(Some(ptr), 1, None, &mut size).ok()?;
        }
        let guard = Self {
            _storage: storage,
            ptr,
            _handles: std::marker::PhantomData,
        };
        let bytes = std::mem::size_of_val(handles);
        unsafe {
            UpdateProcThreadAttribute(
                guard.ptr,
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                Some(handles.as_ptr().cast()),
                bytes,
                None,
                None,
            )
            .ok()?;
        }
        Some(guard)
    }
}

impl Drop for ProcAttrList<'_> {
    fn drop(&mut self) {
        unsafe {
            DeleteProcThreadAttributeList(self.ptr);
        }
    }
}

fn is_remote_unc(path: &str) -> bool {
    if path.len() >= 8 && path[..8].eq_ignore_ascii_case(r"\\?\UNC\") {
        return true;
    }
    path.starts_with(r"\\") && !path.starts_with(r"\\?\")
}

fn drain_available(read_handle: HANDLE, out: &mut Vec<u8>, chunk: &mut [u8]) -> bool {
    loop {
        if out.len() >= PREVIEW_MAX_BYTES {
            return false;
        }
        let mut avail = 0u32;
        if unsafe { PeekNamedPipe(read_handle, None, 0, None, Some(&mut avail), None) }.is_err() {
            // Broken pipe indicates the child closed stdout.
            return true;
        }
        if avail == 0 {
            return false;
        }
        let to_read = (avail as usize)
            .min(chunk.len())
            .min(PREVIEW_MAX_BYTES - out.len());
        let mut bytes_read = 0u32;
        if unsafe {
            ReadFile(
                read_handle,
                Some(&mut chunk[..to_read]),
                Some(&mut bytes_read),
                None,
            )
        }
        .is_err()
            || bytes_read == 0
        {
            return true;
        }
        out.extend_from_slice(&chunk[..bytes_read as usize]);
    }
}

/// Spawn `ziplyn.exe --menu-preview <archive_path>` with a strict deadline,
/// explicit handle-list inheritance, zero detached threads, and a short TTL cache
/// keyed by `(path, size, mtime)`.
pub(super) fn query_archive_preview(
    exe: &str,
    archive_path: &str,
) -> Option<super::preview::PreviewData> {
    use super::preview::{PreviewData, PreviewStatus};

    if is_remote_unc(archive_path) {
        return Some(PreviewData::with_status(PreviewStatus::Remote));
    }

    let meta = std::fs::metadata(archive_path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let size = meta.len();
    let mtime = meta.modified().ok();

    if let Ok(guard) = PREVIEW_CACHE.lock() {
        if let Some(cached) = guard.as_ref() {
            if cached.path.eq_ignore_ascii_case(archive_path)
                && cached.size == size
                && cached.mtime == mtime
                && cached.cached_at.elapsed() < cached.ttl
            {
                return Some(cached.data.clone());
            }
        }
    }

    let data = run_preview_subprocess(exe, archive_path)?;
    let ttl = match data.status {
        PreviewStatus::Timeout => Some(PREVIEW_TIMEOUT_CACHE_TTL),
        PreviewStatus::Error => None,
        _ => Some(PREVIEW_CACHE_TTL),
    };
    if let Some(ttl) = ttl {
        if let Ok(mut guard) = PREVIEW_CACHE.lock() {
            *guard = Some(CachedPreview {
                path: archive_path.to_owned(),
                size,
                mtime,
                cached_at: Instant::now(),
                ttl,
                data: data.clone(),
            });
        }
    }
    Some(data)
}

fn run_preview_subprocess(exe: &str, archive_path: &str) -> Option<super::preview::PreviewData> {
    use super::preview::{PreviewData, PreviewStatus};

    let exe_wide: Vec<u16> = OsString::from(exe).encode_wide().chain([0]).collect();
    let cmd_line = build_command_line(exe, "--menu-preview", &[archive_path.to_owned()]);
    let mut cmd_wide: Vec<u16> = OsString::from(&cmd_line).encode_wide().chain([0]).collect();
    if cmd_wide.len() > 32767 {
        return Some(PreviewData::with_status(PreviewStatus::Error));
    }

    let mut read_handle = HANDLE::default();
    let mut write_handle = HANDLE::default();
    let sa = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: std::ptr::null_mut(),
        bInheritHandle: BOOL(1),
    };
    unsafe {
        CreatePipe(&mut read_handle, &mut write_handle, Some(&sa), 0).ok()?;
        let _ = SetHandleInformation(read_handle, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0));
    }

    // Restrict child handle inheritance exclusively to the stdout write pipe so no
    // unrelated inheritable handles from explorer.exe leak into the preview helper.
    let mut inherit_handles = [write_handle];
    let Some(attr_list) = ProcAttrList::with_handle_list(&mut inherit_handles) else {
        unsafe {
            let _ = CloseHandle(write_handle);
            let _ = CloseHandle(read_handle);
        }
        return Some(PreviewData::with_status(PreviewStatus::Error));
    };

    let startup = STARTUPINFOEXW {
        StartupInfo: STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOEXW>() as u32,
            dwFlags: STARTF_USESTDHANDLES,
            hStdInput: INVALID_HANDLE_VALUE,
            hStdOutput: write_handle,
            hStdError: INVALID_HANDLE_VALUE,
            ..Default::default()
        },
        lpAttributeList: attr_list.ptr,
    };
    let mut proc_info = PROCESS_INFORMATION::default();
    let spawned = unsafe {
        CreateProcessW(
            PCWSTR(exe_wide.as_ptr()),
            Some(PWSTR(cmd_wide.as_mut_ptr())),
            None,
            None,
            true,
            CREATE_NO_WINDOW | EXTENDED_STARTUPINFO_PRESENT,
            None,
            PCWSTR::null(),
            &startup.StartupInfo,
            &mut proc_info,
        )
    };
    drop(attr_list);
    // Always close the parent's copy of the write end so PeekNamedPipe detects EOF cleanly.
    unsafe {
        let _ = CloseHandle(write_handle);
    }
    if spawned.is_err() {
        unsafe {
            let _ = CloseHandle(read_handle);
        }
        return Some(PreviewData::with_status(PreviewStatus::Error));
    }

    // Single-threaded non-blocking poll loop: avoids detached threads that could
    // outlive DllCanUnloadNow and crash explorer.exe.
    let deadline = Instant::now() + PREVIEW_TIMEOUT;
    let mut out = Vec::new();
    let mut chunk = [0u8; 8192];
    let mut child_exited = false;
    let mut timed_out = false;

    loop {
        if drain_available(read_handle, &mut out, &mut chunk) {
            child_exited = true;
            break;
        }
        if out.len() >= PREVIEW_MAX_BYTES {
            break;
        }
        let now = Instant::now();
        if now >= deadline {
            timed_out = true;
            break;
        }
        let wait_ms = (deadline - now).as_millis().clamp(1, 5) as u32;
        if unsafe { WaitForSingleObject(proc_info.hProcess, wait_ms) } == WAIT_OBJECT_0 {
            child_exited = true;
            let _ = drain_available(read_handle, &mut out, &mut chunk);
            break;
        }
    }

    if timed_out || (!child_exited && out.len() >= PREVIEW_MAX_BYTES) {
        unsafe {
            let _ = TerminateProcess(proc_info.hProcess, 1);
            let _ = WaitForSingleObject(proc_info.hProcess, 20);
        }
    } else if !child_exited {
        unsafe {
            let _ = WaitForSingleObject(proc_info.hProcess, 20);
        }
    }
    unsafe {
        let _ = CloseHandle(read_handle);
        let _ = CloseHandle(proc_info.hProcess);
        let _ = CloseHandle(proc_info.hThread);
    }

    if timed_out {
        return Some(PreviewData::with_status(PreviewStatus::Timeout));
    }
    match serde_json::from_slice::<PreviewData>(&out) {
        Ok(data) => Some(data),
        Err(_) => Some(PreviewData::with_status(PreviewStatus::Error)),
    }
}
