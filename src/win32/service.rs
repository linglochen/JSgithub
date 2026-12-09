//! GithubJS Windows 服务安装/删除/状态查询（LocalSystem，无界面）
//!
//! 仅做 SCM 控制，不在这里跑守护循环；守护循环见 `core::service_runtime`。

use std::ffi::{c_void, OsStr};
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

const SERVICE_NAME: &str = "GithubJS";
const SERVICE_DISPLAY: &str = "GithubJS 守护服务";
const SERVICE_DESC: &str = "以 SYSTEM 权限守护 GitHub 加速链路（JSgithub）";

const SC_MANAGER_CONNECT: u32 = 0x0001;
const SC_MANAGER_CREATE_SERVICE: u32 = 0x0002;
const SERVICE_QUERY_STATUS: u32 = 0x0004;
const SERVICE_START: u32 = 0x0010;
const SERVICE_STOP: u32 = 0x0020;
const DELETE: u32 = 0x0001_0000;
const SERVICE_ALL_ACCESS: u32 = 0xF01FF;

const SERVICE_WIN32_OWN_PROCESS: u32 = 0x0000_0010;
const SERVICE_AUTO_START: u32 = 0x0000_0002;
const SERVICE_ERROR_NORMAL: u32 = 0x0000_0001;

const SERVICE_CONTROL_STOP: u32 = 0x0000_0001;
const SERVICE_RUNNING: u32 = 0x0000_0004;
const SERVICE_STOPPED: u32 = 0x0000_0001;
const SERVICE_START_PENDING: u32 = 0x0000_0002;
const SERVICE_STOP_PENDING: u32 = 0x0000_0003;
const SERVICE_PAUSED: u32 = 0x0000_0007;
const SERVICE_CONTINUE_PENDING: u32 = 0x0000_0005;
const SERVICE_PAUSE_PENDING: u32 = 0x0000_0006;

const SC_STATUS_PROCESS_INFO: u32 = 0;
const SERVICE_CONFIG_DESCRIPTION: u32 = 1;

const ERROR_SERVICE_DOES_NOT_EXIST: u32 = 1060;
const ERROR_SERVICE_ALREADY_RUNNING: u32 = 1056;
const ERROR_SERVICE_NOT_ACTIVE: u32 = 1062;

#[repr(C)]
struct ServiceStatus {
    service_type: u32,
    current_state: u32,
    controls_accepted: u32,
    win32_exit_code: u32,
    service_specific_exit_code: u32,
    check_point: u32,
    wait_hint: u32,
}

#[repr(C)]
struct ServiceStatusProcess {
    service_type: u32,
    current_state: u32,
    controls_accepted: u32,
    win32_exit_code: u32,
    service_specific_exit_code: u32,
    check_point: u32,
    wait_hint: u32,
    process_id: u32,
    service_flags: u32,
}

#[repr(C)]
struct ServiceDescription {
    description: *mut u16,
}

#[link(name = "advapi32")]
extern "system" {
    fn OpenSCManagerW(machine: *const u16, database: *const u16, access: u32) -> isize;
    fn CreateServiceW(
        scm: isize,
        name: *const u16,
        display: *const u16,
        access: u32,
        service_type: u32,
        start_type: u32,
        error_control: u32,
        binary_path: *const u16,
        load_order: *const u16,
        tag_id: u32,
        dependencies: *const u16,
        start_name: *const u16,
        password: *const u16,
    ) -> isize;
    fn OpenServiceW(scm: isize, name: *const u16, access: u32) -> isize;
    fn StartServiceW(service: isize, argc: u32, argv: *const *const u16) -> i32;
    fn ControlService(service: isize, control: u32, status: *mut ServiceStatus) -> i32;
    fn DeleteService(service: isize) -> i32;
    fn CloseServiceHandle(handle: isize) -> i32;
    fn QueryServiceStatusEx(
        service: isize,
        level: u32,
        buffer: *mut u8,
        size: u32,
        needed: *mut u32,
    ) -> i32;
    fn ChangeServiceConfigW(
        service: isize,
        service_type: u32,
        start_type: u32,
        error_control: u32,
        binary_path: *const u16,
        load_order: *const u16,
        tag_id: u32,
        dependencies: *const u16,
        start_name: *const u16,
        password: *const u16,
        display_name: *const u16,
    ) -> i32;
    fn ChangeServiceConfig2W(service: isize, level: u32, info: *const c_void) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn GetLastError() -> u32;
}

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServiceState {
    NotInstalled,
    Stopped,
    StartPending,
    StopPending,
    Running,
    Paused,
    Unknown,
}

