use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{
    AtomicBool, AtomicI8, AtomicI32, AtomicIsize, AtomicU8, AtomicU64, Ordering,
};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
use windows_sys::Win32::Graphics::Gdi::{
    CreateSolidBrush, DeleteObject, InvalidateRect, LockWindowUpdate, ScreenToClient,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::SystemInformation::GetTickCount64;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput,
    VK_LBUTTON, VK_MBUTTON, VK_TAB,
};
use windows_sys::Win32::UI::Shell::{
    DefSubclassProc, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
    SetWindowSubclass, Shell_NotifyIconW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CallNextHookEx, CreatePopupMenu, DestroyMenu, EnumThreadWindows,
    GCLP_HBRBACKGROUND, GetClientRect, GetCursorPos, GetForegroundWindow, GetWindowTextW,
    IDC_SIZENS, IDC_SIZEWE, IDI_APPLICATION, IsWindowVisible, LoadCursorW, LoadIconW, MF_STRING,
    MSG, PM_REMOVE, PostMessageW, SW_HIDE, SW_RESTORE, SetClassLongPtrW, SetCursor,
    SetForegroundWindow, SetWindowsHookExW, ShowWindow, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    TrackPopupMenu, WH_GETMESSAGE, WH_MOUSE_LL, WM_APP, WM_CLOSE, WM_KEYDOWN, WM_LBUTTONDBLCLK,
    WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MOUSEWHEEL, WM_NULL, WM_RBUTTONUP,
};

const WM_TRAY_CALLBACK: u32 = WM_APP + 101;
const TRAY_ICON_ID: u32 = 1;
const MENU_SHOW: usize = 1001;
const MENU_EXIT: usize = 1002;

static MINIMIZE_TO_TRAY: AtomicBool = AtomicBool::new(true);
static FORCE_EXIT: AtomicBool = AtomicBool::new(false);
static TRAY_INSTALLED: AtomicBool = AtomicBool::new(false);
static MAIN_HWND_RAW: AtomicIsize = AtomicIsize::new(0);
static DRAG_MODE: AtomicU8 = AtomicU8::new(0);
static PREV_LBTN: AtomicBool = AtomicBool::new(false);

// beta.19 滚轮/键盘：WH_GETMESSAGE 线程钩子（只挂界面线程，子窗口
// 消息也能截到；WinUI 3 鼠标输入发给内部子窗口，顶层子类化收不到，
// 这是旧滚轮无效的根因，评审 beta.17）。截 WM_POINTERWHEEL/
// WM_MOUSEWHEEL 与 WM_KEYDOWN，仅当画布激活且光标在画布矩形内才
// 消费（消息改 WM_NULL，右栏不跟着滚、按键不落到按钮）；否则放行。
// 事件经原子队列由后台轮询送回 UI。
const WM_POINTERWHEEL: u32 = 0x024E;
static WHEEL_CANVAS_ACTIVE: AtomicBool = AtomicBool::new(false);
// 画布矩形（客户区 DIP）：由 app 在指针移动时用 window_x-x/window_y-y
// 动态记录左上角，不再写死 ly>=140 的近似区域
static CANVAS_X0_X10: AtomicI32 = AtomicI32::new(0);
static CANVAS_Y0_X10: AtomicI32 = AtomicI32::new(0);
static CANVAS_W_X10: AtomicI32 = AtomicI32::new(8000);
static CANVAS_H_X10: AtomicI32 = AtomicI32::new(5000);
static CANVAS_RECT_KNOWN: AtomicBool = AtomicBool::new(false);
static WHEEL_DELTA_ACC: AtomicI32 = AtomicI32::new(0);
static WHEEL_CURSOR_X10: AtomicI32 = AtomicI32::new(0);
static WHEEL_CURSOR_Y10: AtomicI32 = AtomicI32::new(0);
static WHEEL_SEQ: AtomicU64 = AtomicU64::new(0);
// 键盘队列：光标在画布内时的 WM_KEYDOWN 虚拟键码（单槽+序号，
// 轮询 60ms 内连按只保留最后一次，缩放/平移连按由系统重复消息补）
static KEY_PENDING: AtomicI32 = AtomicI32::new(0);
static INPUT_HOOK_INSTALLED: AtomicBool = AtomicBool::new(false);
static MOUSE_LL_INSTALLED: AtomicBool = AtomicBool::new(false);
static HOOK_INSTALL_TRIES: AtomicU64 = AtomicU64::new(0);
static WHEEL_SEEN: AtomicU64 = AtomicU64::new(0);
static WHEEL_ACCEPTED: AtomicU64 = AtomicU64::new(0);
static WHEEL_LAST_DELTA: AtomicI32 = AtomicI32::new(0);
static MIDDLE_SEEN: AtomicU64 = AtomicU64::new(0);
static PREV_MBTN: AtomicBool = AtomicBool::new(false);
static WHEEL_LAST_TICK: AtomicU64 = AtomicU64::new(0);
/// 上次接受滚轮的来源（1=GETMESSAGE 2=MOUSE_LL）与光标位置：
/// 双钩子去重只认「不同来源 + 同 delta + 同光标 + 25ms 内」
/// 的同一物理事件。旧版先覆盖 WHEEL_LAST_DELTA 再与之比较
/// 恒相等，25ms 内任何合法滚轮（快滚/高精度滚轮）都被误杀，
/// 缩放步进忽有忽无、停稳计时被误触发，是残余闪烁源之一。
static WHEEL_LAST_SOURCE: AtomicU8 = AtomicU8::new(0);
static WHEEL_LAST_CURSOR_X10: AtomicI32 = AtomicI32::new(0);
static WHEEL_LAST_CURSOR_Y10: AtomicI32 = AtomicI32::new(0);
static MIDDLE_LAST_X10: AtomicI32 = AtomicI32::new(0);
static MIDDLE_LAST_Y10: AtomicI32 = AtomicI32::new(0);

