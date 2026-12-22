use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicU8, Ordering};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Shell::{
    DefSubclassProc, SetWindowSubclass, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP,
    NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CallNextHookEx, CreatePopupMenu, DestroyMenu, EnumThreadWindows,
    GetClientRect, GetCursorPos, GetWindowTextLengthW, IsWindowVisible, LoadCursorW, LoadIconW,
    PostMessageW, SetCursor, SetForegroundWindow, SetWindowsHookExW, ShowWindow, TrackPopupMenu,
    IDC_SIZENS, IDC_SIZEWE, IDI_APPLICATION, MF_STRING, MOUSEHOOKSTRUCT, SW_HIDE, SW_RESTORE,
    TPM_RETURNCMD, TPM_RIGHTBUTTON, WH_MOUSE, WM_APP, WM_CLOSE, WM_LBUTTONDBLCLK,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_RBUTTONUP,
};

const WM_TRAY_CALLBACK: u32 = WM_APP + 101;
const TRAY_ICON_ID: u32 = 1;
const MENU_SHOW: usize = 1001;
const MENU_EXIT: usize = 1002;

static MINIMIZE_TO_TRAY: AtomicBool = AtomicBool::new(true);
static FORCE_EXIT: AtomicBool = AtomicBool::new(false);
static TRAY_INSTALLED: AtomicBool = AtomicBool::new(false);

// 拖拽状态共享原子变量（单位：0.1 像素 / 0.1%）
static MAIN_HWND_RAW: AtomicIsize = AtomicIsize::new(0);
static MOUSE_HOOK_RAW: AtomicIsize = AtomicIsize::new(0);
static DRAG_MODE: AtomicU8 = AtomicU8::new(0); // 0=无, 1=左栏宽, 2=右栏宽, 3=左栏上下比例
static DRAG_DIRTY: AtomicBool = AtomicBool::new(false);
static DRAG_FINISHED: AtomicBool = AtomicBool::new(false);
static LEFT_W_X10: AtomicI32 = AtomicI32::new(2350);
static RIGHT_W_X10: AtomicI32 = AtomicI32::new(2800);
static TREE_PCT_X10: AtomicI32 = AtomicI32::new(580);
static SHOW_WIZARD_FLAG: AtomicBool = AtomicBool::new(true);
static SHOW_SETTINGS_FLAG: AtomicBool = AtomicBool::new(false);

fn default_left_w() -> f64 { 235.0 }
fn default_right_w() -> f64 { 280.0 }
fn default_tree_pct() -> f64 { 58.0 }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSettings {
    pub minimize_to_tray: bool,
    pub is_dark: bool,
    pub show_wizard: bool,
    #[serde(default = "default_left_w")]
    pub left_width: f64,
    #[serde(default = "default_right_w")]
    pub right_width: f64,
    #[serde(default = "default_tree_pct")]
    pub left_tree_pct: f64,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            minimize_to_tray: true,
            is_dark: false,
            show_wizard: true,
            left_width: default_left_w(),
            right_width: default_right_w(),
            left_tree_pct: default_tree_pct(),
        }
    }
}

fn settings_path() -> PathBuf {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("gcsp")
        .join("settings.json")
}

pub fn load_settings() -> AppSettings {
    let p = settings_path();
    let mut cfg = std::fs::read_to_string(&p)
        .ok()
        .and_then(|s| serde_json::from_str::<AppSettings>(&s).ok())
        .unwrap_or_default();
    cfg.left_width = cfg.left_width.clamp(170.0, 480.0);
    cfg.right_width = cfg.right_width.clamp(210.0, 480.0);
    cfg.left_tree_pct = cfg.left_tree_pct.clamp(25.0, 80.0);
    MINIMIZE_TO_TRAY.store(cfg.minimize_to_tray, Ordering::Relaxed);
    sync_layout_snapshot(&cfg, false);
    cfg
}

pub fn save_settings(cfg: &AppSettings) {
    MINIMIZE_TO_TRAY.store(cfg.minimize_to_tray, Ordering::Relaxed);
    let p = settings_path();
    if let Some(dir) = p.parent() { let _ = std::fs::create_dir_all(dir); }
    if let Ok(json) = serde_json::to_string_pretty(cfg) { let _ = std::fs::write(&p, json); }
}

pub fn sync_layout_snapshot(cfg: &AppSettings, show_settings: bool) {
    if DRAG_MODE.load(Ordering::Relaxed) == 0 {
        LEFT_W_X10.store((cfg.left_width * 10.0) as i32, Ordering::Relaxed);
        RIGHT_W_X10.store((cfg.right_width * 10.0) as i32, Ordering::Relaxed);
        TREE_PCT_X10.store((cfg.left_tree_pct * 10.0) as i32, Ordering::Relaxed);
    }
    SHOW_WIZARD_FLAG.store(cfg.show_wizard, Ordering::Relaxed);
    SHOW_SETTINGS_FLAG.store(show_settings, Ordering::Relaxed);
}

pub fn is_dragging() -> bool {
    DRAG_MODE.load(Ordering::Relaxed) != 0
}