impl ServiceState {
    pub fn label(self) -> &'static str {
        match self {
            Self::NotInstalled => "未安装",
            Self::Stopped => "已停止",
            Self::StartPending => "启动中",
            Self::StopPending => "停止中",
            Self::Running => "运行中（SYSTEM）",
            Self::Paused => "已暂停",
            Self::Unknown => "未知",
        }
    }

    pub fn is_running(self) -> bool {
        matches!(self, Self::Running)
    }

    pub fn is_installed(self) -> bool {
        !matches!(self, Self::NotInstalled)
    }
}

fn map_state(code: u32) -> ServiceState {
    match code {
        SERVICE_STOPPED => ServiceState::Stopped,
        SERVICE_START_PENDING => ServiceState::StartPending,
        SERVICE_STOP_PENDING => ServiceState::StopPending,
        SERVICE_RUNNING => ServiceState::Running,
        SERVICE_PAUSED => ServiceState::Paused,
        SERVICE_CONTINUE_PENDING | SERVICE_PAUSE_PENDING => ServiceState::Unknown,
        _ => ServiceState::Unknown,
    }
}

struct Scm(isize);
struct Sc(isize);

impl Drop for Scm {
    fn drop(&mut self) {
        if self.0 != 0 {
            unsafe {
                CloseServiceHandle(self.0);
            }
        }
    }
}

impl Drop for Sc {
    fn drop(&mut self) {
        if self.0 != 0 {
            unsafe {
                CloseServiceHandle(self.0);
            }
        }
    }
}

fn open_scm(extra: u32) -> Result<Scm, String> {
    let h = unsafe {
        OpenSCManagerW(
            std::ptr::null(),
            std::ptr::null(),
            SC_MANAGER_CONNECT | extra,
        )
    };
    if h == 0 {
        return Err(format!(
            "打开服务管理器失败（Win32 {}），请以管理员身份运行",
            unsafe { GetLastError() }
        ));
    }
    Ok(Scm(h))
}

fn open_service(scm: isize, access: u32) -> Result<Sc, u32> {
    let name = to_wide(SERVICE_NAME);
    let h = unsafe { OpenServiceW(scm, name.as_ptr(), access) };
    if h == 0 {
        Err(unsafe { GetLastError() })
    } else {
        Ok(Sc(h))
    }
}

pub fn status() -> ServiceState {
    let Ok(scm) = open_scm(0) else {
        return ServiceState::Unknown;
    };
    let sc = match open_service(scm.0, SERVICE_QUERY_STATUS) {
        Ok(sc) => sc,
        Err(ERROR_SERVICE_DOES_NOT_EXIST) => return ServiceState::NotInstalled,
        Err(_) => return ServiceState::Unknown,
    };
    let mut buf = ServiceStatusProcess {
        service_type: 0,
        current_state: 0,
        controls_accepted: 0,
        win32_exit_code: 0,
        service_specific_exit_code: 0,
        check_point: 0,
        wait_hint: 0,
        process_id: 0,
        service_flags: 0,
    };
    let mut needed = 0u32;
    let ok = unsafe {
        QueryServiceStatusEx(
            sc.0,
            SC_STATUS_PROCESS_INFO,
            &mut buf as *mut _ as *mut u8,
            std::mem::size_of::<ServiceStatusProcess>() as u32,
            &mut needed,
        )
    };
    if ok == 0 {
        return ServiceState::Unknown;
    }
    map_state(buf.current_state)
}

pub fn is_running() -> bool {
    status().is_running()
}

pub fn is_installed() -> bool {
    status().is_installed()
}

fn service_binary_path(config_path: &Path, candidates_path: &Path) -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|e| format!("获取程序路径失败：{e}"))?;
    Ok(format!(
        "\"{}\" --service --config \"{}\" --candidates \"{}\"",
        exe.to_string_lossy(),
        config_path.to_string_lossy(),
        candidates_path.to_string_lossy()
    ))
}