/// 输入诊断（状态栏/诊断包）：钩子安装与滚轮/中键计数，实机定位用
pub fn input_diagnostics() -> String {
    format!(
        "钩子[尝试{} GETMESSAGE{} MOUSE_LL{} 窗口{} 画布激活{} 矩形已知{}] 滚轮[见{} 受{} 最近delta{}] 中键[见{}]",
        HOOK_INSTALL_TRIES.load(Ordering::Relaxed),
        if INPUT_HOOK_INSTALLED.load(Ordering::Relaxed) {
            "✓"
        } else {
            "✗"
        },
        if MOUSE_LL_INSTALLED.load(Ordering::Relaxed) {
            "✓"
        } else {
            "✗"
        },
        if MAIN_HWND_RAW.load(Ordering::Relaxed) != 0 {
            "✓"
        } else {
            "✗"
        },
        if WHEEL_CANVAS_ACTIVE.load(Ordering::Relaxed) {
            "✓"
        } else {
            "✗"
        },
        if CANVAS_RECT_KNOWN.load(Ordering::Relaxed) {
            "✓"
        } else {
            "✗"
        },
        WHEEL_SEEN.load(Ordering::Relaxed),
        WHEEL_ACCEPTED.load(Ordering::Relaxed),
        WHEEL_LAST_DELTA.load(Ordering::Relaxed),
        MIDDLE_SEEN.load(Ordering::Relaxed),
    )
}

/// app 每帧发布画布是否激活与尺寸（DIP）；左上角由指针事件动态记录
pub fn set_wheel_canvas(active: bool, canvas_w_dip: f64, canvas_h_dip: f64) {
    WHEEL_CANVAS_ACTIVE.store(active, Ordering::Relaxed);
    CANVAS_W_X10.store((canvas_w_dip * 10.0) as i32, Ordering::Relaxed);
    CANVAS_H_X10.store((canvas_h_dip * 10.0) as i32, Ordering::Relaxed);
}

/// 指针在画布上移动时记录画布左上角（客户区 DIP）：
/// window_x - x、window_y - y（评审 beta.17 配套改法）
pub fn note_canvas_origin(x0_dip: f64, y0_dip: f64) {
    CANVAS_X0_X10.store((x0_dip * 10.0) as i32, Ordering::Relaxed);
    CANVAS_Y0_X10.store((y0_dip * 10.0) as i32, Ordering::Relaxed);
    CANVAS_RECT_KNOWN.store(true, Ordering::Relaxed);
}

/// 光标（客户区 DIP）是否落在已记录的画布矩形内
fn cursor_in_canvas(lx: f64, ly: f64) -> bool {
    if !CANVAS_RECT_KNOWN.load(Ordering::Relaxed) {
        // 矩形未记录（指针还没在画布上移动过）时不再一律拒绝：
        // 画布激活即接受，缩放中心用光标坐标钳制（旧逻辑此处恒
        // false，是滚轮无反应的一个断点）
        return WHEEL_CANVAS_ACTIVE.load(Ordering::Relaxed);
    }
    let x0 = CANVAS_X0_X10.load(Ordering::Relaxed) as f64 / 10.0;
    let y0 = CANVAS_Y0_X10.load(Ordering::Relaxed) as f64 / 10.0;
    let w = CANVAS_W_X10.load(Ordering::Relaxed) as f64 / 10.0;
    let h = CANVAS_H_X10.load(Ordering::Relaxed) as f64 / 10.0;
    lx >= x0 && lx <= x0 + w && ly >= y0 && ly <= y0 + h
}

/// 当前光标客户区 DIP 坐标（主窗口为前台时），否则 None
fn cursor_client_dip() -> Option<(f64, f64)> {
    let hwnd = MAIN_HWND_RAW.load(Ordering::Relaxed) as HWND;
    if hwnd.is_null() {
        return None;
    }
    unsafe {
        if GetForegroundWindow() != hwnd {
            return None;
        }
        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        if ScreenToClient(hwnd, &mut pt) == 0 {
            return None;
        }
        let dpi = GetDpiForWindow(hwnd);
        let scale = if dpi >= 96 { dpi as f64 / 96.0 } else { 1.0 };
        Some((pt.x as f64 / scale, pt.y as f64 / scale))
    }
}