/// 轮询读取边缘拖拽产生的最新尺寸：(left_w, right_w, tree_pct, finished)
pub fn poll_drag_update() -> Option<(f64, f64, f64, bool)> {
    let dirty = DRAG_DIRTY.swap(false, Ordering::AcqRel);
    let finished = DRAG_FINISHED.swap(false, Ordering::AcqRel);
    if dirty || finished {
        Some((
            LEFT_W_X10.load(Ordering::Relaxed) as f64 / 10.0,
            RIGHT_W_X10.load(Ordering::Relaxed) as f64 / 10.0,
            TREE_PCT_X10.load(Ordering::Relaxed) as f64 / 10.0,
            finished,
        ))
    } else {
        None
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe fn add_tray_icon(hwnd: HWND) {
    let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = TRAY_ICON_ID;
    nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    nid.uCallbackMessage = WM_TRAY_CALLBACK;
    nid.hIcon = unsafe { LoadIconW(std::ptr::null_mut(), IDI_APPLICATION) };
    let tip = to_wide("工程算盘 - 左键恢复窗口，右键菜单");
    let copy_len = tip.len().min(nid.szTip.len() - 1);
    nid.szTip[..copy_len].copy_from_slice(&tip[..copy_len]);
    unsafe { Shell_NotifyIconW(NIM_ADD, &nid) };
}

unsafe fn remove_tray_icon(hwnd: HWND) {
    let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = TRAY_ICON_ID;
    unsafe { Shell_NotifyIconW(NIM_DELETE, &nid) };
}

fn hit_test_edge(lx: f64, ly: f64, cw: f64, ch: f64) -> u8 {
    let pad = 8.0;
    let top_bar_end = if SHOW_SETTINGS_FLAG.load(Ordering::Relaxed) { 104.0 } else { 54.0 };
    let bot_bar_start = ch - 38.0;
    if ly < top_bar_end || ly > bot_bar_start {
        return 0;
    }
    let lw = LEFT_W_X10.load(Ordering::Relaxed) as f64 / 10.0;
    let rw = RIGHT_W_X10.load(Ordering::Relaxed) as f64 / 10.0;
    let pct = TREE_PCT_X10.load(Ordering::Relaxed) as f64 / 10.0;

    let left_edge_x = pad + lw + 3.0;
    if (lx - left_edge_x).abs() <= 7.0 {
        return 1;
    }
    if SHOW_WIZARD_FLAG.load(Ordering::Relaxed) {
        let right_edge_x = cw - pad - rw - 3.0;
        if (lx - right_edge_x).abs() <= 7.0 {
            return 2;
        }
    }
    if lx >= pad && lx <= pad + lw {
        let mid_h = (bot_bar_start - top_bar_end).max(80.0);
        let split_y = top_bar_end + mid_h * (pct / 100.0);
        if (ly - split_y).abs() <= 7.0 {
            return 3;
        }
    }
    0
}

unsafe extern "system" fn mouse_hook_proc(ncode: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let hook = MOUSE_HOOK_RAW.load(Ordering::Relaxed) as *mut core::ffi::c_void;
    if ncode >= 0 {
        let hwnd = MAIN_HWND_RAW.load(Ordering::Relaxed) as HWND;
        if !hwnd.is_null() && unsafe { IsWindowVisible(hwnd) } != 0 {
            let mh = lparam as *const MOUSEHOOKSTRUCT;
            if !mh.is_null() {
                let mut pt = unsafe { (*mh).pt };
                unsafe { ScreenToClient(hwnd, &mut pt) };
                let mut rc: RECT = unsafe { std::mem::zeroed() };
                unsafe { GetClientRect(hwnd, &mut rc) };
                let dpi = unsafe { GetDpiForWindow(hwnd) };
                let scale = if dpi >= 96 { dpi as f64 / 96.0 } else { 1.0 };
                let lx = pt.x as f64 / scale;
                let ly = pt.y as f64 / scale;
                let cw = (rc.right - rc.left) as f64 / scale;
                let ch = (rc.bottom - rc.top) as f64 / scale;
                let msg = wparam as u32;
                let mode = DRAG_MODE.load(Ordering::Relaxed);

                if msg == WM_LBUTTONDOWN && mode == 0 {
                    let hit = hit_test_edge(lx, ly, cw, ch);
                    if hit != 0 {
                        DRAG_MODE.store(hit, Ordering::SeqCst);
                        unsafe {
                            let cur = if hit == 3 { IDC_SIZENS } else { IDC_SIZEWE };
                            SetCursor(LoadCursorW(std::ptr::null_mut(), cur));
                        }
                        return 1;
                    }
                } else if msg == WM_MOUSEMOVE {
                    if mode != 0 {
                        let pad = 8.0;
                        let top_bar_end = if SHOW_SETTINGS_FLAG.load(Ordering::Relaxed) { 104.0 } else { 54.0 };
                        let bot_bar_start = ch - 38.0;
                        match mode {
                            1 => {
                                let new_lw = (lx - pad - 3.0).clamp(170.0, 480.0);
                                LEFT_W_X10.store((new_lw * 10.0) as i32, Ordering::Relaxed);
                            }
                            2 => {
                                let new_rw = (cw - pad - 3.0 - lx).clamp(210.0, 480.0);
                                RIGHT_W_X10.store((new_rw * 10.0) as i32, Ordering::Relaxed);
                            }
                            3 => {
                                let mid_h = (bot_bar_start - top_bar_end).max(80.0);
                                let pct = ((ly - top_bar_end) / mid_h * 100.0).clamp(25.0, 80.0);
                                TREE_PCT_X10.store((pct * 10.0) as i32, Ordering::Relaxed);
                            }
                            _ => {}
                        }
                        DRAG_DIRTY.store(true, Ordering::Release);
                        unsafe {
                            let cur = if mode == 3 { IDC_SIZENS } else { IDC_SIZEWE };
                            SetCursor(LoadCursorW(std::ptr::null_mut(), cur));
                        }
                        return 1;
                    } else {
                        let hit = hit_test_edge(lx, ly, cw, ch);
                        if hit != 0 {
                            unsafe {
                                let cur = if hit == 3 { IDC_SIZENS } else { IDC_SIZEWE };
                                SetCursor(LoadCursorW(std::ptr::null_mut(), cur));
                            }
                        }
                    }
                } else if msg == WM_LBUTTONUP && mode != 0 {
                    DRAG_MODE.store(0, Ordering::SeqCst);
                    DRAG_FINISHED.store(true, Ordering::Release);
                    return 1;
                }
            }
        }
    }
    unsafe { CallNextHookEx(hook, ncode, wparam, lparam) }
}

unsafe extern "system" fn tray_subclass_proc(
    hwnd: HWND, umsg: u32, wparam: WPARAM, lparam: LPARAM, _uid: usize, _ref: usize,
) -> LRESULT {
    if umsg == WM_CLOSE {
        if MINIMIZE_TO_TRAY.load(Ordering::Relaxed) && !FORCE_EXIT.load(Ordering::Relaxed) {
            unsafe { ShowWindow(hwnd, SW_HIDE) };
            return 0;
        } else {
            unsafe { remove_tray_icon(hwnd) };
        }
    } else if umsg == WM_TRAY_CALLBACK {
        let ev = lparam as u32;
        if ev == WM_LBUTTONUP || ev == WM_LBUTTONDBLCLK {
            unsafe { ShowWindow(hwnd, SW_RESTORE); SetForegroundWindow(hwnd); }
            return 0;
        } else if ev == WM_RBUTTONUP {
            unsafe {
                let menu = CreatePopupMenu();
                if !menu.is_null() {
                    let s_show = to_wide("显示工程算盘主窗口");
                    let s_exit = to_wide("彻底退出工程算盘");
                    AppendMenuW(menu, MF_STRING, MENU_SHOW, s_show.as_ptr());
                    AppendMenuW(menu, MF_STRING, MENU_EXIT, s_exit.as_ptr());
                    let mut pt = POINT { x: 0, y: 0 };
                    GetCursorPos(&mut pt);
                    SetForegroundWindow(hwnd);
                    let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, pt.x, pt.y, 0, hwnd, std::ptr::null());
                    DestroyMenu(menu);
                    if cmd == MENU_SHOW as i32 {
                        ShowWindow(hwnd, SW_RESTORE); SetForegroundWindow(hwnd);
                    } else if cmd == MENU_EXIT as i32 {
                        FORCE_EXIT.store(true, Ordering::SeqCst);
                        PostMessageW(hwnd, WM_CLOSE, 0, 0);
                    }
                }
            }
            return 0;
        }
    }
    unsafe { DefSubclassProc(hwnd, umsg, wparam, lparam) }
}

unsafe extern "system" fn enum_thread_wnd(hwnd: HWND, lparam: LPARAM) -> i32 {
    unsafe {
        if IsWindowVisible(hwnd) != 0 && GetWindowTextLengthW(hwnd) > 0 {
            let out_ptr = lparam as *mut HWND;
            if !out_ptr.is_null() { *out_ptr = hwnd; }
            return 0;
        }
    }
    1
}

pub fn install_tray_hook_on_ui() {
    if TRAY_INSTALLED.load(Ordering::Relaxed) { return; }
    unsafe {
        let tid = GetCurrentThreadId();
        let mut target: HWND = std::ptr::null_mut();
        EnumThreadWindows(tid, Some(enum_thread_wnd), (&mut target as *mut HWND) as LPARAM);
        if !target.is_null() && SetWindowSubclass(target, Some(tray_subclass_proc), 101, 0) != 0 {
            MAIN_HWND_RAW.store(target as isize, Ordering::SeqCst);
            let hhook = SetWindowsHookExW(WH_MOUSE, Some(mouse_hook_proc), std::ptr::null_mut(), tid);
            if !hhook.is_null() {
                MOUSE_HOOK_RAW.store(hhook as isize, Ordering::SeqCst);
            }
            add_tray_icon(target);
            TRAY_INSTALLED.store(true, Ordering::Relaxed);
        }
    }
}