/// 安装（或更新）并启动 GithubJS 服务。
pub fn install(config_path: &Path, candidates_path: &Path) -> Result<String, String> {
    let scm = open_scm(SC_MANAGER_CREATE_SERVICE)?;
    let binary = service_binary_path(config_path, candidates_path)?;
    let name = to_wide(SERVICE_NAME);
    let display = to_wide(SERVICE_DISPLAY);
    let desc = to_wide(SERVICE_DESC);
    let bin = to_wide(&binary);

    let sc = match open_service(scm.0, SERVICE_ALL_ACCESS) {
        Ok(sc) => {
            let ok = unsafe {
                ChangeServiceConfigW(
                    sc.0,
                    SERVICE_WIN32_OWN_PROCESS,
                    SERVICE_AUTO_START,
                    SERVICE_ERROR_NORMAL,
                    bin.as_ptr(),
                    std::ptr::null(),
                    0,
                    std::ptr::null(),
                    std::ptr::null(),
                    std::ptr::null(),
                    display.as_ptr(),
                )
            };
            if ok == 0 {
                return Err(format!("更新服务配置失败（Win32 {}）", unsafe {
                    GetLastError()
                }));
            }
            sc
        }
        Err(ERROR_SERVICE_DOES_NOT_EXIST) => {
            let h = unsafe {
                CreateServiceW(
                    scm.0,
                    name.as_ptr(),
                    display.as_ptr(),
                    SERVICE_ALL_ACCESS,
                    SERVICE_WIN32_OWN_PROCESS,
                    SERVICE_AUTO_START,
                    SERVICE_ERROR_NORMAL,
                    bin.as_ptr(),
                    std::ptr::null(),
                    0,
                    std::ptr::null(),
                    std::ptr::null(),
                    std::ptr::null(),
                )
            };
            if h == 0 {
                return Err(format!("创建服务失败（Win32 {}）", unsafe {
                    GetLastError()
                }));
            }
            Sc(h)
        }
        Err(code) => return Err(format!("打开服务失败（Win32 {code}）")),
    };

    let info = ServiceDescription {
        description: desc.as_ptr() as *mut u16,
    };
    unsafe {
        ChangeServiceConfig2W(
            sc.0,
            SERVICE_CONFIG_DESCRIPTION,
            &info as *const _ as *const c_void,
        );
    }

    start_service(sc.0)?;
    Ok("GithubJS 守护服务已安装并运行（SYSTEM）".to_string())
}

fn start_service(sc: isize) -> Result<(), String> {
    let ok = unsafe { StartServiceW(sc, 0, std::ptr::null()) };
    if ok == 0 {
        let code = unsafe { GetLastError() };
        if code != ERROR_SERVICE_ALREADY_RUNNING {
            return Err(format!("启动服务失败（Win32 {code}）"));
        }
    }
    Ok(())
}

/// 停止并等待服务完全退出，释放被服务进程占用的 exe 文件。
/// 服务未安装或已停止时直接返回成功。
pub fn stop_and_wait() -> Result<(), String> {
    let state = status();
    if matches!(state, ServiceState::NotInstalled | ServiceState::Stopped) {
        return Ok(());
    }
    if state == ServiceState::StopPending {
        return if wait_for_state(ServiceState::Stopped, Duration::from_secs(10)) {
            Ok(())
        } else {
            Err("等待服务停止超时，请关闭占用 JSgithub.exe 的进程后重试".to_string())
        };
    }
    let scm = open_scm(0)?;
    let sc = match open_service(scm.0, SERVICE_STOP | SERVICE_QUERY_STATUS) {
        Ok(sc) => sc,
        Err(ERROR_SERVICE_DOES_NOT_EXIST) => return Ok(()),
        Err(code) => return Err(format!("打开服务失败（Win32 {code}）")),
    };
    let mut buf = ServiceStatus {
        service_type: SERVICE_WIN32_OWN_PROCESS,
        current_state: state_code(state),
        controls_accepted: 0,
        win32_exit_code: 0,
        service_specific_exit_code: 0,
        check_point: 0,
        wait_hint: 0,
    };
    let ok = unsafe { ControlService(sc.0, SERVICE_CONTROL_STOP, &mut buf) };
    if ok == 0 {
        let code = unsafe { GetLastError() };
        if code != ERROR_SERVICE_NOT_ACTIVE && code != ERROR_SERVICE_DOES_NOT_EXIST {
            return Err(format!("停止服务失败（Win32 {code}）"));
        }
    }
    if wait_for_state(ServiceState::Stopped, Duration::from_secs(10)) {
        Ok(())
    } else {
        Err("等待服务停止超时，请关闭占用 JSgithub.exe 的进程后重试".to_string())
    }
}

