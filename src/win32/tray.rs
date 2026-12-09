//! 纯 Win32 原生系统托盘（零外部依赖，独立消息线程，不阻塞 Slint 主循环）
//! 支持：常驻图标、右键菜单、左键/双击打开主窗口、状态提示更新、气泡通知

use std::ffi::OsStr;
use std::os::raw::{c_int, c_void};
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug)]
pub enum TrayCommand {
    ShowWindow,
    EnableAccel,
    DisableAccel,
    ToggleGitMirror,
    TestConnectivity,
    CleanupTemps,
    OpenLog,
    Exit,
}

const WM_USER_TRAY: u32 = 0x0400 + 101;
const WM_DESTROY: u32 = 0x0002;
const WM_CLOSE: u32 = 0x0010;
const WM_LBUTTONUP: isize = 0x0202;
const WM_LBUTTONDBLCLK: isize = 0x0203;
const WM_RBUTTONUP: isize = 0x0205;

const NIM_ADD: u32 = 0x0000_0000;
const NIM_MODIFY: u32 = 0x0000_0001;
const NIM_DELETE: u32 = 0x0000_0002;
const NIF_MESSAGE: u32 = 0x0000_0001;
const NIF_ICON: u32 = 0x0000_0002;
const NIF_TIP: u32 = 0x0000_0004;
const NIF_INFO: u32 = 0x0000_0010;
const NIIF_INFO: u32 = 0x0000_0001;

const MF_STRING: u32 = 0x0000_0000;
const MF_SEPARATOR: u32 = 0x0000_0800;
const TPM_RIGHTALIGN: u32 = 0x0008;
const TPM_BOTTOMALIGN: u32 = 0x0020;
const TPM_RETURNCMD: u32 = 0x0100;
const TPM_NONOTIFY: u32 = 0x0080;

const ID_SHOW: usize = 1001;
const ID_ENABLE: usize = 1002;
const ID_DISABLE: usize = 1003;
const ID_GIT_MIRROR: usize = 1004;
const ID_CONN: usize = 1005;
const ID_CLEAN: usize = 1006;
const ID_LOG: usize = 1007;
const ID_EXIT: usize = 1008;

#[repr(C)]
struct WndClassW {
    style: u32,
    lpfn_wnd_proc: extern "system" fn(usize, u32, usize, isize) -> isize,
    cb_cls_extra: c_int,
    cb_wnd_extra: c_int,
    h_instance: usize,
    h_icon: usize,
    h_cursor: usize,
    hbr_background: usize,
    lpsz_menu_name: *const u16,
    lpsz_class_name: *const u16,
}

#[repr(C)]
struct Point {
    x: i32,
    y: i32,
}

#[repr(C)]
struct Msg {
    hwnd: usize,
    message: u32,
    w_param: usize,
    l_param: isize,
    time: u32,
    pt: Point,
}

#[repr(C)]
struct NotifyIconDataW {
    cb_size: u32,
    h_wnd: usize,
    u_id: u32,
    u_flags: u32,
    u_callback_message: u32,
    h_icon: usize,
    sz_tip: [u16; 128],
    dw_state: u32,
    dw_state_mask: u32,
    sz_info: [u16; 256],
    u_timeout_or_version: u32,
    sz_info_title: [u16; 64],
    dw_info_flags: u32,
    guid_item: [u8; 16],
    h_balloon_icon: usize,
}

#[link(name = "user32")]
extern "system" {
    fn RegisterClassW(wc: *const WndClassW) -> u16;
    fn CreateWindowExW(
        ex_style: u32,
        class: *const u16,
        title: *const u16,
        style: u32,
        x: c_int,
        y: c_int,
        w: c_int,
        h: c_int,
        parent: usize,
        menu: usize,
        inst: usize,
        param: *mut c_void,
    ) -> usize;
    fn DefWindowProcW(h: usize, msg: u32, wp: usize, lp: isize) -> isize;
    fn GetMessageW(msg: *mut Msg, h: usize, min: u32, max: u32) -> c_int;
    fn TranslateMessage(msg: *const Msg) -> c_int;
    fn DispatchMessageW(msg: *const Msg) -> isize;
    fn PostQuitMessage(code: c_int);
    fn PostMessageW(h: usize, msg: u32, wp: usize, lp: isize) -> c_int;
    fn LoadIconW(inst: usize, name: *const u16) -> usize;
    fn CreatePopupMenu() -> usize;
    fn AppendMenuW(hmenu: usize, flags: u32, id: usize, text: *const u16) -> c_int;
    fn TrackPopupMenuEx(
        hmenu: usize,
        flags: u32,
        x: c_int,
        y: c_int,
        hwnd: usize,
        lptpm: *const c_void,
    ) -> c_int;
    fn DestroyMenu(hmenu: usize) -> c_int;
    fn GetCursorPos(pt: *mut Point) -> c_int;
    fn SetForegroundWindow(h: usize) -> c_int;
}

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleW(name: *const u16) -> usize;
}

#[link(name = "shell32")]
extern "system" {
    fn Shell_NotifyIconW(dw_message: u32, lp_data: *const NotifyIconDataW) -> c_int;
}

static TRAY_TX: OnceLock<Sender<TrayCommand>> = OnceLock::new();
static TRAY_HWND: AtomicUsize = AtomicUsize::new(0);

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn copy_wide_buf<const N: usize>(dst: &mut [u16; N], text: &str) {
    dst.fill(0);
    for (i, ch) in text.encode_utf16().take(N - 1).enumerate() {
        dst[i] = ch;
    }
}

