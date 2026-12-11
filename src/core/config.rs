//! 配置管理与内置加速 Profiles（支持损坏自动备份与默认值回填）

use crate::core::logger;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub const APP_VERSION: &str = "1.6.0.0";
pub const APP_TITLE: &str = "JSgithub · GitHub 加速器";

pub const DEFAULT_REMOTE_SOURCES: &[&str] = &[
    "https://cdn.jsdelivr.net/gh/maxiaof/github-hosts@master/hosts",
    "https://cdn.jsdelivr.net/gh/521xueweihan/GitHub520@main/hosts",
    "https://fastly.jsdelivr.net/gh/521xueweihan/GitHub520@main/hosts",
    "https://gcore.jsdelivr.net/gh/521xueweihan/GitHub520@main/hosts",
    "https://testingcf.jsdelivr.net/gh/521xueweihan/GitHub520@main/hosts",
    "https://gitlab.com/ineo6/hosts/-/raw/master/next-hosts",
    "https://gh-proxy.org/https://raw.githubusercontent.com/521xueweihan/GitHub520/main/hosts",
    "https://gh-proxy.com/https://raw.githubusercontent.com/maxiaof/github-hosts/master/hosts",
    "https://hosts.gitcdn.top/hosts.txt",
    "https://raw.hellogithub.com/hosts",
];

pub const DEFAULT_MIRRORS: &[&str] = &[
    "https://gh-proxy.com/",
    "https://hk.gh-proxy.org/",
    "https://gh.dpik.top/",
    "https://gh-proxy.org/",
    "https://v6.gh-proxy.org/",
    "https://edgeone.gh-proxy.org/",
    "https://ghfile.geekertao.top/",
    "https://gh.chjina.com/",
    "https://cdn.gh-proxy.org/",
    "https://hk.gh-proxy.com/",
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
    /// 启用内置 GitHub 加速代理（仅接管 GitHub 域名）
    pub proxy_enabled: bool,
    /// 本地加速代理监听端口（127.0.0.1）
    pub proxy_port: u16,
    /// 代理上游：builtin=内置优选 IP / system=复用系统代理 / custom=自定义
    pub proxy_upstream: String,
    /// 自定义上游代理（http:// 或 socks5://）
    pub proxy_custom_url: String,
    /// 启动代理时自动写入 GitHub-only PAC（退出/停用时还原系统代理）
    pub proxy_apply_pac: bool,
    /// 本地代理内置线路是否启用免证书 TLS ClientHello SNI 分片抗阻断
    pub proxy_sni_fragment: bool,
    /// 一键加速是否联动开启本地抗 SNI 代理（双引擎：Hosts + 本地代理 HTTP PAC）
    pub enable_dual_engine: bool,
    /// 本地代理连接上游超时（毫秒）
    pub proxy_connect_timeout_ms: u32,
    /// 本地代理换 IP 重试次数
    pub proxy_retry_count: u32,
    /// 连接日志内存上限
    pub proxy_log_limit: usize,
    /// GitHub API 连接超时（秒）
    pub api_connect_timeout_secs: u32,
    /// GitHub API 读取超时（秒）
    pub api_read_timeout_secs: u32,
    /// GitHub API 403/429 限流重试次数
    pub api_max_retries: u32,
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
    /// 用户已选择“永久不再提示”退出点星弹窗
    pub star_prompt_disabled: bool,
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
            proxy_enabled: false,
            proxy_port: 17890,
            proxy_upstream: "builtin".to_string(),
            proxy_custom_url: String::new(),
            proxy_apply_pac: true,
            proxy_sni_fragment: true,
            enable_dual_engine: true,
            proxy_connect_timeout_ms: 3500,
            proxy_retry_count: 3,
            proxy_log_limit: 500,
            api_connect_timeout_secs: 6,
            api_read_timeout_secs: 10,
            api_max_retries: 1,
            test_timeout_secs: 2.0,
            strict_tls_verify: true,
            tls_failure_fallback: false,
            tls_candidate_limit: 6,
            selection_probe_https: true,
            selection_https_max_candidates: 4,
            selection_https_timeout: 4.0,
            keep_accel_on_exit: true,
            startup_enabled: false,
            service_enabled: false,
            minimize_to_tray: true,
            star_prompt_disabled: false,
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
        self.proxy_port = self.proxy_port.clamp(1024, 65_535);
        if !matches!(
            self.proxy_upstream.as_str(),
            "builtin" | "system" | "custom"
        ) {
            self.proxy_upstream = "builtin".to_string();
        }
        self.proxy_custom_url = self.proxy_custom_url.trim().to_string();
        if self.proxy_custom_url.len() > 256 {
            self.proxy_custom_url.truncate(256);
        }
        if self.proxy_upstream == "custom"
            && !(self.proxy_custom_url.starts_with("http://")
                || self.proxy_custom_url.starts_with("https://")
                || self.proxy_custom_url.starts_with("socks5://")
                || self.proxy_custom_url.starts_with("socks5h://"))
        {
            self.proxy_custom_url.clear();
            self.proxy_upstream = "builtin".to_string();
        }
        self.proxy_connect_timeout_ms = self.proxy_connect_timeout_ms.clamp(1_000, 30_000);
        self.proxy_retry_count = self.proxy_retry_count.min(5);
        self.proxy_log_limit = self.proxy_log_limit.clamp(50, 5_000);
        self.api_connect_timeout_secs = self.api_connect_timeout_secs.clamp(2, 30);
        self.api_read_timeout_secs = self.api_read_timeout_secs.clamp(3, 60);
        self.api_max_retries = self.api_max_retries.min(3);
        self.tls_candidate_limit = self.tls_candidate_limit.clamp(1, 10);
        self.selection_https_max_candidates = self.selection_https_max_candidates.clamp(1, 6);
        self.selection_https_timeout = self.selection_https_timeout.clamp(1.0, 15.0);
        if !matches!(self.theme_mode.as_str(), "auto" | "light" | "dark") {
            self.theme_mode = "auto".to_string();
        }
        if !self.preferred_mirror.starts_with("https://")
            || self.preferred_mirror.contains("ghfast.top")
            || self.preferred_mirror.contains("ghproxy.net")
            || self.preferred_mirror.contains("gh-proxy.net")
            || self.preferred_mirror.contains("gh.catmak.name")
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
const LEGACY_DIR_NAME: &str = "JSgithub";

/// 安装版由 MSI 写入 HKLM 标记；便携版无此键。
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
    let dir: String = key
        .get_value("DataDir")
        .unwrap_or_else(|_| program_data_dir().display().to_string());
    Some(PathBuf::from(dir))
}