/// 启动已安装的 GithubJS 服务（用于更新失败时恢复守护）。
pub fn start() -> Result<(), String> {
    let scm = open_scm(0)?;
    let sc = match open_service(scm.0, SERVICE_START | SERVICE_QUERY_STATUS) {
        Ok(sc) => sc,
        Err(ERROR_SERVICE_DOES_NOT_EXIST) => return Ok(()),
        Err(code) => return Err(format!("打开服务失败（Win32 {code}）")),
    };
    start_service(sc.0)
}

/// 停止并删除服务。服务不存在视为成功。
pub fn uninstall() -> Result<String, String> {
    let scm = open_scm(0)?;
    let sc = match open_service(scm.0, SERVICE_STOP | SERVICE_QUERY_STATUS | DELETE) {
        Ok(sc) => sc,
        Err(ERROR_SERVICE_DOES_NOT_EXIST) => {
            return Ok("服务未安装，无需删除".to_string());
        }
        Err(code) => return Err(format!("打开服务失败（Win32 {code}）")),
    };
    let state = status();
    if !matches!(state, ServiceState::Stopped | ServiceState::NotInstalled) {
        let mut buf = ServiceStatus {
            service_type: SERVICE_WIN32_OWN_PROCESS,
            current_state: state_code(state),
            controls_accepted: 0,
            win32_exit_code: 0,
            service_specific_exit_code: 0,
            check_point: 0,
            wait_hint: 0,
        };
        unsafe {
            ControlService(sc.0, SERVICE_CONTROL_STOP, &mut buf);
        }
        let _ = wait_for_state(ServiceState::Stopped, Duration::from_secs(10));
    }
    let ok = unsafe { DeleteService(sc.0) };
    if ok == 0 {
        let code = unsafe { GetLastError() };
        if code != ERROR_SERVICE_DOES_NOT_EXIST {
            return Err(format!("删除服务失败（Win32 {code}）"));
        }
    }
    Ok("GithubJS 守护服务已停止并删除".to_string())
}

fn state_code(state: ServiceState) -> u32 {
    match state {
        ServiceState::Stopped | ServiceState::NotInstalled => SERVICE_STOPPED,
        ServiceState::StartPending => SERVICE_START_PENDING,
        ServiceState::StopPending => SERVICE_STOP_PENDING,
        ServiceState::Running => SERVICE_RUNNING,
        ServiceState::Paused => SERVICE_PAUSED,
        ServiceState::Unknown => 0,
    }
}

fn wait_for_state(target: ServiceState, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if status() == target {
            return true;
        }
        thread::sleep(Duration::from_millis(150));
    }
    status() == target
}

pub const SERVICE_NAME_PUBLIC: &str = SERVICE_NAME;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_labels_are_stable() {
        assert_eq!(ServiceState::NotInstalled.label(), "未安装");
        assert_eq!(ServiceState::Running.label(), "运行中（SYSTEM）");
        assert!(ServiceState::Running.is_running());
        assert!(ServiceState::Stopped.is_installed());
        assert!(!ServiceState::NotInstalled.is_installed());
    }

    #[test]
    fn binary_path_contains_service_args() {
        let path = service_binary_path(
            Path::new(r"C:\Users\fan15\AppData\Local\JSgithub\config\config.json"),
            Path::new(r"C:\Users\fan15\AppData\Local\JSgithub\config\github_hosts.txt"),
        )
        .expect("path");
        assert!(path.contains("--service"));
        assert!(path.contains("--config"));
        assert!(path.contains("--candidates"));
    }
}
