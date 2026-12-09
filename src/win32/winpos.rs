//! Win32 窗口与系统集成（严格遵循岚乔 UI 标准 v1.7 & zhufang-slint v1.0）
//! - `run()` 前按 SPI_GETWORKAREA + DPI 计算尺寸并定位于工作区中心上移 4%
//! - 主线程 150ms Timer 装 WM_SETICON（任务栏/标题栏/Alt-Tab 岚乔蓝图标，非白框）
//! - 主线程 150ms Timer 装 Win32 文件拖放子类（RevokeDragDrop → DragAcceptFiles → UIPI 白名单 + 0x8001 探针）
//! - 系统深浅色注册表读取、剪贴板写入、窗口显示/隐藏（托盘联动）

use std::cell::Cell;
use std::os::raw::{c_int, c_void};

pub fn system_dark() -> bool {
    use winreg::enums::*;
    use winreg::RegKey;
    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize")
        .and_then(|k| k.get_value::<u32, _>("AppsUseLightTheme"))
        .map(|v| v == 0)
        .unwrap_or(false)
}

#[repr(C)]
#[derive(Default)]
pub struct Rect {
    pub left: c_int,
    pub top: c_int,
    pub right: c_int,
    pub bottom: c_int,
}

#[link(name = "user32")]
extern "system" {
    fn SystemParametersInfoW(action: u32, param: usize, out: *mut c_void, flags: u32) -> c_int;
    fn GetDpiForSystem() -> u32;
    fn EnumWindows(cb: extern "system" fn(usize, *mut c_void) -> c_int, l: *mut c_void) -> c_int;
    fn GetWindowThreadProcessId(h: usize, pid: *mut u32) -> u32;
    fn GetWindowTextW(h: usize, buf: *mut u16, n: c_int) -> c_int;
    fn IsWindowVisible(h: usize) -> c_int;
    fn LoadIconW(inst: usize, name: *const u16) -> usize;
    fn SendMessageW(h: usize, msg: u32, wp: usize, lp: isize) -> isize;
    fn ShowWindow(h: usize, cmd: c_int) -> c_int;
    fn SetForegroundWindow(h: usize) -> c_int;
    fn OpenClipboard(hwnd: usize) -> c_int;
    fn EmptyClipboard() -> c_int;
    fn SetClipboardData(fmt: u32, hmem: usize) -> usize;
    fn CloseClipboard() -> c_int;
}

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleW(name: *const u16) -> usize;
    fn GetCurrentProcessId() -> u32;
    fn GlobalAlloc(flags: u32, bytes: usize) -> usize;
    fn GlobalLock(hmem: usize) -> *mut c_void;
    fn GlobalUnlock(hmem: usize) -> c_int;
    fn GlobalFree(hmem: usize) -> usize;
}

thread_local! {
    static MAIN_HWND: Cell<usize> = const { Cell::new(0) };
}

pub fn work_area_and_dpi() -> Option<(Rect, u32)> {
    unsafe {
        let mut r = Rect::default();
        if SystemParametersInfoW(0x0030, 0, &mut r as *mut _ as *mut c_void, 0) == 0 {
            return None;
        }
        let dpi = GetDpiForSystem();
        Some((r, if dpi == 0 { 96 } else { dpi }))
    }
}

/// 计算岚乔规范启动物理尺寸与坐标：钳入工作区-16px，水平居中，窗口中心位于工作区中心上移 4%
pub fn compute_startup_geometry(logical_w: f32, logical_h: f32) -> Option<(u32, u32, i32, i32)> {
    let (wa, dpi) = work_area_and_dpi()?;
    let scale = dpi as f32 / 96.0;
    let wa_w = (wa.right - wa.left).max(400);
    let wa_h = (wa.bottom - wa.top).max(300);

    let max_w = (wa_w - 16).max(400);
    let max_h = (wa_h - 16).max(300);
    let pw = ((logical_w * scale).round() as i32).clamp(400, max_w);
    let ph = ((logical_h * scale).round() as i32).clamp(300, max_h);

    let cx = wa.left + wa_w / 2;
    let cy = wa.top + wa_h / 2 - ((wa_h as f32) * 0.04).round() as i32;
    let x = (cx - pw / 2).clamp(wa.left, wa.right - pw);
    let y = (cy - ph / 2).clamp(wa.top, wa.bottom - ph);
    Some((pw as u32, ph as u32, x, y))
}

