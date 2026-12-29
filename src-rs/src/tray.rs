use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CreateBitmap, CreateDIBSection, DeleteObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    DIB_RGB_COLORS, HBITMAP,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
    DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW,
    GetWindowLongPtrW, PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW,
    SetForegroundWindow, SetWindowLongPtrW, TrackPopupMenu, TranslateMessage, GWLP_USERDATA,
    HICON, ICONINFO, MF_GRAYED, MF_SEPARATOR, MF_STRING, MSG, TPM_NONOTIFY, TPM_RETURNCMD,
    WM_APP, WM_CONTEXTMENU, WM_DESTROY, WM_LBUTTONUP, WM_MBUTTONUP, WM_NULL, WM_POWERBROADCAST,
    WM_RBUTTONUP, WNDCLASSW,
};

use crate::engine::EngineState;
use crate::winutil::{
    hide_window_async, is_window_visible, monotonic_ms, show_and_focus_window, to_wide_null,
};

const WM_TRAY_CALLBACK: u32 = WM_APP + 1;
const WM_TRAY_UPDATE: u32 = WM_APP + 2;
const WM_TRAY_QUIT: u32 = WM_APP + 3;
const PBT_APMRESUMEAUTOMATIC: usize = 0x0012;
const PBT_APMRESUMESUSPEND: usize = 0x0007;

const ID_TOGGLE: usize = 1001;
const ID_AUTOPICK: usize = 1002;
const ID_UPDATE_CORE: usize = 1003;
const ID_OPEN: usize = 1004;
const ID_EXIT: usize = 1005;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayEvent {
    ShowWindow,
    HideWindow,
    ToggleBypass,
    AutoPick,
    CheckUpdates,
    SystemResume,
    Exit,
}

#[derive(Clone)]
struct TrayVisual {
    state: EngineState,
    tooltip: String,
    menu_status: String,
    is_active: bool,
}

pub struct TrayHandle {
    hwnd: Mutex<usize>,
    pending_visual: Arc<Mutex<TrayVisual>>,
}

impl TrayHandle {
    pub fn spawn(
        main_hwnd: Arc<AtomicUsize>,
        last_blur_hide_ms: Arc<AtomicU64>,
        last_show_ms: Arc<AtomicU64>,
        on_wake_repaint: impl Fn() + Send + Sync + 'static,
    ) -> (Self, Receiver<TrayEvent>) {
        let (tx, rx) = mpsc::channel();
        let pending = Arc::new(Mutex::new(TrayVisual {
            state: EngineState::Stopped,
            tooltip: "Zapret — Отключён (сеть чистая)".to_string(),
            menu_status: "zapret · Отключён".to_string(),
            is_active: false,
        }));

        let (hwnd_tx, hwnd_rx) = mpsc::channel::<usize>();
        let pending_clone = pending.clone();

        std::thread::spawn(move || {
            run_tray_thread(
                tx,
                hwnd_tx,
                pending_clone,
                main_hwnd,
                last_blur_hide_ms,
                last_show_ms,
                Box::new(on_wake_repaint),
            );
        });

        let hwnd = hwnd_rx.recv().unwrap_or(0);
        (
            Self {
                hwnd: Mutex::new(hwnd),
                pending_visual: pending,
            },
            rx,
        )
    }

    pub fn update_status(&self, state: EngineState, active_strategy: Option<&str>) {
        let status_short = match state {
            EngineState::Running => format!("Активен · {}", active_strategy.unwrap_or("zapret2")),
            EngineState::Starting => "Запуск…".to_string(),
            EngineState::Testing => "Автоподбор стратегии…".to_string(),
            EngineState::Stopping => "Остановка…".to_string(),
            EngineState::Error => "Ошибка запуска".to_string(),
            EngineState::Stopped => "Отключён (сеть чистая)".to_string(),
        };

        if let Ok(mut v) = self.pending_visual.lock() {
            v.state = state;
            v.tooltip = format!("Zapret — {status_short}");
            v.menu_status = format!("zapret · {status_short}");
            v.is_active = matches!(state, EngineState::Running | EngineState::Starting);
        }

        let hwnd = *self.hwnd.lock().unwrap();
        if hwnd != 0 {
            unsafe {
                PostMessageW(hwnd as HWND, WM_TRAY_UPDATE, 0, 0);
            }
        }
    }