/// 处理一条滚轮消息：光标在画布内则累积 delta+光标位置并返回 true（消费）
/// source: 1=WH_GETMESSAGE 2=WH_MOUSE_LL（双钩子去重用）
fn push_wheel(wparam: WPARAM, lparam: LPARAM, source: u8) -> bool {
    WHEEL_SEEN.fetch_add(1, Ordering::Relaxed);
    let delta = ((wparam >> 16) & 0xffff) as u16 as i16 as i32;
    if delta == 0 {
        return false;
    }
    // lparam 为屏幕坐标；换算到主窗口客户区 DIP 与画布矩形比对
    let hwnd = MAIN_HWND_RAW.load(Ordering::Relaxed) as HWND;
    if hwnd.is_null() {
        return false;
    }
    let mut pt = POINT {
        x: (lparam & 0xffff) as u16 as i16 as i32,
        y: ((lparam >> 16) & 0xffff) as u16 as i16 as i32,
    };
    unsafe {
        if GetForegroundWindow() != hwnd || ScreenToClient(hwnd, &mut pt) == 0 {
            return false;
        }
        let dpi = GetDpiForWindow(hwnd);
        let scale = if dpi >= 96 { dpi as f64 / 96.0 } else { 1.0 };
        let (lx, ly) = (pt.x as f64 / scale, pt.y as f64 / scale);
        if !cursor_in_canvas(lx, ly) {
            return false;
        }
        // 双钩子去重：仅不同来源在 25ms 内报同 delta+同光标
        // 才判同一物理滚轮；同源连续滚轮一律接受累积。
        let now = GetTickCount64();
        let last_tick = WHEEL_LAST_TICK.load(Ordering::SeqCst);
        let dup = WHEEL_LAST_SOURCE.load(Ordering::Relaxed) != 0
            && WHEEL_LAST_SOURCE.load(Ordering::Relaxed) != source
            && now.saturating_sub(last_tick) < 25
            && WHEEL_LAST_DELTA.load(Ordering::Relaxed) == delta
            && (WHEEL_LAST_CURSOR_X10.load(Ordering::Relaxed) - (lx * 10.0) as i32).abs() <= 2
            && (WHEEL_LAST_CURSOR_Y10.load(Ordering::Relaxed) - (ly * 10.0) as i32).abs() <= 2;
        if dup {
            return true;
        }
        WHEEL_LAST_TICK.store(now, Ordering::SeqCst);
        WHEEL_LAST_SOURCE.store(source, Ordering::Relaxed);
        WHEEL_LAST_CURSOR_X10.store((lx * 10.0) as i32, Ordering::Relaxed);
        WHEEL_LAST_CURSOR_Y10.store((ly * 10.0) as i32, Ordering::Relaxed);
        WHEEL_LAST_DELTA.store(delta, Ordering::Relaxed);
        WHEEL_DELTA_ACC.fetch_add(delta, Ordering::SeqCst);
        WHEEL_CURSOR_X10.store((lx * 10.0) as i32, Ordering::Relaxed);
        WHEEL_CURSOR_Y10.store((ly * 10.0) as i32, Ordering::Relaxed);
        WHEEL_SEQ.fetch_add(1, Ordering::Relaxed);
        WHEEL_ACCEPTED.fetch_add(1, Ordering::Relaxed);
        true
    }
}

/// WH_GETMESSAGE 线程钩子：截子窗口的滚轮/键盘消息（评审 beta.17）
unsafe extern "system" fn input_hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code >= 0 && wp as u32 == PM_REMOVE {
        let msg = unsafe { &mut *(lp as *mut MSG) };
        // beta.32 全局快捷键 Ctrl+S 保存 / Ctrl+Z 逐步撤销 /
        // Ctrl+Y 重做：不依赖画布激活/光标位置，编码 vk+0x10000
        // 走既有键盘队列。输入框内 Ctrl+Z 也走工程撤销（一步）。
        if msg.message == WM_KEYDOWN
            && matches!(msg.wParam as i32, 0x53 | 0x5A | 0x59)
            && (unsafe { GetAsyncKeyState(0x11) } as u16 & 0x8000) != 0
        {
            KEY_PENDING.store(msg.wParam as i32 + 0x10000, Ordering::SeqCst);
            msg.message = WM_NULL;
            return unsafe { CallNextHookEx(std::ptr::null_mut(), code, wp, lp) };
        }
        if !WHEEL_CANVAS_ACTIVE.load(Ordering::Relaxed) {
            return unsafe { CallNextHookEx(std::ptr::null_mut(), code, wp, lp) };
        }
        if (msg.message == WM_POINTERWHEEL || msg.message == WM_MOUSEWHEEL)
            && push_wheel(msg.wParam, msg.lParam, 1)
        {
            msg.message = WM_NULL; // 已处理，右栏不跟着滚
        } else if msg.message == WM_KEYDOWN {
            // 仅光标在画布内时接管快捷键，不用先点画布获焦；
            // 输入框打字时光标通常不在画布上，不受影响
            if let Some((lx, ly)) = cursor_client_dip() {
                if cursor_in_canvas(lx, ly) {
                    KEY_PENDING.store(msg.wParam as i32, Ordering::SeqCst);
                    msg.message = WM_NULL;
                }
            }
        }
    }
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wp, lp) }
}

