use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicU8, Ordering};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
use windows_sys::Win32::UI::Shell::{
    DefSubclassProc, SetWindowSubclass, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP,
    NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, EnumThreadWindows, GetClientRect, GetCursorPos,
    GetForegroundWindow, GetWindowTextW, IsWindowVisible, LoadCursorW, LoadIconW, PostMessageW,
    SetCursor, SetForegroundWindow, ShowWindow, TrackPopupMenu, IDC_SIZENS, IDC_SIZEWE,
    IDI_APPLICATION, MF_STRING, SW_HIDE, SW_RESTORE, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_APP,
    WM_CLOSE, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_RBUTTONUP,
};

const WM_TRAY_CALLBACK: u32 = WM_APP + 101;
const TRAY_ICON_ID: u32 = 1;
const MENU_SHOW: usize = 1001;
const MENU_EXIT: usize = 1002;

static MINIMIZE_TO_TRAY: AtomicBool = AtomicBool::new(true);
static FORCE_EXIT: AtomicBool = AtomicBool::new(false);
static TRAY_INSTALLED: AtomicBool = AtomicBool::new(false);

static MAIN_HWND_RAW: AtomicIsize = AtomicIsize::new(0);
// 0=无, 1=左栏宽↔, 2=右栏宽↔, 3=左栏上下↕, 4=计算式拓展窗高度↕
static DRAG_MODE: AtomicU8 = AtomicU8::new(0);
static PREV_LBTN: AtomicBool = AtomicBool::new(false);
static SHOW_WIZARD_FLAG: AtomicBool = AtomicBool::new(true);
static SHOW_SETTINGS_FLAG: AtomicBool = AtomicBool::new(false);
static SHOW_DETAIL_FLAG: AtomicBool = AtomicBool::new(true);

static LEFT_W_X10: AtomicI32 = AtomicI32::new(2350);
static RIGHT_W_X10: AtomicI32 = AtomicI32::new(2800);
static TREE_PCT_X10: AtomicI32 = AtomicI32::new(580);
static DETAIL_H_X10: AtomicI32 = AtomicI32::new(1500);

fn default_left_w() -> f64 { 235.0 }
fn default_right_w() -> f64 { 280.0 }
fn default_tree_pct() -> f64 { 58.0 }
fn default_detail_h() -> f64 { 150.0 }
fn default_true() -> bool { true }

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
    #[serde(default = "default_detail_h")]
    pub detail_height: f64,
    #[serde(default = "default_true")]
    pub show_detail_pane: bool,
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
            detail_height: default_detail_h(),
            show_detail_pane: true,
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
    let mut cfg = std::fs::read_to_string(settings_path())
        .ok()
        .and_then(|s| serde_json::from_str::<AppSettings>(&s).ok())
        .unwrap_or_default();
    cfg.left_width = cfg.left_width.clamp(160.0, 480.0);
    cfg.right_width = cfg.right_width.clamp(200.0, 480.0);
    cfg.left_tree_pct = cfg.left_tree_pct.clamp(22.0, 82.0);
    cfg.detail_height = cfg.detail_height.clamp(86.0, 380.0);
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
        DETAIL_H_X10.store((cfg.detail_height * 10.0) as i32, Ordering::Relaxed);
    }
    SHOW_WIZARD_FLAG.store(cfg.show_wizard, Ordering::Relaxed);
    SHOW_SETTINGS_FLAG.store(show_settings, Ordering::Relaxed);
    SHOW_DETAIL_FLAG.store(cfg.show_detail_pane, Ordering::Relaxed);
}

#[derive(Debug, Clone, Copy)]
pub struct DragTickResult {
    pub active_mode: u8,
    pub changed: Option<(f64, f64, f64, f64, bool)>, // (lw, rw, pct, detail_h, finished)
}

