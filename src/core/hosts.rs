//! 系统 hosts 管理与本地候选清单（github_hosts.txt）管理
//!
//! 关键设计：
//! - 字节级无损保留用户原 hosts（含 GBK 注释、UTF-8 BOM、CRLF/LF 风格）；
//! - 加速段置顶写入，保证 Windows DNS "首个命中生效" 规则优先；
//! - 白名单后缀 + 公网 IPv4/IPv6 双保险校验，防污染与钓鱼；
//! - 首次备份绝不覆盖，还原/移除均走 `fileio::safe_write_bytes` 零残留引擎。

use crate::core::{config, fileio, logger};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

pub const HOSTS_PATH: &str = r"C:\Windows\System32\drivers\etc\hosts";
pub const BACKUP_PATH: &str = r"C:\Windows\System32\drivers\etc\hosts.github_backup";
pub const ETC_DIR: &str = r"C:\Windows\System32\drivers\etc";
pub const CANDIDATE_FILENAME: &str = "github_hosts.txt";

pub const START_MARKER: &str = "# === GitHub Accelerate Start ===";
pub const END_MARKER: &str = "# === GitHub Accelerate End ===";
const REMOTE_LINE_MARK: &str = "  # gha:remote";
const MAX_REMOTE_PER_DOMAIN: usize = 6;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub const ALLOWED_DOMAIN_SUFFIXES: &[&str] = &[
    "github.com",
    "github.io",
    "github.blog",
    "github.community",
    "githubstatus.com",
    "githubcopilot.com",
    "githubusercontent.com",
    "githubassets.com",
    "fastly.net",
    "amazonaws.com",
    "vscode.dev",
];

const GITHUB_CONTENT_IPS: &[&str] = &[
    "185.199.108.133",
    "185.199.109.133",
    "185.199.110.133",
    "185.199.111.133",
];

const GITHUB_ASSETS_IPS: &[&str] = &[
    "185.199.108.154",
    "185.199.109.154",
    "185.199.110.154",
    "185.199.111.154",
];

const GITHUB_PAGES_IPS: &[&str] = &[
    "185.199.108.153",
    "185.199.109.153",
    "185.199.110.153",
    "185.199.111.153",
];

pub const BUILTIN_FALLBACKS: &[(&str, &[&str])] = &[
    (
        "github.com",
        &[
            "20.205.243.166",
            "20.27.177.113",
            "20.200.245.247",
            "20.207.73.82",
            "140.82.112.3",
            "140.82.113.3",
            "140.82.114.3",
            "140.82.121.3",
            "140.82.121.4",
        ],
    ),
    (
        "api.github.com",
        &[
            "20.205.243.168",
            "20.200.245.245",
            "20.27.177.116",
            "140.82.112.6",
            "140.82.113.6",
            "140.82.114.6",
            "140.82.121.6",
        ],
    ),
    (
        "codeload.github.com",
        &[
            "20.205.243.165",
            "20.200.245.246",
            "20.27.177.114",
            "140.82.112.10",
            "140.82.113.10",
            "140.82.121.10",
        ],
    ),
    (
        "gist.github.com",
        &[
            "20.205.243.166",
            "20.27.177.113",
            "140.82.112.9",
            "140.82.113.9",
            "140.82.114.9",
        ],
    ),
    (
        "uploads.github.com",
        &["140.82.112.10", "140.82.113.10", "140.82.114.10"],
    ),
    (
        "alive.github.com",
        &["140.82.112.25", "140.82.113.25", "140.82.114.25"],
    ),
    (
        "collector.github.com",
        &["140.82.112.22", "140.82.113.22", "140.82.114.22"],
    ),
    ("github.githubassets.com", GITHUB_ASSETS_IPS),
    ("assets-cdn.github.com", GITHUB_PAGES_IPS),
    ("github.io", GITHUB_PAGES_IPS),
    ("githubstatus.com", GITHUB_PAGES_IPS),
    ("raw.githubusercontent.com", GITHUB_CONTENT_IPS),
    ("objects.githubusercontent.com", GITHUB_CONTENT_IPS),
    ("release-assets.githubusercontent.com", GITHUB_CONTENT_IPS),
    ("avatars.githubusercontent.com", GITHUB_CONTENT_IPS),
    ("user-images.githubusercontent.com", GITHUB_CONTENT_IPS),
    ("media.githubusercontent.com", GITHUB_CONTENT_IPS),
    (
        "private-user-images.githubusercontent.com",
        GITHUB_CONTENT_IPS,
    ),
    ("camo.githubusercontent.com", GITHUB_CONTENT_IPS),
    ("gist.githubusercontent.com", GITHUB_CONTENT_IPS),
    ("cloud.githubusercontent.com", GITHUB_CONTENT_IPS),
];