#[repr(C)]
struct MsllHookStruct {
    pt: POINT,
    mouse_data: u32,
    flags: u32,
    time: u32,
    extra: usize,
}
/// WH_MOUSE_LL 低级鼠标钩子：不依赖 WinUI 子窗口消息分发，滚轮/中键
/// 必达（GETMESSAGE 钩子在 WinUI 指针管线下可能截不到滚轮）。
/// 只记录不吞消息（返回 CallNextHookEx），避免影响其他应用。
unsafe extern "system" fn mouse_ll_hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code >= 0 && WHEEL_CANVAS_ACTIVE.load(Ordering::Relaxed) {
        let info = unsafe { &*(lp as *const MsllHookStruct) };
        if wp as u32 == WM_MOUSEWHEEL {
            let delta = ((info.mouse_data >> 16) & 0xffff) as u16 as i16 as i32;
            let lparam =
                ((info.pt.y as u32 & 0xffff) << 16 | (info.pt.x as u32 & 0xffff)) as LPARAM;
            // 复用 push_wheel 的坐标换算/画布判定（wparam 高字=delta）
            push_wheel(((delta as u32 & 0xffff) << 16) as WPARAM, lparam, 2);
        } else if wp as u32 == WM_MBUTTONDOWN {
            MIDDLE_SEEN.fetch_add(1, Ordering::Relaxed);
        }
    }
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wp, lp) }
}

/// 取走待处理键盘虚拟键码，无则 None
pub fn take_key_event() -> Option<i32> {
    let k = KEY_PENDING.swap(0, Ordering::SeqCst);
    if k == 0 { None } else { Some(k) }
}

/// 取走累积的滚轮事件 (总delta, 光标客户区DIP坐标)，无则 None
pub fn take_wheel_event() -> Option<(i32, f64, f64)> {
    let delta = WHEEL_DELTA_ACC.swap(0, Ordering::SeqCst);
    if delta == 0 {
        return None;
    }
    Some((
        delta,
        WHEEL_CURSOR_X10.load(Ordering::Relaxed) as f64 / 10.0,
        WHEEL_CURSOR_Y10.load(Ordering::Relaxed) as f64 / 10.0,
    ))
}
pub fn wheel_pending() -> bool {
    WHEEL_DELTA_ACC.load(Ordering::Relaxed) != 0
}

static SHOW_WIZARD_FLAG: AtomicBool = AtomicBool::new(true);
/// 窄屏派生可见性覆盖（app 每帧发布 effective 值）：-1=未发布（用
/// SHOW_WIZARD_FLAG），0=窄屏自动折叠，1=显示。用户 settings 不被改写，
/// 拖拽命中判定与画面一致，避免抓到已折叠的右栏分隔条。
static EFFECTIVE_WIZARD_VISIBLE: AtomicI8 = AtomicI8::new(-1);

pub fn set_effective_wizard_visible(visible: bool) {
    EFFECTIVE_WIZARD_VISIBLE.store(if visible { 1 } else { 0 }, Ordering::Relaxed);
}
static SHOW_SETTINGS_FLAG: AtomicBool = AtomicBool::new(false);
static SHOW_DETAIL_FLAG: AtomicBool = AtomicBool::new(true);

static LEFT_W_X10: AtomicI32 = AtomicI32::new(2250);
static RIGHT_W_X10: AtomicI32 = AtomicI32::new(2800);
static TREE_PCT_X10: AtomicI32 = AtomicI32::new(580);
static DETAIL_H_X10: AtomicI32 = AtomicI32::new(1280);

