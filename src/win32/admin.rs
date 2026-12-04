//! Windows 管理员权限检测、UAC 提权重启续接、单实例互斥与系统打开操作

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

const ERROR_ALREADY_EXISTS: u32 = 183;
const SW_SHOWNORMAL: i32 = 1;

#[link(name = "shell32")]
extern "system" {
    fn IsUserAnAdmin() -> i32;
    fn ShellExecuteW(
        hwnd: usize,
        op: *const u16,
        file: *const u16,
        params: *const u16,
        dir: *const u16,
        show: i32,
    ) -> isize;
}

#[link(name = "kernel32")]
extern "system" {
    fn CreateMutexW(attrs: *const u8, initial_owner: i32, name: *const u16) -> usize;
    fn GetLastError() -> u32;
    fn CloseHandle(h: usize) -> i32;
}

#[link(name = "user32")]
extern "system" {
    fn FindWindowW(class: *const u16, title: *const u16) -> usize;
    fn ShowWindow(hwnd: usize, cmd: i32) -> i32;
    fn SetForegroundWindow(hwnd: usize) -> i32;
}

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

pub fn is_admin() -> bool {
    unsafe { IsUserAnAdmin() != 0 }
}

/// 通过 UAC 请求管理员权限并重启当前 exe，附带 `--action <action>` 实现提权后自动续做
pub fn relaunch_as_admin(action: &str) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| format!("获取当前程序路径失败：{e}"))?;
    let exe_str = exe.to_string_lossy().to_string();
    let dir_str = exe
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    let params = format!("--elevated --action {action}");

    let op = to_wide("runas");
    let file = to_wide(&exe_str);
    let par = to_wide(&params);
    let dir = to_wide(&dir_str);

    let rc = unsafe {
        ShellExecuteW(
            0,
            op.as_ptr(),
            file.as_ptr(),
            par.as_ptr(),
            dir.as_ptr(),
            SW_SHOWNORMAL,
        )
    };
    if rc > 32 {
        Ok(())
    } else {
        Err(format!("UAC 提权请求被取消或拒绝（返回码 {rc}）"))
    }
}

/// 用系统默认应用打开文件或 URL
pub fn open_shell(target: &str) -> bool {
    let op = to_wide("open");
    let file = to_wide(target);
    let rc = unsafe {
        ShellExecuteW(
            0,
            op.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    rc > 32
}

pub fn open_path(path: &Path) -> bool {
    open_shell(&path.to_string_lossy())
}

/// 单实例互斥锁守卫（Local 命名空间，确保跨会话安全且退出时自动释放）
pub struct SingleInstanceGuard {
    handles: Vec<usize>,
}

impl SingleInstanceGuard {
    pub fn acquire(wait_for_handover: bool) -> Option<Self> {
        let names = [
            "Local\\LanQiao.JSgithub.SingleInstance.v1",
            "Global\\LanQiao.JSgithub.SingleInstance.v1",
        ];
        let retries = if wait_for_handover { 25 } else { 1 };
        for attempt in 0..retries {
            let mut acquired = Vec::new();
            let mut already = false;
            for name in &names {
                let w = to_wide(name);
                let h = unsafe { CreateMutexW(std::ptr::null(), 0, w.as_ptr()) };
                if h == 0 {
                    // Global 命名空间普通用户可能被拒绝访问，忽略之
                    continue;
                }
                let err = unsafe { GetLastError() };
                if err == ERROR_ALREADY_EXISTS {
                    unsafe { CloseHandle(h) };
                    already = true;
                    break;
                }
                acquired.push(h);
            }
            if !already && !acquired.is_empty() {
                return Some(Self { handles: acquired });
            }
            for h in acquired {
                unsafe { CloseHandle(h) };
            }
            if attempt + 1 < retries {
                std::thread::sleep(std::time::Duration::from_millis(120));
            }
        }
        None
    }

    pub fn release_now(&mut self) {
        for h in self.handles.drain(..) {
            unsafe { CloseHandle(h) };
        }
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        self.release_now();
    }
}

/// 若已存在运行实例，唤醒并前置原窗口
pub fn activate_existing_window(title: &str) {
    let t = to_wide(title);
    unsafe {
        let hwnd = FindWindowW(std::ptr::null(), t.as_ptr());
        if hwnd != 0 {
            ShowWindow(hwnd, 9); // SW_RESTORE
            SetForegroundWindow(hwnd);
        }
    }
}
