use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{BOOL, CloseHandle, HANDLE, HWND, LPARAM, RECT};
use windows_sys::Win32::Graphics::Gdi::InvalidateRect;
use windows_sys::Win32::Security::{
    GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, REG_DWORD,
    REG_SZ,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentThreadId, OpenProcessToken};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, BringWindowToTop, EnumThreadWindows, GetWindowRect, GetWindowTextW,
    IsIconic, IsWindowVisible, SetForegroundWindow, SetWindowPos, ShowWindow, ShowWindowAsync,
    SystemParametersInfoW, ASFW_ANY, HWND_TOPMOST, SPI_GETWORKAREA, SWP_ASYNCWINDOWPOS,
    SWP_NOSIZE, SWP_SHOWWINDOW, SW_HIDE, SW_RESTORE, SW_SHOW, SW_SHOWNORMAL,
};

pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn to_wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

pub fn run_hidden_command(program: &str, args: &[&str], timeout_ms: u64) -> (i32, String) {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW);

    let Ok(mut child) = cmd.spawn() else {
        return (-1, String::new());
    };

    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return (-1, String::new());
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(_) => return (-1, String::new()),
        }
    }

    match child.wait_with_output() {
        Ok(out) => {
            let code = out.status.code().unwrap_or(-1);
            let mut combined = String::from_utf8_lossy(&out.stdout).into_owned();
            if !out.stderr.is_empty() {
                combined.push('\n');
                combined.push_str(&String::from_utf8_lossy(&out.stderr));
            }
            (code, combined)
        }
        Err(_) => (-1, String::new()),
    }
}

pub fn run_powershell_encoded(script: &str, timeout_ms: u64) -> (i32, String) {
    let utf16: Vec<u8> = script
        .encode_utf16()
        .flat_map(|u| u.to_le_bytes())
        .collect();
    let encoded = base64_encode(&utf16);
    run_hidden_command(
        "powershell.exe",
        &["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded],
        timeout_ms,
    )
}

pub fn is_administrator() -> bool {
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut elev = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut ret_len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            &mut elev as *mut _ as *mut _,
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        );
        CloseHandle(token);
        ok != 0 && elev.TokenIsElevated != 0
    }
}

pub fn get_work_area() -> (i32, i32, i32, i32) {
    unsafe {
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        if SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut rect as *mut _ as *mut _, 0) != 0 {
            (rect.left, rect.top, rect.right, rect.bottom)
        } else {
            (0, 0, 1920, 1040)
        }
    }
}

pub fn open_with_shell(path: &Path) {
    let verb = to_wide_null("open");
    let target = to_wide_null(&path.to_string_lossy());
    unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            target.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        );
    }
}

pub fn open_notepad_and_select_hosts(temp_hosts: &Path) {
    let notepad = to_wide_null("notepad.exe");
    let arg = to_wide_null(&format!("\"{}\"", temp_hosts.to_string_lossy()));
    let open_verb = to_wide_null("open");
    unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            open_verb.as_ptr(),
            notepad.as_ptr(),
            arg.as_ptr(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        );
    }

    let sys_root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_string());
    let hosts_path = format!("{sys_root}\\System32\\drivers\\etc\\hosts");
    let explorer = to_wide_null("explorer.exe");
    let sel_arg = to_wide_null(&format!("/select,\"{hosts_path}\""));
    unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            open_verb.as_ptr(),
            explorer.as_ptr(),
            sel_arg.as_ptr(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        );
    }
}

pub fn copy_to_clipboard(text: &str) {
    const CF_UNICODETEXT: u32 = 13;
    let wide = to_wide_null(text);
    let byte_len = wide.len() * 2;
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return;
        }
        EmptyClipboard();
        let hmem = GlobalAlloc(GMEM_MOVEABLE, byte_len);
        if !hmem.is_null() {
            let ptr = GlobalLock(hmem) as *mut u16;
            if !ptr.is_null() {
                std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
                GlobalUnlock(hmem);
                SetClipboardData(CF_UNICODETEXT, hmem);
            }
        }
        CloseClipboard();
    }
}

/// Reads Windows WinINET ProxyEnable + ProxyServer from HKCU (for GitHub proxy fallback & diagnostics).
pub fn read_windows_system_proxy() -> Option<String> {
    unsafe {
        let subkey = to_wide_null(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings");
        let mut hkey: HKEY = std::ptr::null_mut();
        if RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut hkey) != 0 {
            return None;
        }

        let mut enable = 0u32;
        let mut reg_type = 0u32;
        let mut size = std::mem::size_of::<u32>() as u32;
        let name_en = to_wide_null("ProxyEnable");
        let rc = RegQueryValueExW(
            hkey,
            name_en.as_ptr(),
            std::ptr::null(),
            &mut reg_type,
            &mut enable as *mut u32 as *mut u8,
            &mut size,
        );
        if rc != 0 || reg_type != REG_DWORD || enable == 0 {
            RegCloseKey(hkey);
            return None;
        }

        let name_srv = to_wide_null("ProxyServer");
        let mut srv_type = 0u32;
        let mut byte_len = 0u32;
        let rc = RegQueryValueExW(
            hkey,
            name_srv.as_ptr(),
            std::ptr::null(),
            &mut srv_type,
            std::ptr::null_mut(),
            &mut byte_len,
        );
        if rc != 0 || srv_type != REG_SZ || byte_len == 0 || byte_len > 4096 {
            RegCloseKey(hkey);
            return None;
        }

        let mut buf = vec![0u16; (byte_len as usize).div_ceil(2)];
        let rc = RegQueryValueExW(
            hkey,
            name_srv.as_ptr(),
            std::ptr::null(),
            &mut srv_type,
            buf.as_mut_ptr() as *mut u8,
            &mut byte_len,
        );
        RegCloseKey(hkey);
        if rc != 0 {
            return None;
        }

        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let raw = String::from_utf16_lossy(&buf[..end]).trim().to_string();
        if raw.is_empty() {
            return None;
        }
        if !raw.contains('=') {
            return Some(raw);
        }
        for part in raw.split(';') {
            let p = part.trim();
            if let Some(v) = p.strip_prefix("https=") {
                return Some(v.trim().to_string());
            }
        }
        for part in raw.split(';') {
            let p = part.trim();
            if let Some(v) = p.strip_prefix("http=") {
                return Some(v.trim().to_string());
            }
        }
        None
    }
}

