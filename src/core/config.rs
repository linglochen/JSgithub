//! 配置管理与内置加速 Profiles（支持损坏自动备份与默认值回填）

use crate::core::{fileio, logger};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub const APP_VERSION: &str = "1.2.0.0";
pub const APP_TITLE: &str = "JSgithub · GitHub 加速器";

pub const DEFAULT_REMOTE_SOURCES: &[&str] = &[
    "https://raw.hellogithub.com/hosts",
    "https://hosts.gitcdn.top/hosts.txt",
    "https://gitlab.com/ineo6/hosts/-/raw/master/next-hosts",
    "https://cdn.jsdelivr.net/gh/maxiaof/github-hosts@master/hosts",
    "https://cdn.jsdelivr.net/gh/521xueweihan/GitHub520@main/hosts",
    "https://fastly.jsdelivr.net/gh/521xueweihan/GitHub520@main/hosts",
    "https://gcore.jsdelivr.net/gh/521xueweihan/GitHub520@main/hosts",
];

pub const DEFAULT_MIRRORS: &[&str] = &[
    "https://gh-proxy.org/",
    "https://gh-proxy.com/",
    "https://gh-proxy.net/",
    "https://gh.dpik.top/",
    "https://hk.gh-proxy.com/",
    "https://gh.catmak.name/",
    "https://ghfile.geekertao.top/",
];

pub const DEFAULT_DOH_ENDPOINTS: &[&str] =
    &["https://dns.alidns.com/resolve", "https://doh.pub/resolve"];

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    /// 启用加速时是否先在线更新 IP 列表
    pub auto_update_on_enable: bool,
    /// 启动时是否自动检查 GitHub Release 更新
    pub auto_check_update_on_start: bool,
    /// 运行期间自动检查更新间隔（小时，0=仅启动时检查）
    pub update_check_interval_hours: u32,
    /// 定时自动刷新间隔（小时，0=关闭）
    pub refresh_interval_hours: u32,
    /// 实时链路守护：后台探测当前 hosts 映射，超时自动切换可用 IP
    pub link_watch_enabled: bool,
    /// 实时链路探测间隔（毫秒，100~10000）
    pub link_watch_interval_ms: u32,
    /// 实时链路单次探测超时（毫秒，100~5000）
    pub link_watch_timeout_ms: u32,
    /// 单次 TCP 443 测速超时（秒）
    pub test_timeout_secs: f64,
    /// 是否对核心域名启用严格 TLS 证书校验
    pub strict_tls_verify: bool,
    /// TLS 因网络干扰（重置/超时）失败时是否允许回退 TCP 可用 IP
    pub tls_failure_fallback: bool,
    /// 每域名 TLS 候选上限
    pub tls_candidate_limit: usize,
    /// 是否开启 HTTPS 首字节精确选优（防止 8ms 假连通）
    pub selection_probe_https: bool,
    /// HTTPS 精确选优每域名候选数
    pub selection_https_max_candidates: usize,
    /// HTTPS 精确选优超时（秒）
    pub selection_https_timeout: f64,
    /// 退出程序时是否保留已写入的 hosts 加速（默认 true，不破坏用户正在进行的加速）
    pub keep_accel_on_exit: bool,
    /// 开机启动主界面（HKCU Run，绝对路径）
    pub startup_enabled: bool,
    /// 安装并运行 GithubJS 守护服务（LocalSystem）
    pub service_enabled: bool,
    /// 点击关闭按钮时是否最小化到托盘
    pub minimize_to_tray: bool,
    /// Hosts 被彻底锁死或无管理员权限时，一键加速是否自动降级启用 Git 镜像加速
    pub auto_fallback_git_mirror: bool,
    /// 更新候选时是否启用 DoH（AliDNS / DNSPod）实时无污染解析补充全球边缘 IP
    pub doh_discovery_enabled: bool,
    /// 是否采集 Debug 级别详细日志
    pub debug_logging: bool,
    /// 主题模式："auto" / "light" / "dark"
    pub theme_mode: String,
    /// 首选下载/Git 镜像前缀
    pub preferred_mirror: String,
    /// 用户自定义追加镜像前缀列表
    pub custom_mirrors: Vec<String>,
    /// 远端 hosts 拉取源列表（按顺序尝试）
    pub remote_sources: Vec<String>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            auto_update_on_enable: true,
            auto_check_update_on_start: true,
            update_check_interval_hours: 24,
            refresh_interval_hours: 6,
            link_watch_enabled: true,
            link_watch_interval_ms: 1000,
            link_watch_timeout_ms: 1000,
            test_timeout_secs: 2.0,
            strict_tls_verify: true,
            tls_failure_fallback: true,
            tls_candidate_limit: 3,
            selection_probe_https: false,
            selection_https_max_candidates: 2,
            selection_https_timeout: 4.0,
            keep_accel_on_exit: true,
            startup_enabled: false,
            service_enabled: false,
            minimize_to_tray: true,
            auto_fallback_git_mirror: true,
            doh_discovery_enabled: true,
            debug_logging: false,
            theme_mode: "auto".to_string(),
            preferred_mirror: DEFAULT_MIRRORS[0].to_string(),
            custom_mirrors: Vec::new(),
            remote_sources: DEFAULT_REMOTE_SOURCES
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
        }
    }
}