const CANDIDATE_TEMPLATE: &str = "\
# ============================================================
# github_hosts.txt —— JSgithub · GitHub 加速器 IP 候选列表
# 格式：每行一条「IP 域名」，支持 # 注释、IPv4 与 IPv6
# ============================================================

# ---- github.com ----
140.82.112.3 github.com
140.82.113.3 github.com
140.82.114.3 github.com
20.27.177.113 github.com
20.205.243.166 github.com

# ---- api.github.com ----
140.82.112.6 api.github.com
140.82.113.6 api.github.com
20.205.243.168 api.github.com

# ---- codeload.github.com ----
140.82.112.10 codeload.github.com
140.82.113.10 codeload.github.com

# ---- gist.github.com ----
140.82.112.9 gist.github.com

# ---- github.global.ssl.fastly.net ----
199.232.69.194 github.global.ssl.fastly.net
151.101.1.194 github.global.ssl.fastly.net

# ---- githubusercontent ----
185.199.108.133 raw.githubusercontent.com
185.199.109.133 raw.githubusercontent.com
185.199.108.133 gist.githubusercontent.com
185.199.109.133 gist.githubusercontent.com
185.199.108.133 objects.githubusercontent.com
185.199.109.133 objects.githubusercontent.com
185.199.108.133 avatars.githubusercontent.com
185.199.109.133 avatars.githubusercontent.com
185.199.108.133 user-images.githubusercontent.com
";

#[derive(Clone, Debug)]
pub struct WriteReport {
    pub method: fileio::WriteMethod,
    pub cleared_readonly: bool,
    pub mismatched: Vec<String>,
}

pub fn candidate_path() -> PathBuf {
    config::config_dir().join(CANDIDATE_FILENAME)
}

fn read_candidate_text(path: &Path) -> Result<String, String> {
    crate::core::secure_store::read_string(path)
}

fn write_candidate_text(path: &Path, text: &str) -> Result<(), String> {
    crate::core::secure_store::write_string(path, text)
}

/// 校验是否为合法公网 IPv4 / IPv6 地址（拦截私网/回环/链路本地/组播/未指定）
pub fn is_public_ip(text: &str) -> bool {
    let Ok(ip) = text.trim().parse::<IpAddr>() else {
        return false;
    };
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            if v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_documentation()
                || v4.is_unspecified()
                || v4.is_multicast()
            {
                return false;
            }
            // CGNAT 100.64.0.0/10, benchmark 198.18.0.0/15, reserved >=240
            if (a == 100 && (64..=127).contains(&b))
                || (a == 198 && (b == 18 || b == 19))
                || a >= 240
                || a == 0
            {
                return false;
            }
            true
        }
        IpAddr::V6(v6) => {
            let seg0 = v6.segments()[0];
            if v6.is_loopback() || v6.is_unspecified() || v6.is_multicast() {
                return false;
            }
            // Unique local fc00::/7, link-local fe80::/10
            if (seg0 & 0xfe00) == 0xfc00 || (seg0 & 0xffc0) == 0xfe80 {
                return false;
            }
            true
        }
    }
}