    pub fn shutdown(&self) {
        let hwnd = {
            let mut g = self.hwnd.lock().unwrap();
            let h = *g;
            *g = 0;
            h
        };
        if hwnd != 0 {
            unsafe {
                PostMessageW(hwnd as HWND, WM_TRAY_QUIT, 0, 0);
            }
        }
    }
}

struct TrayThreadState {
    hwnd: HWND,
    tx: Sender<TrayEvent>,
    wake_ui: Box<dyn Fn() + Send + Sync>,
    pending_visual: Arc<Mutex<TrayVisual>>,
    main_hwnd: Arc<AtomicUsize>,
    last_blur_hide_ms: Arc<AtomicU64>,
    last_show_ms: Arc<AtomicU64>,
    hicon: HICON,
    taskbar_created: u32,
    added: bool,
}

impl TrayThreadState {
    fn emit(&self, ev: TrayEvent) {
        let _ = self.tx.send(ev);
        (self.wake_ui)();
    }

    fn request_show_window(&self, ev: TrayEvent) {
        let now = monotonic_ms();
        self.last_show_ms.store(now, Ordering::Relaxed);
        self.last_blur_hide_ms.store(0, Ordering::Relaxed);
        // Queue event FIRST so it's ready the instant WM_SHOWWINDOW/WM_PAINT wakes App::update()
        let _ = self.tx.send(ev);
        let main_h = self.main_hwnd.load(Ordering::Relaxed);
        if main_h != 0 {
            show_and_focus_window(main_h);
        }
        (self.wake_ui)();
    }

    fn handle_left_click(&self) {
        let main_h = self.main_hwnd.load(Ordering::Relaxed);
        let now = monotonic_ms();
        if main_h != 0 && is_window_visible(main_h) {
            // Protect against accidental double-click right after opening
            let shown_at = self.last_show_ms.load(Ordering::Relaxed);
            if shown_at > 0 && now.saturating_sub(shown_at) < 350 {
                show_and_focus_window(main_h);
                return;
            }
            let _ = self.tx.send(TrayEvent::HideWindow);
            hide_window_async(main_h);
            (self.wake_ui)();
        } else {
            // If clicking the tray icon while panel was open caused focus-loss hide moments ago,
            // treat this click as "close" instead of bouncing the window back open.
            let blur_at = self.last_blur_hide_ms.load(Ordering::Relaxed);
            if blur_at > 0 && now.saturating_sub(blur_at) < 280 {
                self.last_blur_hide_ms.store(0, Ordering::Relaxed);
                return;
            }
            self.request_show_window(TrayEvent::ShowWindow);
        }
    }

    fn apply_visual(&mut self, add_if_missing: bool) {
        let vis = self.pending_visual.lock().unwrap().clone();
        let new_icon = create_status_hicon(vis.state);
        if !new_icon.is_null() {
            let old = self.hicon;
            self.hicon = new_icon;
            if !old.is_null() {
                unsafe { DestroyIcon(old) };
            }
        }

        let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = self.hwnd;
        nid.uID = 1;
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.uCallbackMessage = WM_TRAY_CALLBACK;
        nid.hIcon = self.hicon;
        encode_tip(&vis.tooltip, &mut nid.szTip);

        unsafe {
            if !self.added || add_if_missing {
                if Shell_NotifyIconW(NIM_ADD, &nid) != 0 {
                    self.added = true;
                }
            } else {
                Shell_NotifyIconW(NIM_MODIFY, &nid);
            }
        }
    }

    fn delete_icon(&mut self) {
        if self.added {
            let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
            nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
            nid.hWnd = self.hwnd;
            nid.uID = 1;
            unsafe { Shell_NotifyIconW(NIM_DELETE, &nid) };
            self.added = false;
        }
        if !self.hicon.is_null() {
            unsafe { DestroyIcon(self.hicon) };
            self.hicon = std::ptr::null_mut();
        }
    }
}