// 必须读入缓冲再判标题非空（GetWindowTextW 空缓冲恒返 0）
extern "system" fn on_wnd(h: usize, _l: *mut c_void) -> c_int {
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, &mut pid);
        let mut name = [0u16; 64];
        let n = GetWindowTextW(h, name.as_mut_ptr(), 64);
        if pid == GetCurrentProcessId() && IsWindowVisible(h) != 0 && n > 0 {
            MAIN_HWND.with(|c| c.set(h));
            0
        } else {
            1
        }
    }
}

pub fn main_hwnd() -> usize {
    let h = MAIN_HWND.with(|c| c.get());
    if h != 0 {
        return h;
    }
    unsafe { EnumWindows(on_wnd, std::ptr::null_mut()) };
    MAIN_HWND.with(|c| c.get())
}

pub fn apply_icon_from_exe_resource() -> bool {
    let h = main_hwnd();
    if h == 0 {
        return false;
    }
    unsafe {
        let inst = GetModuleHandleW(std::ptr::null());
        if inst == 0 {
            return false;
        }
        let res_id = std::ptr::without_provenance::<u16>(1); // winresource 将 ICO 组写入资源 ID 1
        let big = LoadIconW(inst, res_id);
        let small = LoadIconW(inst, res_id);
        if big == 0 && small == 0 {
            return false;
        }
        SendMessageW(h, 0x0080, 1, big as isize); // ICON_BIG
        SendMessageW(h, 0x0080, 0, small as isize); // ICON_SMALL
    }
    true
}

pub fn show_main_window() {
    let h = main_hwnd();
    if h != 0 {
        unsafe {
            ShowWindow(h, 9); // SW_RESTORE
            ShowWindow(h, 5); // SW_SHOW
            SetForegroundWindow(h);
        }
    }
}

pub fn hide_main_window() {
    let h = main_hwnd();
    if h != 0 {
        unsafe {
            ShowWindow(h, 0); // SW_HIDE
        }
    }
}