pub fn looks_like_ip(text: &str) -> bool {
    text.trim().parse::<IpAddr>().is_ok()
}

pub fn looks_like_domain(text: &str) -> bool {
    let s = text.trim();
    if s.is_empty() || s.len() > 253 || s.contains("..") {
        return false;
    }
    let bytes = s.as_bytes();
    if !bytes.first().is_some_and(|b| b.is_ascii_alphanumeric())
        || !bytes.last().is_some_and(|b| b.is_ascii_alphanumeric())
    {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'.' || *b == b'-')
}

pub fn is_allowed_domain(domain: &str) -> bool {
    let d = domain.trim().trim_end_matches('.').to_ascii_lowercase();
    if !looks_like_domain(&d) {
        return false;
    }
    ALLOWED_DOMAIN_SUFFIXES
        .iter()
        .any(|suf| d == *suf || d.ends_with(&format!(".{suf}")))
}

pub fn filter_allowed_entries(pairs: &[(String, String)]) -> (Vec<(String, String)>, usize) {
    let mut allowed = Vec::new();
    let mut rejected = 0usize;
    for (ip, domain) in pairs {
        if is_public_ip(ip) && is_allowed_domain(domain) {
            allowed.push((ip.clone(), domain.to_ascii_lowercase()));
        } else {
            rejected += 1;
        }
    }
    (allowed, rejected)
}

pub fn with_builtin_fallbacks(pairs: &[(String, String)]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = pairs.to_vec();
    let mut seen: HashSet<(String, String)> = out
        .iter()
        .map(|(ip, d)| (ip.clone(), d.to_ascii_lowercase()))
        .collect();

    // 无论本地列表是否已有该域名，都将官方核心兜底 IP 补齐，避免缺失 githubassets / release-assets 等关键域
    for (domain, ips) in BUILTIN_FALLBACKS {
        let dom = (*domain).to_string();
        for ip in *ips {
            let key = ((*ip).to_string(), dom.clone());
            if seen.insert(key.clone()) {
                out.push(key);
            }
        }
    }
    out
}

/// 返回指定 GitHub 域名（含泛子域）对应的内置官方兜底 IP 列表（用于本地代理零配置兜底）
pub fn builtin_ips_for_domain(domain: &str) -> Vec<String> {
    let d = domain.trim().trim_end_matches('.').to_ascii_lowercase();
    for (dom, ips) in BUILTIN_FALLBACKS {
        if *dom == d {
            return ips.iter().map(|s| (*s).to_string()).collect();
        }
    }
    if d.ends_with(".githubusercontent.com") {
        return GITHUB_CONTENT_IPS
            .iter()
            .map(|s| (*s).to_string())
            .collect();
    }
    if d.ends_with(".githubassets.com") {
        return GITHUB_ASSETS_IPS.iter().map(|s| (*s).to_string()).collect();
    }
    if d.ends_with(".github.io") {
        return GITHUB_PAGES_IPS.iter().map(|s| (*s).to_string()).collect();
    }
    if d.ends_with(".github.com") {
        return BUILTIN_FALLBACKS
            .iter()
            .find(|(dom, _)| *dom == "github.com")
            .map(|(_, ips)| ips.iter().map(|s| (*s).to_string()).collect())
            .unwrap_or_default();
    }
    Vec::new()
}

/// 字节级查找子切片
fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// 字节级无损移除加速段（完整段 + 未闭合残段），绝不破坏原始 GBK/ANSI 注释字节
pub fn remove_accel_sections_bytes(raw: &[u8]) -> Vec<u8> {
    let start_pat = START_MARKER.as_bytes();
    let end_pat = END_MARKER.as_bytes();
    let mut buf = raw.to_vec();

    while let Some(start) = find_subslice(&buf, start_pat) {
        let search_from = start + start_pat.len();
        if let Some(rel_end) = find_subslice(&buf[search_from..], end_pat) {
            let mut end = search_from + rel_end + end_pat.len();
            while end < buf.len() && (buf[end] == b' ' || buf[end] == b'\t') {
                end += 1;
            }
            if end < buf.len() && buf[end] == b'\r' {
                end += 1;
            }
            if end < buf.len() && buf[end] == b'\n' {
                end += 1;
            }
            buf.drain(start..end);
        } else {
            // 未闭合残段：截到文件尾
            buf.truncate(start);
            break;
        }
    }
    buf
}