fn new_nid(hwnd: usize) -> NotifyIconDataW {
    NotifyIconDataW {
        cb_size: std::mem::size_of::<NotifyIconDataW>() as u32,
        h_wnd: hwnd,
        u_id: 1,
        u_flags: 0,
        u_callback_message: WM_USER_TRAY,
        h_icon: 0,
        sz_tip: [0; 128],
        dw_state: 0,
        dw_state_mask: 0,
        sz_info: [0; 256],
        u_timeout_or_version: 3000,
        sz_info_title: [0; 64],
        dw_info_flags: NIIF_INFO,
        guid_item: [0; 16],
        h_balloon_icon: 0,
    }
}

extern "system" fn tray_wnd_proc(hwnd: usize, msg: u32, wp: usize, lp: isize) -> isize {
    if msg == WM_USER_TRAY {
        match lp {
            WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                if let Some(tx) = TRAY_TX.get() {
                    let _ = tx.send(TrayCommand::ShowWindow);
                }
            }
            WM_RBUTTONUP => {
                show_context_menu(hwnd);
            }
            _ => {}
        }
        return 0;
    }
    if msg == WM_DESTROY {
        let nid = new_nid(hwnd);
        unsafe {
            Shell_NotifyIconW(NIM_DELETE, &nid);
            PostQuitMessage(0);
        }
        return 0;
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

fn show_context_menu(hwnd: usize) {
    unsafe {
        let hmenu = CreatePopupMenu();
        if hmenu == 0 {
            return;
        }
        let add = |id: usize, text: &str| {
            let w = to_wide(text);
            AppendMenuW(hmenu, MF_STRING, id, w.as_ptr());
        };
        add(ID_SHOW, "打开主窗口");
        AppendMenuW(hmenu, MF_SEPARATOR, 0, std::ptr::null());
        add(ID_ENABLE, "⚡ 一键加速");
        add(ID_DISABLE, "停用加速 / 还原 hosts");
        add(ID_GIT_MIRROR, "切换 Git 镜像加速");
        add(ID_CONN, "测试连通性");
        add(ID_CLEAN, "清理残留临时缓存");
        AppendMenuW(hmenu, MF_SEPARATOR, 0, std::ptr::null());
        add(ID_LOG, "打开日志文件");
        add(ID_EXIT, "退出程序");

        let mut pt = Point { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenuEx(
            hmenu,
            TPM_RIGHTALIGN | TPM_BOTTOMALIGN | TPM_RETURNCMD | TPM_NONOTIFY,
            pt.x,
            pt.y,
            hwnd,
            std::ptr::null(),
        ) as usize;
        DestroyMenu(hmenu);

        let mapped = match cmd {
            ID_SHOW => Some(TrayCommand::ShowWindow),
            ID_ENABLE => Some(TrayCommand::EnableAccel),
            ID_DISABLE => Some(TrayCommand::DisableAccel),
            ID_GIT_MIRROR => Some(TrayCommand::ToggleGitMirror),
            ID_CONN => Some(TrayCommand::TestConnectivity),
            ID_CLEAN => Some(TrayCommand::CleanupTemps),
            ID_LOG => Some(TrayCommand::OpenLog),
            ID_EXIT => Some(TrayCommand::Exit),
            _ => None,
        };
        if let (Some(c), Some(tx)) = (mapped, TRAY_TX.get()) {
            let _ = tx.send(c);
        }
    }
}

pub fn start(tx: Sender<TrayCommand>, title: String) {
    let _ = TRAY_TX.set(tx);
    std::thread::spawn(move || unsafe {
        let hinst = GetModuleHandleW(std::ptr::null());
        let cls = to_wide("LanQiaoJSgithubTrayWnd");
        let wc = WndClassW {
            style: 0,
            lpfn_wnd_proc: tray_wnd_proc,
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            h_instance: hinst,
            h_icon: 0,
            h_cursor: 0,
            hbr_background: 0,
            lpsz_menu_name: std::ptr::null(),
            lpsz_class_name: cls.as_ptr(),
        };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            0,
            cls.as_ptr(),
            cls.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            hinst,
            std::ptr::null_mut(),
        );
        if hwnd == 0 {
            return;
        }
        TRAY_HWND.store(hwnd, Ordering::Release);

        let mut nid = new_nid(hwnd);
        nid.u_flags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.h_icon = LoadIconW(hinst, std::ptr::without_provenance::<u16>(1)); // 资源 ID 1：exe 内嵌岚乔 ICO
        copy_wide_buf(&mut nid.sz_tip, &title);
        Shell_NotifyIconW(NIM_ADD, &nid);

        let mut msg = std::mem::zeroed::<Msg>();
        while GetMessageW(&mut msg, 0, 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        TRAY_HWND.store(0, Ordering::Release);
    });
}

pub fn update_tooltip(tip: &str) {
    let hwnd = TRAY_HWND.load(Ordering::Acquire);
    if hwnd == 0 {
        return;
    }
    let mut nid = new_nid(hwnd);
    nid.u_flags = NIF_TIP;
    copy_wide_buf(&mut nid.sz_tip, tip);
    unsafe {
        Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

pub fn notify(title: &str, body: &str) {
    let hwnd = TRAY_HWND.load(Ordering::Acquire);
    if hwnd == 0 {
        return;
    }
    let mut nid = new_nid(hwnd);
    nid.u_flags = NIF_INFO;
    copy_wide_buf(&mut nid.sz_info_title, title);
    copy_wide_buf(&mut nid.sz_info, body);
    nid.dw_info_flags = NIIF_INFO;
    unsafe {
        Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

pub fn stop() {
    let hwnd = TRAY_HWND.load(Ordering::Acquire);
    if hwnd != 0 {
        unsafe {
            PostMessageW(hwnd, WM_CLOSE, 0, 0);
        }
    }
}