fn def_left() -> f64 {
    225.0
}
fn def_right() -> f64 {
    280.0
}
fn def_pct() -> f64 {
    58.0
}
fn def_det() -> f64 {
    128.0
}
fn def_true() -> bool {
    true
}
fn def_false() -> bool {
    false
}
fn def_row_h() -> f64 {
    // 与 main.rs MIN_ROW_H/标准档一致：低于 34 行内容会压缩溢出重叠
    36.0
}
fn def_cols() -> [f64; 6] {
    [78.0, 220.0, 320.0, 86.0, 104.0, 82.0]
} // v1.2.0: 单位列默认 86px，避免 m³ 下拉框被裁切

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSettings {
    pub minimize_to_tray: bool,
    pub is_dark: bool,
    pub show_wizard: bool,
    #[serde(default = "def_left")]
    pub left_width: f64,
    #[serde(default = "def_right")]
    pub right_width: f64,
    #[serde(default = "def_pct")]
    pub left_tree_pct: f64,
    #[serde(default = "def_det")]
    pub detail_height: f64,
    #[serde(default = "def_true")]
    pub show_detail_pane: bool,
    #[serde(default = "def_row_h")]
    pub row_height: f64,
    #[serde(default = "def_cols")]
    pub col_widths: [f64; 6], // 编号/名称/公式/单位/工程量/引用代码 (备注列自适应)
    /// beta.33 常用常量默认折叠（旧设置已存 true 的保留用户选择）
    #[serde(default = "def_false")]
    pub show_constants: bool,
    /// v1.2.0 引用代码列默认隐藏（更多▾列开关可开，宽度让给备注）
    #[serde(default = "def_false")]
    pub show_ref_col: bool,
    #[serde(default = "def_true")]
    pub show_source_col: bool,
    #[serde(default = "def_true")]
    pub show_note_col: bool,
    /// beta.36 备注列宽（拖公式列右界时与备注列互换宽度写入）；
    /// 0=自动（宽屏 160/窄屏 110），旧设置无此字段默认 0。
    #[serde(default)]
    pub note_col_width: f64,
    /// beta.37 公式/件数/来源/状态列宽：0=自动（公式=剩余宽、
    /// 件数 64、来源 150/104、状态 92/72）。拖件数往后任一列界
    /// 时公式宽先固化为当前剩余宽写入 formula_col_width，此后
    /// 各列界拖动 1:1 跟随光标（旧版公式列吸收增量，件数后列
    /// 界不动、列向左长，看似拖拽方向反了）。旧设置无字段默认 0。
    #[serde(default)]
    pub formula_col_width: f64,
    #[serde(default)]
    pub count_col_width: f64,
    #[serde(default)]
    pub source_col_width: f64,
    #[serde(default)]
    pub status_col_width: f64,
    /// beta.9 拖拽预览线：true=拖分隔条时内容区冻结、只显示预览线
    /// 目标值，松手才应用布局；false=beta.8 实时跟随。旧设置文件
    /// 无此字段时默认 true。
    #[serde(default = "def_true")]
    pub drag_preview_line: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            minimize_to_tray: true,
            is_dark: false,
            show_wizard: true,
            left_width: def_left(),
            right_width: def_right(),
            left_tree_pct: def_pct(),
            detail_height: def_det(),
            show_detail_pane: true,
            row_height: def_row_h(),
            col_widths: def_cols(),
            show_constants: false,
            show_ref_col: false,
            show_source_col: true,
            show_note_col: true,
            note_col_width: 0.0,
            formula_col_width: 0.0,
            count_col_width: 0.0,
            source_col_width: 0.0,
            status_col_width: 0.0,
            drag_preview_line: true,
        }
    }
}

fn settings_path() -> PathBuf {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("squirrel_qty")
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
    // 行高下限 34（main.rs MIN_ROW_H）：旧设置存的 28/30 在此钳回，避免行内容重叠
    cfg.row_height = cfg.row_height.clamp(34.0, 56.0);
    // beta.4 小屏列宽下限/上限保护
    let col_mins = [56.0, 110.0, 180.0, 86.0, 78.0, 64.0];
    let col_maxs = [140.0, 360.0, 680.0, 140.0, 180.0, 140.0];
    for i in 0..6 {
        cfg.col_widths[i] = cfg.col_widths[i].clamp(col_mins[i], col_maxs[i]);
    }
    // beta.36 备注列宽：0=自动，非 0 钳到拖宽范围
    if cfg.note_col_width > 0.0 {
        cfg.note_col_width = cfg.note_col_width.clamp(80.0, 420.0);
    }
    // beta.37 新增列宽：0=自动，非 0 钳到拖宽范围
    if cfg.formula_col_width > 0.0 {
        cfg.formula_col_width = cfg.formula_col_width.clamp(220.0, 1400.0);
    }
    if cfg.count_col_width > 0.0 {
        cfg.count_col_width = cfg.count_col_width.clamp(44.0, 120.0);
    }
    if cfg.source_col_width > 0.0 {
        cfg.source_col_width = cfg.source_col_width.clamp(70.0, 320.0);
    }
    if cfg.status_col_width > 0.0 {
        cfg.status_col_width = cfg.status_col_width.clamp(64.0, 180.0);
    }
    MINIMIZE_TO_TRAY.store(cfg.minimize_to_tray, Ordering::Relaxed);
    sync_layout_snapshot(&cfg, false);
    cfg
}

