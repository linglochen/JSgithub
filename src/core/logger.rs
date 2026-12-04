//! 轮转文件日志 + 内存环形缓冲（支持 DEBUG 采集开关与 DEBUG/INFO/ERROR 颗粒度过滤）

use chrono::Local;
use std::collections::VecDeque;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;
const MAX_MEM_LINES: usize = 600;

#[derive(Clone, Debug)]
pub struct LogEntry {
    pub level: LogLevel,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum LogLevel {
    Debug = 0,
    Info = 1,
    Warn = 2,
    Error = 3,
}

struct LoggerInner {
    file_path: PathBuf,
    ring: VecDeque<LogEntry>,
    seq: u64,
}

static LOGGER: OnceLock<Mutex<LoggerInner>> = OnceLock::new();
static DEBUG_ENABLED: AtomicBool = AtomicBool::new(false);

pub fn init(log_path: PathBuf, debug_enabled: bool) {
    DEBUG_ENABLED.store(debug_enabled, Ordering::Release);
    let mut ring = VecDeque::with_capacity(MAX_MEM_LINES);
    if let Ok(content) = fs::read_to_string(&log_path) {
        let lines: Vec<&str> = content.lines().collect();
        let start = lines.len().saturating_sub(300);
        for line in &lines[start..] {
            ring.push_back(LogEntry {
                level: classify_line(line),
                text: (*line).to_string(),
            });
        }
    }
    let _ = LOGGER.set(Mutex::new(LoggerInner {
        file_path: log_path,
        ring,
        seq: 1,
    }));
}

pub fn set_debug_enabled(enabled: bool) {
    DEBUG_ENABLED.store(enabled, Ordering::Release);
    if enabled {
        debug("Debug 详细日志采集已开启");
    } else {
        info("Debug 详细日志采集已关闭");
    }
}

pub fn is_debug_enabled() -> bool {
    DEBUG_ENABLED.load(Ordering::Acquire)
}

fn classify_line(line: &str) -> LogLevel {
    if line.contains("[ERROR]") {
        LogLevel::Error
    } else if line.contains("[WARN]") || line.contains("[WARNING]") {
        LogLevel::Warn
    } else if line.contains("[DEBUG]") {
        LogLevel::Debug
    } else {
        LogLevel::Info
    }
}

pub fn log_path() -> Option<PathBuf> {
    LOGGER
        .get()
        .and_then(|m| m.lock().ok().map(|g| g.file_path.clone()))
}

pub fn log_seq() -> u64 {
    LOGGER
        .get()
        .and_then(|m| m.lock().ok().map(|g| g.seq))
        .unwrap_or(0)
}

pub fn recent_entries() -> Vec<LogEntry> {
    LOGGER
        .get()
        .and_then(|m| m.lock().ok().map(|g| g.ring.iter().cloned().collect()))
        .unwrap_or_default()
}

/// 按颗粒度过滤日志文本：
/// filter = 0 => DEBUG（全部：DEBUG + INFO + WARN + ERROR）
/// filter = 1 => INFO（常规：INFO + WARN + ERROR）
/// filter = 2 => ERROR（仅错误：ERROR）
pub fn filtered_text(filter: i32) -> String {
    let min_level = match filter {
        0 => LogLevel::Debug,
        2 => LogLevel::Error,
        _ => LogLevel::Info,
    };
    let lines: Vec<String> = recent_entries()
        .into_iter()
        .filter(|e| e.level >= min_level)
        .map(|e| e.text)
        .collect();
    if lines.is_empty() {
        match filter {
            2 => "当前无 ERROR 日志".to_string(),
            0 => "暂无日志".to_string(),
            _ => "暂无 INFO 日志".to_string(),
        }
    } else {
        lines.join("\n")
    }
}

fn write_log(level: LogLevel, msg: &str) {
    if level == LogLevel::Debug && !DEBUG_ENABLED.load(Ordering::Acquire) {
        return;
    }
    let tag = match level {
        LogLevel::Debug => "DEBUG",
        LogLevel::Info => "INFO",
        LogLevel::Warn => "WARN",
        LogLevel::Error => "ERROR",
    };
    let ts = Local::now().format("%Y-%m-%d %H:%M:%S%.3f");
    let line = format!("{ts} [{tag}] {msg}");

    if let Some(lock) = LOGGER.get() {
        if let Ok(mut guard) = lock.lock() {
            if guard.ring.len() >= MAX_MEM_LINES {
                guard.ring.pop_front();
            }
            guard.ring.push_back(LogEntry {
                level,
                text: line.clone(),
            });
            guard.seq = guard.seq.wrapping_add(1);

            let path = guard.file_path.clone();
            drop(guard);

            if let Ok(md) = fs::metadata(&path) {
                if md.len() > MAX_LOG_BYTES {
                    let rotated = path.with_extension("log.1");
                    let _ = fs::remove_file(&rotated);
                    let _ = fs::rename(&path, &rotated);
                }
            }
            if let Some(parent) = path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&path) {
                let _ = writeln!(f, "{line}");
            }
        }
    }
}

pub fn debug(msg: impl AsRef<str>) {
    write_log(LogLevel::Debug, msg.as_ref());
}

pub fn info(msg: impl AsRef<str>) {
    write_log(LogLevel::Info, msg.as_ref());
}

pub fn warn(msg: impl AsRef<str>) {
    write_log(LogLevel::Warn, msg.as_ref());
}

pub fn error(msg: impl AsRef<str>) {
    write_log(LogLevel::Error, msg.as_ref());
}