fn detect_newline_bytes(raw: &[u8]) -> &'static [u8] {
    if find_subslice(raw, b"\r\n").is_some() {
        b"\r\n"
    } else {
        b"\n"
    }
}

pub fn read_hosts_bytes() -> Result<Vec<u8>, String> {
    fs::read(HOSTS_PATH).map_err(|e| format!("读取系统 hosts 失败：{e}"))
}

pub fn write_hosts_bytes(data: &[u8]) -> Result<fileio::SafeWriteOutcome, fileio::SafeWriteError> {
    let _cross_process = CrossProcessHostsLock::acquire(10_000)
        .ok_or_else(|| fileio::SafeWriteError::Io("等待 hosts 跨进程写锁超时".to_string()))?;
    fileio::safe_write_bytes(Path::new(HOSTS_PATH), data, true)
}

/// 跨进程 hosts 写锁：GUI 与 SYSTEM 服务分别在不同会话，Local 命名空间无法互斥，
/// 因此使用 Global 命名互斥量；管理员/SYSTEM 均具备创建权限。
struct CrossProcessHostsLock {
    #[cfg(windows)]
    handle: usize,
}

impl CrossProcessHostsLock {
    #[cfg(windows)]
    fn acquire(timeout_ms: u32) -> Option<Self> {
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;

        #[link(name = "kernel32")]
        extern "system" {
            fn CreateMutexW(attrs: *const u8, owner: i32, name: *const u16) -> usize;
            fn WaitForSingleObject(handle: usize, ms: u32) -> u32;
            fn CloseHandle(handle: usize) -> i32;
        }

        let wide: Vec<u16> = OsStr::new(r"Global\LanQiao.JSgithub.HostsWrite.v1")
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let handle = unsafe { CreateMutexW(std::ptr::null(), 0, wide.as_ptr()) };
        if handle == 0 {
            return None;
        }
        const WAIT_OBJECT_0: u32 = 0;
        const WAIT_ABANDONED: u32 = 0x80;
        let rc = unsafe { WaitForSingleObject(handle, timeout_ms) };
        if rc == WAIT_OBJECT_0 || rc == WAIT_ABANDONED {
            Some(Self { handle })
        } else {
            unsafe {
                CloseHandle(handle);
            }
            None
        }
    }

    #[cfg(not(windows))]
    fn acquire(_timeout_ms: u32) -> Option<Self> {
        Some(Self {})
    }
}

#[cfg(windows)]
impl Drop for CrossProcessHostsLock {
    fn drop(&mut self) {
        #[link(name = "kernel32")]
        extern "system" {
            fn ReleaseMutex(handle: usize) -> i32;
            fn CloseHandle(handle: usize) -> i32;
        }
        unsafe {
            ReleaseMutex(self.handle);
            CloseHandle(self.handle);
        }
    }
}

pub fn count_accel_entries() -> usize {
    active_accel_pairs().len()
}

/// hosts 写锁：实时守护与一键加速/还原串行化，避免并发覆盖
fn hosts_write_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

/// 当前 hosts 加速段的 domain -> ip 映射（同域名按写入顺序只保留首个）
pub fn active_accel_map() -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for (ip, domain) in accel_pairs_in_order() {
        map.entry(domain).or_insert(ip);
    }
    map
}