/// beta.8 主题切换防闪白：先把原生窗口（标题栏/边框/DWM 合成层）
/// 同步到目标主题并失效重绘，再由 app 翻转调色板整树重建，
/// 避免深色内容配浅色标题栏/白帧的中间态。
pub fn sync_native_theme(is_dark: bool, freeze: bool) {
    let hwnd = MAIN_HWND_RAW.load(Ordering::Relaxed) as HWND;
    if hwnd.is_null() {
        return;
    }
    unsafe {
        let v: i32 = if is_dark { 1 } else { 0 };
        // Win10 22H2 兼容：属性20(20H1+)失败时回退19(1809-1909)，均失败忽略不阻启动
        let hr = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
            &v as *const i32 as *const core::ffi::c_void,
            core::mem::size_of::<i32>() as u32,
        );
        if hr < 0 {
            let _ = DwmSetWindowAttribute(
                hwnd,
                19,
                &v as *const i32 as *const core::ffi::c_void,
                core::mem::size_of::<i32>() as u32,
            );
        }
        // beta.12 冻结一帧：先把窗口类背景刷设为目标主题底色并锁定
        // 更新，整树重建期间擦除背景即为目标色，不再闪白/残影；
        // 解锁由 app 在下一帧 view 后调用 unfreeze_frame。
        let (r, g, b): (u32, u32, u32) = if is_dark {
            (22, 24, 29)
        } else {
            (244, 246, 249)
        };
        let brush = CreateSolidBrush(r | (g << 8) | (b << 16));
        if !brush.is_null() {
            let old = SetClassLongPtrW(hwnd, GCLP_HBRBACKGROUND, brush as isize);
            if old != 0 {
                let _ = DeleteObject(old as *mut core::ffi::c_void);
            }
        }
        if freeze {
            let _ = LockWindowUpdate(hwnd);
        }
        // beta.33 深色白闪：erase=0 不擦除背景（旧 erase=1 先擦成
        // 白/类背景再重绘，子窗口逐个擦除即整屏白闪）；类背景刷
        // 已先设为目标主题色，冻结帧期间保留旧帧，解锁后整树新帧。
        let _ = InvalidateRect(hwnd, std::ptr::null(), 0);
    }
}

/// 解锁 sync_native_theme 的冻结帧（主题切换后下一帧调用）。
pub fn unfreeze_frame() {
    unsafe {
        let _ = LockWindowUpdate(std::ptr::null_mut());
    }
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
    pub changed: Option<(f64, f64, f64, f64, bool)>,
    /// 累积滚轮事件 (delta, 光标客户区DIP x, y)
    pub wheel: Option<(i32, f64, f64)>,
    /// 光标在画布内时的键盘虚拟键码（WH_GETMESSAGE 钩子截获）
    pub key: Option<i32>,
    /// 中键拖拽平移增量 DIP（GetAsyncKeyState 轮询，不依赖 WinUI 指针事件）；(dx,dy,按下中)
    pub middle_pan: Option<(f64, f64, bool)>,
    /// 窗口客户区尺寸（DIP，已除 DPI 缩放）；0=尚未取得（窗口未就绪/
    /// 不可见）。app 据此派生窄屏布局（1366x768@125% 约 1093x614 DIP）。
    pub client_w_dip: f64,
    pub client_h_dip: f64,
    /// beta.21 滚轮停稳到期唤醒（app 全量渲染）
    pub settle_due: bool,
}

