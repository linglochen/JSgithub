//! GithubJS 守护服务运行时（Session 0，LocalSystem，无界面）
//!
//! 复用 `link_watch` 引擎：从显式配置/候选路径读取快照，持续探测并自动切换。
//! GUI 通过 SCM 查询状态、通过用户数据目录下的 config.json 共享设置。

use crate::core::service::ServiceEvent;
use crate::core::{config, hosts, link_watch, logger, network};
use crate::win32::service::SERVICE_NAME_PUBLIC;
use serde::Serialize;
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::mpsc;
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime};

const SERVICE_WIN32_OWN_PROCESS: u32 = 0x0000_0010;
const SERVICE_ACCEPT_STOP: u32 = 0x0000_0001;
const SERVICE_ACCEPT_SHUTDOWN: u32 = 0x0000_0004;
const SERVICE_CONTROL_STOP: u32 = 0x0000_0001;
const SERVICE_CONTROL_SHUTDOWN: u32 = 0x0000_0005;

const SERVICE_STOPPED: u32 = 0x0000_0001;
const SERVICE_START_PENDING: u32 = 0x0000_0002;
const SERVICE_STOP_PENDING: u32 = 0x0000_0003;
const SERVICE_RUNNING: u32 = 0x0000_0004;

static STOP: AtomicBool = AtomicBool::new(false);
static STATUS_HANDLE: AtomicIsize = AtomicIsize::new(0);
static PATHS: OnceLock<(PathBuf, PathBuf)> = OnceLock::new();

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

type HandlerFn = extern "system" fn(u32, u32, *mut c_void, *mut c_void) -> u32;
type ServiceMainFn = extern "system" fn(u32, *mut *mut u16);

#[repr(C)]
struct ServiceTableEntry {
    name: *const u16,
    proc_: Option<ServiceMainFn>,
}

#[link(name = "advapi32")]
extern "system" {
    fn StartServiceCtrlDispatcherW(table: *const ServiceTableEntry) -> i32;
    fn RegisterServiceCtrlHandlerExW(
        name: *const u16,
        handler: Option<HandlerFn>,
        context: *mut c_void,
    ) -> isize;
    fn SetServiceStatus(handle: isize, status: *const ServiceStatus) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn GetLastError() -> u32;
}

fn to_wide(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

#[derive(Serialize)]
struct StatusFile {
    pid: u32,
    running: bool,
    updated_at: String,
    active_domains: usize,
    last_event: String,
    version: String,
}

/// 数据根目录：config 路径为 `<root>\\config\\config.json` 时取 `<root>`。
fn data_root(config_path: &Path) -> PathBuf {
    let dir = config_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    if dir.file_name().and_then(|s| s.to_str()) == Some("config") {
        dir.parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."))
    } else {
        dir
    }
}

/// 服务入口：由 main() 在检测到 `--service` 时调用。
pub fn run(config_path: PathBuf, candidates_path: PathBuf) -> Result<(), String> {
    let _ = PATHS.set((config_path.clone(), candidates_path));
    let root = data_root(&config_path);
    let log_dir = root.join("log");
    let data_dir = root.join("data");
    let _ = std::fs::create_dir_all(&log_dir);
    let _ = std::fs::create_dir_all(&data_dir);
    let cfg = if config_path.exists() {
        config::load_config_at(&config_path)
    } else {
        config::AppConfig::default()
    };
    logger::init(log_dir.join("service.log"), cfg.debug_logging);
    logger::info(format!(
        "GithubJS 服务启动：config={} candidates={}",
        config_path.display(),
        PATHS
            .get()
            .map(|(_, c)| c.display().to_string())
            .unwrap_or_default()
    ));

    let name = to_wide(SERVICE_NAME_PUBLIC);
    let table = [
        ServiceTableEntry {
            name: name.as_ptr(),
            proc_: Some(service_main),
        },
        ServiceTableEntry {
            name: std::ptr::null(),
            proc_: None,
        },
    ];
    let ok = unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) };
    if ok == 0 {
        let code = unsafe { GetLastError() };
        return Err(format!(
            "连接服务控制管理器失败（Win32 {code}）；该参数仅用于 SCM 启动"
        ));
    }
    Ok(())
}

extern "system" fn service_main(_argc: u32, _argv: *mut *mut u16) {
    let name = to_wide(SERVICE_NAME_PUBLIC);
    let handle = unsafe {
        RegisterServiceCtrlHandlerExW(name.as_ptr(), Some(handler), std::ptr::null_mut())
    };
    if handle == 0 {
        return;
    }
    STATUS_HANDLE.store(handle, Ordering::Release);
    set_status(
        handle,
        SERVICE_START_PENDING,
        SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN,
        1,
        10_000,
    );

    let (config_path, candidates_path) = match PATHS.get() {
        Some((c, k)) => (c.clone(), k.clone()),
        None => {
            set_status(handle, SERVICE_STOPPED, 0, 0, 0);
            return;
        }
    };

    set_status(
        handle,
        SERVICE_RUNNING,
        SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN,
        0,
        0,
    );

    worker(config_path, candidates_path);

    set_status(handle, SERVICE_STOP_PENDING, 0, 1, 5_000);
    set_status(handle, SERVICE_STOPPED, 0, 0, 0);
}

extern "system" fn handler(
    control: u32,
    _event_type: u32,
    _event_data: *mut c_void,
    _context: *mut c_void,
) -> u32 {
    if control == SERVICE_CONTROL_STOP || control == SERVICE_CONTROL_SHUTDOWN {
        STOP.store(true, Ordering::Release);
        link_watch::stop();
        let handle = STATUS_HANDLE.load(Ordering::Acquire);
        if handle != 0 {
            set_status(handle, SERVICE_STOP_PENDING, 0, 1, 5_000);
        }
    }
    0
}