/// 读取当前系统 hosts 加速段中正在生效的 (ip, domain) 集合
pub fn active_accel_pairs() -> HashSet<(String, String)> {
    accel_pairs_in_order().into_iter().collect()
}

fn accel_pairs_in_order() -> Vec<(String, String)> {
    let mut out = Vec::new();
    let Ok(raw) = read_hosts_bytes() else {
        return out;
    };
    let text = String::from_utf8_lossy(&raw);
    let Some(s) = text.find(START_MARKER) else {
        return out;
    };
    let rest = &text[s + START_MARKER.len()..];
    let Some(e) = rest.find(END_MARKER) else {
        return out;
    };
    for line in rest[..e].lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        let mut parts = t.split_whitespace();
        if let (Some(ip), Some(dom)) = (parts.next(), parts.next()) {
            if looks_like_ip(ip) {
                out.push((ip.to_string(), dom.to_ascii_lowercase()));
            }
        }
    }
    out
}

pub fn hosts_is_readonly() -> bool {
    fileio::is_readonly(Path::new(HOSTS_PATH))
}

/// 扫描并清理系统 etc 目录与数据目录中历史遗留的 `.tmp` / `.lqtmp`
pub fn cleanup_all_stale_temps() -> (usize, usize) {
    let (d1, f1) = fileio::cleanup_stale_temps(Path::new(ETC_DIR), "hosts.");
    let mut d2 = 0;
    let mut f2 = 0;
    for dir in [
        config::data_dir(),
        config::config_dir(),
        config::log_dir(),
        config::data_store_dir(),
        config::runtime_dir(),
    ] {
        let (d, f) = fileio::cleanup_stale_temps(&dir, "");
        d2 += d;
        f2 += f;
    }
    (d1 + d2, f1 + f2)
}

/// 首次启用前备份原始 hosts（已存在绝不覆盖）
pub fn ensure_backup() -> Result<String, String> {
    let backup = Path::new(BACKUP_PATH);
    if backup.exists() {
        logger::info(format!("已存在原始 hosts 备份，跳过备份：{BACKUP_PATH}"));
        return Ok("备份已存在".to_string());
    }
    let raw = read_hosts_bytes()?;
    let cleaned = if find_subslice(&raw, START_MARKER.as_bytes()).is_some() {
        logger::warn("首次备份前发现 hosts 已含加速段，已先剔除再保存原始备份");
        remove_accel_sections_bytes(&raw)
    } else {
        raw
    };
    fileio::safe_write_bytes(backup, &cleaned, true)
        .map_err(|e| format!("备份 hosts 失败：{e}"))?;
    logger::info(format!("已备份原始 hosts -> {BACKUP_PATH}"));
    Ok("已创建原始备份".to_string())
}

/// 把优选映射置顶写入系统 hosts，并逐域名自检
pub fn write_accel_section(
    best: &BTreeMap<String, String>,
) -> Result<WriteReport, fileio::SafeWriteError> {
    let _guard = hosts_write_lock().lock().unwrap_or_else(|e| e.into_inner());
    let raw = fs::read(HOSTS_PATH)
        .map_err(|e| fileio::SafeWriteError::Io(format!("读取 hosts 失败：{e}")))?;
    let mut original = remove_accel_sections_bytes(&raw);
    let nl = detect_newline_bytes(&original);

    // 保留 UTF-8 BOM
    let has_bom = original.starts_with(&[0xEF, 0xBB, 0xBF]);
    if has_bom {
        original.drain(0..3);
    }

    // 去掉首尾多余换行，保持整洁
    while original.first() == Some(&b'\r') || original.first() == Some(&b'\n') {
        original.remove(0);
    }
    while original.last() == Some(&b'\r') || original.last() == Some(&b'\n') {
        original.pop();
    }

    let mut out = Vec::with_capacity(original.len() + best.len() * 48 + 128);
    if has_bom {
        out.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    }
    out.extend_from_slice(START_MARKER.as_bytes());
    out.extend_from_slice(nl);
    for (domain, ip) in best {
        out.extend_from_slice(ip.as_bytes());
        out.push(b' ');
        out.extend_from_slice(domain.as_bytes());
        out.extend_from_slice(nl);
    }
    out.extend_from_slice(END_MARKER.as_bytes());
    out.extend_from_slice(nl);
    if !original.is_empty() {
        out.extend_from_slice(nl);
        out.extend_from_slice(&original);
        out.extend_from_slice(nl);
    }

    let outcome = write_hosts_bytes(&out)?;
    let mismatched = verify_accel_section(best);
    Ok(WriteReport {
        method: outcome.method,
        cleared_readonly: outcome.cleared_readonly,
        mismatched,
    })
}

