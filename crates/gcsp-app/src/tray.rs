use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Shell::{
    DefSubclassProc, SetWindowSubclass, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP,
    NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, EnumThreadWindows, GetCursorPos,
    GetWindowTextLengthW, IsWindowVisible, LoadIconW, PostMessageW, SetForegroundWindow,
    ShowWindow, TrackPopupMenu, IDI_APPLICATION, MF_STRING, SW_HIDE, SW_RESTORE,
    TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_APP, WM_CLOSE, WM_LBUTTONDBLCLK, WM_LBUTTONUP,
    WM_RBUTTONUP,
};

const WM_TRAY_CALLBACK: u32 = WM_APP + 101;
const TRAY_ICON_ID: u32 = 1;
const MENU_SHOW: usize = 1001;
const MENU_EXIT: usize = 1002;

static MINIMIZE_TO_TRAY: AtomicBool = AtomicBool::new(true);
static FORCE_EXIT: AtomicBool = AtomicBool::new(false);
static TRAY_INSTALLED: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSettings {
    pub minimize_to_tray: bool,
    pub is_dark: bool,
    pub show_wizard: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            minimize_to_tray: true,
            is_dark: false,
            show_wizard: true,
        }
    }
}

fn settings_path() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("gcsp").join("settings.json")
}

pub fn load_settings() -> AppSettings {
    let p = settings_path();
    let cfg = std::fs::read_to_string(&p)
        .ok()
        .and_then(|s| serde_json::from_str::<AppSettings>(&s).ok())
        .unwrap_or_default();
    MINIMIZE_TO_TRAY.store(cfg.minimize_to_tray, Ordering::Relaxed);
    cfg
}

pub fn save_settings(cfg: &AppSettings) {
    MINIMIZE_TO_TRAY.store(cfg.minimize_to_tray, Ordering::Relaxed);
    let p = settings_path();
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(json) = serde_json::to_string_pretty(cfg) {
        let _ = std::fs::write(&p, json);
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

unsafe extern "system" fn tray_subclass_proc(
    hwnd: HWND,
    umsg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _uid_subclass: usize,
    _dw_ref_data: usize,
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
            unsafe {
                ShowWindow(hwnd, SW_RESTORE);
                SetForegroundWindow(hwnd);
            }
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
                    let cmd = TrackPopupMenu(
                        menu,
                        TPM_RETURNCMD | TPM_RIGHTBUTTON,
                        pt.x,
                        pt.y,
                        0,
                        hwnd,
                        std::ptr::null(),
                    );
                    DestroyMenu(menu);

                    if cmd == MENU_SHOW as i32 {
                        ShowWindow(hwnd, SW_RESTORE);
                        SetForegroundWindow(hwnd);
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
            if !out_ptr.is_null() {
                *out_ptr = hwnd;
            }
            return 0;
        }
    }
    1
}

/// 在 UI 线程上调用：查找当前窗口句柄并挂载托盘与 WM_CLOSE 拦截
pub fn install_tray_hook_on_ui() {
    if TRAY_INSTALLED.load(Ordering::Relaxed) {
        return;
    }
    unsafe {
        let tid = GetCurrentThreadId();
        let mut target: HWND = std::ptr::null_mut();
        EnumThreadWindows(tid, Some(enum_thread_wnd), (&mut target as *mut HWND) as LPARAM);
        if !target.is_null() {
            if SetWindowSubclass(target, Some(tray_subclass_proc), 101, 0) != 0 {
                add_tray_icon(target);
                TRAY_INSTALLED.store(true, Ordering::Relaxed);
            }
        }
    }
}