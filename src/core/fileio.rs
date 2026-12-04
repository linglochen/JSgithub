//! 零残留安全文件写入引擎（彻底根治原版 WinError 5 与 .tmp 垃圾堆积问题）
//!
//! 核心保障：
//! 1. 写入前自动清除目标文件的只读/隐藏/系统属性；
//! 2. 临时文件绝不复制只读位，由 `TempFileGuard`（RAII）托管——无论失败、取消还是 panic，
//!    `Drop` 时都会强制清除只读位并彻底删除临时文件，保证 0 残留；
//! 3. 首选同目录原子替换（MoveFileExW REPLACE_EXISTING | WRITE_THROUGH，重试 3 次）；
//! 4. 当安全软件/EDR 拦截重命名替换（WinError 5）且允许原地回退时，先删除 .tmp 再原地覆写
//!    并 `sync_all`，保留原文件对象与自定义 NTFS ACL；
//! 5. 提供 `cleanup_stale_temps` 一键清理历史遗留的只读 `hosts.*.tmp` / `*.lqtmp`。

use crate::core::logger;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const REPLACE_RETRIES: usize = 3;
const REPLACE_RETRY_BASE_MS: u64 = 60;
static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteMethod {
    Atomic,
    InPlace,
}

impl WriteMethod {
    pub fn label(self) -> &'static str {
        match self {
            Self::Atomic => "原子替换",
            Self::InPlace => "原地覆写",
        }
    }
}

#[derive(Debug)]
pub struct SafeWriteOutcome {
    pub method: WriteMethod,
    pub cleared_readonly: bool,
}

#[derive(Debug)]
pub enum SafeWriteError {
    PermissionLocked(String),
    Io(String),
}

impl std::fmt::Display for SafeWriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PermissionLocked(s) | Self::Io(s) => write!(f, "{s}"),
        }
    }
}

/// RAII 临时文件清理守卫：未 `disarm()` 时，Drop 必清除只读并删除临时文件，绝不留垃圾。
pub struct TempFileGuard {
    path: Option<PathBuf>,
}

impl TempFileGuard {
    pub fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    pub fn path(&self) -> &Path {
        self.path.as_deref().unwrap_or_else(|| Path::new(""))
    }

    pub fn disarm(&mut self) {
        self.path = None;
    }

    pub fn cleanup_now(&mut self) {
        if let Some(p) = self.path.take() {
            force_remove_file(&p);
        }
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        self.cleanup_now();
    }
}

#[cfg(windows)]
mod win_fs {
    use std::ffi::OsStr;
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    const INVALID_FILE_ATTRIBUTES: u32 = u32::MAX;
    const FILE_ATTRIBUTE_READONLY: u32 = 0x0000_0001;
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x0000_0002;
    const FILE_ATTRIBUTE_SYSTEM: u32 = 0x0000_0004;
    const FILE_ATTRIBUTE_NORMAL: u32 = 0x0000_0080;
    const MOVEFILE_REPLACE_EXISTING: u32 = 0x0000_0001;
    const MOVEFILE_WRITE_THROUGH: u32 = 0x0000_0008;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetFileAttributesW(path: *const u16) -> u32;
        fn SetFileAttributesW(path: *const u16, attrs: u32) -> i32;
        fn MoveFileExW(src: *const u16, dst: *const u16, flags: u32) -> i32;
    }

    fn to_wide(p: &Path) -> Vec<u16> {
        OsStr::new(p)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    /// 清除文件的只读/隐藏/系统属性，返回原本是否带只读位
    pub fn ensure_writable(path: &Path) -> bool {
        let wide = to_wide(path);
        unsafe {
            let attrs = GetFileAttributesW(wide.as_ptr());
            if attrs == INVALID_FILE_ATTRIBUTES {
                return false;
            }
            let was_ro = (attrs & FILE_ATTRIBUTE_READONLY) != 0;
            let mask = FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM;
            if (attrs & mask) != 0 {
                let mut new_attrs = attrs & !mask;
                if new_attrs == 0 {
                    new_attrs = FILE_ATTRIBUTE_NORMAL;
                }
                let _ = SetFileAttributesW(wide.as_ptr(), new_attrs);
            }
            was_ro
        }
    }

    pub fn is_readonly(path: &Path) -> bool {
        let wide = to_wide(path);
        unsafe {
            let attrs = GetFileAttributesW(wide.as_ptr());
            attrs != INVALID_FILE_ATTRIBUTES && (attrs & FILE_ATTRIBUTE_READONLY) != 0
        }
    }

    pub fn replace_atomic(src: &Path, dst: &Path) -> io::Result<()> {
        let s = to_wide(src);
        let d = to_wide(dst);
        unsafe {
            if MoveFileExW(
                s.as_ptr(),
                d.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            ) != 0
            {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            }
        }
    }
}