/// MSI 安装目录；未安装或键值缺失时返回 `None`。
pub fn install_dir() -> Option<PathBuf> {
    use winreg::enums::{HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY};
    use winreg::RegKey;

    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    let key = hklm
        .open_subkey_with_flags(INSTALL_REG_KEY, KEY_READ | KEY_WOW64_64KEY)
        .ok()?;
    let dir: String = key.get_value("InstallDir").ok()?;
    if dir.trim().is_empty() {
        return None;
    }
    Some(PathBuf::from(dir))
}

/// 当前进程是否从 MSI 安装目录运行。
///
/// 仅凭 HKLM 标记不足以区分：安装版用户也可能直接运行便携 exe。
/// 因此必须同时确认当前 exe 位于 MSI 的 `InstallDir` 下。
pub fn is_installed_runtime() -> bool {
    let Some(dir) = install_dir() else {
        return false;
    };
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let exe = exe.canonicalize().unwrap_or(exe);
    let dir = dir.canonicalize().unwrap_or(dir);
    let exe = exe.to_string_lossy().to_ascii_lowercase();
    let mut dir = dir.to_string_lossy().to_ascii_lowercase();
    while dir.ends_with('\\') || dir.ends_with('/') {
        dir.pop();
    }
    exe == dir || exe.starts_with(&format!("{dir}\\")) || exe.starts_with(&format!("{dir}/"))
}

/// v1.2 及更早版本的安装版数据目录（仅用于迁移与卸载清理）。
pub fn program_data_dir() -> PathBuf {
    std::env::var("ProgramData")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(r"C:\ProgramData"))
        .join("LanQiao")
        .join(LEGACY_DIR_NAME)
}

/// v1.2 便携版曾经使用的 LocalAppData 兜底目录（仅用于迁移）。
pub fn legacy_local_data_dir() -> Option<PathBuf> {
    std::env::var("LOCALAPPDATA")
        .ok()
        .map(|local| PathBuf::from(local).join("LanQiao").join(LEGACY_DIR_NAME))
}

/// 统一的用户数据根目录：`%LOCALAPPDATA%\JSgithub`。
///
/// 所有运行数据都收拢到这里，并按用途分目录：
/// - `config\`  配置、节点清单与各类备份（AES-256 加密）
/// - `log\`     运行日志 / 服务日志（纯文本，便于排障）
/// - `data\`    访问记录、服务状态（加密）
/// - `runtime\`  PAC 等必须交给系统读取的临时运行时文件
pub fn data_dir() -> PathBuf {
    DATA_DIR
        .get_or_init(|| {
            let root = default_data_root();
            ensure_layout(&root);
            migrate_legacy_data(&root);
            root
        })
        .clone()
}

fn default_data_root() -> PathBuf {
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        if !local.trim().is_empty() {
            return PathBuf::from(local).join(LEGACY_DIR_NAME);
        }
    }
    if let Ok(roaming) = std::env::var("APPDATA") {
        if !roaming.trim().is_empty() {
            return PathBuf::from(roaming).join(LEGACY_DIR_NAME);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            if is_dir_writable(dir) {
                return dir.to_path_buf();
            }
        }
    }
    std::env::temp_dir().join(LEGACY_DIR_NAME)
}