pub fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as usize;
        let b1 = *chunk.get(1).unwrap_or(&0) as usize;
        let b2 = *chunk.get(2).unwrap_or(&0) as usize;
        out.push(TABLE[b0 >> 2] as char);
        out.push(TABLE[((b0 & 0x03) << 4) | (b1 >> 4)] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((b1 & 0x0f) << 2) | (b2 >> 6)] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[b2 & 0x3f] as char
        } else {
            '='
        });
    }
    out
}

pub fn now_hms() -> String {
    // Lightweight local wall-clock HH:MM:SS via Win32 GetLocalTime (zero chrono crate bloat!)
    #[repr(C)]
    struct SystemTime {
        w_year: u16,
        w_month: u16,
        w_day_of_week: u16,
        w_day: u16,
        w_hour: u16,
        w_minute: u16,
        w_second: u16,
        w_milliseconds: u16,
    }
    extern "system" {
        fn GetLocalTime(lp_system_time: *mut SystemTime);
    }
    let mut st = SystemTime {
        w_year: 0,
        w_month: 0,
        w_day_of_week: 0,
        w_day: 0,
        w_hour: 0,
        w_minute: 0,
        w_second: 0,
        w_milliseconds: 0,
    };
    unsafe { GetLocalTime(&mut st) };
    format!("{:02}:{:02}:{:02}", st.w_hour, st.w_minute, st.w_second)
}

pub fn monotonic_ms() -> u64 {
    extern "system" {
        fn GetTickCount64() -> u64;
    }
    unsafe { GetTickCount64() }
}

pub fn allow_any_foreground() {
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
}

/// Finds our eframe/winit Win32 HWND on the current UI thread by its window title.
pub fn find_current_thread_window_by_title(title: &str) -> usize {
    struct SearchCtx {
        target: String,
        found: usize,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam as *mut SearchCtx);
        let mut buf = [0u16; 128];
        let len = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
        if len > 0 {
            let text = String::from_utf16_lossy(&buf[..len as usize]);
            if text == ctx.target {
                ctx.found = hwnd as usize;
                return 0; // stop enumeration
            }
        }
        1
    }

    let mut ctx = SearchCtx {
        target: title.to_string(),
        found: 0,
    };
    unsafe {
        EnumThreadWindows(
            GetCurrentThreadId(),
            Some(enum_proc),
            &mut ctx as *mut SearchCtx as LPARAM,
        );
    }
    ctx.found
}

pub fn is_window_visible(hwnd_raw: usize) -> bool {
    if hwnd_raw == 0 {
        return false;
    }
    unsafe { IsWindowVisible(hwnd_raw as HWND) != 0 }
}

/// Reliably unhides, positions near tray, focuses, and forces WM_PAINT on our Win32 window
/// from ANY thread (crucial because winit/eframe stops pumping App::update while SW_HIDE).
pub fn show_and_focus_window(hwnd_raw: usize) {
    if hwnd_raw == 0 {
        return;
    }
    let hwnd = hwnd_raw as HWND;
    unsafe {
        let (wl, wt, wr, wb) = get_work_area();
        let mut wrect = RECT {
            left: 0,
            top: 0,
            right: 380,
            bottom: 372,
        };
        let (w, h) = if GetWindowRect(hwnd, &mut wrect) != 0 && (wrect.right - wrect.left) > 50 {
            (wrect.right - wrect.left, wrect.bottom - wrect.top)
        } else {
            (380, 372)
        };
        let x = (wr - w - 10).max(wl + 8);
        let y = (wb - h - 10).max(wt + 8);

        if IsIconic(hwnd) != 0 {
            ShowWindowAsync(hwnd, SW_RESTORE);
        }
        ShowWindowAsync(hwnd, SW_SHOW);
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            x,
            y,
            0,
            0,
            SWP_NOSIZE | SWP_SHOWWINDOW | SWP_ASYNCWINDOWPOS,
        );
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        InvalidateRect(hwnd, std::ptr::null(), 0);
    }
}

pub fn hide_window_sync(hwnd_raw: usize) {
    if hwnd_raw != 0 {
        unsafe {
            ShowWindow(hwnd_raw as HWND, SW_HIDE);
        }
    }
}

pub fn hide_window_async(hwnd_raw: usize) {
    if hwnd_raw != 0 {
        unsafe {
            ShowWindowAsync(hwnd_raw as HWND, SW_HIDE);
        }
    }
}