fn set_status(handle: isize, state: u32, accepted: u32, checkpoint: u32, wait_hint: u32) {
    let status = ServiceStatus {
        service_type: SERVICE_WIN32_OWN_PROCESS,
        current_state: state,
        controls_accepted: accepted,
        win32_exit_code: 0,
        service_specific_exit_code: 0,
        check_point: checkpoint,
        wait_hint,
    };
    unsafe {
        SetServiceStatus(handle, &status);
    }
}

struct ServiceWatch {
    config_path: PathBuf,
    candidates_path: PathBuf,
    cfg: config::AppConfig,
    candidates: Vec<(String, String)>,
    config_stamp: Option<SystemTime>,
    candidates_stamp: Option<SystemTime>,
    last_refresh: Instant,
}

impl ServiceWatch {
    fn new(config_path: PathBuf, candidates_path: PathBuf) -> Self {
        let mut watch = Self {
            config_path,
            candidates_path,
            cfg: config::AppConfig::default(),
            candidates: Vec::new(),
            config_stamp: None,
            candidates_stamp: None,
            last_refresh: Instant::now() - Duration::from_secs(2),
        };
        watch.reload();
        watch
    }

    fn reload(&mut self) {
        if self.config_path.exists() {
            self.cfg = config::load_config_at(&self.config_path);
            self.config_stamp = modified(&self.config_path);
        } else {
            self.cfg = config::AppConfig::default();
            self.cfg.link_watch_enabled = false;
            self.cfg.service_enabled = false;
            self.config_stamp = None;
        }
        self.candidates = hosts::load_candidate_pairs_at(&self.candidates_path).unwrap_or_default();
        self.candidates_stamp = modified(&self.candidates_path);
        self.last_refresh = Instant::now();
    }

    fn refresh_if_changed(&mut self) {
        if self.last_refresh.elapsed() < Duration::from_millis(800) {
            return;
        }
        let cfg_changed = modified(&self.config_path) != self.config_stamp;
        let cand_changed = modified(&self.candidates_path) != self.candidates_stamp;
        if cfg_changed || cand_changed || !self.config_path.exists() {
            self.reload();
            logger::info(format!(
                "服务配置已重载：hosts守护={} 服务开关={} 候选={}",
                self.cfg.link_watch_enabled,
                self.cfg.service_enabled,
                self.candidates.len()
            ));
        } else {
            self.last_refresh = Instant::now();
        }
    }

    fn input(&mut self) -> link_watch::WatchInput {
        self.refresh_if_changed();
        link_watch::WatchInput {
            enabled: self.cfg.service_enabled && self.cfg.link_watch_enabled,
            interval_ms: self.cfg.link_watch_interval_ms as u64,
            timeout_ms: self.cfg.link_watch_timeout_ms as u64,
            strict_tls: self.cfg.strict_tls_verify,
            tls_fallback: self.cfg.tls_failure_fallback,
            is_admin: true,
            candidates: self.candidates.clone(),
            test_timeout_secs: self.cfg.test_timeout_secs,
        }
    }
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

fn worker(config_path: PathBuf, candidates_path: PathBuf) {
    let data_dir = data_root(&config_path).join("data");
    let _ = std::fs::create_dir_all(&data_dir);
    let mut watch = ServiceWatch::new(config_path, candidates_path);
    let (tx, rx) = mpsc::channel::<ServiceEvent>();
    let handle = link_watch::spawn(tx, move || watch.input());

    let mut last_status = Instant::now() - Duration::from_secs(10);
    let mut last_event = "服务已启动".to_string();
    while !STOP.load(Ordering::Acquire) {
        match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(ev) => {
                last_event = log_event(&ev);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        if last_status.elapsed() >= Duration::from_secs(5) {
            write_status(&data_dir, true, &last_event);
            last_status = Instant::now();
        }
    }

    link_watch::stop();
    let _ = handle.join();
    write_status(&data_dir, false, "服务已停止");
    logger::info("GithubJS 服务已停止");
}

fn log_event(ev: &ServiceEvent) -> String {
    match ev {
        ServiceEvent::LinkFailover {
            domain,
            from,
            to,
            latency_ms,
        } => {
            let msg = format!("链路自动切换：{domain} {from} -> {to}（{latency_ms} ms）");
            logger::info(&msg);
            msg
        }
        ServiceEvent::LinkSpeed {
            domain,
            ip,
            speed_kbps,
            latency_ms,
            reason,
        } => {
            let speed = speed_kbps
                .map(network::SpeedResult::format_speed)
                .unwrap_or_else(|| "测速失败".to_string());
            let msg = format!(
                "切换后测速：{domain} ({ip}) {speed}，TCP {} ms{}",
                latency_ms.unwrap_or(0),
                reason
                    .as_deref()
                    .map(|r| format!("（{r}）"))
                    .unwrap_or_default()
            );
            logger::info(&msg);
            msg
        }
        ServiceEvent::LinkWatchNotice { level, message } => {
            if *level >= 2 {
                logger::warn(message);
            } else {
                logger::info(message);
            }
            message.clone()
        }
        ServiceEvent::OpFinished { message, .. } => {
            logger::info(message);
            message.clone()
        }
        other => format!("{other:?}"),
    }
}

fn write_status(data_dir: &Path, running: bool, last_event: &str) {
    let status = StatusFile {
        pid: std::process::id(),
        running,
        updated_at: chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
        active_domains: hosts::count_accel_entries(),
        last_event: last_event.to_string(),
        version: config::APP_VERSION.to_string(),
    };
    let Ok(json) = serde_json::to_vec_pretty(&status) else {
        return;
    };
    let _ =
        crate::core::secure_store::write_bytes(&data_dir.join("service_status.json"), &json, true);
}