pub fn sample_edge_drag() -> DragTickResult {
    let hwnd = MAIN_HWND_RAW.load(Ordering::Relaxed) as HWND;
    if hwnd.is_null() {
        return DragTickResult {
            active_mode: 0,
            changed: None,
            wheel: take_wheel_event(),
            key: take_key_event(),
            middle_pan: None,
            client_w_dip: 0.0,
            client_h_dip: 0.0,
            settle_due: false,
        };
    }
    unsafe {
        if IsWindowVisible(hwnd) == 0 || GetForegroundWindow() != hwnd {
            PREV_LBTN.store(false, Ordering::Relaxed);
            DRAG_MODE.store(0, Ordering::Relaxed);
            return DragTickResult {
                active_mode: 0,
                changed: None,
                wheel: take_wheel_event(),
                key: take_key_event(),
                middle_pan: None,
                client_w_dip: 0.0,
                client_h_dip: 0.0,
                settle_due: false,
            };
        }
        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        ScreenToClient(hwnd, &mut pt);
        let mut rc: RECT = std::mem::zeroed();
        GetClientRect(hwnd, &mut rc);
        let dpi = GetDpiForWindow(hwnd);
        let scale = if dpi >= 96 { dpi as f64 / 96.0 } else { 1.0 };

        let (lx, ly) = (pt.x as f64 / scale, pt.y as f64 / scale);
        let (cw, ch) = (
            (rc.right - rc.left) as f64 / scale,
            (rc.bottom - rc.top) as f64 / scale,
        );
        let lbtn = (GetAsyncKeyState(VK_LBUTTON as i32) as u16 & 0x8000) != 0;
        let prev = PREV_LBTN.swap(lbtn, Ordering::Relaxed);
        let just_down = lbtn && !prev;
        // 中键轮询平移：WinUI 指针事件未必报中键，GetAsyncKeyState 必达
        let mbtn = (GetAsyncKeyState(VK_MBUTTON as i32) as u16 & 0x8000) != 0;
        let prev_m = PREV_MBTN.swap(mbtn, Ordering::Relaxed);
        let middle_pan = if WHEEL_CANVAS_ACTIVE.load(Ordering::Relaxed) && mbtn {
            if !prev_m {
                MIDDLE_SEEN.fetch_add(1, Ordering::Relaxed);
                MIDDLE_LAST_X10.store((lx * 10.0) as i32, Ordering::Relaxed);
                MIDDLE_LAST_Y10.store((ly * 10.0) as i32, Ordering::Relaxed);
                Some((0.0, 0.0, true))
            } else {
                let dx = lx - MIDDLE_LAST_X10.load(Ordering::Relaxed) as f64 / 10.0;
                let dy = ly - MIDDLE_LAST_Y10.load(Ordering::Relaxed) as f64 / 10.0;
                MIDDLE_LAST_X10.store((lx * 10.0) as i32, Ordering::Relaxed);
                MIDDLE_LAST_Y10.store((ly * 10.0) as i32, Ordering::Relaxed);
                if dx.abs() > 0.1 || dy.abs() > 0.1 {
                    Some((dx, dy, true))
                } else {
                    None
                }
            }
        } else {
            None
        };

        let pad = 8.0;
        let top_end = if SHOW_SETTINGS_FLAG.load(Ordering::Relaxed) {
            104.0
        } else {
            54.0
        };
        let bot_start = ch - 36.0;
        let lw = LEFT_W_X10.load(Ordering::Relaxed) as f64 / 10.0;
        let rw = RIGHT_W_X10.load(Ordering::Relaxed) as f64 / 10.0;
        let pct = TREE_PCT_X10.load(Ordering::Relaxed) as f64 / 10.0;
        let dh = DETAIL_H_X10.load(Ordering::Relaxed) as f64 / 10.0;
        let show_wiz = match EFFECTIVE_WIZARD_VISIBLE.load(Ordering::Relaxed) {
            0 => false,
            1 => true,
            _ => SHOW_WIZARD_FLAG.load(Ordering::Relaxed),
        };
        let show_det = SHOW_DETAIL_FLAG.load(Ordering::Relaxed);

        let mut mode = DRAG_MODE.load(Ordering::Relaxed);
        let mut hit = 0u8;

        // 光标在画布内时不判分隔条命中：画布边缘与分隔条
        // ±10px 命中带重叠，旧版画布拖拽中光标扫过边缘会
        // 高亮/抢占分隔条，布局跳变叠加画布平移闪烁。
        // 已在分隔条拖拽中（mode!=0）不受影响，照常跟随。
        let in_canvas = WHEEL_CANVAS_ACTIVE.load(Ordering::Relaxed) && cursor_in_canvas(lx, ly);
        if !in_canvas && ly >= top_end && ly <= bot_start {
            if (lx - (pad + lw + 4.0)).abs() <= 10.0 {
                hit = 1;
            }
            if hit == 0 && show_wiz && (lx - (cw - pad - rw - 4.0)).abs() <= 10.0 {
                hit = 2;
            }
            if hit == 0 && lx >= pad && lx <= pad + lw {
                let mid_h = (bot_start - top_end).max(100.0);
                if (ly - (top_end + mid_h * (pct / 100.0))).abs() <= 10.0 {
                    hit = 3;
                }
            }
            let cl = pad + lw + 10.0;
            let cr = if show_wiz {
                cw - pad - rw - 10.0
            } else {
                cw - pad
            };
            if hit == 0
                && show_det
                && lx >= cl
                && lx <= cr
                && (ly - (bot_start - dh - 4.0)).abs() <= 10.0
            {
                hit = 4;
            }
        }

        if mode == 0 && just_down && hit != 0 {
            mode = hit;
            DRAG_MODE.store(mode, Ordering::Relaxed);
        }

        if mode != 0 {
            let cur = if mode == 3 || mode == 4 {
                IDC_SIZENS
            } else {
                IDC_SIZEWE
            };
            SetCursor(LoadCursorW(std::ptr::null_mut(), cur));
            let (mut nlw, mut nrw, mut npct, mut ndh) = (lw, rw, pct, dh);
            match mode {
                1 => nlw = (lx - pad - 4.0).clamp(160.0, 480.0),
                2 => nrw = (cw - pad - 4.0 - lx).clamp(200.0, 480.0),
                3 => {
                    let mid_h = (bot_start - top_end).max(100.0);
                    npct = ((ly - top_end) / mid_h * 100.0).clamp(22.0, 82.0);
                }
                4 => {
                    let max_dh = ((bot_start - top_end) * 0.65).clamp(160.0, 420.0);
                    ndh = (bot_start - ly - 4.0).clamp(86.0, max_dh);
                }
                _ => {}
            }
            LEFT_W_X10.store((nlw * 10.0) as i32, Ordering::Relaxed);
            RIGHT_W_X10.store((nrw * 10.0) as i32, Ordering::Relaxed);
            TREE_PCT_X10.store((npct * 10.0) as i32, Ordering::Relaxed);
            DETAIL_H_X10.store((ndh * 10.0) as i32, Ordering::Relaxed);
            if !lbtn {
                DRAG_MODE.store(0, Ordering::Relaxed);
                return DragTickResult {
                    active_mode: 0,
                    changed: Some((nlw, nrw, npct, ndh, true)),
                    wheel: take_wheel_event(),
                    key: take_key_event(),
                    middle_pan,
                    client_w_dip: cw,
                    client_h_dip: ch,
                    settle_due: false,
                };
            }
            return DragTickResult {
                active_mode: mode,
                changed: Some((nlw, nrw, npct, ndh, false)),
                wheel: take_wheel_event(),
                key: take_key_event(),
                middle_pan,
                client_w_dip: cw,
                client_h_dip: ch,
                settle_due: false,
            };
        }
        if hit != 0 {
            let cur = if hit == 3 || hit == 4 {
                IDC_SIZENS
            } else {
                IDC_SIZEWE
            };
            SetCursor(LoadCursorW(std::ptr::null_mut(), cur));
        }
        DragTickResult {
            active_mode: hit,
            changed: None,
            wheel: take_wheel_event(),
            key: take_key_event(),
            middle_pan,
            client_w_dip: cw,
            client_h_dip: ch,
            settle_due: false,
        }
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
    let hinst = unsafe { GetModuleHandleW(std::ptr::null()) };
    let custom_ico = unsafe { LoadIconW(hinst, 1 as *const u16) };
    nid.hIcon = if !custom_ico.is_null() {
        custom_ico
    } else {
        unsafe { LoadIconW(std::ptr::null_mut(), IDI_APPLICATION) }
    };
    let tip = to_wide("松鼠算量 - 左键恢复窗口，右键菜单");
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
    _uid: usize,
    _ref: usize,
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
                    let s_show = to_wide("显示松鼠算量主窗口");
                    let s_exit = to_wide("彻底退出松鼠算量");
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
        if IsWindowVisible(hwnd) != 0 {
            let mut buf = [0u16; 256];
            let len = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
            if len > 0 {
                let title = String::from_utf16_lossy(&buf[..len as usize]);
                if title.contains("松鼠算量") {
                    let out_ptr = lparam as *mut HWND;
                    if !out_ptr.is_null() {
                        *out_ptr = hwnd;
                    }
                    return 0;
                }
            }
        }
    }
    1
}