impl AppConfig {
    pub fn sanitize(&mut self) {
        self.test_timeout_secs = self.test_timeout_secs.clamp(0.5, 10.0);
        self.update_check_interval_hours = self.update_check_interval_hours.min(168);
        self.refresh_interval_hours = self.refresh_interval_hours.min(168);
        self.link_watch_interval_ms = self.link_watch_interval_ms.clamp(100, 10_000);
        self.link_watch_timeout_ms = self.link_watch_timeout_ms.clamp(100, 5_000);
        self.tls_candidate_limit = self.tls_candidate_limit.clamp(1, 10);
        self.selection_https_max_candidates = self.selection_https_max_candidates.clamp(1, 6);
        self.selection_https_timeout = self.selection_https_timeout.clamp(1.0, 15.0);
        if !matches!(self.theme_mode.as_str(), "auto" | "light" | "dark") {
            self.theme_mode = "auto".to_string();
        }
        if !self.preferred_mirror.starts_with("https://")
            || self.preferred_mirror.contains("ghfast.top")
            || self.preferred_mirror.contains("ghproxy.net")
        {
            self.preferred_mirror = DEFAULT_MIRRORS[0].to_string();
        }
        self.custom_mirrors.retain(|m| {
            let t = m.trim();
            t.starts_with("https://") && t.len() <= 256
        });
        for m in &mut self.custom_mirrors {
            *m = format!("{}/", m.trim().trim_end_matches('/'));
        }
        // 自动合并新增的内置稳定源（保留用户自定义源，确保升级即享全网多源聚合）
        for src in DEFAULT_REMOTE_SOURCES {
            let s = (*src).to_string();
            if !self.remote_sources.contains(&s) {
                self.remote_sources.push(s);
            }
        }
    }

    /// 合并内置与用户自定义镜像列表（去重）
    pub fn all_mirrors(&self) -> Vec<String> {
        let mut out = Vec::new();
        for m in &self.custom_mirrors {
            let norm = format!("{}/", m.trim().trim_end_matches('/'));
            if norm.starts_with("https://") && !out.contains(&norm) {
                out.push(norm);
            }
        }
        for m in DEFAULT_MIRRORS {
            let norm = (*m).to_string();
            if !out.contains(&norm) {
                out.push(norm);
            }
        }
        out
    }
}

static DATA_DIR: OnceLock<PathBuf> = OnceLock::new();

const INSTALL_REG_KEY: &str = r"SOFTWARE\LanQiao\JSgithub";

/// 安装版由 MSI 写入 HKLM 标记；便携版无此键。
pub fn is_installed() -> bool {
    installed_data_dir().is_some()
}