pub fn find_hosts_ip(domain: &str) -> Option<String> {
    let raw = read_hosts_bytes().ok()?;
    let text = String::from_utf8_lossy(&raw);
    let target = domain.to_ascii_lowercase();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(ip) = parts.next() else { continue };
        let Some(dom) = parts.next() else { continue };
        if dom.eq_ignore_ascii_case(&target) && looks_like_ip(ip) {
            return Some(ip.to_string());
        }
    }
    None
}

pub fn verify_accel_section(best: &BTreeMap<String, String>) -> Vec<String> {
    let mut mismatched = Vec::new();
    for (domain, expected) in best {
        let actual = find_hosts_ip(domain);
        if actual.as_deref() != Some(expected.as_str()) {
            mismatched.push(format!(
                "{domain}（期望 {expected}，实际 {}）",
                actual.as_deref().unwrap_or("无")
            ));
        }
    }
    if mismatched.is_empty() {
        logger::info(format!(
            "hosts 写入后自检通过：{} 个域名均命中加速段",
            best.len()
        ));
    } else {
        logger::error(format!("hosts 写入后自检不一致：{}", mismatched.join("；")));
    }
    mismatched
}

pub fn restore_from_backup() -> Result<String, String> {
    let _guard = hosts_write_lock().lock().unwrap_or_else(|e| e.into_inner());
    let backup = Path::new(BACKUP_PATH);
    if backup.exists() {
        let raw = fs::read(backup).map_err(|e| format!("读取备份失败：{e}"))?;
        let cleaned = if find_subslice(&raw, START_MARKER.as_bytes()).is_some() {
            logger::warn("备份含历史加速段，还原时已自动剔除");
            remove_accel_sections_bytes(&raw)
        } else {
            raw
        };
        let out = write_hosts_bytes(&cleaned).map_err(|e| format!("还原 hosts 失败：{e}"))?;
        logger::info(format!("已用备份还原 hosts（{}）", out.method.label()));
        let _ = flush_dns();
        return Ok(format!("hosts 已从原始备份还原（{}）", out.method.label()));
    }

    let raw = read_hosts_bytes()?;
    if find_subslice(&raw, START_MARKER.as_bytes()).is_none() {
        return Ok("未发现备份文件，且 hosts 中无加速段（已是原始状态）".to_string());
    }
    let cleaned = remove_accel_sections_bytes(&raw);
    let out = write_hosts_bytes(&cleaned).map_err(|e| format!("移除加速段失败：{e}"))?;
    let _ = flush_dns();
    logger::info(format!(
        "备份缺失，已按标记移除加速段（{}）",
        out.method.label()
    ));
    Ok(format!(
        "备份缺失，已按标记安全移除加速段（{}）",
        out.method.label()
    ))
}

pub fn flush_dns() -> bool {
    let mut cmd = Command::new("ipconfig");
    cmd.arg("/flushdns");
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    match cmd.output() {
        Ok(out) if out.status.success() => {
            logger::info("DNS 缓存刷新成功（ipconfig /flushdns）");
            true
        }
        Ok(out) => {
            logger::warn(format!("DNS 缓存刷新返回非零：{:?}", out.status.code()));
            false
        }
        Err(e) => {
            logger::warn(format!("执行 ipconfig /flushdns 失败：{e}"));
            false
        }
    }
}