pub fn install_tray_hook_on_ui() {
    HOOK_INSTALL_TRIES.fetch_add(1, Ordering::Relaxed);
    unsafe {
        // 输入钩子与托盘解耦：托盘/子类化失败也不能挡滚轮钩子；
        // 可重复调用重试（旧逻辑只在启动500ms装一次且绑托盘成功，
        // 窗口未就绪即永久失效——滚轮一直没实现的根因之一）
        if !INPUT_HOOK_INSTALLED.load(Ordering::Relaxed) {
            let hook = SetWindowsHookExW(
                WH_GETMESSAGE,
                Some(input_hook),
                std::ptr::null_mut(),
                GetCurrentThreadId(),
            );
            if !hook.is_null() {
                INPUT_HOOK_INSTALLED.store(true, Ordering::Relaxed);
            }
        }
        if !MOUSE_LL_INSTALLED.load(Ordering::Relaxed) {
            let hinst = GetModuleHandleW(std::ptr::null());
            let hook = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_ll_hook), hinst, 0);
            if !hook.is_null() {
                MOUSE_LL_INSTALLED.store(true, Ordering::Relaxed);
            }
        }
        if TRAY_INSTALLED.load(Ordering::Relaxed) {
            return;
        }
        let tid = GetCurrentThreadId();
        let mut target: HWND = std::ptr::null_mut();
        EnumThreadWindows(
            tid,
            Some(enum_thread_wnd),
            (&mut target as *mut HWND) as LPARAM,
        );
        if !target.is_null() {
            MAIN_HWND_RAW.store(target as isize, Ordering::SeqCst);
            if SetWindowSubclass(target, Some(tray_subclass_proc), 101, 0) != 0 {
                add_tray_icon(target);
                TRAY_INSTALLED.store(true, Ordering::Relaxed);
            }
        }
    }
}

/// beta.24 合成 Tab 按键：计算书回车下一行后让系统自然移焦到下一格
/// （windows-reactor 0.101 无编程聚焦 API）。仅本进程前台时发送。
pub fn send_tab_key() {
    unsafe {
        let fg = GetForegroundWindow();
        let main = MAIN_HWND_RAW.load(Ordering::Relaxed);
        if main != 0 && fg as isize != main {
            return;
        }
        let mk = |flags: u32| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_TAB,
                    wScan: 0,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        let inputs = [mk(0), mk(KEYEVENTF_KEYUP)];
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            std::mem::size_of::<INPUT>() as i32,
        );
    }
}