/// 跨 XAML Island 100% 可靠的边缘拖拽采样器（仅在本窗口处于前台时生效）
pub fn sample_edge_drag() -> DragTickResult {
    let hwnd = MAIN_HWND_RAW.load(Ordering::Relaxed) as HWND;
    if hwnd.is_null() {
        return DragTickResult { active_mode: 0, changed: None };
    }
    unsafe {
        if IsWindowVisible(hwnd) == 0 || GetForegroundWindow() != hwnd {
            PREV_LBTN.store(false, Ordering::Relaxed);
            if DRAG_MODE.swap(0, Ordering::Relaxed) != 0 {
                return DragTickResult { active_mode: 0, changed: None };
            }
            return DragTickResult { active_mode: 0, changed: None };
        }

        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        ScreenToClient(hwnd, &mut pt);
        let mut rc: RECT = std::mem::zeroed();
        GetClientRect(hwnd, &mut rc);
        let dpi = GetDpiForWindow(hwnd);
        let scale = if dpi >= 96 { dpi as f64 / 96.0 } else { 1.0 };

        let lx = pt.x as f64 / scale;
        let ly = pt.y as f64 / scale;
        let cw = (rc.right - rc.left) as f64 / scale;
        let ch = (rc.bottom - rc.top) as f64 / scale;

        let lbtn = (GetAsyncKeyState(VK_LBUTTON as i32) as u16 & 0x8000) != 0;
        let prev = PREV_LBTN.swap(lbtn, Ordering::Relaxed);
        let just_down = lbtn && !prev;

        let pad = 8.0;
        let top_end = if SHOW_SETTINGS_FLAG.load(Ordering::Relaxed) { 104.0 } else { 54.0 };
        let bot_start = ch - 36.0;
        let lw = LEFT_W_X10.load(Ordering::Relaxed) as f64 / 10.0;
        let rw = RIGHT_W_X10.load(Ordering::Relaxed) as f64 / 10.0;
        let pct = TREE_PCT_X10.load(Ordering::Relaxed) as f64 / 10.0;
        let dh = DETAIL_H_X10.load(Ordering::Relaxed) as f64 / 10.0;
        let show_wiz = SHOW_WIZARD_FLAG.load(Ordering::Relaxed);
        let show_det = SHOW_DETAIL_FLAG.load(Ordering::Relaxed);

        let mut mode = DRAG_MODE.load(Ordering::Relaxed);
        let mut hit = 0u8;

        if ly >= top_end && ly <= bot_start {
            // 1. 左栏与中表分隔条 ↔
            let left_edge_x = pad + lw + 4.0;
            if (lx - left_edge_x).abs() <= 10.0 {
                hit = 1;
            }
            // 2. 中表与右栏分隔条 ↔
            if hit == 0 && show_wiz {
                let right_edge_x = cw - pad - rw - 4.0;
                if (lx - right_edge_x).abs() <= 10.0 {
                    hit = 2;
                }
            }
            // 3. 左栏上下（目录树 / 常用常量）分隔条 ↕
            if hit == 0 && lx >= pad && lx <= pad + lw {
                let mid_h = (bot_start - top_end).max(100.0);
                let split_y = top_end + mid_h * (pct / 100.0);
                if (ly - split_y).abs() <= 10.0 {
                    hit = 3;
                }
            }
            // 4. 中间表格与「计算式拓展窗口」分隔条 ↕
            let center_left = pad + lw + 10.0;
            let center_right = if show_wiz { cw - pad - rw - 10.0 } else { cw - pad };
            if hit == 0 && show_det && lx >= center_left && lx <= center_right {
                let det_top_edge = bot_start - dh - 4.0;
                if (ly - det_top_edge).abs() <= 10.0 {
                    hit = 4;
                }
            }
        }

        if mode == 0 && just_down && hit != 0 {
            mode = hit;
            DRAG_MODE.store(mode, Ordering::Relaxed);
        }

        if mode != 0 {
            let cur = if mode == 3 || mode == 4 { IDC_SIZENS } else { IDC_SIZEWE };
            SetCursor(LoadCursorW(std::ptr::null_mut(), cur));

            let mut new_lw = lw;
            let mut new_rw = rw;
            let mut new_pct = pct;
            let mut new_dh = dh;

            match mode {
                1 => new_lw = (lx - pad - 4.0).clamp(160.0, 480.0),
                2 => new_rw = (cw - pad - 4.0 - lx).clamp(200.0, 480.0),
                3 => {
                    let mid_h = (bot_start - top_end).max(100.0);
                    new_pct = ((ly - top_end) / mid_h * 100.0).clamp(22.0, 82.0);
                }
                4 => {
                    let max_dh = ((bot_start - top_end) * 0.65).clamp(160.0, 420.0);
                    new_dh = (bot_start - ly - 4.0).clamp(86.0, max_dh);
                }
                _ => {}
            }

            LEFT_W_X10.store((new_lw * 10.0) as i32, Ordering::Relaxed);
            RIGHT_W_X10.store((new_rw * 10.0) as i32, Ordering::Relaxed);
            TREE_PCT_X10.store((new_pct * 10.0) as i32, Ordering::Relaxed);
            DETAIL_H_X10.store((new_dh * 10.0) as i32, Ordering::Relaxed);

            if !lbtn {
                DRAG_MODE.store(0, Ordering::Relaxed);
                return DragTickResult {
                    active_mode: 0,
                    changed: Some((new_lw, new_rw, new_pct, new_dh, true)),
                };
            }
            return DragTickResult {
                active_mode: mode,
                changed: Some((new_lw, new_rw, new_pct, new_dh, false)),
            };
        }

        if hit != 0 {
            let cur = if hit == 3 || hit == 4 { IDC_SIZENS } else { IDC_SIZEWE };
            SetCursor(LoadCursorW(std::ptr::null_mut(), cur));
        }

        DragTickResult { active_mode: hit, changed: None }
    }
}

fn to_wide(s: &str) -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() }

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
        if IsWindowVisible(hwnd) != 0 {
            let mut buf = [0u16; 256];
            let len = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
            if len > 0 {
                let title = String::from_utf16_lossy(&buf[..len as usize]);
                if title.contains("工程算盘") {
                    let out_ptr = lparam as *mut HWND;
                    if !out_ptr.is_null() { *out_ptr = hwnd; }
                    return 0;
                }
            }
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
            add_tray_icon(target);
            TRAY_INSTALLED.store(true, Ordering::Relaxed);
        }
    }
}