pub fn copy_text(text: &str) -> bool {
    const CF_UNICODETEXT: u32 = 13;
    const GMEM_MOVEABLE: u32 = 0x0002;
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    wide.push(0);
    let byte_len = wide.len() * 2;

    for _ in 0..3 {
        unsafe {
            if OpenClipboard(0) == 0 {
                std::thread::sleep(std::time::Duration::from_millis(20));
                continue;
            }
            EmptyClipboard();
            let hmem = GlobalAlloc(GMEM_MOVEABLE, byte_len);
            if hmem == 0 {
                CloseClipboard();
                return false;
            }
            let ptr = GlobalLock(hmem) as *mut u16;
            if ptr.is_null() {
                GlobalFree(hmem);
                CloseClipboard();
                return false;
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
            GlobalUnlock(hmem);
            let ok = SetClipboardData(CF_UNICODETEXT, hmem) != 0;
            if !ok {
                GlobalFree(hmem);
            }
            CloseClipboard();
            return ok;
        }
    }
    false
}

/// Win32 文件拖放子类（严格按岚乔 Slint §四.7 实现，必须在主线程由 150ms Timer 安装）
pub mod fdrop {
    use super::main_hwnd;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    type DropHandler = Box<dyn Fn(PathBuf)>;

    struct Ctx {
        on_drop: DropHandler,
    }

    static CTX_PTR: AtomicUsize = AtomicUsize::new(0);
    static INSTALLED: AtomicBool = AtomicBool::new(false);
    static PROBE_OK: AtomicBool = AtomicBool::new(false);

    #[link(name = "comctl32")]
    extern "system" {
        fn SetWindowSubclass(h: usize, proc: usize, id: usize, data: usize) -> i32;
        fn DefSubclassProc(h: usize, msg: u32, wp: usize, lp: isize) -> isize;
    }
    #[link(name = "user32")]
    extern "system" {
        fn DragAcceptFiles(h: usize, accept: i32);
        fn DragQueryFileW(hdrop: usize, idx: u32, buf: *mut u16, n: u32) -> u32;
        fn DragFinish(hdrop: usize);
        fn ChangeWindowMessageFilterEx(h: usize, msg: u32, action: u32, p: *mut u8) -> i32;
        fn SendMessageW(h: usize, msg: u32, wp: usize, lp: isize) -> isize;
    }
    #[link(name = "ole32")]
    extern "system" {
        fn RevokeDragDrop(h: usize) -> i32;
    }

    const WM_DROPFILES: u32 = 0x0233;
    const WM_APP_PROBE: u32 = 0x8001;
    const MSGFLT_ALLOW: u32 = 1;

    extern "system" fn sub_proc(
        h: usize,
        msg: u32,
        wp: usize,
        lp: isize,
        _id: usize,
        data: usize,
    ) -> isize {
        if msg == WM_APP_PROBE {
            PROBE_OK.store(true, Ordering::Release);
            return 0x50524F42;
        }
        if msg == WM_DROPFILES {
            unsafe {
                let cnt = DragQueryFileW(wp, u32::MAX, std::ptr::null_mut(), 0);
                for idx in 0..cnt {
                    let n = DragQueryFileW(wp, idx, std::ptr::null_mut(), 0) as usize;
                    let mut buf = vec![0u16; n + 1];
                    DragQueryFileW(wp, idx, buf.as_mut_ptr(), (n + 1) as u32);
                    if let Ok(s) = String::from_utf16(&buf[..n]) {
                        let p = data as *const Ctx;
                        if !p.is_null() {
                            ((*p).on_drop)(PathBuf::from(s));
                        }
                    }
                }
                DragFinish(wp);
            }
            return 0;
        }
        unsafe { DefSubclassProc(h, msg, wp, lp) }
    }

    pub fn install<F>(on_drop: F) -> bool
    where
        F: Fn(PathBuf) + 'static,
    {
        if INSTALLED.load(Ordering::Acquire) {
            return PROBE_OK.load(Ordering::Acquire);
        }
        let h = main_hwnd();
        if h == 0 {
            return false;
        }
        let p = CTX_PTR.load(Ordering::Acquire);
        let p = if p != 0 {
            p
        } else {
            let b = Box::into_raw(Box::new(Ctx {
                on_drop: Box::new(on_drop),
            })) as usize;
            CTX_PTR.store(b, Ordering::Release);
            b
        };
        unsafe {
            if SetWindowSubclass(h, sub_proc as *const () as usize, 0x5A47, p) == 0 {
                return false;
            }
            RevokeDragDrop(h);
            DragAcceptFiles(h, 1);
            ChangeWindowMessageFilterEx(h, WM_DROPFILES, MSGFLT_ALLOW, std::ptr::null_mut());
            ChangeWindowMessageFilterEx(h, 0x004A, MSGFLT_ALLOW, std::ptr::null_mut());
            ChangeWindowMessageFilterEx(h, 0x0049, MSGFLT_ALLOW, std::ptr::null_mut());
            SendMessageW(h, WM_APP_PROBE, 0, 0);
            let ok = PROBE_OK.load(Ordering::Acquire);
            if ok {
                INSTALLED.store(true, Ordering::Release);
            }
            ok
        }
    }
}