pub fn installed_data_dir() -> Option<PathBuf> {
    use winreg::enums::{HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY};
    use winreg::RegKey;

    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    let key = hklm
        .open_subkey_with_flags(INSTALL_REG_KEY, KEY_READ | KEY_WOW64_64KEY)
        .ok()?;
    let mode: String = key.get_value("Mode").unwrap_or_default();
    if !mode.eq_ignore_ascii_case("installed") {
        return None;
    }
    let dir: String = key.get_value("DataDir").ok()?;
    Some(PathBuf::from(dir))
}

pub fn program_data_dir() -> PathBuf {
    std::env::var("ProgramData")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(r"C:\ProgramData"))
        .join("LanQiao")
        .join("JSgithub")
}

/// 获取可写的数据目录：安装版用 ProgramData；便携版优先 exe 同目录，不可写则降级 LocalAppData。
pub fn data_dir() -> PathBuf {
    DATA_DIR
        .get_or_init(|| {
            if let Some(d) = installed_data_dir() {
                let _ = fs::create_dir_all(&d);
                return d;
            }
            if let Ok(exe) = std::env::current_exe() {
                if let Some(dir) = exe.parent() {
                    if is_dir_writable(dir) {
                        return dir.to_path_buf();
                    }
                }
            }
            if let Ok(local) = std::env::var("LOCALAPPDATA") {
                let d = PathBuf::from(local).join("LanQiao").join("JSgithub");
                let _ = fs::create_dir_all(&d);
                return d;
            }
            std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
        })
        .clone()
}

fn is_dir_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".lq_probe_{}.lqtmp", std::process::id()));
    match fs::write(&probe, b"1") {
        Ok(()) => {
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

pub fn config_path() -> PathBuf {
    data_dir().join("config.json")
}

pub fn log_file_path() -> PathBuf {
    data_dir().join("app.log")
}

pub fn load_config() -> AppConfig {
    load_config_at(&config_path())
}

pub fn load_config_at(path: &Path) -> AppConfig {
    if !path.exists() {
        let cfg = AppConfig::default();
        let _ = save_config_at(path, &cfg);
        return cfg;
    }
    match fs::read_to_string(path) {
        Ok(text) => match serde_json::from_str::<AppConfig>(&text) {
            Ok(mut cfg) => {
                cfg.sanitize();
                cfg
            }
            Err(e) => {
                logger::warn(format!("config.json 解析失败（{e}），已备份并回退默认配置"));
                let broken = path.with_extension("json.broken");
                let _ = fs::copy(path, &broken);
                let cfg = AppConfig::default();
                let _ = save_config_at(path, &cfg);
                cfg
            }
        },
        Err(e) => {
            logger::warn(format!("读取 config.json 失败（{e}），使用默认配置"));
            AppConfig::default()
        }
    }
}

pub fn save_config(cfg: &AppConfig) -> Result<(), String> {
    save_config_at(&config_path(), cfg)
}

pub fn save_config_at(path: &Path, cfg: &AppConfig) -> Result<(), String> {
    let mut cloned = cfg.clone();
    cloned.sanitize();
    let json = serde_json::to_string_pretty(&cloned).map_err(|e| e.to_string())?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("创建配置目录失败：{e}"))?;
    }
    fileio::safe_write_bytes(path, json.as_bytes(), true)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_config_without_link_watch_fields_uses_defaults() {
        let cfg: AppConfig =
            serde_json::from_str(r#"{"test_timeout_secs":2.0}"#).expect("解析旧配置失败");
        assert!(cfg.link_watch_enabled);
        assert_eq!(cfg.link_watch_interval_ms, 1000);
        assert_eq!(cfg.link_watch_timeout_ms, 1000);
    }

    #[test]
    fn sanitize_clamps_link_watch_ranges() {
        let mut cfg = AppConfig {
            link_watch_interval_ms: 1,
            link_watch_timeout_ms: 99_999,
            ..Default::default()
        };
        cfg.sanitize();
        assert_eq!(cfg.link_watch_interval_ms, 100);
        assert_eq!(cfg.link_watch_timeout_ms, 5_000);
    }
}