fn ensure_layout(root: &Path) {
    for sub in ["config", "log", "data", "runtime"] {
        let _ = fs::create_dir_all(root.join(sub));
    }
}

fn legacy_data_roots(root: &Path) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(dir) = installed_data_dir() {
        roots.push(dir);
    }
    roots.push(program_data_dir());
    if let Some(dir) = legacy_local_data_dir() {
        roots.push(dir);
    }
    roots.push(root.to_path_buf());
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            roots.push(dir.to_path_buf());
        }
    }
    let mut out: Vec<PathBuf> = Vec::new();
    for dir in roots {
        if dir == root {
            continue;
        }
        if dir.as_os_str().is_empty() || out.contains(&dir) {
            continue;
        }
        out.push(dir);
    }
    out
}

/// 将 v1.2（ProgramData / 便携版 exe 目录 / 旧 LanQiao 目录）的数据迁入新结构。
/// 仅在新目录尚无 `config\config.json` 时执行；配置文件迁移为密文并删除旧明文。
fn migrate_legacy_data(root: &Path) {
    let new_config = root.join("config").join("config.json");
    if new_config.exists() {
        return;
    }
    let Some(legacy) = legacy_data_roots(root).into_iter().find(|dir| {
        dir.join("config.json").is_file()
            || dir.join("github_hosts.txt").is_file()
            || dir.join("visit_history.json").is_file()
    }) else {
        return;
    };

    let json_files = [
        "config.json",
        "config.json.broken",
        "github_hosts.txt",
        "git_mirror_backup.json",
        "git_tuning_backup.json",
        "git_proxy_backup.json",
        "wininet_backup.json",
        "visit_history.json",
    ];
    for name in json_files {
        let src = legacy.join(name);
        if !src.is_file() {
            continue;
        }
        let (sub, target_name) = if name == "visit_history.json" {
            ("data", name)
        } else {
            ("config", name)
        };
        let dst = root.join(sub).join(target_name);
        let _ = crate::core::secure_store::migrate_file(&src, &dst);
    }
    let status_src = legacy.join("service_status.json");
    if status_src.is_file() {
        let _ = crate::core::secure_store::migrate_file(
            &status_src,
            &root.join("data").join("service_status.json"),
        );
    }

    // 日志保持纯文本，迁移后删除旧文件，确保旧目录不再残留运行数据。
    for name in ["app.log", "service.log", "service_boot_error.log"] {
        let src = legacy.join(name);
        if !src.is_file() {
            continue;
        }
        let dst = root.join("log").join(name);
        if !dst.exists() && fs::copy(&src, &dst).is_ok() {
            let _ = fs::remove_file(&src);
        }
    }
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

pub fn config_dir() -> PathBuf {
    data_dir().join("config")
}

pub fn log_dir() -> PathBuf {
    data_dir().join("log")
}

pub fn data_store_dir() -> PathBuf {
    data_dir().join("data")
}

pub fn runtime_dir() -> PathBuf {
    data_dir().join("runtime")
}

pub fn config_path() -> PathBuf {
    config_dir().join("config.json")
}

pub fn log_file_path() -> PathBuf {
    log_dir().join("app.log")
}

pub fn service_log_path() -> PathBuf {
    log_dir().join("service.log")
}

pub fn service_status_path() -> PathBuf {
    data_store_dir().join("service_status.json")
}

pub fn visit_history_path() -> PathBuf {
    data_store_dir().join("visit_history.json")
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
    match crate::core::secure_store::read_string(path) {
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
            logger::warn(format!(
                "读取/解密 config.json 失败（{e}），已备份并回退默认配置"
            ));
            let broken = path.with_extension("json.broken");
            let _ = fs::copy(path, &broken);
            let cfg = AppConfig::default();
            let _ = save_config_at(path, &cfg);
            cfg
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
        fs::create_dir_all(parent).map_err(|e| format!("创建配置目录失败：{e}"))?;
    }
    crate::core::secure_store::write_string(path, &json)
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

    #[test]
    fn proxy_defaults_are_localhost_safe() {
        let cfg = AppConfig::default();
        assert!(!cfg.proxy_enabled);
        assert_eq!(cfg.proxy_upstream, "builtin");
        assert!(cfg.proxy_port >= 1024);
        assert!(cfg.proxy_apply_pac);
    }

    #[test]
    fn sanitize_rejects_bad_custom_upstream() {
        let mut cfg = AppConfig {
            proxy_upstream: "custom".to_string(),
            proxy_custom_url: "ftp://example.com".to_string(),
            ..Default::default()
        };
        cfg.sanitize();
        assert_eq!(cfg.proxy_upstream, "builtin");
        assert!(cfg.proxy_custom_url.is_empty());
    }
}