#[cfg(not(windows))]
mod win_fs {
    use std::io;
    use std::path::Path;

    pub fn ensure_writable(path: &Path) -> bool {
        if let Ok(md) = std::fs::metadata(path) {
            let mut perms = md.permissions();
            if perms.readonly() {
                perms.set_readonly(false);
                let _ = std::fs::set_permissions(path, perms);
                return true;
            }
        }
        false
    }

    pub fn is_readonly(path: &Path) -> bool {
        std::fs::metadata(path)
            .map(|m| m.permissions().readonly())
            .unwrap_or(false)
    }

    pub fn replace_atomic(src: &Path, dst: &Path) -> io::Result<()> {
        std::fs::rename(src, dst)
    }
}

pub fn is_readonly(path: &Path) -> bool {
    win_fs::is_readonly(path)
}

/// 强制删除文件：先清除只读/系统/隐藏位，最多重试 3 次
pub fn force_remove_file(path: &Path) -> bool {
    if !path.exists() {
        return true;
    }
    for attempt in 0..3 {
        let _ = win_fs::ensure_writable(path);
        match fs::remove_file(path) {
            Ok(()) => return true,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return true,
            Err(_) if attempt < 2 => {
                std::thread::sleep(Duration::from_millis(40 * (attempt as u64 + 1)));
            }
            Err(_) => return false,
        }
    }
    !path.exists()
}

fn make_temp_path(target: &Path) -> PathBuf {
    let dir = target.parent().unwrap_or_else(|| Path::new("."));
    let base = target
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("file");
    let pid = std::process::id();
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    dir.join(format!("{base}.{pid}_{seq}_{nanos:08x}.lqtmp"))
}

fn is_permission_error(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::PermissionDenied || err.raw_os_error() == Some(5)
}

/// 零残留安全写入：
/// 1. 自动剥离目标文件只读位；
/// 2. 写普通可写 `.lqtmp` + `sync_all` + 重试原子替换；
/// 3. 原子替换被拦截（WinError 5）且允许原地回退时，立即清除 `.lqtmp` 并降级原地覆写；
/// 4. 任何路径失败均由 RAII 守卫确保零残留。
pub fn safe_write_bytes(
    path: &Path,
    data: &[u8],
    allow_inplace_fallback: bool,
) -> Result<SafeWriteOutcome, SafeWriteError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            fs::create_dir_all(parent)
                .map_err(|e| SafeWriteError::Io(format!("创建目录失败：{e}")))?;
        }
    }

    let cleared_readonly = if path.exists() {
        let was_ro = win_fs::ensure_writable(path);
        if was_ro {
            logger::info(format!(
                "检测到目标文件带有只读属性，已自动清除：{}",
                path.display()
            ));
        }
        was_ro
    } else {
        false
    };

    // 第 1 级：同目录临时文件 + 原子替换（绝不复制只读位到临时文件）
    let tmp_path = make_temp_path(path);
    let mut guard = TempFileGuard::new(tmp_path.clone());

    let create_res = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(guard.path())
        .and_then(|mut f| {
            f.write_all(data)?;
            f.flush()?;
            f.sync_all()
        });

    let mut atomic_err: Option<io::Error> = None;
    match create_res {
        Ok(()) => {
            let mut replaced = false;
            for attempt in 0..REPLACE_RETRIES {
                // 每次重试前再次确认目标不是只读（防止后台安全软件瞬时改回 R 属性）
                let _ = win_fs::ensure_writable(path);
                match win_fs::replace_atomic(guard.path(), path) {
                    Ok(()) => {
                        guard.disarm();
                        replaced = true;
                        break;
                    }
                    Err(e) => {
                        atomic_err = Some(e);
                        if attempt + 1 < REPLACE_RETRIES {
                            std::thread::sleep(Duration::from_millis(
                                REPLACE_RETRY_BASE_MS * (attempt as u64 + 1),
                            ));
                        }
                    }
                }
            }
            if replaced {
                return Ok(SafeWriteOutcome {
                    method: WriteMethod::Atomic,
                    cleared_readonly,
                });
            }
        }
        Err(e) => {
            atomic_err = Some(e);
        }
    }

    // 原子替换失败：立即清理临时文件，确保进入回退或返回错误前 0 残留
    guard.cleanup_now();

    let first_err = atomic_err.unwrap_or_else(|| io::Error::other("未知写入错误"));

    // 第 2 级：若允许原地回退（针对 Windows hosts 被杀软拦截 MoveFileExW 或自定义 ACL）
    if allow_inplace_fallback {
        logger::warn(format!(
            "原子替换未通过（{}），已清理临时文件，正在尝试原地覆写：{}",
            first_err,
            path.display()
        ));
        let mut last_inplace_err: Option<io::Error> = None;
        for attempt in 0..REPLACE_RETRIES {
            let _ = win_fs::ensure_writable(path);
            let res = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(path)
                .and_then(|mut f| {
                    f.write_all(data)?;
                    f.flush()?;
                    f.sync_all()
                });
            match res {
                Ok(()) => {
                    return Ok(SafeWriteOutcome {
                        method: WriteMethod::InPlace,
                        cleared_readonly,
                    });
                }
                Err(e) => {
                    last_inplace_err = Some(e);
                    if attempt + 1 < REPLACE_RETRIES {
                        std::thread::sleep(Duration::from_millis(
                            REPLACE_RETRY_BASE_MS * (attempt as u64 + 1),
                        ));
                    }
                }
            }
        }
        let err = last_inplace_err.unwrap_or(first_err);
        if is_permission_error(&err) {
            return Err(SafeWriteError::PermissionLocked(format!(
                "拒绝访问（WinError 5）：{} 可能被安全软件/EDR 锁定防篡改（已确保零临时文件残留）",
                path.display()
            )));
        }
        return Err(SafeWriteError::Io(format!("写入失败：{err}")));
    }

    if is_permission_error(&first_err) {
        Err(SafeWriteError::PermissionLocked(format!(
            "拒绝访问（WinError 5）：{}（已自动清理临时文件）",
            path.display()
        )))
    } else {
        Err(SafeWriteError::Io(format!("写入失败：{first_err}")))
    }
}