// ---------------------------------------------------------------------------
// 候选清单（github_hosts.txt）管理
// ---------------------------------------------------------------------------

pub fn parse_pairs(text: &str) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim().trim_start_matches('\u{feff}');
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(ip) = parts.next() else { continue };
        let Some(domain) = parts.next() else { continue };
        if looks_like_ip(ip) && looks_like_domain(domain) {
            pairs.push((ip.to_string(), domain.to_ascii_lowercase()));
        }
    }
    pairs
}

pub fn load_candidate_pairs() -> Result<Vec<(String, String)>, String> {
    let path = candidate_path();
    if !path.exists() {
        write_candidate_text(&path, CANDIDATE_TEMPLATE)
            .map_err(|e| format!("生成候选模板失败：{e}"))?;
        logger::info(format!("已自动生成默认候选清单：{}", path.display()));
    }
    load_candidate_pairs_at(&path)
}

/// 服务模式按显式路径读取候选清单；文件缺失时返回空列表，不生成模板。
pub fn load_candidate_pairs_at(path: &Path) -> Result<Vec<(String, String)>, String> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let text = read_candidate_text(path).map_err(|e| format!("读取候选清单失败：{e}"))?;
    Ok(parse_pairs(&text))
}

pub fn add_candidate_pair(ip: &str, domain: &str) -> Result<(), String> {
    let path = candidate_path();
    if !path.exists() {
        let _ = load_candidate_pairs()?;
    }
    let mut text = read_candidate_text(&path).unwrap_or_default();
    if !text.ends_with('\n') && !text.is_empty() {
        text.push('\n');
    }
    text.push_str(&format!(
        "{} {}\n",
        ip.trim(),
        domain.trim().to_ascii_lowercase()
    ));
    write_candidate_text(&path, &text)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

pub fn replace_candidate_pair(
    old_ip: &str,
    old_domain: &str,
    new_ip: &str,
    new_domain: &str,
) -> Result<bool, String> {
    let path = candidate_path();
    let text = read_candidate_text(&path).map_err(|e| e.to_string())?;
    let mut changed = false;
    let mut out = Vec::new();
    for line in text.lines() {
        let t = line.trim();
        if !changed && !t.is_empty() && !t.starts_with('#') {
            let parts: Vec<&str> = t.split_whitespace().collect();
            if parts.len() >= 2 && parts[0] == old_ip && parts[1].eq_ignore_ascii_case(old_domain) {
                out.push(format!(
                    "{} {}",
                    new_ip.trim(),
                    new_domain.trim().to_ascii_lowercase()
                ));
                changed = true;
                continue;
            }
        }
        out.push(line.to_string());
    }
    if changed {
        let content = out.join("\n") + "\n";
        write_candidate_text(&path, &content).map_err(|e| e.to_string())?;
    }
    Ok(changed)
}

pub fn remove_candidate_pairs(targets: &HashSet<(String, String)>) -> Result<usize, String> {
    let path = candidate_path();
    let text = read_candidate_text(&path).map_err(|e| e.to_string())?;
    let mut kept = Vec::new();
    let mut removed = 0usize;
    for line in text.lines() {
        let t = line.trim();
        if !t.is_empty() && !t.starts_with('#') {
            let parts: Vec<&str> = t.split_whitespace().collect();
            if parts.len() >= 2
                && targets.contains(&(parts[0].to_string(), parts[1].to_ascii_lowercase()))
            {
                removed += 1;
                continue;
            }
        }
        kept.push(line.to_string());
    }
    if removed > 0 {
        let content = kept.join("\n") + "\n";
        write_candidate_text(&path, &content).map_err(|e| e.to_string())?;
    }
    Ok(removed)
}

/// 合并远端或外部文件解析出的候选（保留用户手写行，远端行每域名最多保留 MAX_REMOTE_PER_DOMAIN 条）
pub fn merge_remote_into_local(
    remote_pairs: &[(String, String)],
    mark_remote: bool,
) -> Result<(usize, usize), String> {
    let path = candidate_path();
    if !path.exists() {
        let _ = load_candidate_pairs()?;
    }
    let text = read_candidate_text(&path).map_err(|e| e.to_string())?;
    let original: HashSet<(String, String)> = parse_pairs(&text).into_iter().collect();
    let mut seen = original.clone();
    let mut new_lines = Vec::new();
    for (ip, domain) in remote_pairs {
        let key = (ip.clone(), domain.to_ascii_lowercase());
        if seen.insert(key.clone()) {
            if mark_remote {
                new_lines.push(format!("{} {}{}", key.0, key.1, REMOTE_LINE_MARK));
            } else {
                new_lines.push(format!("{} {}", key.0, key.1));
            }
        }
    }
    if new_lines.is_empty() {
        return Ok((0, original.len()));
    }

    let mut lines: Vec<String> = text.lines().map(|s| s.to_string()).collect();
    lines.extend(new_lines);
    let pruned = prune_remote_lines(lines);
    let merged_text = pruned.join("\n") + "\n";
    write_candidate_text(&path, &merged_text).map_err(|e| e.to_string())?;

    let merged_set: HashSet<(String, String)> = parse_pairs(&merged_text).into_iter().collect();
    let added = merged_set.difference(&original).count();
    Ok((added, merged_set.len()))
}

fn prune_remote_lines(lines: Vec<String>) -> Vec<String> {
    let mut by_domain: HashMap<String, Vec<usize>> = HashMap::new();
    let mut drop_idx: HashSet<usize> = HashSet::new();
    for (idx, line) in lines.iter().enumerate() {
        if !line.contains(REMOTE_LINE_MARK) {
            continue;
        }
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 2 {
            continue;
        }
        let list = by_domain.entry(parts[1].to_ascii_lowercase()).or_default();
        list.push(idx);
        if list.len() > MAX_REMOTE_PER_DOMAIN {
            drop_idx.insert(list.remove(0));
        }
    }
    if drop_idx.is_empty() {
        return lines;
    }
    lines
        .into_iter()
        .enumerate()
        .filter(|(i, _)| !drop_idx.contains(i))
        .map(|(_, l)| l)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_whitelist_and_public_ip() {
        assert!(is_public_ip("140.82.114.3"));
        assert!(is_public_ip("2606:50c0:8000::153"));
        assert!(!is_public_ip("127.0.0.1"));
        assert!(!is_public_ip("192.168.1.1"));
        assert!(!is_public_ip("10.0.0.1"));
        assert!(!is_public_ip("100.64.0.1"));

        assert!(is_allowed_domain("github.com"));
        assert!(is_allowed_domain("api.github.com"));
        assert!(is_allowed_domain("raw.githubusercontent.com"));
        assert!(!is_allowed_domain("evilgithub.com"));
        assert!(!is_allowed_domain("bank.example.com"));
    }

    #[test]
    fn test_remove_accel_sections_preserves_gbk_bytes() {
        // 含非 UTF-8 原始字节（模拟 GBK 注释）
        let gbk_comment: &[u8] = b"# \xd6\xd0\xce\xc4\xd7\xa2\xca\xcd\r\n127.0.0.1 localhost\r\n";
        let mut raw = Vec::new();
        raw.extend_from_slice(START_MARKER.as_bytes());
        raw.extend_from_slice(b"\r\n140.82.114.3 github.com\r\n");
        raw.extend_from_slice(END_MARKER.as_bytes());
        raw.extend_from_slice(b"\r\n");
        raw.extend_from_slice(gbk_comment);

        let cleaned = remove_accel_sections_bytes(&raw);
        assert_eq!(cleaned.as_slice(), gbk_comment);
    }
}