fn run_tray_thread(
    tx: Sender<TrayEvent>,
    hwnd_tx: Sender<usize>,
    pending_visual: Arc<Mutex<TrayVisual>>,
    main_hwnd: Arc<AtomicUsize>,
    last_blur_hide_ms: Arc<AtomicU64>,
    last_show_ms: Arc<AtomicU64>,
    wake_ui: Box<dyn Fn() + Send + Sync>,
) {
    unsafe {
        let hinst = GetModuleHandleW(std::ptr::null());
        let class_name = to_wide_null("ZapretTrayHiddenWnd");
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(tray_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: std::ptr::null_mut(),
            hCursor: std::ptr::null_mut(),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: class_name.as_ptr(),
        };
        RegisterClassW(&wc);

        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            class_name.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinst,
            std::ptr::null(),
        );

        let taskbar_msg = RegisterWindowMessageW(to_wide_null("TaskbarCreated").as_ptr());

        let mut state = Box::new(TrayThreadState {
            hwnd,
            tx,
            wake_ui,
            pending_visual,
            main_hwnd,
            last_blur_hide_ms,
            last_show_ms,
            hicon: std::ptr::null_mut(),
            taskbar_created: taskbar_msg,
            added: false,
        });
        state.apply_visual(true);

        let ptr = Box::into_raw(state);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
        let _ = hwnd_tx.send(hwnd as usize);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

unsafe fn show_context_menu(hwnd: HWND, state: &TrayThreadState) {
    let vis = state.pending_visual.lock().unwrap().clone();
    let menu = CreatePopupMenu();
    if menu.is_null() {
        return;
    }

    let add = |flags: u32, id: usize, text: &str| {
        let wide = to_wide_null(text);
        AppendMenuW(menu, flags, id, wide.as_ptr());
    };

    add(MF_STRING | MF_GRAYED, 0, &vis.menu_status);
    AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
    add(
        MF_STRING,
        ID_TOGGLE,
        if vis.is_active {
            "Отключить обход"
        } else {
            "Включить обход"
        },
    );
    add(MF_STRING, ID_AUTOPICK, "Подобрать стратегию…");
    add(MF_STRING, ID_UPDATE_CORE, "Проверить обновления");
    AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
    add(MF_STRING, ID_OPEN, "Открыть панель");
    add(MF_STRING, ID_EXIT, "Выход (выгрузить WinDivert)");

    let mut pt = POINT { x: 0, y: 0 };
    GetCursorPos(&mut pt);
    SetForegroundWindow(hwnd);
    let cmd = TrackPopupMenu(
        menu,
        TPM_RETURNCMD | TPM_NONOTIFY,
        pt.x,
        pt.y,
        0,
        hwnd,
        std::ptr::null(),
    ) as usize;
    PostMessageW(hwnd, WM_NULL, 0, 0);
    DestroyMenu(menu);

    match cmd {
        ID_TOGGLE => state.emit(TrayEvent::ToggleBypass),
        ID_AUTOPICK => state.request_show_window(TrayEvent::AutoPick),
        ID_UPDATE_CORE => state.request_show_window(TrayEvent::CheckUpdates),
        ID_OPEN => state.request_show_window(TrayEvent::ShowWindow),
        ID_EXIT => state.emit(TrayEvent::Exit),
        _ => {}
    }
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
    if raw == 0 {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let state = &mut *(raw as *mut TrayThreadState);

    match msg {
        WM_TRAY_UPDATE => {
            state.apply_visual(false);
            return 0;
        }
        WM_TRAY_QUIT => {
            state.delete_icon();
            DestroyWindow(hwnd);
            return 0;
        }
        WM_TRAY_CALLBACK => {
            match (lparam as u32) & 0xFFFF {
                WM_LBUTTONUP => state.handle_left_click(),
                WM_MBUTTONUP => state.emit(TrayEvent::ToggleBypass),
                WM_RBUTTONUP | WM_CONTEXTMENU => show_context_menu(hwnd, state),
                _ => {}
            }
            return 0;
        }
        WM_POWERBROADCAST => {
            if wparam == PBT_APMRESUMEAUTOMATIC || wparam == PBT_APMRESUMESUSPEND {
                state.emit(TrayEvent::SystemResume);
            }
            return 1;
        }
        WM_DESTROY => {
            let ptr = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            if ptr != 0 {
                let mut owned = Box::from_raw(ptr as *mut TrayThreadState);
                owned.delete_icon();
            }
            PostQuitMessage(0);
            return 0;
        }
        _ => {
            if state.taskbar_created != 0 && msg == state.taskbar_created {
                state.added = false;
                state.apply_visual(true);
                return 0;
            }
        }
    }

    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn encode_tip(text: &str, dest: &mut [u16; 128]) {
    dest.fill(0);
    let mut i = 0usize;
    for ch in text.chars() {
        let mut buf = [0u16; 2];
        let units = ch.encode_utf16(&mut buf);
        if i + units.len() >= 127 {
            break;
        }
        for &u in units.iter() {
            dest[i] = u;
            i += 1;
        }
    }
}

/// Procedurally generates a crisp 32x32 ARGB Win32 HICON matching our matte-obsidian LED identity.
fn create_status_hicon(state: EngineState) -> HICON {
    const SIZE: i32 = 32;
    let (ring, led, dim) = match state {
        EngineState::Running => (
            (0x22u8, 0xC5u8, 0x5Eu8, 0xAAu8),
            (0x22, 0xC5, 0x5E, 0xFF),
            (0x14, 0x53, 0x2D, 0xFF),
        ),
        EngineState::Starting | EngineState::Stopping | EngineState::Testing => (
            (0xF5, 0x9E, 0x0B, 0xAA),
            (0xF5, 0x9E, 0x0B, 0xFF),
            (0x92, 0x40, 0x0E, 0xFF),
        ),
        EngineState::Error => (
            (0xDC, 0x26, 0x26, 0xBB),
            (0xDC, 0x26, 0x26, 0xFF),
            (0x7F, 0x1D, 0x1D, 0xFF),
        ),
        EngineState::Stopped => (
            (0x8E, 0x8E, 0x93, 0x6E),
            (0x8E, 0x8E, 0x93, 0xFF),
            (0x48, 0x48, 0x4D, 0xFF),
        ),
    };

    unsafe {
        let mut bmi: BITMAPINFO = std::mem::zeroed();
        bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = SIZE;
        bmi.bmiHeader.biHeight = -SIZE; // top-down DIB
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB;

        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let color_bmp: HBITMAP = CreateDIBSection(
            std::ptr::null_mut(),
            &bmi,
            DIB_RGB_COLORS,
            &mut bits,
            std::ptr::null_mut(),
            0,
        );
        if color_bmp.is_null() || bits.is_null() {
            return std::ptr::null_mut();
        }

        let pixels = std::slice::from_raw_parts_mut(bits as *mut u8, (SIZE * SIZE * 4) as usize);
        let cx = 15.5f32;
        let cy = 15.5f32;

        for y in 0..SIZE {
            for x in 0..SIZE {
                let dx = x as f32 - cx;
                let dy = y as f32 - cy;
                let dist = (dx * dx + dy * dy).sqrt();
                let (r, g, b, a) = if dist <= 14.0 {
                    if dist >= 12.2 {
                        ring
                    } else {
                        (0x10, 0x10, 0x12, 0xFF)
                    }
                } else {
                    (0, 0, 0, 0)
                };
                let idx = ((y * SIZE + x) * 4) as usize;
                // Premultiplied BGRA for Windows 32bpp icon
                let af = a as u16;
                pixels[idx] = ((b as u16 * af) / 255) as u8;
                pixels[idx + 1] = ((g as u16 * af) / 255) as u8;
                pixels[idx + 2] = ((r as u16 * af) / 255) as u8;
                pixels[idx + 3] = a;
            }
        }

        // Crisp 3x3 LED dot-matrix cross inside
        let origins = [9i32, 14, 19];
        for (ri, &oy) in origins.iter().enumerate() {
            for (ci, &ox) in origins.iter().enumerate() {
                let is_cross = ri == 1 || ci == 1;
                if state == EngineState::Stopped && !is_cross {
                    continue;
                }
                let (r, g, b, a) = if is_cross { led } else { dim };
                for dy in 0..3 {
                    for dx in 0..3 {
                        let idx = (((oy + dy) * SIZE + (ox + dx)) * 4) as usize;
                        pixels[idx] = b;
                        pixels[idx + 1] = g;
                        pixels[idx + 2] = r;
                        pixels[idx + 3] = a;
                    }
                }
            }
        }

        let mask_bmp: HBITMAP = CreateBitmap(SIZE, SIZE, 1, 1, std::ptr::null());
        let ii = ICONINFO {
            fIcon: 1,
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask_bmp,
            hbmColor: color_bmp,
        };
        let hicon = CreateIconIndirect(&ii);
        DeleteObject(color_bmp as _);
        DeleteObject(mask_bmp as _);
        hicon
    }
}