/// 清理指定目录下所有匹配 `prefix*.tmp` / `prefix*.lqtmp` 的残留临时文件（先去只读再删）
/// 返回 (成功删除数, 删除失败数)
pub fn cleanup_stale_temps(dir: &Path, prefix: &str) -> (usize, usize) {
    let mut deleted = 0usize;
    let mut failed = 0usize;
    let Ok(rd) = fs::read_dir(dir) else {
        return (0, 0);
    };
    let prefix_lower = prefix.to_ascii_lowercase();
    for entry in rd.flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let lower = name.to_ascii_lowercase();
        let is_tmp = lower.ends_with(".tmp") || lower.ends_with(".lqtmp");
        if is_tmp && (prefix_lower.is_empty() || lower.starts_with(&prefix_lower)) {
            if force_remove_file(&p) {
                deleted += 1;
            } else {
                failed += 1;
            }
        }
    }
    (deleted, failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_safe_write_readonly_and_zero_residual() {
        let dir = std::env::temp_dir().join(format!("lq_fileio_test_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let target = dir.join("hosts_sim");
        fs::write(&target, b"old content").unwrap();
        let mut perms = fs::metadata(&target).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&target, perms).unwrap();
        assert!(is_readonly(&target));

        let out = safe_write_bytes(&target, b"new content", true).unwrap();
        assert!(out.cleared_readonly);
        assert_eq!(fs::read(&target).unwrap(), b"new content");

        // 确保目录中无任何 .tmp/.lqtmp 残留
        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| {
                let n = e.file_name().to_string_lossy().to_lowercase();
                n.ends_with(".tmp") || n.ends_with(".lqtmp")
            })
            .collect();
        assert!(leftovers.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_cleanup_stale_readonly_temps() {
        let dir = std::env::temp_dir().join(format!("lq_clean_test_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let stale = dir.join("hosts.abc12345.tmp");
        fs::write(&stale, b"junk").unwrap();
        let mut perms = fs::metadata(&stale).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&stale, perms).unwrap();

        let (del, fail) = cleanup_stale_temps(&dir, "hosts.");
        assert_eq!(del, 1);
        assert_eq!(fail, 0);
        assert!(!stale.exists());

        let _ = fs::remove_dir_all(&dir);
    }
}
